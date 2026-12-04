//! Provider adapters for different LLM providers.
//!
//! Each provider has different API format, auth, and SSE streaming format.
//! This module abstracts those differences so the main chat handler can
//! work with any provider.

use async_trait::async_trait;
use serde_json::Value;
use std::collections::HashMap;

use crate::config::ConnectionSettings;
use zhuo_llm::Msg;

mod anthropic;
mod google;

pub use anthropic::AnthropicProvider;
pub use google::GoogleProvider;

/// Event yielded by provider stream to the SSE channel.
/// 只保留真正会被发出的两种：增量 token 与上游用量。
/// 错误通过 `Result<String, String>` 返回，流结束由 `stream_chat` 返回隐式表达，
/// 因此不再需要 Error / Done 变体。
#[derive(Debug, Clone)]
pub enum LlmEvent {
    Token(String),
    Usage(Option<u32>),
}

/// Callback type for sending events to the SSE channel
pub type EventCallback = Box<dyn Fn(LlmEvent) + Send + Sync>;

/// Trait for LLM chat providers
#[async_trait]
pub trait ChatProvider: Send + Sync {
    /// Build the chat completion URL
    fn chat_url(&self, connection: &ConnectionSettings, model: &str) -> String;

    /// Build HTTP headers for the request
    fn build_headers(&self, api_key: &str) -> HashMap<String, String>;

    /// Build the request body for chat completion
    fn build_request_body(
        &self,
        messages: Vec<Msg>,
        model: &str,
        temperature: f32,
        max_tokens: u32,
        top_p: f32,
        stop: Option<Vec<String>>,
    ) -> Value;

    /// Stream chat completion, yielding events via callback.
    /// Returns the full accumulated text content.
    /// `should_stop` is called before each event dispatch; if it returns true,
    /// streaming stops early and the accumulated partial text is returned.
    async fn stream_chat(
        &self,
        url: String,
        headers: HashMap<String, String>,
        body: Value,
        on_event: EventCallback,
        should_stop: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<String, String>;
}

/// Provider registry.
///
/// 只有线格式与 OpenAI-compatible 不同的厂商才需要适配器（Anthropic messages、
/// Gemini generateContent）。返回 `None` 表示「走统一传输层 zhuo-llm」——
/// ollama / openai / custom / deepseek / moonshot 等全是 OpenAI 形状，不该再分叉。
pub fn provider_for(name: &str) -> Option<Box<dyn ChatProvider>> {
    match name {
        "anthropic" => Some(Box::new(AnthropicProvider)),
        "google" => Some(Box::new(GoogleProvider)),
        _ => None,
    }
}
