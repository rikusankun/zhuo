//! HTTP 路由：SSE 流式对话（含记忆注入）+ 历史 + 重置 + 卡列表 + 记忆卡片管理。
//! 域处理已拆分至子模块：connection / cards / chat / history / state / compatibility。

pub mod memory;

pub mod cards;
pub mod chat;
pub mod chats;
pub mod compatibility;
pub mod connection;
pub mod history;
pub mod state;
pub mod vault;

pub use cards::{
    cards, create_card, delete_card, export_card, get_overrides, import_card, import_cards,
    import_chat, import_preset, import_regex, import_worldbook, put_overrides,
};
pub use chats::{create_chat, delete_chat, list_chats, rename_chat, warmup};
pub use compatibility::compatibility;
pub use connection::{connection_models, get_connection, ollama_tags, set_connection};
pub use history::{clear_history, history, reset};
pub use state::{get_state, set_state};
pub use vault::{
    checkpoint_vault, evolve_notes, export_vault, get_vault, import_vault, list_notes,
    probe_entities, promote_note, rebuild_vault, reclassify_vault, retag_vault, set_vault,
};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::stream::Stream;
use serde::Deserialize;
use serde_json::{json, Value};
use std::convert::Infallible;
use std::sync::Arc;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

use crate::config::{ollama_root, ChatLoreEntry};

/// 统一 SSE 流类型：盒装动态流，保证所有返回路径是同一个具体类型。
pub type SseStream = std::pin::Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>>;

#[derive(Deserialize)]
pub struct ChatRequest {
    pub card: String,
    #[serde(default)]
    pub chat_id: String,
    pub message: String,
    #[serde(default)]
    pub regenerate: bool,
    #[serde(default)]
    pub display_message: String,
    #[serde(default)]
    pub persona: Option<ChatPersona>,
    #[serde(default)]
    pub world_info: Vec<String>,
    #[serde(default)]
    pub lore_entries: Vec<ChatLoreEntry>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub images: Vec<ChatImage>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChatImage {
    pub url: String,
    /// 前端会带 mime，目前按 url 直接嵌入 Markdown，先保留字段兼容旧客户端。
    #[serde(default)]
    pub mime: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChatPersona {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Deserialize)]
pub struct CreateChatRequest {
    pub card: String,
    #[serde(default)]
    pub title: String,
}

#[derive(Deserialize)]
pub struct RenameChatRequest {
    pub title: String,
}

#[derive(Deserialize)]
pub struct ImportCardRequest {
    pub filename: String,
    pub data: String,
}

/// 批量导入：一次拖一堆卡（一张一个 `{filename, data}`）
#[derive(Deserialize)]
pub struct ImportCardsRequest {
    pub files: Vec<ImportCardRequest>,
}

/// ST 聊天记录导入（`.jsonl`）
#[derive(Deserialize)]
pub struct ImportChatRequest {
    /// 目标角色卡 id
    pub card: String,
    pub filename: String,
    /// 文件内容的 Base64
    pub data: String,
    /// 可选标题，空则用文件名
    #[serde(default)]
    pub title: String,
}

#[derive(Deserialize)]
pub struct CreateCardRequest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub first_mes: String,
    #[serde(default)]
    pub system_prompt: String,
}

#[derive(Deserialize)]
pub struct ExportQuery {
    #[serde(default = "default_export_format")]
    pub format: String,
}
fn default_export_format() -> String {
    "json".into()
}

#[derive(Deserialize)]
pub struct ConnectionModelsRequest {
    pub provider: String,
    pub base_url: String,
    pub api_key: String,
}

#[derive(Deserialize)]
pub struct ResetRequest {
    pub card: String,
    #[serde(default)]
    pub memories: bool,
}

#[derive(Deserialize)]
pub struct SetStateRequest {
    pub card: String,
    pub state: serde_json::Value,
}

pub const DEFAULT_USER_NAME: &str = "旅人";

fn extract_model_names(payload: &Value) -> Vec<String> {
    let arr = payload
        .get("data")
        .or_else(|| payload.get("数据"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    arr.into_iter()
        .filter_map(|m| {
            m.get("id")
                .or_else(|| m.get("ID"))
                .or_else(|| m.get("name"))
                .and_then(Value::as_str)
        })
        .map(str::to_string)
        .collect()
}

fn ollama_model_names(payload: &Value) -> Vec<String> {
    payload
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|model| {
            model
                .get("name")
                .or_else(|| model.get("ID"))
                .or_else(|| model.get("id"))
                .and_then(Value::as_str)
        })
        .map(str::to_string)
        .collect()
}

pub async fn fetch_ollama_models(base_url: &str) -> Result<Vec<String>, String> {
    let url = format!("{}/api/tags", ollama_root(base_url));
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .map_err(|e| format!("create Ollama client: {e}"))?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Ollama tags request failed: {e}"))?;
    if !response.status().is_success() {
        let status = response.status();
        let detail = match response.text().await {
            Ok(detail) => detail.chars().take(500).collect::<String>(),
            Err(e) => format!("could not read error response: {e}"),
        };
        return Err(format!("Ollama tags returned HTTP {status}: {detail}"));
    }
    let payload: Value = response
        .json()
        .await
        .map_err(|e| format!("parse Ollama tags response: {e}"))?;
    Ok(ollama_model_names(&payload))
}

pub async fn fetch_openai_models(base_url: &str, api_key: &str) -> Result<Vec<String>, String> {
    let base = base_url.trim_end_matches('/');
    let url = format!("{base}/models");
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .map_err(|e| format!("create OpenAI client: {e}"))?;
    let response = {
        let mut req = client.get(url);
        if !api_key.is_empty() {
            req = req.header("Authorization", format!("Bearer {api_key}"));
        }
        req.send()
            .await
            .map_err(|e| format!("OpenAI models request failed: {e}"))?
    };
    if !response.status().is_success() {
        let status = response.status();
        let detail = match response.text().await {
            Ok(detail) => detail.chars().take(500).collect::<String>(),
            Err(e) => format!("could not read error response: {e}"),
        };
        return Err(format!("OpenAI models returned HTTP {status}: {detail}"));
    }
    let payload: Value = response
        .json()
        .await
        .map_err(|e| format!("parse OpenAI models response: {e}"))?;
    Ok(extract_model_names(&payload))
}

pub async fn fetch_models(
    provider: &str,
    base_url: &str,
    api_key: &str,
) -> Result<Vec<String>, String> {
    if provider.is_empty() {
        return Err("尚未选择服务类型".into());
    }
    match provider {
        "ollama" => fetch_ollama_models(base_url).await,
        // llama-server 只挂 OpenAI 兼容端点：/v1/models、/v1/chat/completions。
        // 面板里填的是裸地址 http://127.0.0.1:8080，这里补 /v1，否则拉模型列表 404。
        "llamacpp" => {
            let base = base_url.trim_end_matches('/');
            let url = if base.ends_with("/v1") {
                base.to_string()
            } else {
                format!("{base}/v1")
            };
            fetch_openai_models(&url, api_key).await
        }
        "anthropic" => fetch_anthropic_models(base_url, api_key).await,
        "google" => fetch_google_models(base_url, api_key).await,
        _ => fetch_openai_models(base_url, api_key).await,
    }
}

async fn fetch_anthropic_models(base_url: &str, api_key: &str) -> Result<Vec<String>, String> {
    let url = format!("{}/v1/models", base_url.trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| format!("create Anthropic client: {e}"))?;
    let response = client
        .get(&url)
        .header("x-api-key", api_key)
        .header("anthropic-version", "2023-06-01")
        .send()
        .await
        .map_err(|e| format!("Anthropic models request failed: {e}"))?;
    if !response.status().is_success() {
        let status = response.status();
        let detail = response.text().await.unwrap_or_default();
        return Err(format!("Anthropic models returned HTTP {status}: {detail}"));
    }
    let payload: Value = response
        .json()
        .await
        .map_err(|e| format!("parse Anthropic models response: {e}"))?;
    Ok(payload
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| m.get("id").and_then(Value::as_str))
        .map(str::to_string)
        .collect())
}

async fn fetch_google_models(base_url: &str, api_key: &str) -> Result<Vec<String>, String> {
    let url = format!(
        "{}/v1beta/models?key={}",
        base_url.trim_end_matches('/'),
        api_key
    );
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| format!("create Google client: {e}"))?;
    let response = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Google models request failed: {e}"))?;
    if !response.status().is_success() {
        let status = response.status();
        let detail = response.text().await.unwrap_or_default();
        return Err(format!("Google models returned HTTP {status}: {detail}"));
    }
    let payload: Value = response
        .json()
        .await
        .map_err(|e| format!("parse Google models response: {e}"))?;
    Ok(payload
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| m.get("name").and_then(Value::as_str))
        .map(|name| name.strip_prefix("models/").unwrap_or(name).to_string())
        .collect())
}

/// 失败响应统一出口：body 恒为 `{"error": "..."}`，**状态码必须是真的**。
///
/// 之前 92 处失败一律回 200，代价有三：前端只能靠 body 猜成败、请求日志里
/// 的 5xx 分支永远不触发、将来接指标也统计不出失败率。
///
/// 返回 `Response` 而不是 `(StatusCode, Json<Value>)`，这样 handler 里
/// 「成功 `ok_json(..)` / 失败 `bad_request(..)`」可以直接混在同一个 match
/// 的各个分支里，不用每处再补 `.into_response()`。
pub fn fail(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

/// 成功响应：语义上等价于原来的 `Json(json!(..))`，只补了显式的 200。
pub fn ok_json(value: Value) -> Response {
    (StatusCode::OK, Json(value)).into_response()
}

/// 参数不合法 / 前置条件缺失（缺字段、内容为空、没配置模型）。
pub fn bad_request(message: impl Into<String>) -> Response {
    fail(StatusCode::BAD_REQUEST, message)
}

/// 目标不存在（会话 / 记忆 / 角色卡找不到）。
pub fn not_found(message: impl Into<String>) -> Response {
    fail(StatusCode::NOT_FOUND, message)
}

/// 状态冲突（正在提取中、已经确认过、已存在）。
pub fn conflict(message: impl Into<String>) -> Response {
    fail(StatusCode::CONFLICT, message)
}

/// 本机内部错误（IO / 解析 / 数据库），body 只给一行。
///
/// 这里统一留一条 warn：调用点大多是 `Err(e) => internal(...)` 直接 return，
/// 之前出现过「日志里只有 `请求失败 status=500`，原因是模型连不上还是数据库
/// 被占用完全查不到」的情况（第二阶段真机验证）。重复一条日志，好过丢一条原因。
pub fn internal(message: impl Into<String>) -> Response {
    let message = message.into();
    tracing::warn!("5xx: {message}");
    fail(StatusCode::INTERNAL_SERVER_ERROR, message)
}

pub fn sse_error(msg: String) -> Sse<SseStream> {
    let (tx, rx) = unbounded_channel::<String>();
    let _ = tx.send(json!({ "error": msg }).to_string());
    let _ = tx.send("[DONE]".into());
    Sse::new(unfold_rx(rx, None, None))
}

/// E6 断线可续：每个事件带 `id: 轮次:序号`，同时把事件体记进内存缓冲，
/// 客户端断线重连时带 `Last-Event-ID` 来补尾巴（见 `crate::replay`）。
pub fn unfold_rx(
    rx: UnboundedReceiver<String>,
    on_close: Option<Box<dyn FnOnce() + Send>>,
    replay: Option<crate::replay::ReplayHandle>,
) -> SseStream {
    let on_close = Arc::new(std::sync::Mutex::new(on_close));
    Box::pin(futures_util::stream::unfold(
        (rx, 0u64),
        move |(mut rx, idx)| {
            let on_close = on_close.clone();
            let replay = replay.clone();
            async move {
                match rx.recv().await {
                    Some(payload) => {
                        let event = match replay.as_ref() {
                            Some(h) => {
                                crate::replay::record(h, &payload);
                                Event::default()
                                    .id(format!("{}:{idx}", h.turn()))
                                    .data(payload)
                            }
                            None => Event::default().data(payload),
                        };
                        Some((Ok(event), (rx, idx + 1)))
                    }
                    None => {
                        // 流结束后取回调；锁中毒也要拿到它，否则 on_close 永远不触发。
                        if let Some(h) = replay.as_ref() {
                            crate::replay::mark_done(h);
                        }
                        if let Some(cb) = on_close.lock().unwrap_or_else(|e| e.into_inner()).take()
                        {
                            cb();
                        }
                        None
                    }
                }
            }
        },
    ))
}

/// 模型调用失败时给用户看的一句话。原文（带内网地址、os error 码）只进日志。
///
/// 真机验证（第二阶段）发现：模型服务没起时，聊天和整理都把 reqwest 的
/// `error sending request for url (http://127.0.0.1:11435/api/chat): ... os error 10061`
/// 原样吐到界面上。看得懂的人知道是 Ollama 没开，看不懂的人只会以为软件坏了。
pub fn upstream_error_message(error: &anyhow::Error) -> String {
    if error.to_string() == zhuo_llm::FIRST_TOKEN_TIMEOUT_ERROR {
        return "生成超时：本地请检查上下文或降低显存层数；云端请稍后重试或换模型".to_string();
    }
    let raw = format!("{error:#}");
    if raw.contains("tcp connect error") || raw.contains("client error (Connect)") {
        return "连不上推理服务：确认 Ollama 或代理已启动，且设置面板里的地址可用".to_string();
    }
    if raw.contains("timed out") {
        return "推理服务没有响应，请稍后重试".to_string();
    }
    raw
}

/// 进程启动时刻。health 用它算 uptime；main 启动时调用 `mark_started` 定零点，
/// 没调用时退化为首次请求时刻（只影响 uptime 数值，不影响探活）。
static STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

pub fn mark_started() {
    STARTED.get_or_init(std::time::Instant::now);
}

/// 探活：部署脚本 / 前端启动自检都打这个，不碰数据库、不碰模型，纯本地返回。
pub async fn health() -> Json<Value> {
    let started = STARTED.get_or_init(std::time::Instant::now);
    Json(json!({
        "ok": true,
        "name": "zhuo-server",
        "version": env!("CARGO_PKG_VERSION"),
        "uptime_ms": started.elapsed().as_millis() as u64,
    }))
}

/// G2 `/metrics`：机器自己看得见自己。Prometheus 文本格式，可直接被刮取。
/// 缓存命中只记上游明确报的数（`prompt_tokens_details.cached_tokens`），不猜。
pub async fn metrics(State(st): State<crate::state::ServerState>) -> Response {
    let c = crate::metrics::counters();
    let body = format!(
        "# TYPE zhuo_chat_requests_total counter\nzhuo_chat_requests_total {}\n\
         # TYPE zhuo_tokens_prompt_total counter\nzhuo_tokens_prompt_total {}\n\
         # TYPE zhuo_tokens_completion_total counter\nzhuo_tokens_completion_total {}\n\
         # TYPE zhuo_tokens_cached_total counter\nzhuo_tokens_cached_total {}\n\
         # TYPE zhuo_inflight_chats gauge\nzhuo_inflight_chats {}\n\
         # TYPE zhuo_extracting_now gauge\nzhuo_extracting_now {}\n",
        c.chat_requests.load(std::sync::atomic::Ordering::Relaxed),
        c.prompt_tokens.load(std::sync::atomic::Ordering::Relaxed),
        c.completion_tokens
            .load(std::sync::atomic::Ordering::Relaxed),
        c.cached_tokens.load(std::sync::atomic::Ordering::Relaxed),
        st.inflight_chats(),
        st.extracting_now(),
    );
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
        .into_response()
}
