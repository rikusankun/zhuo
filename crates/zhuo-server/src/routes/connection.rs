use crate::routes::{bad_request, fail, internal, ok_json};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use crate::config::{
    api_key_source, book_override_key, connection_settings, ollama_root, BookConnectionOverride,
    ConnectionSettings,
};
use crate::routes::ConnectionModelsRequest;
use crate::state::ServerState;

pub async fn ollama_tags(State(st): State<ServerState>) -> Response {
    match super::fetch_ollama_models(&connection_settings(&st).base_url).await {
        Ok(models) => ok_json(json!({"models": models})),
        Err(e) => internal(e),
    }
}

/// G3 `/api/ps`：把 Ollama 的 `/api/ps` 原样代理回来——现在有哪些模型驻留、
/// 占了多少显存、加载了多久。Ollama 没开就如实报错，不编「一个模型 5.1G」。
pub async fn ollama_ps(State(st): State<ServerState>) -> Response {
    let url = format!("{}/api/ps", ollama_root(&connection_settings(&st).base_url));
    let client = match reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .build()
    {
        Ok(client) => client,
        Err(e) => return internal(format!("create Ollama client: {e}")),
    };
    match client.get(&url).send().await {
        Ok(response) if response.status().is_success() => {
            match response.json::<serde_json::Value>().await {
                Ok(payload) => ok_json(json!({ "ok": true, "ps": payload })),
                Err(e) => internal(format!("parse Ollama ps response: {e}")),
            }
        }
        Ok(response) => {
            let status = response.status();
            let detail = response
                .text()
                .await
                .unwrap_or_default()
                .chars()
                .take(300)
                .collect::<String>();
            fail(
                StatusCode::BAD_GATEWAY,
                format!("Ollama ps returned HTTP {status}: {detail}"),
            )
        }
        Err(e) => fail(
            StatusCode::BAD_GATEWAY,
            format!("连不上 Ollama（确认推理服务已启动）: {e}"),
        ),
    }
}

pub async fn connection_models(
    State(st): State<ServerState>,
    Json(mut payload): Json<ConnectionModelsRequest>,
) -> Response {
    // 前端留空或只回传掩码时，用库里已保存的 key，避免「已存了 key 还测不通」
    if payload.api_key.trim().is_empty() || payload.api_key == "••••••••" {
        payload.api_key = connection_settings(&st).api_key;
    }
    match super::fetch_models(&payload.provider, &payload.base_url, &payload.api_key).await {
        Ok(models) => ok_json(json!({"models": models})),
        Err(e) => ok_json(json!({"models": [], "error": e})),
    }
}

/// 连接配置的对外视图（密钥打码）。`get_connection` 与卡片导入（导入后回读配置）
/// 共用同一份，避免两处各拼一遍字段。
pub fn connection_view(st: &ServerState) -> serde_json::Value {
    let mut cfg = connection_settings(st);
    let configured = !cfg.base_url.trim().is_empty() && !cfg.model.trim().is_empty();
    if configured && !cfg.api_key.trim().is_empty() {
        cfg.api_key = "••••••••".into();
    }
    let connection_value = if configured { json!(cfg) } else { json!(null) };
    json!({
        "connection": connection_value,
        "api_key_configured": configured,
        "api_key_source": api_key_source(st),
    })
}

pub async fn get_connection(State(st): State<ServerState>) -> Response {
    ok_json(connection_view(&st))
}

pub async fn set_connection(
    State(st): State<ServerState>,
    Json(mut cfg): Json<ConnectionSettings>,
) -> Response {
    if cfg.base_url.trim().is_empty() || cfg.model.trim().is_empty() {
        return bad_request("Base URL 和模型不能为空");
    }
    const ALLOWED_PROVIDERS: &[&str] = &[
        "ollama",
        "llamacpp",
        "openai",
        "openai_compatible",
        "anthropic",
        "google",
        "openrouter",
        "azure",
        "deepseek",
        "moonshot",
        "baidu",
        "aliyun",
        "tencent",
        "custom",
    ];
    if !ALLOWED_PROVIDERS.contains(&cfg.provider.as_str()) {
        return bad_request("不支持的服务类型");
    }
    cfg.base_url = cfg.base_url.trim().trim_end_matches('/').to_string();
    let valid_url = reqwest::Url::parse(&cfg.base_url).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    });
    if !valid_url {
        return bad_request("Base URL 必须是有效的 HTTP/HTTPS 地址，不能包含凭据、查询或片段");
    }
    cfg.model = cfg.model.trim().to_string();
    cfg.summary_model = cfg.summary_model.trim().to_string();
    cfg.summary_base_url = cfg
        .summary_base_url
        .trim()
        .trim_end_matches('/')
        .to_string();
    if !cfg.summary_base_url.is_empty() {
        let ok = reqwest::Url::parse(&cfg.summary_base_url)
            .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some());
        if !ok {
            return bad_request("后台模型地址必须是有效的 HTTP/HTTPS 地址");
        }
    }
    if let Some(g) = cfg.summary_num_gpu {
        cfg.summary_num_gpu = Some(g.clamp(0, 99));
    }
    if cfg.api_key.trim().is_empty() || cfg.api_key == "••••••••" {
        cfg.api_key = connection_settings(&st).api_key;
    }
    cfg.temperature = cfg.temperature.clamp(0.0, 2.0);
    cfg.max_tokens = cfg.max_tokens.clamp(1, 32768);
    cfg.top_p = cfg.top_p.clamp(0.0, 1.0);
    cfg.frequency_penalty = cfg.frequency_penalty.clamp(-2.0, 2.0);
    cfg.presence_penalty = cfg.presence_penalty.clamp(-2.0, 2.0);
    cfg.repetition_penalty = cfg.repetition_penalty.clamp(0.0, 2.0);
    if let Some(gpu) = cfg.num_gpu {
        cfg.num_gpu = Some(gpu.clamp(0, 99));
    }
    // 序列化失败若回落成空串，等于把连接配置整个抹掉，下次启动连模型地址都没了
    let raw = match serde_json::to_string(&cfg) {
        Ok(v) => v,
        Err(e) => return internal(format!("连接配置保存失败：{e}")),
    };
    let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
    match mem.set_setting("connection", &raw) {
        Ok(()) => ok_json(json!({"ok":true})),
        Err(e) => internal(format!("{e:#}")),
    }
}

/// PUT /api/connection/book —— 书级覆盖（E4）：一本书的采样与预算设置。
///
/// 只收采样与预算字段；模型/地址/key/GPU 层数是「一份权重」的承重墙，书级不收。
#[derive(Debug, Deserialize)]
pub struct BookOverrideRequest {
    pub book: String,
    #[serde(flatten)]
    pub override_: BookConnectionOverride,
}

pub async fn set_book_connection(
    State(st): State<ServerState>,
    Json(req): Json<BookOverrideRequest>,
) -> Response {
    let book = req.book.trim().to_string();
    if book.is_empty() {
        return bad_request("书目录键不能为空");
    }
    let mut ov = req.override_;
    if let Some(v) = ov.temperature {
        ov.temperature = Some(v.clamp(0.0, 2.0));
    }
    if let Some(v) = ov.max_tokens {
        ov.max_tokens = Some(v.clamp(1, 32768));
    }
    if let Some(v) = ov.top_p {
        ov.top_p = Some(v.clamp(0.0, 1.0));
    }
    if let Some(v) = ov.frequency_penalty {
        ov.frequency_penalty = Some(v.clamp(-2.0, 2.0));
    }
    if let Some(v) = ov.presence_penalty {
        ov.presence_penalty = Some(v.clamp(-2.0, 2.0));
    }
    if let Some(v) = ov.repetition_penalty {
        ov.repetition_penalty = Some(v.clamp(0.0, 2.0));
    }
    let raw = match serde_json::to_string(&ov) {
        Ok(v) => v,
        Err(e) => return internal(format!("书级设置保存失败：{e}")),
    };
    let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
    match mem.set_setting(&book_override_key(&book), &raw) {
        Ok(()) => ok_json(json!({"ok":true})),
        Err(e) => internal(format!("{e:#}")),
    }
}
