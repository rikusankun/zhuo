//! G2 `/metrics`：进程级计数。只记「数得清的数」，不编缓存命中——
//! 缓存命中只认上游 usage 里明确报的 `prompt_tokens_details.cached_tokens`，
//! 上游没报就按 0 记。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

pub struct Counters {
    /// `/api/chat` 请求数（断线重连的续传不算新请求）
    pub chat_requests: AtomicU64,
    /// 输入 token 总量（本轮起的进程累计）
    pub prompt_tokens: AtomicU64,
    /// 输出 token 总量
    pub completion_tokens: AtomicU64,
    /// 上游明确报告的缓存命中 token
    pub cached_tokens: AtomicU64,
}

static COUNTERS: OnceLock<Counters> = OnceLock::new();

pub fn counters() -> &'static Counters {
    COUNTERS.get_or_init(|| Counters {
        chat_requests: AtomicU64::new(0),
        prompt_tokens: AtomicU64::new(0),
        completion_tokens: AtomicU64::new(0),
        cached_tokens: AtomicU64::new(0),
    })
}

pub fn count_chat_request() {
    counters().chat_requests.fetch_add(1, Ordering::Relaxed);
}

pub fn add_usage(u: &zhuo_llm::Usage) {
    let c = counters();
    c.prompt_tokens
        .fetch_add(u.prompt_tokens.unwrap_or(0), Ordering::Relaxed);
    c.completion_tokens
        .fetch_add(u.completion_tokens.unwrap_or(0), Ordering::Relaxed);
    c.cached_tokens
        .fetch_add(u.cached_tokens.unwrap_or(0), Ordering::Relaxed);
}
