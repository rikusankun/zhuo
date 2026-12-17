use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use zhuo_memory::{MemoryHit, MemoryStore};

use crate::routes::{bad_request, conflict, internal, not_found, ok_json};
use crate::services::memory_service::{self, MemoryQuery, SummaryOutcome};
use crate::state::ServerState;

#[derive(Deserialize)]
pub struct AddMemoryRequest {
    pub card: String,
    pub summary: String,
    #[serde(default)]
    pub keywords: String,
    #[serde(default)]
    pub source_round: i64,
}

#[derive(Deserialize)]
pub struct RestoreMemoryRequest {
    pub card: String,
    pub id: i64,
}

/// POST /api/memories/restore — 去掉一条记忆的 `@废` 标记（B6 重生成撤销后可复活）。
pub async fn restore_memory(
    State(st): State<ServerState>,
    Json(req): Json<RestoreMemoryRequest>,
) -> Response {
    let key = st.card_key(&req.card);
    let store = st.memory.lock().unwrap_or_else(|e| e.into_inner());
    match store.restore_memory(&key, req.id) {
        Ok(restored) => ok_json(json!({"ok": true, "restored": restored})),
        Err(e) => internal(format!("{e:#}")),
    }
}

#[derive(Deserialize)]
pub struct SummarizeRequest {
    pub card: String,
    /// 指定会话；不传则取该角色最近的会话
    #[serde(default)]
    pub chat: String,
    /// 手动触发时忽略「攒够 20 条」的门槛，有几条搬几条
    #[serde(default)]
    pub force: bool,
}

fn memory_payload(hits: &[MemoryHit]) -> Value {
    json!({
        "memory_hits": hits.iter().map(|hit| json!({
            "summary": hit.summary,
            "keywords": hit.keywords,
            "source_round": hit.source_round,
            "confidence": hit.confidence(),
            "evidence": hit.evidence,
            "evidence_ref": hit.evidence_ref,
        })).collect::<Vec<_>>(),
    })
}

/// 取记忆库的读句柄：有只读连接就用它（读写不互相排队），没有就用主连接。
///
/// 全局库是单连接 + 单锁。后台提取写记忆时，聊天读设置/读记忆要排在写后面；
/// 有了这条只读连接就不用排。开不出来时（内存测试库）行为不变。
fn with_memory_reader<T>(st: &ServerState, f: impl FnOnce(&MemoryStore) -> T) -> T {
    match &st.memory_reader {
        Some(reader) => {
            let guard = reader.lock().unwrap_or_else(|e| e.into_inner());
            f(&guard)
        }
        None => {
            let guard = st.memory.lock().unwrap_or_else(|e| e.into_inner());
            f(&guard)
        }
    }
}

/// POST /api/memories — manually add a memory card.
pub async fn add_memory(
    State(st): State<ServerState>,
    Json(req): Json<AddMemoryRequest>,
) -> Response {
    let key = st.card_key(&req.card);
    let store = st.memory.lock().unwrap_or_else(|e| e.into_inner());
    match memory_service::add_memory(&store, &key, &req.summary, &req.keywords, req.source_round) {
        Ok((id, total)) => ok_json(json!({"ok": true, "id": id, "total": total})),
        Err(e) => internal(format!("{e:#}")),
    }
}

/// GET /api/memories?card=&q=&limit= — recent list or FTS search.
pub async fn search_memories(
    State(st): State<ServerState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let key = st.card_key(&q.get("card").cloned().unwrap_or_default());
    let query = q.get("q").cloned().unwrap_or_default();
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(20)
        .clamp(1, 100);
    // 先算未处理条数（会锁全局库与会话库），再取全局库句柄，避免同一把锁重入。
    // 口径只走 hub 一处：以前这里自己写了一遍「遍历会话累加」，和提取侧各算各的。
    let unprocessed = st.hub.card_unprocessed_count(&key).unwrap_or(0);
    let result = with_memory_reader(&st, |store| {
        memory_service::query_memories(store, &key, &query, limit, unprocessed)
    });
    match result {
        Ok(MemoryQuery::Recent {
            total,
            uncertain,
            unprocessed,
            memories,
        }) => ok_json(json!({
            "total": total,
            "uncertain": uncertain,
            "unprocessed": unprocessed,
            "memories": memories.iter().map(|hit| json!({
                "id": hit.id,
                "summary": hit.summary,
                "display": hit.display_summary(),
                "keywords": hit.keywords,
                "source_round": hit.source_round,
                "created_at": hit.created_at,
                "confidence": hit.confidence(),
                "evidence": hit.evidence,
                "evidence_ref": hit.evidence_ref,
            })).collect::<Vec<_>>(),
        })),
        Ok(MemoryQuery::Search(hits)) => ok_json(memory_payload(&hits)),
        Err(e) => internal(format!("{e:#}")),
    }
}

/// DELETE /api/memories/:id?card= — remove one memory card.
pub async fn delete_memory(
    State(st): State<ServerState>,
    axum::extract::Path(id): axum::extract::Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let card = q.get("card").cloned().unwrap_or_default();
    let key = st.card_key(&card);
    let store = st.memory.lock().unwrap_or_else(|e| e.into_inner());
    match memory_service::delete_memory(&store, &key, id) {
        Ok((0, _)) => not_found("没有找到这条记忆"),
        Ok((_, total)) => ok_json(json!({"ok": true, "total": total})),
        Err(e) => internal(format!("{e:#}")),
    }
}

/// GET /api/memories/export?card= —— 把某个角色的长期记忆导成 JSON
///
/// 记忆只存在全局库里，导出是它唯一的第二条路：库坏了、换机器了，
/// 至少还有一份能看能存的副本。
pub async fn export_memories(
    State(st): State<ServerState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let key = st.card_key(&q.get("card").cloned().unwrap_or_default());
    let rows = match with_memory_reader(&st, |store| {
        memory_service::export_memories(store, &key, 5000)
    }) {
        Ok(rows) => rows,
        Err(e) => return internal(format!("{e:#}")),
    };
    ok_json(json!({
        "ok": true,
        "card": key,
        "total": rows.len(),
        "memories": rows,
    }))
}

/// GET /api/memories/source?card=&key= —— 看一条检索命中记忆的出处（只读）
///
/// B2 面板「来源」：拿注入台账里的 `hit_key`（就是记忆的 fact_key），
/// 回来给出模型当时引用的原文 `q`、它在书里的位置 `卷1#12` 与摘要。
pub async fn memory_source(
    State(st): State<ServerState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let key = st.card_key(&q.get("card").cloned().unwrap_or_default());
    let fact_key = q.get("key").cloned().unwrap_or_default();
    let fact_key = fact_key.trim();
    if fact_key.is_empty() {
        return bad_request("缺少 key（检索命中项的事实键）");
    }
    let result = with_memory_reader(&st, |store| {
        store.find_memory_evidence(&key, fact_key)
    });
    match result {
        Ok(Some(hit)) => ok_json(json!({
            "ok": true,
            "found": true,
            "summary": hit.summary,
            "display": hit.display_summary(),
            "evidence": hit.evidence,
            "evidence_ref": hit.evidence_ref,
            "source_round": hit.source_round,
            "created_at": hit.created_at,
        })),
        Ok(None) => ok_json(json!({"ok": true, "found": false})),
        Err(e) => internal(format!("{e:#}")),
    }
}

/// POST /api/summarize — manually trigger memory extraction.
pub async fn summarize(
    State(st): State<ServerState>,
    Json(req): Json<SummarizeRequest>,
) -> Response {
    let key = st.card_key(&req.card);
    let chat = if req.chat.trim().is_empty() {
        match st.hub.list_chats(Some(&key)) {
            Ok(chats) => match chats.first() {
                Some(chat) => chat.id.clone(),
                None => return conflict("该角色还没有会话").into_response(),
            },
            Err(e) => return internal(format!("{e:#}")).into_response(),
        }
    } else {
        req.chat.clone()
    };
    match memory_service::summarize_card(&st, &key, &chat, req.force).await {
        // 一个模型都没配才算配置缺失（留空后台模型会跟随主模型，不再是关闭态）
        Ok(SummaryOutcome::Disabled) => {
            bad_request("未配置任何模型，自动提取无法启动").into_response()
        }
        // 同一张卡正在提取：再点一次不该当成失败，但也确实没做事
        Ok(SummaryOutcome::Busy) => conflict("该卡正在提取中，请稍后再试").into_response(),
        // 没有新对话不算错，前端据此提示「这次没有可整理的内容」
        Ok(SummaryOutcome::Skipped) => ok_json(json!({
            "ok": true,
            "skipped": "没有可整理的新对话，或模型输出不可解析"
        }))
        .into_response(),
        Ok(SummaryOutcome::Completed(summary)) => {
            ok_json(json!({"ok": true, "summary": summary})).into_response()
        }
        // 上游连不上 / 超时都翻成人话；原文在 memory_service 那层已经进日志
        Err(e) => internal(crate::routes::upstream_error_message(&e)).into_response(),
    }
}
