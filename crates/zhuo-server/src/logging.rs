//! 日志：全项目只有这一处初始化，其余地方一律用 `tracing` 宏。
//!
//! 级别由 `ZHUO_LOG` 控制（语法同 `RUST_LOG`）：
//!   `ZHUO_LOG=debug`                              全部 debug
//!   `ZHUO_LOG=zhuo_server=debug,zhuo_memory=warn`  按模块
//! 默认 `info`。
//!
//! 不引 JSON 输出：单机场景要的是「哪次请求、哪一步、多少毫秒」，
//! 人眼直接能读比机器可解析更有用。请求 id 会同时回写到响应头
//! `x-request-id`，前端报错时可以把它贴过来，直接定位那一次。

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use axum::extract::Request;
use axum::http::HeaderValue;
use axum::middleware::Next;
use axum::response::Response;
use tracing::Instrument;
use tracing_subscriber::EnvFilter;

static SEQ: AtomicU64 = AtomicU64::new(0);

/// 初始化全局订阅者。重复调用会 panic（tracing 的设计），所以只在 main 里调一次。
pub fn init() {
    let filter = EnvFilter::try_from_env("ZHUO_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .compact()
        .init();
}

/// 每个请求一个 span，带上自增 id、方法、路径，结束时打一条耗时。
///
/// 静态资源请求量最大且无诊断价值，只有出错（>=400）才记；API 请求一律记，
/// 慢于 `SLOW_MS` 的单独提成 warn，方便直接 grep。
pub async fn trace_request(req: Request, next: Next) -> Response {
    const SLOW_MS: u128 = 500;

    let id = SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let is_api = path.starts_with("/api/");
    let started = Instant::now();

    let span = tracing::info_span!("http", id, %method, %path);
    let mut res = next.run(req).instrument(span).await;

    let status = res.status().as_u16();
    let ms = started.elapsed().as_millis();
    if let Ok(v) = HeaderValue::from_str(&id.to_string()) {
        res.headers_mut().insert("x-request-id", v);
    }

    if is_api || status >= 400 {
        // 方法/路径必须进这一行：span 上的字段在 span 结束时打不出来，
        // 只留 `id=8 status=404` 会让人对着一串 id 猜是哪个请求。
        if status >= 500 {
            tracing::error!(id, %method, %path, status, ms, "请求失败");
        } else if ms >= SLOW_MS {
            tracing::warn!(id, %method, %path, status, ms, "请求偏慢");
        } else {
            tracing::info!(id, %method, %path, status, ms, "请求完成");
        }
    }
    res
}
