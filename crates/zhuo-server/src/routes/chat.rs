//! 对话：本文件只做参数校验与接线，三段实活分别在
//! `services/context/{view,assembly,generate}.rs`。

use axum::extract::State;
use axum::response::sse::Sse;
use axum::Json;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tokio::sync::mpsc::unbounded_channel;

use crate::config::connection_settings;
use crate::routes::{sse_error, unfold_rx, ChatRequest, SseStream};
use crate::services::context::{assembly, generate, view};
use crate::state::ServerState;

pub async fn chat(State(st): State<ServerState>, Json(req): Json<ChatRequest>) -> Sse<SseStream> {
    if req.message.trim().is_empty() {
        return sse_error("消息不能为空".into());
    }
    // 首字之前全是本机 CPU 活，慢在这里就是「点发送后干等」。分段计时留一条日志，
    // 出问题能直接看出是读上下文、拼 prompt 还是别的地方。
    let t0 = std::time::Instant::now();
    let connection = connection_settings(&st);
    let t_conn = t0.elapsed();

    let view = match view::load(&st, &req) {
        Ok(view) => view,
        Err(message) => return sse_error(message),
    };
    let t_view = t0.elapsed();
    let assembled = match assembly::build(&view, &req.message, connection.context_tokens) {
        Ok(assembled) => assembled,
        Err(message) => return sse_error(message),
    };
    eprintln!(
        "[timing] settings={}ms view={}ms assembly={}ms total={}ms",
        t_conn.as_millis(),
        t_view.as_millis(),
        (t0.elapsed() - t_view).as_millis(),
        t0.elapsed().as_millis()
    );
    eprintln!(
        "[prompt] card={} chars={} estimated_tokens={} retrieved={} recap={} history={} examples={}",
        view.char_name(),
        assembled.chars,
        assembled.estimated_tokens,
        view.hits.len(),
        view.recap_chars(),
        assembled.history_count,
        assembled.examples
    );

    let (tx, rx) = unbounded_channel::<String>();
    let client_aborted = Arc::new(AtomicBool::new(false));

    let prompt_hits = view.hits.clone();
    generate::spawn(
        generate::Turn {
            st,
            connection,
            input: if req.display_message.trim().is_empty() {
                req.message.clone()
            } else {
                req.display_message.clone()
            },
            regenerate: req.regenerate,
            model: req.model.clone(),
            images: req
                .images
                .iter()
                .map(|img| (img.url.clone(), img.mime.clone()))
                .collect(),
            prompt_hits,
            prompt_chars: assembled.chars,
            estimated_tokens: assembled.estimated_tokens,
            history_count: assembled.history_count,
            messages: assembled.messages,
            view,
        },
        tx,
        client_aborted.clone(),
    );

    let client_aborted_for_close = client_aborted.clone();
    let on_close = move || {
        client_aborted_for_close.store(true, std::sync::atomic::Ordering::Relaxed);
    };
    Sse::new(unfold_rx(rx, Some(Box::new(on_close))))
}
