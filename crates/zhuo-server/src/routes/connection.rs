use crate::routes::{bad_request, internal, ok_json};
use axum::extract::State;
use axum::response::Response;
use axum::Json;
use serde_json::json;

use crate::config::{api_key_source, connection_settings, ConnectionSettings};
use crate::routes::ConnectionModelsRequest;
use crate::state::ServerState;

pub async fn ollama_tags(State(st): State<ServerState>) -> Response {
    match super::fetch_ollama_models(&connection_settings(&st).base_url).await {
        Ok(models) => ok_json(json!({"models": models})),
        Err(e) => internal(e),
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
