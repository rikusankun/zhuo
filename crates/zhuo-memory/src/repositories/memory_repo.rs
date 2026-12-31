//! Memory 表 + FTS5：长期记忆卡片 CRUD 与检索。

use anyhow::Result;
use rusqlite::Connection;

use crate::jieba::seg;
use crate::types::{MemoryHit, MemoryRow, PromptHit};

pub struct MemoryRepo;

impl MemoryRepo {
    pub fn add_memory(
        conn: &Connection,
        card_name: &str,
        summary: &str,
        keywords: &str,
        source_round: i64,
    ) -> Result<i64> {
        if summary.trim().is_empty() {
            anyhow::bail!("memory summary is empty");
        }
        let tx = conn.unchecked_transaction()?;
        // 预编译语句
        let mut insert_mem = tx.prepare(
            "INSERT INTO memories (card_name, summary, keywords, source_round)
                 VALUES (?1, ?2, ?3, ?4)",
        )?;
        let mut insert_fts =
            tx.prepare("INSERT INTO memories_fts (mem_id, card_name, body) VALUES (?1, ?2, ?3)")?;
        insert_mem.execute(rusqlite::params![
            card_name,
            summary.trim(),
            keywords.trim(),
            source_round,
        ])?;
        let id = tx.last_insert_rowid();
        let body = seg(&format!("{} {}", summary, keywords));
        insert_fts.execute(rusqlite::params![id, card_name, body])?;
        // 显式 drop 预编译语句，释放对 tx 的借用
        drop(insert_mem);
        drop(insert_fts);
        tx.commit()?;
        Ok(id)
    }

    pub fn commit_memory_batch(
        conn: &Connection,
        card_name: &str,
        summary: &str,
        upto_message_id: i64,
    ) -> Result<bool> {
        let n = Self::commit_memory_batch_in(
            conn,
            card_name,
            "",
            &[MemoryRow::batch_summary(summary)],
            upto_message_id,
        )?;
        Ok(n > 0)
    }

    /// 会话维度写入：同一角色不同会话的消息 id 各自从 1 开始，
    /// 因此幂等键是 (card, chat, message, fact_key)。
    ///
    /// 一次提取写多行（每条事实一行 + 一条提要），返回真正插入的条数。
    /// 重放同一批时靠唯一索引 `ON CONFLICT DO NOTHING` 静默跳过，不会写重。
    pub fn commit_memory_batch_in(
        conn: &Connection,
        card_name: &str,
        chat_id: &str,
        rows: &[MemoryRow],
        upto_message_id: i64,
    ) -> Result<usize> {
        if rows.is_empty() {
            anyhow::bail!("memory batch is empty");
        }
        if rows.iter().any(|r| r.summary.trim().is_empty()) {
            anyhow::bail!("memory summary is empty");
        }

        let tx = conn.unchecked_transaction()?;
        // 预编译语句：避免循环内重复解析 SQL
        let mut insert_mem = tx.prepare(
            "INSERT INTO memories
                    (card_name, summary, source_round, source_message_id, source_chat_id,
                     kind, confirmed, fact_key, freshness, valid_from, pointer, fact_slot,
                     evidence, evidence_ref)
                 VALUES (?1, ?2, ?3, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                 ON CONFLICT DO NOTHING",
        )?;
        let mut insert_fts =
            tx.prepare("INSERT INTO memories_fts (mem_id, card_name, body) VALUES (?1, ?2, ?3)")?;
        // 同槽位顶替：主语+谓语相同的会变事实只留一条生效，旧的不删只打标记。
        // 只顶 confirmed=1 的：待确认的猜测不该因为「后写的猜测」而作废。
        let mut supersede = tx.prepare(
            "UPDATE memories
                SET status = 'superseded', superseded_by = ?3
              WHERE card_name = ?1 AND fact_slot = ?2 AND status = 'stable'
                AND confirmed = 1 AND id <> ?3",
        )?;

        let mut inserted = 0usize;
        // 同一角色已有的生效事实：用来拦「同一件事换个说法又写一条」。
        // 一次批处理只读一遍，新写入的也追加进来，同批内的重复同样拦住。
        let mut existing: Vec<String> = tx
            .prepare(
                "SELECT summary FROM memories
                  WHERE card_name = ?1 AND status = 'stable' AND confirmed = 1 AND kind = 'fact'",
            )?
            .query_map(rusqlite::params![card_name], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for row in rows {
            let body = row.summary.trim();
            // 近似判重只针对「没有槽位」的事实行：会变的状态事实交给槽位顶替，
            // 那里比的是「谁更新」，这里比的是「是不是同一件事」。
            if row.kind == "fact"
                && row.slot().is_none()
                && existing
                    .iter()
                    .any(|have| crate::vault::near_same_fact(have, body))
            {
                continue;
            }
            let fact_key = row.key();
            let slot = row.slot().unwrap_or_default();
            let n = insert_mem.execute(rusqlite::params![
                card_name,
                body,
                upto_message_id,
                chat_id,
                row.kind,
                row.confirmed as i64,
                fact_key,
                row.freshness.as_str(),
                row.valid_from.trim(),
                row.pointer.trim(),
                slot,
                row.evidence.trim(),
                row.evidence_ref.trim(),
            ])?;
            if n == 0 {
                continue;
            }
            inserted += 1;
            let memory_id = tx.last_insert_rowid();
            if row.kind == "fact" && row.confirmed {
                existing.push(body.to_string());
            }
            // 新事实成立，同槽位的旧状态立刻作废（「苏菲在冬堡」被「苏菲在雪原」顶掉）
            if !slot.is_empty() && row.confirmed {
                supersede.execute(rusqlite::params![card_name, slot, memory_id])?;
            }
            // 待确认的不进 FTS：它不该被检索出来，也就没必要占索引。
            // 话中（kind='claim'）同理：角色说出口的话不是事实，永不进检索/提示词；
            // 提要（kind='summary'）照旧进索引。
            if !row.confirmed || row.kind == "claim" {
                continue;
            }
            let index = seg(&format!("{body} {}", row.keywords.trim()));
            insert_fts.execute(rusqlite::params![memory_id, card_name, index])?;
        }
        // 显式 drop 预编译语句，释放对 tx 的借用
        drop(insert_mem);
        drop(insert_fts);
        drop(supersede);
        if chat_id.is_empty() {
            // 旧路径：消息与记忆同库，顺手推进游标
            tx.execute(
                "UPDATE messages SET processed = 1
                 WHERE card_name = ?1 AND id <= ?2 AND processed = 0",
                rusqlite::params![card_name, upto_message_id],
            )?;
        }
        tx.commit()?;
        Ok(inserted)
    }

    pub fn search(
        conn: &Connection,
        card_name: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<MemoryHit>> {
        let q = crate::jieba::fts5_query(query);
        if q.is_empty() {
            return Ok(Vec::new());
        }
        // confirmed = 0 的是模型没抄到原文证据的猜测：它留在笔记和面板里给人看，
        // 但不进提示词 —— 否则猜错的东西会被模型当成既定事实继续往下编。
        let mut stmt = conn.prepare(
            "SELECT m.id, m.summary, m.keywords, m.source_round, m.created_at,
                    m.evidence, m.evidence_ref
             FROM memories_fts f
             JOIN memories m ON m.id = f.mem_id
             WHERE f.card_name = ?2 AND memories_fts MATCH ?1 AND m.confirmed = 1
               AND m.status = 'stable' AND m.summary NOT LIKE '%@废:%'
             ORDER BY bm25(memories_fts)
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(rusqlite::params![q, card_name, limit as i64], |r| {
            Ok(MemoryHit {
                id: r.get(0)?,
                summary: r.get(1)?,
                keywords: r.get(2)?,
                source_round: r.get(3)?,
                created_at: r.get(4)?,
                evidence: r.get(5)?,
                evidence_ref: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// 检索通道：长期记忆。只取已确认的（`confirmed = 1`）。
    ///
    /// `key` 用来标出「召回到了哪一条」：事实行用 `fact_key`，提要用归一化正文。
    pub fn search_prompt_hits(
        conn: &Connection,
        card_name: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<PromptHit>> {
        let q = crate::jieba::fts5_query(query);
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let mut stmt = conn.prepare(
            "SELECT m.summary, m.fact_key, m.freshness, m.valid_from, m.pointer, bm25(memories_fts)
             FROM memories_fts
             JOIN memories m ON m.id = memories_fts.mem_id
             WHERE memories_fts.card_name = ?2 AND memories_fts MATCH ?1
               AND m.confirmed = 1 AND m.status = 'stable' AND m.summary NOT LIKE '%@废:%'
             ORDER BY bm25(memories_fts)
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(rusqlite::params![q, card_name, limit as i64], |r| {
            let summary: String = r.get(0)?;
            let fact_key: String = r.get(1)?;
            let key = if fact_key.trim().is_empty() {
                crate::types::normalized_key(&summary)
            } else {
                fact_key
            };
            // 带时间戳的补「（截至 …）」，指针的补「（出处：…）」：
            // 让模型一眼看出这条是快照而不是此刻，也看得出该去哪儿查原文。
            let content = match crate::freshness::Freshness::parse(&r.get::<_, String>(2)?) {
                crate::freshness::Freshness::Dated => {
                    let when: String = r.get(3)?;
                    if when.trim().is_empty() {
                        summary
                    } else {
                        format!("{summary}（截至 {}）", when.trim())
                    }
                }
                crate::freshness::Freshness::Pointer => {
                    let ptr: String = r.get(4)?;
                    if ptr.trim().is_empty() {
                        summary
                    } else {
                        format!("{summary}（出处：{}）", ptr.trim())
                    }
                }
                crate::freshness::Freshness::Timeless => summary,
            };
            Ok(PromptHit {
                kind: "记忆",
                title: "长期记忆".to_string(),
                content,
                score: r.get(5)?,
                key: Some(key),
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn count_memories(conn: &Connection, card_name: &str) -> Result<usize> {
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM memories WHERE card_name = ?1",
            [card_name],
            |r| r.get::<_, i64>(0),
        )? as usize)
    }

    /// 中置信（带〔待确认〕标记）的条数，用于记忆页分组展示。
    pub fn count_uncertain(conn: &Connection, card_name: &str) -> Result<usize> {
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM memories WHERE card_name = ?1 AND summary LIKE ?2",
            rusqlite::params![card_name, format!("%{}%", crate::types::UNCERTAIN_TAG)],
            |r| r.get::<_, i64>(0),
        )? as usize)
    }

    pub fn clear_memories(conn: &Connection, card_name: &str) -> Result<usize> {
        let tx = conn.unchecked_transaction()?;
        let mut del_mem = tx.prepare("DELETE FROM memories WHERE card_name = ?1")?;
        let mut del_fts = tx.prepare("DELETE FROM memories_fts WHERE card_name = ?1")?;
        let n = del_mem.execute([card_name])?;
        del_fts.execute([card_name])?;
        // 显式 drop 预编译语句，释放对 tx 的借用
        drop(del_mem);
        drop(del_fts);
        tx.commit()?;
        Ok(n)
    }

    /// 删除单条记忆（同时清理对应 FTS 行）。
    pub fn delete_memory(conn: &Connection, card_name: &str, id: i64) -> Result<usize> {
        let tx = conn.unchecked_transaction()?;
        let mut del_mem = tx.prepare("DELETE FROM memories WHERE card_name = ?1 AND id = ?2")?;
        let mut del_fts =
            tx.prepare("DELETE FROM memories_fts WHERE card_name = ?1 AND mem_id = ?2")?;
        let n = del_mem.execute(rusqlite::params![card_name, id])?;
        del_fts.execute(rusqlite::params![card_name, id])?;
        // 显式 drop 预编译语句，释放对 tx 的借用
        drop(del_mem);
        drop(del_fts);
        tx.commit()?;
        Ok(n)
    }

    pub fn list_memories(
        conn: &Connection,
        card_name: &str,
        limit: usize,
    ) -> Result<Vec<MemoryHit>> {
        let mut stmt = conn.prepare(
            "SELECT id, summary, keywords, source_round, created_at, evidence, evidence_ref
             FROM memories WHERE card_name = ?1 AND status = 'stable'
             ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(rusqlite::params![card_name, limit as i64], |r| {
            Ok(MemoryHit {
                id: r.get(0)?,
                summary: r.get(1)?,
                keywords: r.get(2)?,
                source_round: r.get(3)?,
                created_at: r.get(4)?,
                evidence: r.get(5)?,
                evidence_ref: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// B6 重生成撤销：把这条会话 `message_id` 及之后派生的记忆打上 `@废:<reason>`，
    /// 不物理删除，并从 FTS 里摘掉；返回被作废的原始正文（供笔记同步打标记）。
    pub fn void_memories_from(
        conn: &Connection,
        card_name: &str,
        chat_id: &str,
        message_id: i64,
        reason: &str,
    ) -> Result<Vec<String>> {
        let tx = conn.unchecked_transaction()?;
        let rows: Vec<(i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, summary FROM memories
                 WHERE card_name = ?1 AND source_chat_id = ?2 AND source_message_id >= ?3
                   AND summary NOT LIKE '%@废:%'",
            )?;
            let mapped = stmt
                .query_map(rusqlite::params![card_name, chat_id, message_id], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })?;
            mapped.collect::<std::result::Result<Vec<_>, _>>()?
        };
        let mut updated = Vec::new();
        for (id, summary) in rows {
            let marked = crate::freshness::mark_void(&summary, reason);
            tx.execute(
                "UPDATE memories SET summary = ?1 WHERE card_name = ?2 AND id = ?3",
                rusqlite::params![marked, card_name, id],
            )?;
            tx.execute("DELETE FROM memories_fts WHERE mem_id = ?1", [id])?;
            updated.push(summary);
        }
        tx.commit()?;
        Ok(updated)
    }

    /// B6 恢复：去掉某条记忆行尾的 `@废:` 标记；确认过的记忆重新写回 FTS。
    pub fn restore_memory(conn: &Connection, card_name: &str, id: i64) -> Result<bool> {
        let tx = conn.unchecked_transaction()?;
        let found: Option<(String, String, i64, String)> = tx
            .query_row(
                "SELECT summary, keywords, confirmed, kind FROM memories
                 WHERE card_name = ?1 AND id = ?2",
                rusqlite::params![card_name, id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .ok();
        let Some((summary, keywords, confirmed, kind)) = found else {
            return Ok(false);
        };
        if !crate::freshness::is_voided(&summary) {
            return Ok(false);
        }
        let restored = crate::freshness::strip_void(&summary);
        tx.execute(
            "UPDATE memories SET summary = ?1 WHERE card_name = ?2 AND id = ?3",
            rusqlite::params![restored, card_name, id],
        )?;
        let in_fts: i64 = tx.query_row(
            "SELECT COUNT(*) FROM memories_fts WHERE mem_id = ?1",
            [id],
            |r| r.get(0),
        )?;
        if in_fts == 0 && confirmed == 1 && kind != "claim" {
            let body = seg(&format!("{} {}", restored, keywords));
            tx.execute(
                "INSERT INTO memories_fts (mem_id, card_name, body) VALUES (?1, ?2, ?3)",
                rusqlite::params![id, card_name, body],
            )?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// 按稳定事实键找一条生效记忆的出处（B2 面板「看原文」用）。
    ///
    /// `fact_key` 是检索命中项里的 `key`；找不到返回 None。
    pub fn find_evidence(
        conn: &Connection,
        card_name: &str,
        fact_key: &str,
    ) -> Result<Option<MemoryHit>> {
        let mut stmt = conn.prepare(
            "SELECT id, summary, keywords, source_round, created_at, evidence, evidence_ref
             FROM memories
             WHERE card_name = ?1 AND fact_key = ?2 AND confirmed = 1 AND status = 'stable'
               AND summary NOT LIKE '%@废:%'
             ORDER BY id DESC LIMIT 1",
        )?;
        let mut rows = stmt.query_map(rusqlite::params![card_name, fact_key], |r| {
            Ok(MemoryHit {
                id: r.get(0)?,
                summary: r.get(1)?,
                keywords: r.get(2)?,
                source_round: r.get(3)?,
                created_at: r.get(4)?,
                evidence: r.get(5)?,
                evidence_ref: r.get(6)?,
            })
        })?;
        Ok(rows.next().transpose()?)
    }
}
