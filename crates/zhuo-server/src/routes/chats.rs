//! 会话索引的增删改查与显存预热。与「生成一轮对话」分开：
//! 这里都是毫秒级操作，`chat.rs` 那条要走 SSE 长连接。

use axum::extract::{Path, Query, State};
use axum::Json;
use std::collections::HashMap;

use crate::config::{connection_settings, uses_native_ollama};
use crate::routes::{bad_request, internal, not_found, ok_json};
use crate::routes::{CreateChatRequest, RenameChatRequest, DEFAULT_USER_NAME};
use crate::state::ServerState;
use axum::response::Response;
use serde_json::json;
use zhuo_llm::StreamConfig;

pub async fn list_chats(
    State(st): State<ServerState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let card = q.get("card").map(|s| st.card_key(s));
    let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
    match mem.list_chats(card.as_deref()) {
        Ok(v) => ok_json(json!(v)),
        Err(e) => internal(format!("{e:#}")),
    }
}

pub async fn create_chat(
    State(st): State<ServerState>,
    Json(req): Json<CreateChatRequest>,
) -> Response {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let card = match st.find_card(&req.card) {
        Ok(v) => v,
        // 前端传了不存在的角色：这是「目标不存在」，不是服务器内部故障
        Err(_) => return not_found(format!("找不到角色卡：{}", req.card)),
    };
    let id = format!(
        "chat-{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let title = if req.title.trim().is_empty() {
        "新对话"
    } else {
        req.title.trim()
    };
    match st.hub.create_chat(&id, &card.id, title) {
        Ok(chat) => {
            // Markdown 目录用卡名而不是哈希 id，便于直接翻看
            // 失败只是目录名回落成 id，不值得让建会话失败，但日志要留痕
            if let Err(e) = st.hub.remember_card_label(&card.id, &card.name) {
                tracing::warn!("[chat] 记录角色显示名失败（目录名将回落为 id）: {e:#}");
            }
            if !card.first_mes.trim().is_empty() {
                let mut first = card.first_mes.clone();
                for token in ["{{user}}", "{{User}}", "{{USER}}"] {
                    first = first.replace(token, DEFAULT_USER_NAME);
                }
                for token in ["{{char}}", "{{Char}}", "{{CHAR}}"] {
                    first = first.replace(token, &card.name);
                }
                // 开场白写不进去，用户点进新会话看到的是空白：必须留痕，别静默
                if let Err(e) = st.hub.add_chat_message(&id, &card.id, "assistant", &first) {
                    tracing::warn!("[chat] 开场白落盘失败，会话 {id} 将是空对话: {e:#}");
                }
            }
            ok_json(json!(chat))
        }
        Err(e) => internal(format!("{e:#}")),
    }
}

pub async fn rename_chat(
    State(st): State<ServerState>,
    Path(id): Path<String>,
    Json(req): Json<RenameChatRequest>,
) -> Response {
    if req.title.trim().is_empty() {
        return bad_request("标题不能为空");
    }
    match st.hub.rename_chat(&id, req.title.trim()) {
        Ok(n) => ok_json(json!({"ok": n > 0})),
        Err(e) => internal(format!("{e:#}")),
    }
}

pub async fn delete_chat(State(st): State<ServerState>, Path(id): Path<String>) -> Response {
    match st.hub.delete_chat(&id) {
        Ok(n) => ok_json(json!({"ok": n > 0})),
        Err(e) => internal(format!("{e:#}")),
    }
}

/// 预热：打开会话时把主模型先读进显存，免得第一条消息干等二十秒。
/// 只发一个两字请求，结果丢弃；失败无所谓（比如服务没开）。
pub async fn warmup(State(st): State<ServerState>) -> Response {
    let connection = connection_settings(&st);
    if connection.provider != "ollama" {
        // 不是失败：别的厂商没有「加载模型」这一步，前端视作「无需预热」即可
        return ok_json(json!({ "ok": true, "skipped": "只有 Ollama 需要预热" }));
    }
    let native = uses_native_ollama(&connection, st.ollama_native);
    let base = crate::config::api_base_url(&connection, native);
    let model = connection.model.clone();
    let reported = model.clone();
    tokio::spawn(async move {
        let cfg = StreamConfig {
            base_url: base.as_str(),
            api_key: connection.api_key.as_str(),
            model: model.as_str(),
            include_usage: false,
            dump_path: None,
            response_format: None,
            response_schema: None,
            temperature: Some(0.0),
            max_tokens: Some(1),
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            repetition_penalty: None,
            num_gpu: connection.ollama_num_gpu(),
            num_ctx: connection.ollama_num_ctx(),
            ollama_native: native,
            keep_alive: Some(crate::config::OLLAMA_KEEP_ALIVE),
            stop: None,
            think: (connection.provider == "ollama").then_some(false),
        };
        let _ = zhuo_llm::stream_chat_ex(&cfg, &[zhuo_llm::Msg::user("hi")], |_| true).await;
    });
    ok_json(json!({ "ok": true, "model": reported }))
}
