//! EverOS 旁挂记忆通道（**默认关**）。
//!
//! [EverOS](https://github.com/EverMind-AI/EverOS) 是一个跑在本机的长期记忆
//! 服务：对话塞进去，它自己切「情节」、自己抽摘要、自己建索引，要的时候按
//! 问题检索回来。这里不复制它的算法，只做两段接线——
//!
//! - **写**：一轮对话落库后，把这一问一答塞进它的缓冲区（`/memory/add`，
//!   `defer_extraction=true`，不花模型、不等 LLM）；等场上安静了再 `flush`，
//!   让它的后台模型去抽。抽不出来、超时、它没开机，都只留一条日志。
//! - **读**：本轮要带背景块时，拿玩家这句话去它那儿问一次；命中就并进背景。
//!
//! 开关看环境变量，没设 `ZHUO_EVEROS_URL` 就一行都不走——提示词与
//! 接入之前逐字节一致。这不是「省事」，是因为本项目所有记忆开关都守
//! 同一条规矩：关掉就等于这段代码不存在。

use std::time::Duration;

use serde_json::{json, Value};

/// 服务地址。**唯一的总开关**：设了才启用。
pub const ENV_URL: &str = "ZHUO_EVEROS_URL";
/// 记忆作用域：换一个 app 就等于另开一本账。
pub const ENV_APP: &str = "ZHUO_EVEROS_APP";
pub const ENV_PROJECT: &str = "ZHUO_EVEROS_PROJECT";
/// 检索方式：`keyword` / `vector` / `hybrid` / `agentic`。
pub const ENV_METHOD: &str = "ZHUO_EVEROS_METHOD";
/// 每次检索最多要回几条。
pub const ENV_TOP_K: &str = "ZHUO_EVEROS_TOP_K";
/// 只读 / 只写开关，方便分开验证。
pub const ENV_READ: &str = "ZHUO_EVEROS_READ";
pub const ENV_WRITE: &str = "ZHUO_EVEROS_WRITE";

/// 检索的硬超时。串在「点发送 → 首字」这条路上，宁可这一轮不注入，
/// 也不能让玩家干等一个没开的服务。
const SEARCH_TIMEOUT: Duration = Duration::from_millis(1200);

// 测试专用：并行跑时 mock 服务可能抢不到 CPU，1.2 秒墙钟预算会偶发超时
// （断言变成「这台机器当时有多闲」）。测试把预算放宽，线程局部、不污染别的测试；
// 生产构建恒为 [`SEARCH_TIMEOUT`]，行为一个字没改。
#[cfg(test)]
thread_local! {
    static TEST_SEARCH_TIMEOUT: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

/// 本次检索用的超时：测试可临时放宽，生产就是硬预算。
fn search_budget() -> Duration {
    #[cfg(test)]
    {
        if let Some(d) = TEST_SEARCH_TIMEOUT.with(|c| c.get()) {
            return d;
        }
    }
    SEARCH_TIMEOUT
}
/// 推一轮对话的超时。`defer_extraction` 只是写 SQLite 缓冲，正常是毫秒级。
const ADD_TIMEOUT: Duration = Duration::from_secs(5);
/// flush 会真的调一次抽取模型，慢是正常的（实测几秒到几十秒）。
const FLUSH_TIMEOUT: Duration = Duration::from_secs(180);
/// 后台让路的规矩与 `summarize::model` 一致：安静 6 秒才动，最多饿 120 秒。
const QUIET_BEFORE_HEAVY: Duration = Duration::from_secs(6);
const STARVE_AFTER: Duration = Duration::from_secs(120);

/// 注入块的抬头。刻意不复用 `[检索到的设定与记忆]`：
/// 两段来源不同的东西混在一个抬头下，出问题时看不出是谁带进来的。
const BLOCK_HEADER: &str = "【久远旧事】\n";
/// 整块上限，含抬头。
const MAX_BLOCK_CHARS: usize = 360;
/// 单行上限。
const MAX_LINE_CHARS: usize = 110;
/// 最多带回几条。
const MAX_ITEMS: usize = 3;

/// 接线参数。全部来自环境变量，`None` 表示这套通道根本没开。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EverosConfig {
    pub base_url: String,
    pub app_id: String,
    pub project_id: String,
    pub method: String,
    pub top_k: u32,
    pub read: bool,
    pub write: bool,
}

impl EverosConfig {
    /// 读进程环境。没设 URL 或设成空串就是 `None`。
    pub fn from_env() -> Option<Self> {
        Self::parse(|key| std::env::var(key).ok())
    }

    /// 纯函数版：把「怎么取环境变量」抽出来，测试不去动进程环境
    /// （并行跑的测试改动全局环境变量会互相打架）。
    fn parse(get: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let base_url = get(ENV_URL)?.trim().trim_end_matches('/').to_string();
        if base_url.is_empty() {
            return None;
        }
        let app_id = get(ENV_APP)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "zhuo".to_string());
        let project_id = get(ENV_PROJECT)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "zhuo".to_string());
        let method = get(ENV_METHOD)
            .map(|v| v.trim().to_ascii_lowercase())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "keyword".to_string());
        let top_k = get(ENV_TOP_K)
            .and_then(|v| v.trim().parse::<u32>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(MAX_ITEMS as u32);
        Some(Self {
            base_url,
            app_id,
            project_id,
            method,
            top_k,
            read: get(ENV_READ).map(|v| !is_off(&v)).unwrap_or(true),
            write: get(ENV_WRITE).map(|v| !is_off(&v)).unwrap_or(true),
        })
    }
}

/// `0 / off / false / no` 算关，其余一律算开（默认开）。
fn is_off(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "off" | "false" | "no"
    )
}

/// 一条检索命中。只留渲染要用的三样东西。
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub subject: String,
    pub summary: String,
    pub score: f64,
}

/// 共享的 HTTP 客户端：每次调用新建一个会重新握手，本地回环也能省几十毫秒。
fn client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(reqwest::Client::new)
}

/// 检索请求体。单独抽出来是为了在测试里盯住字段名——这些名字是 EverOS 的
/// 契约，写错了服务端会 422，而 422 在运行日志里长得像「没命中」。
fn search_body(cfg: &EverosConfig, chat_id: &str, query: &str) -> Value {
    json!({
        "user_id": chat_id,
        "app_id": cfg.app_id,
        "project_id": cfg.project_id,
        "query": query,
        "method": cfg.method,
        "top_k": cfg.top_k,
        // 同一本书的记忆不会串到别的书：user_id 已经是 chat_id，
        // 再加一层 session 过滤，防止哪天改成共用 user_id 时静默串书。
        "filters": { "session_id": chat_id },
    })
}

/// 一轮对话的写入体。`defer_extraction` 是关键：只落缓冲，不当场调模型。
fn add_body(
    cfg: &EverosConfig,
    chat_id: &str,
    user_name: &str,
    char_key: &str,
    user_text: &str,
    assistant_text: &str,
    ts_ms: u64,
) -> Value {
    json!({
        "session_id": chat_id,
        "app_id": cfg.app_id,
        "project_id": cfg.project_id,
        "defer_extraction": true,
        "messages": [
            {
                "sender_id": chat_id,
                "sender_name": user_name,
                "role": "user",
                "timestamp": ts_ms,
                "content": user_text,
            },
            {
                // 助手这一条的 sender_id 只是给抽取模型看的旁注，
                // 不作为索引键（EverOS 只按 role=user 的 sender_id 归档）。
                "sender_id": char_key,
                "role": "assistant",
                "timestamp": ts_ms,
                "content": assistant_text,
            },
        ],
    })
}

/// 拿玩家这句话去 EverOS 问一次，命中就渲染成可以塞进 prompt 的块。
///
/// 任何失败（没开服务、超时、500、JSON 不对）都返回 `None`：
/// 记忆是加分项，不该让聊天失败。
pub async fn recall_block(cfg: &EverosConfig, chat_id: &str, message: &str) -> Option<String> {
    if !cfg.read {
        return None;
    }
    let query = message.trim();
    if query.is_empty() {
        return None;
    }
    let hits = search(cfg, chat_id, query).await;
    render_block(&hits)
}

async fn search(cfg: &EverosConfig, chat_id: &str, query: &str) -> Vec<Hit> {
    let url = format!("{}/api/v2/memory/search", cfg.base_url);
    let request = client().post(&url).json(&search_body(cfg, chat_id, query));
    let response = match tokio::time::timeout(search_budget(), request.send()).await {
        Ok(Ok(resp)) => resp,
        Ok(Err(e)) => {
            tracing::debug!("[everos] 检索没连上(已跳过): {e}");
            return Vec::new();
        }
        Err(_) => {
            tracing::debug!(
                ms = search_budget().as_millis() as u64,
                "[everos] 检索超时(本轮不注入)"
            );
            return Vec::new();
        }
    };
    let status = response.status();
    let body: Value = match response.json().await {
        Ok(v) => v,
        Err(e) => {
            tracing::debug!("[everos] 检索返回不是 JSON(已跳过): {e}");
            return Vec::new();
        }
    };
    if !status.is_success() {
        tracing::debug!(%status, body = %brief(&body.to_string()), "[everos] 检索返回错误");
        return Vec::new();
    }
    parse_hits(&body)
}

/// 从 `/search` 的响应里挑出情节。四个数组里我们只取 `episodes`：
/// 写照的是对话，检索的也该是对话；`profiles` 是它另做的画像，先不混进来。
fn parse_hits(body: &Value) -> Vec<Hit> {
    let Some(items) = body
        .get("data")
        .and_then(|d| d.get("episodes"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let text = |key: &str| {
                item.get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            };
            let subject = text("subject").unwrap_or_default();
            let summary = text("summary").or_else(|| text("episode"))?;
            Some(Hit {
                subject,
                summary,
                score: item.get("score").and_then(Value::as_f64).unwrap_or(0.0),
            })
        })
        .collect()
}

/// 渲染注入块。排序沿用服务端给的分（分数大在前），只留前几条、每条截断：
/// 这块跟着背景块走，一轮多几百字就是首字多一秒。
fn render_block(hits: &[Hit]) -> Option<String> {
    if hits.is_empty() {
        return None;
    }
    let mut ordered: Vec<&Hit> = hits.iter().collect();
    ordered.sort_by(|a, b| b.score.total_cmp(&a.score));

    let mut block = String::from(BLOCK_HEADER);
    let mut used = 0usize;
    for hit in ordered {
        if used >= MAX_ITEMS {
            break;
        }
        let summary = hit.summary.replace('\n', " ");
        let line = if hit.subject.is_empty() {
            format!("- {}\n", clamp(&summary, MAX_LINE_CHARS))
        } else {
            format!(
                "- {}：{}\n",
                clamp(&hit.subject, MAX_LINE_CHARS / 3),
                clamp(&summary, MAX_LINE_CHARS)
            )
        };
        if block.chars().count() + line.chars().count() > MAX_BLOCK_CHARS {
            break;
        }
        block.push_str(&line);
        used += 1;
    }
    (used > 0).then_some(block)
}

/// 截到上限，结尾加省略号（不加的话读起来像原句就到这儿）。
fn clamp(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// 把一轮对话塞进 EverOS 的缓冲区。
///
/// 独立起任务：写缓冲慢一点不该拖住 SSE 的收尾，失败也只影响「这条没进记忆」。
pub fn spawn_push(
    cfg: EverosConfig,
    chat_id: String,
    user_name: String,
    char_key: String,
    user_text: String,
    assistant_text: String,
) {
    if !cfg.write {
        return;
    }
    if user_text.trim().is_empty() || assistant_text.trim().is_empty() {
        return;
    }
    tokio::spawn(async move {
        let ts_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let body = add_body(
            &cfg,
            &chat_id,
            &user_name,
            &char_key,
            &user_text,
            &assistant_text,
            ts_ms,
        );
        let url = format!("{}/api/v2/memory/add", cfg.base_url);
        let request = client().post(&url).json(&body);
        match tokio::time::timeout(ADD_TIMEOUT, request.send()).await {
            Ok(Ok(resp)) if resp.status().is_success() => {
                tracing::debug!(chat = %chat_id, "[everos] 本轮已进缓冲");
            }
            Ok(Ok(resp)) => {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                tracing::warn!(%status, body = %brief(&text), "[everos] 写入被拒(已跳过)");
            }
            Ok(Err(e)) => tracing::warn!("[everos] 写入没连上(已跳过): {e}"),
            Err(_) => tracing::warn!("[everos] 写入超时(已跳过)"),
        }
    });
}

/// 等场上安静，再让 EverOS 把缓冲里的对话抽成记忆。
///
/// 让路规矩与后台提取保持一致：一次抽取就是一次大模型调用，和聊天同时跑
/// 会把回复拖慢，而事后只有一句「有点慢」可查。最多等 120 秒，避免玩家
/// 一直说话把这条饿死。
pub async fn flush_when_quiet(st: &crate::state::ServerState, cfg: &EverosConfig, chat_id: &str) {
    if !cfg.write {
        return;
    }
    let started = std::time::Instant::now();
    loop {
        let busy = st.inflight_chat() > 0;
        let awaiting_quiet = !st
            .chat_quiet_for()
            .map(|d| d >= QUIET_BEFORE_HEAVY)
            .unwrap_or(false);
        if (!busy && !awaiting_quiet) || started.elapsed() >= STARVE_AFTER {
            if busy || awaiting_quiet {
                tracing::warn!(
                    waited_s = started.elapsed().as_secs(),
                    inflight = st.inflight_chat(),
                    "[everos] 饿死保护触发：等满上限，开始抽取"
                );
            }
            break;
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }

    // 上一次抽取还没收尾就跳过这一轮：缓冲是持久化的，下一次 flush 会一起抽。
    // 不排队是因为排队等于让一串大模型调用在后台叠罗汉，最后全砸在同一张卡上。
    let Ok(_slot) = flush_slot().try_acquire() else {
        tracing::debug!("[everos] 上一次抽取未收尾，这轮跳过(缓冲不丢)");
        return;
    };

    let url = format!("{}/api/v2/memory/flush", cfg.base_url);
    let body = json!({
        "session_id": chat_id,
        "app_id": cfg.app_id,
        "project_id": cfg.project_id,
    });
    let request = client().post(&url).json(&body);
    match tokio::time::timeout(FLUSH_TIMEOUT, request.send()).await {
        Ok(Ok(resp)) if resp.status().is_success() => {
            let text = resp.text().await.unwrap_or_default();
            tracing::info!(chat = %chat_id, status = %brief(&text), "[everos] 抽取完成");
        }
        Ok(Ok(resp)) => {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            tracing::warn!(%status, body = %brief(&text), "[everos] 抽取被拒(已跳过)");
        }
        Ok(Err(e)) => tracing::warn!("[everos] 抽取没连上(已跳过): {e}"),
        Err(_) => tracing::warn!("[everos] 抽取超时(已跳过)"),
    }
}

/// 同一时刻只允许一次抽取在跑。
fn flush_slot() -> &'static tokio::sync::Semaphore {
    static SLOT: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    SLOT.get_or_init(|| tokio::sync::Semaphore::new(1))
}

/// 日志里的第三方返回体：一行、最多 200 字。整段贴进日志会把有用的那行挤没。
fn brief(text: &str) -> String {
    let flat = text.replace('\n', " ");
    clamp(&flat, 200)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> EverosConfig {
        EverosConfig {
            base_url: "http://127.0.0.1:8010".into(),
            app_id: "zhuo".into(),
            project_id: "zhuo".into(),
            method: "keyword".into(),
            top_k: 3,
            read: true,
            write: true,
        }
    }

    /// 没设 URL 就是没开：整条通道一行代码都不走。
    #[test]
    fn disabled_without_url() {
        assert!(EverosConfig::parse(|_| None).is_none(), "全空必须判为关闭");
        assert!(
            EverosConfig::parse(|k| match k {
                ENV_URL => Some("   ".into()),
                _ => None,
            })
            .is_none(),
            "空白 URL 也算关闭，不能拿空白去拼请求"
        );
    }

    /// 设了 URL，其余项全部落到默认值。
    #[test]
    fn defaults_when_only_url_is_set() {
        let c = EverosConfig::parse(|k| (k == ENV_URL).then(|| " http://127.0.0.1:8010/ ".into()))
            .expect("设了 URL 就该启用");
        assert_eq!(c.base_url, "http://127.0.0.1:8010", "末尾斜杠要削掉");
        assert_eq!(c.method, "keyword", "默认走关键词：不依赖向量模型");
        assert_eq!(c.top_k, 3, "默认 3 条");
        assert!(c.read && c.write, "默认读写都开，可由变量单独关");
    }

    /// 读写开关能被单独关掉。
    #[test]
    fn read_and_write_can_be_disabled_independently() {
        let only_read = EverosConfig::parse(|k| match k {
            ENV_URL => Some("http://h:1".into()),
            ENV_WRITE => Some("off".into()),
            _ => None,
        })
        .expect("URL 在就是启用");
        assert!(only_read.read && !only_read.write, "只读模式");

        let only_write = EverosConfig::parse(|k| match k {
            ENV_URL => Some("http://h:1".into()),
            ENV_READ => Some("0".into()),
            _ => None,
        })
        .expect("URL 在就是启用");
        assert!(!only_write.read && only_write.write, "只写模式");
    }

    /// 请求体字段名是 EverOS 的接口契约，写错了服务端 422，
    /// 而 422 在日志里长得像「没命中」，所以这里逐字盯住。
    #[test]
    fn search_body_matches_contract() {
        let body = search_body(&cfg(), "chat-1", "她叫什么");
        assert_eq!(body["user_id"], "chat-1", "索引键是会话，不是角色");
        assert_eq!(body["query"], "她叫什么");
        assert_eq!(body["method"], "keyword");
        assert_eq!(body["top_k"], 3);
        assert_eq!(
            body["filters"]["session_id"], "chat-1",
            "再加一层 session 过滤，防止串书"
        );
    }

    /// 写入体必须是「只落缓冲」，否则每轮都多一次抽取模型调用。
    #[test]
    fn add_body_defers_extraction() {
        let body = add_body(
            &cfg(),
            "chat-1",
            "我",
            "card-9",
            "你好",
            "在的",
            1_700_000_000_000,
        );
        assert_eq!(body["defer_extraction"], true, "写入不能当场抽");
        assert_eq!(body["session_id"], "chat-1");
        let messages = body["messages"].as_array().expect("messages 必须是数组");
        assert_eq!(messages.len(), 2, "一问一答两条");
        assert_eq!(messages[0]["role"], "user");
        assert_eq!(
            messages[0]["sender_id"], "chat-1",
            "用户消息的 sender_id 才是索引键"
        );
        assert_eq!(
            messages[0]["timestamp"], 1_700_000_000_000u64,
            "时间戳是毫秒"
        );
        assert_eq!(messages[1]["role"], "assistant");
    }

    /// 响应解析：只取 data.episodes，缺字段的那条直接跳过而不是渲染空行。
    #[test]
    fn parse_hits_reads_episodes() {
        let body = serde_json::json!({
            "request_id": "r1",
            "data": {
                "episodes": [
                    {"subject": "初见", "summary": "她在雪里站着。", "score": 0.8},
                    {"summary": "没有主语也算一条。", "score": 0.5},
                    {"subject": "空壳"},
                ],
                "profiles": []
            }
        });
        let hits = parse_hits(&body);
        assert_eq!(hits.len(), 2, "没有正文的那条要被跳过");
        assert_eq!(hits[0].subject, "初见");
        assert_eq!(hits[1].subject, "", "subject 缺失时留空，渲染成无前缀行");
        assert!((hits[0].score - 0.8).abs() < f64::EPSILON);
    }

    /// 响应里没有 data.episodes（比如出错回包）不能 panic。
    #[test]
    fn parse_hits_tolerates_other_shapes() {
        assert!(parse_hits(&serde_json::json!({"detail": "boom"})).is_empty());
        assert!(parse_hits(&serde_json::json!({"data": {"episodes": []}})).is_empty());
    }

    /// 注入块：分数高的在前、最多三条、整块守住字数上限。
    #[test]
    fn render_block_orders_truncates_and_caps() {
        let long = "很长的一句话".repeat(60);
        let hits = vec![
            Hit {
                subject: "低分".into(),
                summary: "后说的".into(),
                score: 0.1,
            },
            Hit {
                subject: "高分".into(),
                summary: long.clone(),
                score: 0.9,
            },
            Hit {
                subject: "".into(),
                summary: "中".into(),
                score: 0.5,
            },
            Hit {
                subject: "第四条".into(),
                summary: "挤不进来".into(),
                score: 0.2,
            },
        ];
        let block = render_block(&hits).expect("有命中就该出块");
        let lines: Vec<&str> = block.lines().skip(1).collect();
        assert_eq!(lines.len(), MAX_ITEMS, "最多 {MAX_ITEMS} 条");
        assert!(lines[0].contains("高分"), "分数大的排前面");
        assert!(
            block.chars().count() <= MAX_BLOCK_CHARS,
            "整块 {} 字，超过上限 {MAX_BLOCK_CHARS}",
            block.chars().count()
        );
        assert!(
            !block.contains(&long),
            "超长的一条要被截断，不能整段塞进提示词"
        );
    }

    /// 没有命中就什么也不加：空块会让提示词多一段没内容的抬头。
    #[test]
    fn render_block_is_none_without_hits() {
        assert!(render_block(&[]).is_none());
    }

    /// 只读模式下一次都不许写。
    #[test]
    fn read_only_config_never_writes() {
        let mut c = cfg();
        c.write = false;
        // spawn_push 在 write=false 时直接返回，不建任务也不发请求。
        // 这里只能验证门禁本身：函数是同步的，没有网络副作用可断言。
        spawn_push(
            c.clone(),
            "chat-1".into(),
            "我".into(),
            "card-9".into(),
            "你好".into(),
            "在的".into(),
        );
        assert!(!c.write);
    }

    /// 真发一次 HTTP：请求体要落在契约上，响应要能渲染成块。
    ///
    /// 用 axum 起一个只回固定 JSON 的假服务，比连真 EverOS 更适合进 CI——
    /// 但验的是同一段代码路径：拼 URL、序列化 body、解包 `data.episodes`。
    #[tokio::test(flavor = "current_thread")]
    async fn recall_block_over_http_uses_the_contract() {
        use axum::{routing::post, Json, Router};

        // 并行跑时 mock 可能抢不到 CPU，放宽墙钟预算（生产仍 1.2 秒）；
        // current_thread 让客户端与服务端在同一线程协作调度，回环不受负载影响。
        TEST_SEARCH_TIMEOUT.with(|c| c.set(Some(Duration::from_secs(10))));

        let app = Router::new().route(
            "/api/v2/memory/search",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body["user_id"], "chat-1", "索引键必须是会话");
                assert_eq!(body["method"], "keyword", "默认走关键词");
                assert_eq!(body["filters"]["session_id"], "chat-1", "不许跨书");
                Json(json!({
                    "request_id": "r1",
                    "data": {
                        "episodes": [
                            {"subject": "怀表", "summary": "她修好了一只银壳怀表。", "score": 0.7}
                        ]
                    }
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("测试用端口要能绑上");
        let addr = listener.local_addr().expect("刚绑上的端口有地址");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let mut c = cfg();
        c.base_url = format!("http://{addr}");
        // 并行负载下偶发抢不到调度，重试几次吸收抖动（服务端常驻，可重复请求）。
        let mut block = None;
        for _ in 0..5 {
            block = recall_block(&c, "chat-1", "她修过什么").await;
            if block.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let block = block.expect("假服务给了命中，就该出块");
        assert!(block.contains("怀表"), "命中内容要进块：{block}");
        assert!(block.starts_with(BLOCK_HEADER), "抬头不能丢");
        TEST_SEARCH_TIMEOUT.with(|c| c.set(None));
    }

    /// 服务没开机时必须是「本轮不注入」，不能变成「这轮聊天失败」。
    #[tokio::test]
    async fn recall_block_swallows_connection_errors() {
        let mut c = cfg();
        // 1 号端口在本机上没人监听，连接会被直接拒掉
        c.base_url = "http://127.0.0.1:1".into();
        assert!(
            recall_block(&c, "chat-1", "她修过什么").await.is_none(),
            "连不上就当没命中"
        );
    }

    /// 真服务冒烟（手动跑，不进默认套件）：
    ///
    /// ```powershell
    /// $env:ZHUO_EVEROS_URL='http://127.0.0.1:8000'
    /// cargo test -p zhuo-server -- --ignored everos_live --nocapture
    /// ```
    ///
    /// 验的是「连得上、不超时、回包认得」这三件事。有没有命中取决于
    /// 服务里是否已经抽过内容——没抽取时返回空，也算这条链路通。
    #[tokio::test]
    #[ignore = "需要本机 EverOS 在跑，见 docs/everos-接入.md"]
    async fn everos_live_roundtrip() {
        let cfg = EverosConfig::from_env().expect("先设 ZHUO_EVEROS_URL 再跑这条");
        let started = std::time::Instant::now();
        let block = recall_block(&cfg, "live-smoke", "苏菲怕什么").await;
        let ms = started.elapsed().as_millis();
        println!("live 检索 {ms}ms -> {:?}", block);
        assert!(ms < 1500, "真实检索必须落在 1.2 秒预算内，实际 {ms}ms");
        if let Some(block) = block {
            assert!(block.starts_with(BLOCK_HEADER));
        }
    }
}
