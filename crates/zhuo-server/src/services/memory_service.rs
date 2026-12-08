use anyhow::Result;
use zhuo_memory::{MemoryHit, MemoryStore};

use crate::state::ServerState;

pub enum MemoryQuery {
    Recent {
        total: usize,
        uncertain: usize,
        unprocessed: usize,
        memories: Vec<MemoryHit>,
    },
    Search(Vec<MemoryHit>),
}

pub enum SummaryOutcome {
    Disabled,
    Busy,
    Skipped,
    Completed(String),
}

/// 一次调用里最多顺带补几本别的书。提取一次要几十秒，不设上限会把闸门占成几分钟。
const MAX_SECONDARY_CHATS: usize = 3;

pub fn add_memory(
    store: &MemoryStore,
    card: &str,
    summary: &str,
    keywords: &str,
    source_round: i64,
) -> Result<(i64, usize)> {
    let id = store.add_memory(card, summary, keywords, source_round)?;
    let total = store.count_memories(card)?;
    Ok((id, total))
}

pub fn query_memories(
    store: &MemoryStore,
    card: &str,
    query: &str,
    limit: usize,
    unprocessed: usize,
) -> Result<MemoryQuery> {
    if query.is_empty() {
        return Ok(MemoryQuery::Recent {
            total: store.count_memories(card)?,
            uncertain: store.count_uncertain(card)?,
            unprocessed,
            memories: store.list_memories(card, limit)?,
        });
    }

    Ok(MemoryQuery::Search(store.search(card, query, limit)?))
}

/// 删除单条记忆，返回 (删除条数, 剩余总数)。
pub fn delete_memory(store: &MemoryStore, card: &str, id: i64) -> Result<(usize, usize)> {
    let deleted = store.delete_memory(card, id)?;
    let total = store.count_memories(card)?;
    Ok((deleted, total))
}

/// 导出某个角色的长期记忆：JSON 友好的行。
///
/// 记忆只存在全局库里，导出是它唯一的第二条路。
pub fn export_memories(
    store: &MemoryStore,
    card: &str,
    limit: usize,
) -> Result<Vec<serde_json::Value>> {
    let hits = store.list_memories(card, limit)?;
    Ok(hits
        .iter()
        .map(|hit| {
            serde_json::json!({
                "id": hit.id,
                "summary": hit.summary,
                "display": hit.display_summary(),
                "keywords": hit.keywords,
                "source_round": hit.source_round,
                "created_at": hit.created_at,
                "confidence": hit.confidence(),
            })
        })
        .collect())
}

pub async fn summarize_card(
    st: &ServerState,
    card: &str,
    chat_id: &str,
    force: bool,
) -> Result<SummaryOutcome> {
    if !st.summary_enabled() {
        return Ok(SummaryOutcome::Disabled);
    }

    let key = st.card_key(card);
    let Some(_guard) = st.extraction_guard(&key) else {
        return Ok(SummaryOutcome::Busy);
    };

    // 闸门是角色级的（一张卡同时只让一个模型调用在跑，删除角色也靠它挡），
    // 但每次提取只认一本书。所以先搬被触发的那条会话，再补同角色其他还有积压的会话——
    // 以前只搬 chat_id，同卡的其他会话一旦被冷落就永远排不上，而闸门又会让它们
    // 在别人提取时拿到 Busy，两个口径互相打脸。
    let mut backlog = vec![chat_id.to_string()];
    for chat in st.hub.list_chats(Some(&key)).unwrap_or_default() {
        if chat.id == chat_id || backlog.len() > MAX_SECONDARY_CHATS {
            continue;
        }
        // 没积压的会话不排队，省掉无谓的模型往返
        if st
            .hub
            .with_chat(&chat.id, |c| c.count_unprocessed())
            .unwrap_or(0)
            > 0
        {
            backlog.push(chat.id);
        }
    }

    let mut primary: Option<Option<String>> = None;
    for id in backlog {
        let is_primary = primary.is_none();
        match crate::services::summarize::run_extraction(st, &key, &id, force).await {
            Ok(summary) => {
                if is_primary {
                    primary = Some(summary);
                }
            }
            // 主会话出错要如实上报；顺带补的其他会话失败了不连坐，记一条日志就够
            Err(e) if is_primary => {
                // 真机验证（第二阶段）发现：这里原来直接 `return Err(e)`，
                // 500 的 body 前端未必展示，日志里却只有「请求失败 status=500」，
                // 事后完全查不出是模型连不上还是解析炸了。游标没推进、下次会重抽
                // 这件事也要说清楚，否则读者第一反应是「这几条对话是不是丢了」。
                tracing::warn!(
                    "[summarize] {key}/{id}: 提取失败（游标未推进，这些消息下次还会重抽）: {e:#}"
                );
                return Err(e);
            }
            Err(e) => tracing::warn!("[summarize] {key}/{id}: 其他会话提取失败(已跳过): {e:#}"),
        }
    }

    Ok(match primary.flatten() {
        Some(summary) => SummaryOutcome::Completed(summary),
        None => SummaryOutcome::Skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_memory_returns_id_and_updated_total() {
        let store = MemoryStore::open_in_memory().unwrap();

        let (id, total) = add_memory(&store, "苏菲", "喜欢糖葫芦", "零食", 1).unwrap();

        assert!(id > 0);
        assert_eq!(total, 1);
    }

    #[test]
    fn add_memory_returns_validation_error_without_writing() {
        let store = MemoryStore::open_in_memory().unwrap();

        assert!(add_memory(&store, "苏菲", " ", "", 0).is_err());
        assert_eq!(store.count_memories("苏菲").unwrap(), 0);
    }

    /// 长期记忆只存在全局库里，导出是它唯一的第二条路：得能原样取回来。
    #[test]
    fn export_memories_returns_written_memories_as_json() {
        let store = MemoryStore::open_in_memory().unwrap();
        add_memory(&store, "苏菲", "喜欢糖葫芦", "零食", 1).unwrap();
        add_memory(&store, "苏菲", "住在南区", "地点", 2).unwrap();

        let rows = export_memories(&store, "苏菲", 5000).unwrap();

        assert_eq!(rows.len(), 2, "两条记忆都要导出来");
        // 列表是按新的在前排的，顺序不固定，这里只验内容都在
        let summaries: Vec<&str> = rows
            .iter()
            .map(|r| r["summary"].as_str().unwrap_or_default())
            .collect();
        assert!(
            summaries.contains(&"喜欢糖葫芦"),
            "导出要有第一条：{summaries:?}"
        );
        assert!(
            summaries.contains(&"住在南区"),
            "导出要有第二条：{summaries:?}"
        );
        for row in &rows {
            assert!(row["id"].as_i64().unwrap() > 0);
            let summary = row["summary"].as_str().unwrap();
            assert!(row["display"].as_str().unwrap().contains(summary));
        }
    }

    /// 导出的内容要是 JSON 友好的：不能夹带只有结构体内部才有的类型。
    #[test]
    fn export_memories_rows_are_json_serializable() {
        let store = MemoryStore::open_in_memory().unwrap();
        add_memory(&store, "苏菲", "喜欢糖葫芦", "零食", 1).unwrap();

        let rows = export_memories(&store, "苏菲", 5000).unwrap();
        let text = serde_json::to_string(&rows).expect("导出结果必须能序列化成 JSON");

        assert!(text.contains("糖葫芦"), "导出内容要含记忆正文：{text}");
    }

    /// 导不存在的角色不能炸：给个空数组，前端显示「0 条」。
    #[test]
    fn export_memories_for_unknown_card_is_empty() {
        let store = MemoryStore::open_in_memory().unwrap();

        let rows = export_memories(&store, "不存在", 5000).unwrap();

        assert!(rows.is_empty());
    }
}
