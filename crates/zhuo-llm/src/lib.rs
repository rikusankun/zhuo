//! OpenAI 兼容 `/chat/completions` 客户端 + 按 SSE 事件帧解析的流式切分。
//!
//! 模块分工：
//! - [`types`]：消息、事件、配置与结果结构
//! - [`request`]：请求体构造、事件向结果归并
//! - [`sse`]：SSE / NDJSON 帧解析
//! - [`stream`]：流式对话入口、超时、中断、dump
//! - [`tokens`]：启发式 token 估算

mod request;
mod sse;
mod stream;
mod tokens;
mod types;

#[cfg(test)]
mod tests;

pub use sse::SseParser;
pub use stream::{stream_chat, stream_chat_ex, stream_chat_ex_with_first_token_timeout};
pub use tokens::estimate_tokens;
pub use types::{
    Msg, SseEvent, StreamConfig, StreamOutcome, Usage, DEFAULT_API_KEY, DEFAULT_BASE,
    FIRST_TOKEN_TIMEOUT_ERROR,
};
