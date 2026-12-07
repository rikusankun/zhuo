//! 只读取上下文：会话、角色补充设定、世界书、Markdown 设定回读、前情提要、实体档案、角色状态。
//!
//! 这里唯一允许的写操作是 `replace_lore_entries`（把本轮 lore 重新索引），
//! 它的结果会被同一轮的检索用到，顺序不能挪。
//!
//! 关于锁：`std::sync::Mutex` 不可重入，所以凡是要走 `hub.vault()` / `hub.with_chat()`
//! 的读取都在拿全局库锁之前做完。本函数返回的是「拷贝出来的视图」，
//! 调用方拿到 `ChatView` 时全局锁已经释放。

use crate::prompt::render_state;
use crate::routes::{ChatRequest, DEFAULT_USER_NAME};
use crate::services::lore;
use crate::services::lore::card_lore_entries;
use crate::state::ServerState;
use zhuo_llm::Msg;
use zhuo_memory::{MemoryStore, PromptHit};

/// 一轮对话需要的全部只读输入。全部是拷贝，不持有任何锁或借用。
pub struct ChatView {
    /// 已应用「角色补充设定」后的角色卡
    pub card: zhuo_card::Card,
    /// 玩家自设（名 / 描述），未设置时为 None
    pub persona: Option<(String, String)>,
    /// 会话 id（已按 legacy 规则回填）
    pub chat_id: String,
    /// 本轮写入前最后一条消息 id，用于乐观并发检查
    pub expected_last_id: i64,
    /// 历史（regenerate 时已截掉最后一问一答）
    pub history: Vec<Msg>,
    /// 本轮检索命中的记忆 / 设定 / 世界书
    pub hits: Vec<PromptHit>,
    /// 当前会话对应的 Markdown 书名，为空表示还没落盘
    pub book_title: String,
    /// 前情提要
    pub recap: Option<String>,
    /// 角色状态渲染后的文本
    pub state: Option<String>,
    /// 实体档案块
    pub entity: Option<String>,
    /// 玩家显示名（决定 stop 串与 {{user}} 替换）
    pub user_name: String,
}

impl ChatView {
    /// 前情提要字数，只用于日志
    pub fn recap_chars(&self) -> usize {
        self.recap.as_ref().map(|s| s.chars().count()).unwrap_or(0)
    }

    /// 角色名（决定 stop 串与 {{char}} 替换）
    pub fn char_name(&self) -> &str {
        self.card.name.as_str()
    }

    /// 存储键（角色 id）
    pub fn card_key(&self) -> &str {
        self.card.id.as_str()
    }
}

/// 读取一轮对话所需的全部上下文。出错返回给前端看的中文提示。
pub fn load(st: &ServerState, req: &ChatRequest) -> Result<ChatView, String> {
    let mut card = st.find_card(&req.card).map_err(|e| format!("{e:#}"))?;
    let chat_id = if req.chat_id.is_empty() {
        format!("legacy-{}", card.id)
    } else {
        req.chat_id.clone()
    };

    // 会话索引在全局库，原始消息在会话库——两段锁分开取，避免交叉持锁
    let active_chat = {
        let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
        match mem.get_chat(&chat_id) {
            Ok(Some(c)) if c.card == card.id => c,
            Ok(Some(_)) => return Err("会话不属于当前角色".into()),
            Ok(None) if req.chat_id.is_empty() => {
                match mem.create_chat(&chat_id, &card.id, "默认对话") {
                    Ok(c) => c,
                    Err(e) => return Err(format!("create chat: {e:#}")),
                }
            }
            Ok(None) => return Err("会话不存在，请刷新后重试".into()),
            Err(e) => return Err(format!("read chat: {e:#}")),
        }
    };

    st.hub
        .with_chat(&chat_id, |c| {
            c.ensure_meta(&chat_id, &card.id, &active_chat.title)
        })
        // 这个会话的库打不开，绝大多数不是程序坏了，而是文件被占着：Windows 上
        // 杀毒、网盘同步、备份工具都会短暂按住 .db。原文（带绝对路径和
        // `Error code 14`）留在日志，界面只给能照着做的一句。
        .map_err(|e| {
            tracing::warn!("[view] {chat_id}: 打开会话库失败: {e:#}");
            "打不开这个会话的数据库：文件可能被杀毒软件或同步盘占用着，关掉占用方再试".to_string()
        })?;

    let expected_last_id = st
        .hub
        .with_chat(&chat_id, |c| c.last_message_id())
        .map_err(|e| format!("read last message: {e:#}"))?;

    let mut history = st
        .hub
        .with_chat(&chat_id, |c| c.history(200))
        .map_err(|e| format!("read history: {e:#}"))?;

    // 设定回读：这本书目录下的 Markdown 设定也进索引，
    // 在 Obsidian 里改完下一句就生效（文件即数据库，不靠手动导入）
    // ⚠️ 必须在拿 memory 锁之前做完：hub.vault() / with_chat() 内部会再读全局设置，
    // 而 std::sync::Mutex 不可重入，持锁调用会把自己锁死、连着整个 worker 卡住。
    let book_title = st
        .hub
        .with_chat(&chat_id, |c| c.meta())
        .ok()
        .flatten()
        .map(|m| m.chat_title)
        .unwrap_or_default();
    let book_entries = if book_title.trim().is_empty() {
        Vec::new()
    } else {
        match st.hub.vault().read_book(&book_title) {
            Ok(entries) => entries,
            Err(e) => {
                tracing::warn!("[vault] 设定回读失败(已跳过): {e:#}");
                Vec::new()
            }
        }
    };

    // 前情提要 + 实体档案也走 hub/vault，同样必须在拿锁之前取好
    let recap = st
        .hub
        .with_chat(&chat_id, |c| c.meta())
        .ok()
        .flatten()
        .map(|m| m.summary.trim().to_string())
        .filter(|s| !s.is_empty());
    let entity = if book_title.trim().is_empty() {
        None
    } else {
        lore::entity_block(&st.hub.vault(), &book_title, &req.message, 2, 800)
    };

    let overrides = with_memory(st, |mem| {
        mem.get_setting(&format!("card_overrides:{}", card.id))
    });

    // 角色补充设定：覆盖卡里为空/想改的字段，不动原始角色卡文件
    if let Ok(Some(raw)) = overrides {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
            let apply = |field: &str, target: &mut String| {
                if let Some(text) = v.get(field).and_then(|x| x.as_str()) {
                    if !text.trim().is_empty() {
                        *target = text.trim().to_string();
                    }
                }
            };
            apply("mes_example", &mut card.mes_example);
            apply("system_prompt", &mut card.system_prompt);
            apply("post_history", &mut card.post_history_instructions);
            apply("description", &mut card.description);
        }
    }

    if req.regenerate {
        let len = history.len();
        if len < 2
            || history[len - 1].role != "assistant"
            || history[len - 2].role != "user"
            || history[len - 2].content != req.message
        {
            return Err("只能重新生成最后一轮已保存的回复".into());
        }
        history.truncate(len - 2);
    }

    let worldbook = match with_memory(st, |mem| mem.get_setting("worldbook")) {
        Ok(Some(raw)) => match serde_json::from_str::<zhuo_card::WorldBook>(&raw) {
            Ok(book) => Some(book),
            Err(e) => return Err(format!("parse saved worldbook: {e}")),
        },
        Ok(None) => None,
        Err(e) => return Err(format!("read saved worldbook: {e:#}")),
    };

    let mut scan: Vec<_> = history.iter().map(|m| m.content.clone()).collect();
    scan.push(req.message.clone());
    let mut lore_entries = card_lore_entries(
        &card,
        &st.world,
        worldbook.as_ref(),
        &req.lore_entries,
        &req.world_info,
        Some(&scan),
    );
    if !book_entries.is_empty() {
        lore_entries.extend(lore::vault_lore_entries(&book_title, &book_entries));
    }
    with_memory(st, |mem| mem.replace_lore_entries(&card.id, &lore_entries))
        .map_err(|e| format!("index character lore: {e:#}"))?;

    // 检索查询：先用当前句。指代句（「她呢？」「然后呢？」）单看本句分词后全是停用词，
    // 零召回；这时候才退回「最近几轮 + 当前句」。不无条件扩窗的原因：前文一大段
    // 无关的话会把 bm25 分数稀释，正常提问反而更容易召回偏的东西。
    // 检索失败只降级、不中断：检索是增强，不是这一轮的前置条件。
    // 宁可这轮少带一点背景，也不能让用户点发送后直接收到报错。
    let hits = match with_memory(st, |mem| mem.search_prompt_context(&card.id, &req.message)) {
        Ok(hits) if hits.iter().any(|h| h.score.is_finite()) => hits,
        Ok(_) => {
            let query = retrieval_query(&history, &req.message, RETRIEVAL_WINDOW);
            match with_memory(st, |mem| mem.search_prompt_context(&card.id, &query)) {
                Ok(hits) => hits,
                Err(e) => {
                    tracing::warn!("[retrieve] 扩窗检索失败(已跳过): {e:#}");
                    Vec::new()
                }
            }
        }
        Err(e) => {
            tracing::warn!("[retrieve] 检索失败(已跳过): {e:#}");
            Vec::new()
        }
    };

    let state = with_memory(st, |mem| mem.get_state(&card.id))
        .map_err(|e| format!("read character state: {e:#}"))?
        .and_then(|state| render_state(&state));

    let persona = req
        .persona
        .as_ref()
        .map(|p| (p.name.clone(), p.description.clone()));
    let user_name = persona
        .as_ref()
        .map(|(n, _)| n.clone())
        .unwrap_or_else(|| DEFAULT_USER_NAME.to_string());

    Ok(ChatView {
        card,
        persona,
        chat_id: active_chat.id,
        expected_last_id,
        history,
        hits,
        book_title,
        recap,
        state,
        entity,
        user_name,
    })
}

thread_local! {
    /// 当前线程持有全局库锁的嵌套层数，只在 debug 构建里用于抓重入。
    static MEMORY_LOCK_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// 全局库锁的唯一入口：只包住一次读写，出闭包即释放。
///
/// 两条约束靠这个函数维持，而不是靠注释（拆分前正是靠注释）：
/// 1. **锁不跨 `hub.*` 调用**。`hub.with_chat` / `hub.vault()` 内部会再取这把锁，
///    `std::sync::Mutex` 不可重入，真重入就是整个 worker 静默卡死；
/// 2. **锁不跨 prompt 组装**。否则两路对话在 CPU 上串行，第二路要多等一路的组装时间。
///
/// 重入在 debug 下会立刻 panic 并说明原因，把「卡死」变回「一行报错」。
fn with_memory<T>(st: &ServerState, f: impl FnOnce(&MemoryStore) -> T) -> T {
    debug_assert_eq!(
        MEMORY_LOCK_DEPTH.with(|depth| depth.get()),
        0,
        "全局库锁重入：外层还持着 with_memory，继续下去会把自己锁死"
    );
    let guard = st.memory.lock().unwrap_or_else(|e| e.into_inner());
    MEMORY_LOCK_DEPTH.with(|depth| depth.set(depth.get() + 1));
    let _reset = DepthGuard;
    f(&guard)
}

struct DepthGuard;

impl Drop for DepthGuard {
    fn drop(&mut self) {
        MEMORY_LOCK_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// 指代句兜底检索时带上的历史条数：6 条 = 3 轮。
const RETRIEVAL_WINDOW: usize = 6;

/// 把最近 `turns` 条消息和当前句拼成一段检索文本。
///
/// 只用于「当前句零召回」的兜底。历史里的空消息跳过，避免拼出一堆换行撑大查询。
fn retrieval_query(history: &[Msg], current: &str, turns: usize) -> String {
    let mut parts: Vec<&str> = history
        .iter()
        .rev()
        .take(turns)
        .rev()
        .map(|m| m.content.trim())
        .filter(|c| !c.is_empty())
        .collect();
    let current = current.trim();
    if !current.is_empty() {
        parts.push(current);
    }
    parts.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retrieval_query_keeps_recent_turns_plus_current_sentence() {
        let history: Vec<Msg> = ["第一句", "", "苏菲说她师父在冬堡", "好的"]
            .iter()
            .map(|c| Msg {
                role: "user".into(),
                content: c.to_string(),
            })
            .collect();
        let query = retrieval_query(&history, "她呢？", 2);
        assert_eq!(
            query, "苏菲说她师父在冬堡\n好的\n她呢？",
            "只取最近 2 条，空消息跳过"
        );
        // 历史不够时不能报错，也不能拼出开头的空行
        assert_eq!(retrieval_query(&[], "她呢？", 6), "她呢？");
    }

    /// 「她呢？」这类指代句单看本句是零召回，接上前文才有命中。
    #[test]
    fn pronoun_sentence_recalls_lore_only_with_the_window() {
        let st = ServerState::for_test();
        let entries = vec![zhuo_memory::LoreEntry {
            source_key: "vault:测试书:维尔".into(),
            title: "维尔".into(),
            triggers: "维尔".into(),
            secondary_triggers: String::new(),
            content: "维尔是苏菲的导师，常年待在冬堡。".into(),
            constant: false,
            enabled: true,
            selective: false,
            case_sensitive: false,
            match_whole_words: true,
            order: 3,
            scan_depth: None,
        }];
        with_memory(&st, |mem| mem.replace_lore_entries("苏菲18", &entries)).expect("写索引");

        let bare = with_memory(&st, |mem| mem.search_prompt_context("苏菲18", "她呢？")).unwrap();
        assert!(
            !bare.iter().any(|h| h.score.is_finite()),
            "本句「她呢？」不该召回任何东西：{bare:?}"
        );

        let history: Vec<Msg> = ["苏菲的师父是谁？"]
            .iter()
            .map(|c| Msg {
                role: "user".into(),
                content: c.to_string(),
            })
            .collect();
        let query = retrieval_query(&history, "她呢？", RETRIEVAL_WINDOW);
        let widened = with_memory(&st, |mem| mem.search_prompt_context("苏菲18", &query)).unwrap();
        assert!(
            widened.iter().any(|h| h.title == "维尔"),
            "扩窗后应命中维尔：{widened:?}"
        );
    }

    #[test]
    #[should_panic(expected = "全局库锁重入")]
    fn nested_memory_lock_fails_fast_instead_of_deadlocking() {
        // 拆分前的写法是「持锁调 hub.vault()」，在真实进程里表现为整个 worker 卡死。
        // 现在同一线程第二次进 with_memory 会直接 panic，留下可读的调用栈。
        let st = ServerState::for_test();
        with_memory(&st, |_| {
            with_memory(&st, |_| {});
        });
    }

    #[test]
    fn memory_lock_is_released_after_each_call() {
        let st = ServerState::for_test();
        with_memory(&st, |mem| mem.set_setting("probe", "1")).expect("写设置应成功");
        // 前一次调用已出闭包，这里能再拿到锁；若没释放，这行会阻塞到超时
        let value = with_memory(&st, |mem| mem.get_setting("probe")).expect("读设置应成功");
        assert_eq!(value.as_deref(), Some("1"), "锁释放后应能读到刚写入的值");
    }
}
