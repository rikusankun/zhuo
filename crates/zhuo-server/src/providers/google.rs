//! Gemini Generative Language API 的请求映射。
//!
//! Docs: https://ai.google.dev/api/rest/v1beta/models/streamGenerateContent
//! 只看「怎么发」；「怎么读」在 `zhuo_llm::wire`（`Wire::Gemini`，SSE 与裸 JSON
//! 对象流两种都能解析，因此这里不强制 `alt=sse`）。

use serde_json::{json, Value};
use zhuo_llm::{Msg, Wire};

use super::VendorRequest;
use crate::config::ConnectionSettings;

pub(super) fn request(
    connection: &ConnectionSettings,
    model: &str,
    messages: &[Msg],
    stop: Option<Vec<String>>,
) -> VendorRequest {
    VendorRequest {
        url: url(connection, model),
        headers: vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            // Gemini 用 query 里的 key 鉴权，不需要 Authorization 头
        ],
        body: body(messages, connection, stop),
        wire: Wire::Gemini,
    }
}

fn url(connection: &ConnectionSettings, model: &str) -> String {
    let base = connection.base_url.trim_end_matches('/');
    let model = if model.is_empty() {
        "gemini-1.5-pro"
    } else {
        model
    };
    format!(
        "{}/v1beta/models/{}:streamGenerateContent?alt=sse&key={}",
        base, model, connection.api_key
    )
}

fn body(messages: &[Msg], connection: &ConnectionSettings, stop: Option<Vec<String>>) -> Value {
    // Gemini 的 system 是顶层 systemInstruction，角色用 user / model
    let mut system_text = String::new();
    let mut contents = Vec::new();
    for m in messages {
        if m.role == "system" {
            if !system_text.is_empty() {
                system_text.push('\n');
            }
            system_text.push_str(&m.content);
        } else {
            let role = if m.role == "assistant" {
                "model"
            } else {
                "user"
            };
            contents.push(json!({ "role": role, "parts": [{ "text": m.content }] }));
        }
    }

    let mut generation_config = json!({});
    if connection.temperature > 0.0 {
        generation_config["temperature"] = Value::from(connection.temperature);
    }
    if connection.max_tokens > 0 {
        generation_config["maxOutputTokens"] = Value::from(connection.max_tokens);
    }
    if connection.top_p > 0.0 && connection.top_p < 1.0 {
        generation_config["topP"] = Value::from(connection.top_p);
    }
    if let Some(stop) = stop.filter(|s| !s.is_empty()) {
        generation_config["stopSequences"] = serde_json::to_value(stop).unwrap_or(Value::Null);
    }

    let mut body = json!({
        "contents": contents,
        "generationConfig": generation_config,
    });
    if !system_text.is_empty() {
        body["systemInstruction"] = json!({ "parts": [{ "text": system_text }] });
    }
    body
}
