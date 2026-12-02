use axum::extract::{Query, State};
use axum::Json;
use serde_json::json;
use std::collections::HashMap;

use crate::routes::ResetRequest;
use crate::state::ServerState;

/// POST /api/reset —— 清空对话历史（可选连记忆一起清）
pub async fn reset(
    State(st): State<ServerState>,
    Json(req): Json<ResetRequest>,
) -> Json<serde_json::Value> {
    let key = st.card_key(&req.card);
    let r = st.hub.clear_card_messages(&key);
    let m = if req.memories {
        let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
        mem.clear_memories(&key)
    } else {
        Ok(0)
    };
    match (r, m) {
        (Ok(a), Ok(b)) => Json(json!({"ok": true, "messages_cleared": a, "memories_cleared": b})),
        (Err(e), _) | (_, Err(e)) => Json(json!({"error": format!("{e:#}")})),
    }
}

/// DELETE /api/history?chat= 或 ?card= —— 只清原始对话，记忆与状态保留。
pub async fn clear_history(
    State(st): State<ServerState>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<serde_json::Value> {
    let result = match q.get("chat").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(chat) => st.hub.clear_chat_messages(chat),
        None => {
            let key = st.card_key(&q.get("card").cloned().unwrap_or_default());
            st.hub.clear_card_messages(&key)
        }
    };
    match result {
        Ok(n) => Json(json!({"ok": true, "messages_cleared": n})),
        Err(e) => Json(json!({"error": format!("{e:#}")})),
    }
}

/// GET /api/history?chat= 或 ?card= —— 从会话库读原始对话。
pub async fn history(
    State(st): State<ServerState>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<serde_json::Value> {
    let result = match q.get("chat").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(chat) => st.hub.with_chat(chat, |c| c.history(200)),
        None => {
            // 没给会话时，退回该角色最近的会话
            let key = st.card_key(&q.get("card").cloned().unwrap_or_default());
            match st.hub.list_chats(Some(&key)) {
                Ok(chats) => match chats.first() {
                    Some(chat) => st.hub.with_chat(&chat.id, |c| c.history(200)),
                    None => Ok(Vec::new()),
                },
                Err(e) => Err(e),
            }
        }
    };
    match result {
        Ok(msgs) => Json(json!(msgs
            .iter()
            .map(|m| json!({"role": m.role, "content": m.content}))
            .collect::<Vec<_>>())),
        Err(e) => Json(json!({"error": format!("{e:#}")})),
    }
}
