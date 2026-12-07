//! Anthropic Messages API 的请求映射。
//!
//! Docs: https://docs.anthropic.com/claude/reference/messages-post
//! 只看「怎么发」；「怎么读」在 `zhuo_llm::wire`（`Wire::Anthropic`）。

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
        url: format!("{}/v1/messages", connection.base_url.trim_end_matches('/')),
        headers: headers(&connection.api_key),
        body: body(messages, model, connection, stop),
        wire: Wire::Anthropic,
    }
}

fn headers(api_key: &str) -> Vec<(String, String)> {
    let mut headers = vec![
        ("Content-Type".to_string(), "application/json".to_string()),
        ("anthropic-version".to_string(), "2023-06-01".to_string()),
    ];
    if !api_key.is_empty() {
        headers.push(("x-api-key".to_string(), api_key.to_string()));
    }
    headers
}

fn body(
    messages: &[Msg],
    model: &str,
    connection: &ConnectionSettings,
    stop: Option<Vec<String>>,
) -> Value {
    // Anthropic 的 system 是顶层字段，不放在 messages 里
    let mut system_text = String::new();
    let mut conversation = Vec::new();
    for m in messages {
        if m.role == "system" {
            if !system_text.is_empty() {
                system_text.push('\n');
            }
            system_text.push_str(&m.content);
        } else {
            conversation.push(json!({ "role": m.role, "content": m.content }));
        }
    }

    let mut body = json!({
        "model": model,
        "max_tokens": connection.max_tokens,
        "messages": conversation,
        "stream": true,
    });

    if !system_text.is_empty() {
        body["system"] = Value::String(system_text);
    }
    if connection.temperature > 0.0 {
        body["temperature"] = Value::from(connection.temperature);
    }
    if connection.top_p > 0.0 && connection.top_p < 1.0 {
        body["top_p"] = Value::from(connection.top_p);
    }
    if let Some(stop) = stop.filter(|s| !s.is_empty()) {
        body["stop_sequences"] = serde_json::to_value(stop).unwrap_or(Value::Null);
    }
    body
}
