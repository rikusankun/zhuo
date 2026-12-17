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
use crate::services::everos::{self, EverosConfig};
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

    // view::load 里全是 std::fs（读设定、扫实体笔记、读前情提要），同步跑会占住
    // tokio worker：一本书几百份笔记时，别人发来的请求也会排在这后面。挪到阻塞池。
    let req = Arc::new(req);
    let mut view = {
        let st_bg = st.clone();
        let req_bg = Arc::clone(&req);
        match tokio::task::spawn_blocking(move || view::load(&st_bg, &req_bg)).await {
            Ok(Ok(view)) => view,
            Ok(Err(message)) => return sse_error(message),
            Err(e) => return sse_error(format!("读取上下文的任务异常退出：{e}")),
        }
    };
    // 历史窗口按锚点取，不做「最近 N 条」：后面那种取法每轮整体平移，前缀全变，
    // 本地推理的前缀缓存就全废了。锚点记在内存里，重启后第一轮重算一次即可。
    let budget = crate::prompt::budget_chars(connection.context_tokens);
    let anchor = st
        .prompt_anchor
        .lock()
        .ok()
        .and_then(|m| m.get(&view.chat_id).cloned());
    let (history, next_anchor) =
        assembly::anchor_history(view.history.clone(), anchor.as_ref(), budget, budget / 5);
    view.history = history;
    if let Some(next) = next_anchor {
        if let Ok(mut m) = st.prompt_anchor.lock() {
            m.insert(view.chat_id.clone(), next);
        }
    }
    let t_view = t0.elapsed();

    // EverOS 旁挂：只在「这一轮本来就要带背景块」时才去问它。
    // 不注入的轮次去问等于白多一次往返——那些轮次要的正是纯追加、接上前缀缓存。
    if let Some(cfg) = EverosConfig::from_env() {
        let inject = assembly::needs_context(view.history.len(), &req.message)
            || matches!(
                assembly::RetrievalInjection::from_env(),
                assembly::RetrievalInjection::Always
            );
        if inject {
            let started = std::time::Instant::now();
            if let Some(block) = everos::recall_block(&cfg, &view.chat_id, &req.message).await {
                tracing::info!(
                    ms = started.elapsed().as_millis() as u64,
                    chars = block.chars().count(),
                    chat = view.chat_id.as_str(),
                    "everos 检索命中"
                );
                view.everos = Some(block);
            }
        }
    }

    let assembled = match assembly::build(&view, &req.message, connection.context_tokens) {
        Ok(assembled) => assembled,
        Err(message) => return sse_error(message),
    };
    tracing::info!(
        settings_ms = t_conn.as_millis() as u64,
        view_ms = t_view.as_millis() as u64,
        assembly_ms = (t0.elapsed() - t_view).as_millis() as u64,
        total_ms = t0.elapsed().as_millis() as u64,
        card = view.char_name(),
        chars = assembled.chars,
        estimated_tokens = assembled.estimated_tokens,
        retrieved = view.hits.len(),
        injection = ?assembly::RetrievalInjection::from_env(),
        retrieval_chars = assembled.retrieval_chars,
        recap_chars = view.recap_chars(),
        history = assembled.history_count,
        examples = assembled.examples,
        "首字前的本机开销"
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
            blocks: assembled.blocks,
            ledger: assembled.ledger,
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
