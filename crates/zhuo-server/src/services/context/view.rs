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
    /// 【未完的事】线索块（B3）：只在 `ZHUO_THREADS=1` 且句中提到当事人时才有。
    pub threads: Option<String>,
    /// 【关系】块（B4）：只在 `ZHUO_RELATIONS=1` 且句中同时出现这一对时才有。
    pub relations: Option<String>,
    /// 【偏好】常驻块（D5）：只在 `ZHUO_PREFERENCES=1` 且 `设定/偏好.md` 里有条目时才有。
    pub preferences: Option<String>,
    /// 【图谱】块（C7/C8/D1·图）：只在 `ZHUO_GRAPH=1` 且消息提到实体时才有。
    pub graph: Option<String>,
    /// 【规则】块（D1 第五路）：只在 `ZHUO_RULES=1` 且消息命中规则条件词时才有。
    pub rules: Option<String>,
    /// EverOS 旁挂检索回来的块。
    ///
    /// 在 `view::load` 里永远是 `None`——它要发 HTTP，而这里是同步的文件读。
    /// 由 `routes::chat` 在装配之前填：没开 EverOS、这一轮不该带背景、或
    /// 检索超时，都保持 `None`，提示词因此与开关引入前逐字节一致。
    pub everos: Option<String>,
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

    let t_start = std::time::Instant::now();
    let expected_last_id = st
        .hub
        .with_chat(&chat_id, |c| c.last_message_id())
        .map_err(|e| format!("read last message: {e:#}"))?;

    let mut history = st
        .hub
        .with_chat(&chat_id, |c| c.history(MAX_HISTORY_READ))
        .map_err(|e| format!("read history: {e:#}"))?;
    let t_history = std::time::Instant::now();

    // 设定回读：这本书目录下的 Markdown 设定也进索引，
    // 在 Obsidian 里改完下一句就生效（文件即数据库，不靠手动导入）
    // ⚠️ 必须在拿 memory 锁之前做完：hub.vault() / with_chat() 内部会再读全局设置，
    // 而 std::sync::Mutex 不可重入，持锁调用会把自己锁死、连着整个 worker 卡住。
    let meta = st.hub.with_chat(&chat_id, |c| c.meta()).ok().flatten();
    // 书键（标题_会话id）：同名会话各自成书，目录名要带会话 id
    let book_title = meta
        .as_ref()
        .map(|m| zhuo_memory::vault::Vault::book_key(&m.chat_title, &chat_id))
        .unwrap_or_default();
    let book_entries = if book_title.trim().is_empty() {
        Vec::new()
    } else {
        cached_book_entries(st, &book_title)
    };
    let t_book = std::time::Instant::now();

    // 前情提要：优先按章取最近几章（每整理一批一章），老会话没有章就用 meta 里那一段。
    // 章数不固定，用字数封顶：从最新的往前装，装到 RECAP_TOTAL_CHARS 为止。
    const RECAP_TOTAL_CHARS: usize = 600;
    let chapters = st
        .hub
        .with_chat(&chat_id, |c| c.recent_chapters(12))
        .unwrap_or_default();
    let recap = {
        let mut picked: Vec<String> = Vec::new();
        let mut used = 0usize;
        for (_, _, text) in chapters.iter().rev() {
            let n = text.chars().count();
            if !picked.is_empty() && used + n > RECAP_TOTAL_CHARS {
                break;
            }
            used += n;
            picked.push(text.clone());
        }
        picked.reverse();
        if picked.is_empty() {
            meta.as_ref()
                .map(|m| m.summary.trim().to_string())
                .filter(|s| !s.is_empty())
        } else {
            Some(picked.join("\n"))
        }
    };
    let entity = if book_title.trim().is_empty() {
        None
    } else {
        lore::entity_block(&st.hub.vault(), &book_title, &req.message, 2, 800)
    };
    // B3：开关默认关 → `threads_block` 直接返回 None，下面这条路径与引入前逐字节一致。
    let threads = if book_title.trim().is_empty() {
        None
    } else {
        lore::threads_block(&st.hub.vault(), &book_title, &req.message, 800)
    };
    // B4：同理，`ZHUO_RELATIONS` 默认关时恒为 None。
    let relations = if book_title.trim().is_empty() {
        None
    } else {
        lore::relations_block(&st.hub.vault(), &book_title, &req.message, 800)
    };
    // D5：偏好是「常驻」块——每轮都带，不跟背景块节奏走；开关默认关，恒 None 时
    // 与引入前逐字节一致。
    let preferences = if book_title.trim().is_empty() {
        None
    } else {
        lore::preferences_block(&st.hub.vault(), &book_title)
    };
    // D1·图：句子提到实体时带【图谱】；开关默认关恒 None。
    let graph = if book_title.trim().is_empty() {
        None
    } else {
        lore::graph_block(&st.hub.vault(), &book_title, &req.message)
    };
    // D1 规则：消息命中规则条件词才带【规则】；开关默认关恒 None。
    let rules = if book_title.trim().is_empty() {
        None
    } else {
        lore::rules_block(&st.hub.vault(), &book_title, &req.message)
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
    let t_build = std::time::Instant::now();
    // 内容指纹没变就不碰 lore 表：这一步要把整表（含几万字设定）读出来逐字段比较，
    // 是首字链里最贵的一段。
    let fp = lore_fingerprint(&lore_entries);
    let stale = st
        .lore_fp
        .lock()
        .map(|m| m.get(&card.id) != Some(&fp))
        .unwrap_or(true);
    if stale {
        with_memory(st, |mem| mem.replace_lore_entries(&card.id, &lore_entries))
            .map_err(|e| format!("index character lore: {e:#}"))?;
        if let Ok(mut m) = st.lore_fp.lock() {
            m.insert(card.id.clone(), fp);
        }
    }
    let t_lore = std::time::Instant::now();

    // 检索查询：先用当前句。指代句（「她呢？」「然后呢？」）单看本句分词后全是停用词，
    // 零召回；这时候才退回「最近几轮 + 当前句」。不无条件扩窗的原因：前文一大段
    // 无关的话会把 bm25 分数稀释，正常提问反而更容易召回偏的东西。
    // 检索失败只降级、不中断：检索是增强，不是这一轮的前置条件。
    // 宁可这轮少带一点背景，也不能让用户点发送后直接收到报错。
    let hits = match with_memory(st, |mem| mem.search_prompt_context(&card.id, &req.message)) {
        Ok(hits) if !hits.is_empty() => hits,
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

    // 首字前开销拆解：整条链只有这几段，慢了要能一眼看出是哪一段
    tracing::info!(
        "[perf] open+history={:.1}ms book={:.1}ms lore_build={:.1}ms lore_index={:.1}ms retrieve={:.1}ms",
        t_history.duration_since(t_start).as_secs_f64() * 1000.0,
        (t_book - t_history).as_secs_f64() * 1000.0,
        (t_build - t_book).as_secs_f64() * 1000.0,
        (t_lore - t_build).as_secs_f64() * 1000.0,
        t_lore.elapsed().as_secs_f64() * 1000.0,
    );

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
        threads,
        relations,
        preferences,
        graph,
        rules,
        everos: None,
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

/// 每轮从会话库读多少条历史。
///
/// 组装阶段最多只留 32 轮（64 条，`budget_history` 的上限），多读的必然被丢掉，
/// 却要在 SQLite 里反序列化 + 跨进程拷贝一遍。留 8 条余量给重生成时的回退。
const MAX_HISTORY_READ: usize = 72;

/// 设定条目的内容指纹：key、触发词、正文都参与，顺序变了也算变。
fn lore_fingerprint(entries: &[zhuo_memory::LoreEntry]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for e in entries {
        e.source_key.hash(&mut h);
        e.title.hash(&mut h);
        e.content.hash(&mut h);
        e.triggers.hash(&mut h);
        e.secondary_triggers.hash(&mut h);
        e.constant.hash(&mut h);
        e.enabled.hash(&mut h);
        e.order.hash(&mut h);
    }
    h.finish()
}

/// 读一本书的设定条目，按目录签名缓存。
///
/// 签名是书目录里每个 md 的（相对路径, 修改时间, 字节数）：在 Obsidian 里改完保存，
/// 下一句立刻生效；没改过就直接复用上次解析结果，省掉一轮 200KB 的读盘和解析。
fn cached_book_entries(st: &ServerState, book: &str) -> Vec<zhuo_memory::vault::BookEntry> {
    let vault = st.hub.vault();
    let sig = book_signature(&vault.book_dir(book));
    if let Ok(cache) = st.book_cache.lock() {
        if cache.book == book && cache.sig == sig {
            return cache.entries.clone();
        }
    }
    let entries = match vault.read_book(book) {
        Ok(entries) => entries,
        Err(e) => {
            tracing::warn!("[vault] 设定回读失败(已跳过): {e:#}");
            return Vec::new();
        }
    };
    if let Ok(mut cache) = st.book_cache.lock() {
        cache.book = book.to_string();
        cache.sig = sig;
        cache.entries = entries.clone();
    }
    entries
}

/// 书目录签名。只 stat 不读内容；正文与摘要目录不参与（它们不进设定索引）。
fn book_signature(dir: &std::path::Path) -> Vec<(String, u64, u64)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let skip = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(|n| n == "正文" || n == "摘要" || n.starts_with('.'))
                    .unwrap_or(true);
                if !skip {
                    stack.push(path);
                }
                continue;
            }
            if path.extension().and_then(|s| s.to_str()) != Some("md") {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            let rel = path
                .strip_prefix(dir)
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            out.push((rel, mtime, meta.len()));
        }
    }
    out.sort();
    out
}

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
        assert!(bare.is_empty(), "本句「她呢？」不该召回任何东西：{bare:?}");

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
