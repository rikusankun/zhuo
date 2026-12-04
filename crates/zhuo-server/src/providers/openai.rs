//! OpenAI-compatible provider adapter (OpenAI, OpenRouter, DeepSeek, Moonshot, Aliyun, Ollama-native, Custom)

use super::{ChatProvider, EventCallback, LlmEvent, ProviderType};
use crate::config::ConnectionSettings;
use async_trait::async_trait;
use serde_json::Value;
use std::collections::HashMap;
use zhuo_llm::Msg;

pub struct OpenAiProvider;

/// 去掉 base_url 末尾可能已有的 /v1，避免拼接时重复
fn strip_v1(base: &str) -> String {
    base.trim_end_matches('/')
        .strip_suffix("/v1")
        .unwrap_or(base.trim_end_matches('/'))
        .to_string()
}

#[async_trait]
impl ChatProvider for OpenAiProvider {
    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }

    fn chat_url(&self, connection: &ConnectionSettings, _model: &str) -> String {
        let base = strip_v1(&connection.base_url);
        if connection.provider == "ollama" {
            format!("{}/api/chat", base)
        } else {
            format!("{}/v1/chat/completions", base)
        }
    }

    fn build_headers(&self, api_key: &str) -> HashMap<String, String> {
        let mut m = HashMap::new();
        m.insert("Content-Type".to_string(), "application/json".to_string());
        if !api_key.is_empty() {
            m.insert("Authorization".to_string(), format!("Bearer {}", api_key));
        }
        m
    }

    fn build_request_body(
        &self,
        messages: Vec<Msg>,
        model: &str,
        temperature: f32,
        max_tokens: u32,
        top_p: f32,
        stop: Option<Vec<String>>,
    ) -> Value {
        let msg_list: Value = serde_json::to_value(
            messages
                .into_iter()
                .map(|m| {
                    let content = if m.content.contains("![Image](") {
                        parse_multimodal_content(&m.content)
                    } else {
                        Value::String(m.content)
                    };
                    serde_json::json!({
                        "role": m.role,
                        "content": content,
                    })
                })
                .collect::<Vec<_>>(),
        )
        .unwrap_or(Value::Null);

        let mut body = serde_json::json!({
            "model": model,
            "messages": msg_list,
            "temperature": temperature,
            "max_tokens": max_tokens,
            "top_p": top_p,
            "stream": true,
        });

        if let Some(stop) = stop {
            body["stop"] = serde_json::to_value(stop).unwrap_or(Value::Null);
        }

        body
    }

    fn models_url(&self, connection: &ConnectionSettings) -> String {
        if connection.provider == "ollama" {
            format!(
                "{}/api/tags",
                crate::config::ollama_root(&connection.base_url)
            )
        } else {
            format!("{}/v1/models", strip_v1(&connection.base_url))
        }
    }

    async fn stream_chat(
        &self,
        url: String,
        headers: HashMap<String, String>,
        body: Value,
        on_event: EventCallback,
        should_stop: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<String, String> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(300))
            .build()
            .map_err(|e| format!("create client: {e}"))?;

        let mut req = client.post(&url);
        for (k, v) in &headers {
            req = req.header(k, v);
        }
        let resp = req
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("request failed: {e}"))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("HTTP {status}: {text}"));
        }

        let mut partial = String::new();
        let mut reasoning_chars: usize = 0;
        let mut finish_reason = String::new();
        use futures_util::StreamExt;
        let mut stream = resp.bytes_stream();
        // SSE 行可能被 TCP 拆成两段，必须自己按 \n 拼行，否则半行 JSON 会被丢掉
        let mut buf = String::new();
        while let Some(chunk) = stream.next().await {
            if should_stop() {
                break;
            }
            let chunk = chunk.map_err(|e| format!("stream read: {e}"))?;
            buf.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(idx) = buf.find('\n') {
                let line: String = buf[..idx].trim().to_string();
                buf.drain(..=idx);
                if should_stop() {
                    break;
                }
                if let Some(payload) = line.strip_prefix("data: ") {
                    if payload == "[DONE]" {
                        break;
                    }
                    if let Ok(ev) = serde_json::from_str::<Value>(payload) {
                        if let Some(choice) = ev.get("choices").and_then(|c| c.get(0)) {
                            if let Some(reason) =
                                choice.get("finish_reason").and_then(|r| r.as_str())
                            {
                                finish_reason = reason.to_string();
                            }
                            if let Some(delta) = choice.get("delta") {
                                // 推理模型的思考过程不计入正文，只用来判断是不是被思考吃满了预算
                                if let Some(thought) =
                                    delta.get("reasoning_content").and_then(|c| c.as_str())
                                {
                                    reasoning_chars += thought.chars().count();
                                }
                                if let Some(content) = delta.get("content").and_then(|c| c.as_str())
                                {
                                    if !content.is_empty() {
                                        partial.push_str(content);
                                        on_event(LlmEvent::Token(content.to_string()));
                                    }
                                }
                            }
                        }
                        // Usage
                        if let Some(usage) = ev.get("usage") {
                            if let Some(total) = usage.get("total_tokens").and_then(|t| t.as_u64())
                            {
                                on_event(LlmEvent::Usage(Some(total as u32)));
                            }
                        }
                    }
                }
            }
        }

        if partial.trim().is_empty() && finish_reason == "length" {
            return Err(format!(
                "模型的思考过程占满了 max_tokens（思考 {reasoning_chars} 字，正文 0 字），请把最大生成长度调大（建议 1200 以上）或换非推理模型"
            ));
        }
        Ok(partial)
    }
}

/// 将包含 ![Image](url) 标记的文本解析为 OpenAI 多模态内容数组。
/// 如果没有图像标记，返回原始文本字符串。
fn parse_multimodal_content(content: &str) -> Value {
    let mut parts: Vec<Value> = Vec::new();
    let mut remaining = content;

    while let Some(start) = remaining.find("![Image](") {
        // 标记前的文本
        if start > 0 {
            parts.push(serde_json::json!({
                "type": "text",
                "text": &remaining[..start],
            }));
        }

        // 解析 URL：![Image](url)
        let after_prefix = &remaining[start + 9..]; // 跳过 "![Image]("
        if let Some(end) = after_prefix.find(')') {
            let url = &after_prefix[..end];
            parts.push(serde_json::json!({
                "type": "image_url",
                "image_url": {
                    "url": url,
                },
            }));
            remaining = &after_prefix[end + 1..];
        } else {
            // 未闭合，将剩余全部当作文本
            parts.push(serde_json::json!({
                "type": "text",
                "text": remaining,
            }));
            remaining = "";
        }
    }

    // 剩余文本
    if !remaining.is_empty() {
        parts.push(serde_json::json!({
            "type": "text",
            "text": remaining,
        }));
    }

    // 如果只有一个文本块，返回字符串（向后兼容）
    if parts.len() == 1 {
        if let Some(Value::String(s)) = parts.first() {
            return Value::String(s.clone());
        }
    }

    Value::Array(parts)
}
