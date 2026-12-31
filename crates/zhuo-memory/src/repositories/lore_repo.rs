//! Lore 表 + FTS5：世界书条目 CRUD、替换、提取与注入块。

use anyhow::Result;
use rusqlite::Connection;

use crate::jieba::seg;
use crate::lore_engine::activated_entries_internal;
use crate::repositories::memory_repo::MemoryRepo;
use crate::types::{LoreEntry, PromptHit, RelationRow, ThreadRow};

fn read_scan_depth(row: &rusqlite::Row<'_>, column: usize) -> rusqlite::Result<Option<usize>> {
    let depth: Option<i64> = row.get(column)?;
    depth
        .map(|depth| {
            usize::try_from(depth)
                .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(column, depth))
        })
        .transpose()
}

fn sql_scan_depth(depth: Option<usize>) -> rusqlite::Result<Option<i64>> {
    depth
        .map(|depth| {
            i64::try_from(depth)
                .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
        })
        .transpose()
}

pub struct LoreRepo;

impl LoreRepo {
    pub fn replace_lore_entries(
        conn: &Connection,
        card_name: &str,
        entries: &[LoreEntry],
    ) -> Result<()> {
        let mut expected: Vec<_> = entries
            .iter()
            .filter(|e| !e.content.trim().is_empty())
            .cloned()
            .collect();
        expected.sort_by(|a, b| a.source_key.cmp(&b.source_key));

        let mut stmt = conn.prepare(
            "SELECT source_key, title, triggers, secondary_triggers, content, constant, enabled, selective, case_sensitive, match_whole_words, order_val, scan_depth
             FROM lore_entries WHERE card_name = ?1 ORDER BY source_key",
        )?;
        let rows = stmt.query_map([card_name], |r| {
            Ok(LoreEntry {
                source_key: r.get(0)?,
                title: r.get(1)?,
                triggers: r.get(2)?,
                secondary_triggers: r.get(3)?,
                content: r.get(4)?,
                constant: r.get(5)?,
                enabled: r.get(6)?,
                selective: r.get(7)?,
                case_sensitive: r.get(8)?,
                match_whole_words: r.get(9)?,
                order: r.get(10)?,
                scan_depth: read_scan_depth(r, 11)?,
            })
        })?;
        let current = rows.collect::<std::result::Result<Vec<_>, _>>()?;

        if current == expected {
            return Ok(());
        }

        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM lore_entries_fts WHERE card_name = ?1",
            [card_name],
        )?;
        tx.execute("DELETE FROM lore_entries WHERE card_name = ?1", [card_name])?;

        for entry in entries
            .iter()
            .filter(|entry| !entry.content.trim().is_empty())
        {
            let scan_depth = sql_scan_depth(entry.scan_depth)?;
            tx.execute(
                "INSERT INTO lore_entries (card_name, source_key, title, triggers, secondary_triggers, content, constant, enabled, selective, case_sensitive, match_whole_words, order_val, scan_depth)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                rusqlite::params![
                    card_name,
                    entry.source_key,
                    entry.title,
                    entry.triggers,
                    entry.secondary_triggers,
                    entry.content,
                    entry.constant,
                    entry.enabled,
                    entry.selective,
                    entry.case_sensitive,
                    entry.match_whole_words,
                    entry.order,
                    scan_depth,
                ],
            )?;
            let id = tx.last_insert_rowid();
            let body = seg(&format!(
                "{} {} {} {}",
                entry.title, entry.triggers, entry.secondary_triggers, entry.content
            ));
            tx.execute(
                "INSERT INTO lore_entries_fts (lore_id, card_name, body) VALUES (?1, ?2, ?3)",
                rusqlite::params![id, card_name, body],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_lore_entries(conn: &Connection, card_name: &str) -> Result<Vec<LoreEntry>> {
        let mut stmt = conn.prepare(
            "SELECT source_key, title, triggers, secondary_triggers, content, constant, enabled, selective, case_sensitive, match_whole_words, order_val, scan_depth
             FROM lore_entries WHERE card_name = ?1 AND enabled = 1 ORDER BY source_key",
        )?;
        let rows = stmt.query_map([card_name], |r| {
            Ok(LoreEntry {
                source_key: r.get(0)?,
                title: r.get(1)?,
                triggers: r.get(2)?,
                secondary_triggers: r.get(3)?,
                content: r.get(4)?,
                constant: r.get(5)?,
                enabled: r.get(6)?,
                selective: r.get(7)?,
                case_sensitive: r.get(8)?,
                match_whole_words: r.get(9)?,
                order: r.get(10)?,
                scan_depth: read_scan_depth(r, 11)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn trigger_lore_entries(
        conn: &Connection,
        card_name: &str,
        history: &[zhuo_llm::Msg],
    ) -> Result<Vec<LoreEntry>> {
        let entries = Self::load_lore_entries(conn, card_name)?;
        let history_text: Vec<String> = history.iter().map(|m| m.content.clone()).collect();
        Ok(activated_entries_internal(&entries, &history_text))
    }

    /// 用一份从 `事件/线索.md` 解析出来的线索全量替换某本书的 `threads` 索引。
    ///
    /// Markdown 是唯一真相：这里先删掉该书旧索引再重灌，重建跑几遍都幂等。
    pub fn replace_threads(conn: &Connection, book: &str, threads: &[ThreadRow]) -> Result<()> {
        let tx = conn.unchecked_transaction()?;
        tx.execute("DELETE FROM threads WHERE book = ?1", [book])?;
        for t in threads {
            tx.execute(
                "INSERT OR REPLACE INTO threads
                    (key, kind, subject, relation, object, status, open_round, close_round, book)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                rusqlite::params![
                    t.key,
                    t.kind,
                    t.subject,
                    t.relation,
                    t.object,
                    t.status,
                    t.open_round,
                    t.close_round,
                    book,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_threads(conn: &Connection, book: &str) -> Result<Vec<ThreadRow>> {
        let mut stmt = conn.prepare(
            "SELECT key, kind, subject, relation, object, status, open_round, close_round, book
             FROM threads WHERE book = ?1 ORDER BY open_round ASC, key ASC",
        )?;
        let rows = stmt.query_map([book], |r| {
            Ok(ThreadRow {
                key: r.get(0)?,
                kind: r.get(1)?,
                subject: r.get(2)?,
                relation: r.get(3)?,
                object: r.get(4)?,
                status: r.get(5)?,
                open_round: r.get(6)?,
                close_round: r.get(7)?,
                book: r.get(8)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn list_open_threads(conn: &Connection, book: &str) -> Result<Vec<ThreadRow>> {
        Ok(Self::list_threads(conn, book)?
            .into_iter()
            .filter(|t| t.status == "open")
            .collect())
    }

    /// B4：用从 `事件/关系.md` 读出的关系全量替换某本书的 `relation_state` 索引。
    pub fn replace_relations(
        conn: &Connection,
        book: &str,
        relations: &[RelationRow],
    ) -> Result<()> {
        let tx = conn.unchecked_transaction()?;
        tx.execute("DELETE FROM relation_state WHERE book = ?1", [book])?;
        for r in relations {
            let json = serde_json::to_string(&r.descriptors)?;
            tx.execute(
                "INSERT OR REPLACE INTO relation_state (pair_key, book, descriptors_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![r.pair_key, book, json, r.updated_at],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// 读索引表：名字（a / b）不在表里（真相在 Markdown），这里 a / b 留空只回键与描述词。
    pub fn list_relations(conn: &Connection, book: &str) -> Result<Vec<RelationRow>> {
        let mut stmt = conn.prepare(
            "SELECT pair_key, book, descriptors_json, updated_at FROM relation_state
             WHERE book = ?1 ORDER BY updated_at DESC, pair_key ASC",
        )?;
        let rows = stmt.query_map([book], |r| {
            let pair_key: String = r.get(0)?;
            let book: String = r.get(1)?;
            let json: String = r.get(2)?;
            let updated_at: String = r.get(3)?;
            let descriptors: Vec<crate::types::RelationWord> =
                serde_json::from_str(&json).unwrap_or_default();
            Ok(RelationRow {
                pair_key,
                book,
                a: String::new(),
                b: String::new(),
                descriptors,
                updated_at,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// 检索通道：世界书条目。
    ///
    /// `constant`（常驻）与 `selective`（触发）条目都在这张表里，一视同仁：
    /// 靠内容匹配决定要不要进提示词。以前是「无条件塞前 3 条常驻」，那 3 条
    /// 会把整块注入预算吃光，真正的相关条目一条都挤不进来。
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
            "SELECT l.title, l.content, l.source_key, bm25(lore_entries_fts)
             FROM lore_entries_fts
             JOIN lore_entries l ON l.id = lore_entries_fts.lore_id
             WHERE lore_entries_fts.card_name = ?2 AND lore_entries_fts MATCH ?1 AND l.enabled = 1
             ORDER BY bm25(lore_entries_fts)
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(rusqlite::params![q, card_name, limit as i64], |row| {
            Ok(PromptHit {
                kind: "设定",
                title: row.get(0)?,
                content: row.get(1)?,
                score: row.get(3)?,
                key: Some(row.get::<_, String>(2)?),
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// 检索入口：记忆 / 世界书 / 正文三通道融合后返回候选。
    ///
    /// 融合与配额在 [`crate::retrieval`] 里做，这里只做转发。
    pub fn search_prompt_context(
        conn: &Connection,
        card_name: &str,
        query: &str,
    ) -> Result<Vec<PromptHit>> {
        crate::retrieval::search_prompt_context(conn, card_name, query)
    }

    pub fn memory_block(
        conn: &Connection,
        card_name: &str,
        query: &str,
        max_chars: usize,
    ) -> Result<Option<String>> {
        let hits = MemoryRepo::search(conn, card_name, query, 5)?;
        if hits.is_empty() {
            return Ok(None);
        }
        let mut block =
            String::from("[相关记忆]\n以下是从长期记忆中检索到的、与当前对话相关的事实：\n");
        for h in &hits {
            let line = format!("- {}\n", h.summary);
            if block.chars().count() + line.chars().count() > max_chars {
                break;
            }
            block.push_str(&line);
        }
        Ok(Some(block))
    }
}
