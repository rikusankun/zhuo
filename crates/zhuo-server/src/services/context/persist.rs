//! 写：落库一轮对话，以及之后的后台搬运（记忆提取 + 前情提要重压）。
//!
//! 后台那条链故意不 await：它跑几十秒，挡住的是玩家下一条消息。

use crate::config::connection_settings;
use crate::services::memory_service;
use crate::services::summarize;
use crate::state::ServerState;

/// 写入一轮问答。`expected_last_id` 是乐观并发检查，不匹配会报错而不是覆盖别人的写入。
pub fn commit_turn(
    st: &ServerState,
    chat_id: &str,
    card_key: &str,
    input: &str,
    processed: &str,
    expected_last_id: i64,
    regenerate: bool,
) -> anyhow::Result<()> {
    st.hub.commit_chat_turn(
        chat_id,
        card_key,
        input,
        processed,
        expected_last_id,
        regenerate,
    )
}

/// 落库成功后踢一轮后台搬运。
///
/// 前置条件：至少配了一个模型（后台模型留空即跟随主模型）。一个都没有才整段跳过。
/// 提取完成且「提要是空的」或「已落后 24 条以上」时，顺带重压前情提要。
pub fn spawn_after_turn(st: ServerState, card_key: String, chat_id: String) {
    if connection_settings(&st).extraction_model().is_empty() {
        return;
    }
    tokio::spawn(async move {
        let card = card_key.clone();
        let chat = chat_id.clone();
        let result = memory_service::summarize_card(&st, &card, &chat, false).await;
        match result {
            Ok(memory_service::SummaryOutcome::Completed(summary)) => {
                tracing::info!("[summarize] {card}: 自动提取 -> {summary}");
                if needs_recap(&st, &chat) {
                    match summarize::rebuild_recap(&st, &card, &chat).await {
                        Ok(recap) => tracing::info!(
                            "[recap] {card}: 更新 -> {}",
                            recap.chars().take(40).collect::<String>()
                        ),
                        Err(e) => tracing::warn!("[recap] {card}: 更新失败(已跳过): {e:#}"),
                    }
                }
            }
            Ok(memory_service::SummaryOutcome::Disabled)
            | Ok(memory_service::SummaryOutcome::Busy)
            | Ok(memory_service::SummaryOutcome::Skipped) => {}
            Err(e) => tracing::warn!("[summarize] {card}: 提取失败(已跳过): {e:#}"),
        }
    });
}

/// 提要为空，或已落后 24 条以上才重压，避免每轮都占主模型。
fn needs_recap(st: &ServerState, chat_id: &str) -> bool {
    let meta = st.hub.with_chat(chat_id, |c| c.meta()).ok().flatten();
    let empty = meta
        .as_ref()
        .map(|m| m.summary.trim().is_empty())
        .unwrap_or(true);
    let upto: i64 = {
        let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
        mem.get_setting(&format!("recap_upto:{chat_id}"))
            .ok()
            .flatten()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    };
    let last = st
        .hub
        .with_chat(chat_id, |c| c.last_message_id())
        .unwrap_or(0);
    empty || last - upto >= 24
}
