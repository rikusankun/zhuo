use axum::extract::{Path, Query, State};
use axum::Json;
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;

use crate::routes::ResetRequest;
use crate::state::ServerState;

#[derive(Deserialize)]
pub struct MessageEditRequest {
    pub chat: String,
    pub content: String,
}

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

/// GET /api/history?chat= 或 ?card= —— 从会话库读原始对话（带 id 与时间）。
pub async fn history(
    State(st): State<ServerState>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<serde_json::Value> {
    let result = match q.get("chat").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(chat) => st.hub.chat_messages(chat, 200),
        None => {
            // 没给会话时，退回该角色最近的会话
            let key = st.card_key(&q.get("card").cloned().unwrap_or_default());
            match st.hub.list_chats(Some(&key)) {
                Ok(chats) => match chats.first() {
                    Some(chat) => st.hub.chat_messages(&chat.id, 200),
                    None => Ok(Vec::new()),
                },
                Err(e) => Err(e),
            }
        }
    };
    match result {
        Ok(rows) => Json(json!(rows
            .iter()
            .map(|m| json!({
                "id": m.id,
                "role": m.role,
                "content": m.content,
                "created_at": m.created_at,
            }))
            .collect::<Vec<_>>())),
        Err(e) => Json(json!({"error": format!("{e:#}")})),
    }
}

/// PATCH /api/messages/:id —— 编辑单条消息正文。
pub async fn update_message(
    State(st): State<ServerState>,
    Path(id): Path<i64>,
    Json(req): Json<MessageEditRequest>,
) -> Json<serde_json::Value> {
    if req.content.trim().is_empty() {
        return Json(json!({"error": "内容不能为空"}));
    }
    match st.hub.update_chat_message(&req.chat, id, &req.content) {
        Ok(0) => Json(json!({"error": "没有找到这条消息"})),
        Ok(_) => Json(json!({"ok": true})),
        Err(e) => Json(json!({"error": format!("{e:#}")})),
    }
}

#[derive(Deserialize)]
pub struct RecapRebuildRequest {
    pub card: String,
    pub chat: String,
}

/// POST /api/recap/rebuild —— 把该会话最近若干条消息重新压成一段前情提要（老会话补一次用）。
pub async fn rebuild_recap(
    State(st): State<ServerState>,
    Json(req): Json<RecapRebuildRequest>,
) -> Json<serde_json::Value> {
    if req.chat.trim().is_empty() {
        return Json(json!({"error": "缺少 chat 参数"}));
    }
    let key = st.card_key(&req.card);
    match crate::services::summarize::rebuild_recap(&st, &key, req.chat.trim()).await {
        Ok(summary) => Json(json!({"ok": true, "summary": summary})),
        Err(e) => Json(json!({"error": format!("{e:#}")})),
    }
}

/// GET /api/recap?chat= —— 读该会话的前情提要（更早剧情的压缩摘要）。
pub async fn get_recap(
    State(st): State<ServerState>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<serde_json::Value> {
    let Some(chat) = q
        .get("chat")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Json(json!({"error": "缺少 chat 参数"}));
    };
    match st.hub.with_chat(&chat, |c| c.meta()) {
        Ok(meta) => Json(json!({"summary": meta.map(|m| m.summary).unwrap_or_default()})),
        Err(e) => Json(json!({"error": format!("{e:#}")})),
    }
}

#[derive(Deserialize)]
pub struct RecapEditRequest {
    pub chat: String,
    #[serde(default)]
    pub text: String,
}

/// PUT /api/recap —— 手写/清空前情提要（清空后等下次自动摘要重新生成）。
pub async fn put_recap(
    State(st): State<ServerState>,
    Json(req): Json<RecapEditRequest>,
) -> Json<serde_json::Value> {
    if req.chat.trim().is_empty() {
        return Json(json!({"error": "缺少 chat 参数"}));
    }
    let text: String = req.text.trim().chars().take(600).collect();
    match st.hub.with_chat(&req.chat, |c| c.set_summary(&text)) {
        Ok(_) => Json(json!({"ok": true, "summary": text})),
        Err(e) => Json(json!({"error": format!("{e:#}")})),
    }
}

/// DELETE /api/messages/:id?chat= —— 软删除单条消息。
pub async fn delete_message(
    State(st): State<ServerState>,
    Path(id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<serde_json::Value> {
    let Some(chat) = q
        .get("chat")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Json(json!({"error": "缺少 chat 参数"}));
    };
    match st.hub.delete_chat_message(&chat, id) {
        Ok(0) => Json(json!({"error": "没有找到这条消息"})),
        Ok(_) => Json(json!({"ok": true})),
        Err(e) => Json(json!({"error": format!("{e:#}")})),
    }
}
