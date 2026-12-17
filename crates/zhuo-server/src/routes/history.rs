use axum::extract::{Path, Query, State};
use axum::Json;
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;

use crate::routes::ResetRequest;
use crate::routes::{bad_request, internal, not_found, ok_json};
use crate::state::ServerState;
use axum::response::Response;

#[derive(Deserialize)]
pub struct MessageEditRequest {
    pub chat: String,
    pub content: String,
}

/// POST /api/reset —— 清空对话历史（可选连记忆一起清）
pub async fn reset(State(st): State<ServerState>, Json(req): Json<ResetRequest>) -> Response {
    let key = st.card_key(&req.card);
    let r = st.hub.clear_card_messages(&key);
    let m = if req.memories {
        let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
        mem.clear_memories(&key)
    } else {
        Ok(0)
    };
    match (r, m) {
        (Ok(a), Ok(b)) => {
            ok_json(json!({"ok": true, "messages_cleared": a, "memories_cleared": b}))
        }
        (Err(e), _) | (_, Err(e)) => internal(format!("{e:#}")),
    }
}

/// DELETE /api/history?chat= 或 ?card= —— 只清原始对话，记忆与状态保留。
pub async fn clear_history(
    State(st): State<ServerState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let result = match q.get("chat").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(chat) => st.hub.clear_chat_messages(chat),
        None => {
            let key = st.card_key(&q.get("card").cloned().unwrap_or_default());
            st.hub.clear_card_messages(&key)
        }
    };
    match result {
        Ok(n) => ok_json(json!({"ok": true, "messages_cleared": n})),
        Err(e) => internal(format!("{e:#}")),
    }
}

/// GET /api/history?chat= 或 ?card= —— 从会话库读原始对话（带 id 与时间）。
pub async fn history(
    State(st): State<ServerState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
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
        Ok(rows) => ok_json(json!(rows
            .iter()
            .map(|m| json!({
                "id": m.id,
                "role": m.role,
                "content": m.content,
                "created_at": m.created_at,
            }))
            .collect::<Vec<_>>())),
        Err(e) => internal(format!("{e:#}")),
    }
}

/// PATCH /api/messages/:id —— 编辑单条消息正文。
pub async fn update_message(
    State(st): State<ServerState>,
    Path(id): Path<i64>,
    Json(req): Json<MessageEditRequest>,
) -> Response {
    if req.content.trim().is_empty() {
        return bad_request("内容不能为空");
    }
    match st.hub.update_chat_message(&req.chat, id, &req.content) {
        Ok(0) => not_found("没有找到这条消息"),
        Ok(_) => ok_json(json!({"ok": true})),
        Err(e) => internal(format!("{e:#}")),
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
) -> Response {
    if req.chat.trim().is_empty() {
        return bad_request("缺少 chat 参数");
    }
    let key = st.card_key(&req.card);
    match crate::services::summarize::rebuild_recap(&st, &key, req.chat.trim()).await {
        Ok(summary) => ok_json(json!({"ok": true, "summary": summary})),
        Err(e) => internal(format!("{e:#}")),
    }
}

/// 读这个会话的前情提要：优先分章（最近的几章拼起来），老会话没有章就用 meta 那一段。
fn read_recap(st: &crate::state::ServerState, chat: &str) -> anyhow::Result<String> {
    const RECAP_TOTAL_CHARS: usize = 600;
    let (chapters, legacy) = st.hub.with_chat(chat, |c| {
        let chapters = c.recent_chapters(12)?;
        let legacy = c.meta()?.map(|m| m.summary).unwrap_or_default();
        Ok((chapters, legacy))
    })?;
    let mut picked: Vec<String> = Vec::new();
    let mut used = 0usize;
    for (_, _, text) in chapters.iter().rev() {
        let n = text.chars().count();
        if !picked.is_empty() && used + n > RECAP_TOTAL_CHARS {
            break;
        }
        used += n;
        picked.push(text.clone());
    }
    picked.reverse();
    if picked.is_empty() {
        Ok(legacy.trim().to_string())
    } else {
        Ok(picked.join("\n"))
    }
}

/// GET /api/recap?chat= —— 读该会话的前情提要（更早剧情的分章摘要）。
pub async fn get_recap(
    State(st): State<ServerState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let Some(chat) = q
        .get("chat")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return bad_request("缺少 chat 参数");
    };
    match read_recap(&st, &chat) {
        Ok(summary) => ok_json(json!({"summary": summary})),
        Err(e) => internal(format!("{e:#}")),
    }
}

#[derive(Deserialize)]
pub struct RecapEditRequest {
    pub chat: String,
    #[serde(default)]
    pub text: String,
}

/// PUT /api/recap —— 手写/清空前情提要（清空后等下次自动摘要重新生成）。
///
/// 手写的那段算作「最新一章」，这样它下一轮真的会被注入；
/// 只写进 meta 而不落章，用户会以为改了没用（注入侧优先读章）。
pub async fn put_recap(
    State(st): State<ServerState>,
    Json(req): Json<RecapEditRequest>,
) -> Response {
    if req.chat.trim().is_empty() {
        return bad_request("缺少 chat 参数");
    }
    let chat = req.chat.trim().to_string();
    let text: String = req.text.trim().chars().take(600).collect();
    let result = st.hub.with_chat(&chat, |c| {
        c.set_summary(&text)?;
        if text.is_empty() {
            c.clear_chapters()?;
            return Ok(());
        }
        let start = c
            .recent_chapters(1)?
            .last()
            .map(|(_, end, _)| *end + 1)
            .unwrap_or(1);
        let end = c.last_message_id()?.max(start);
        c.append_chapter(start, end, &text)?;
        Ok(())
    });
    match result {
        Ok(_) => ok_json(json!({"ok": true, "summary": text})),
        Err(e) => internal(format!("{e:#}")),
    }
}

/// DELETE /api/messages/:id?chat= —— 软删除单条消息。
pub async fn delete_message(
    State(st): State<ServerState>,
    Path(id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let Some(chat) = q
        .get("chat")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return bad_request("缺少 chat 参数");
    };
    match st.hub.delete_chat_message(&chat, id) {
        Ok(0) => not_found("没有找到这条消息"),
        Ok(_) => ok_json(json!({"ok": true})),
        Err(e) => internal(format!("{e:#}")),
    }
}

/// GET /api/injections?chat=&limit= —— 最近几轮的注入台账（只读，B2）。
///
/// 每轮喂给模型的块与检索条目、各自多少字，按轮次倒序返回；面板来源展示用。
/// 只读不写；台账本身由落库时写入（`ZHUO_INJECT_LOG` 默认开）。
pub async fn injection_log(
    State(st): State<ServerState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let Some(chat) = q
        .get("chat")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return bad_request("缺少 chat 参数");
    };
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(20)
        .clamp(1, 200);
    let rows = {
        let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
        match mem.list_injection_log(&chat, limit) {
            Ok(rows) => rows,
            Err(e) => return internal(format!("{e:#}")),
        }
    };
    // 行按 round 倒序、同轮按写入顺序；聚成「一轮一组」给面板直接渲染。
    let mut rounds: Vec<serde_json::Value> = Vec::new();
    let mut last_round: Option<i64> = None;
    for row in rows {
        if last_round != Some(row.round) {
            rounds.push(json!({
                "round": row.round,
                "created_at": row.created_at,
                "entries": [],
            }));
            last_round = Some(row.round);
        }
        if let Some(entries) = rounds
            .last_mut()
            .and_then(|r| r.get_mut("entries"))
            .and_then(|v| v.as_array_mut())
        {
            entries.push(json!({
                "channel": row.channel,
                "hit_key": row.hit_key,
                "title": row.title,
                "chars": row.chars,
            }));
        }
    }
    ok_json(json!({"ok": true, "chat": chat, "rounds": rounds}))
}
