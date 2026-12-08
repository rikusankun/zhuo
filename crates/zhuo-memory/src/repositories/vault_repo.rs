//! vault_chunks 表：正文分块的写入与检索。
//!
//! 正文（`type: chat` 的 Markdown）是唯一还没进任何 FTS 表的一层：设定在
//! `lore_entries` 里，实体事实已经是长期记忆。这里补上正文这一层，检索
//! 才答得出「剧情里发生过什么」。

use anyhow::Result;
use rusqlite::Connection;

use crate::jieba::seg;
use crate::types::PromptHit;
use crate::vault::VaultChunk;

pub struct VaultRepo;

impl VaultRepo {
    /// 写入某个角色的正文分块（先清后写）。
    pub fn replace_chunks(
        conn: &Connection,
        card_name: &str,
        chunks: &[VaultChunk],
    ) -> Result<usize> {
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM vault_chunks_fts WHERE card_name = ?1",
            [card_name],
        )?;
        tx.execute("DELETE FROM vault_chunks WHERE card_name = ?1", [card_name])?;
        let n = insert_chunks(&tx, chunks)?;
        tx.commit()?;
        Ok(n)
    }

    /// 只重建一本书的分块（其余书不动）。
    pub fn replace_book_chunks(
        conn: &Connection,
        book: &str,
        chunks: &[VaultChunk],
    ) -> Result<usize> {
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM vault_chunks_fts WHERE chunk_id IN (SELECT id FROM vault_chunks WHERE book = ?1)",
            [book],
        )?;
        tx.execute("DELETE FROM vault_chunks WHERE book = ?1", [book])?;
        let n = insert_chunks(&tx, chunks)?;
        tx.commit()?;
        Ok(n)
    }

    /// 索引里出现过的角色（清理无源分块时用）。
    pub fn card_names(conn: &Connection) -> Result<Vec<String>> {
        let mut stmt = conn.prepare("SELECT DISTINCT card_name FROM vault_chunks")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// 删掉一本书的分块（这本书被重写或删掉时用）。
    pub fn delete_book_chunks(conn: &Connection, book: &str) -> Result<usize> {
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM vault_chunks_fts WHERE chunk_id IN (SELECT id FROM vault_chunks WHERE book = ?1)",
            [book],
        )?;
        let n = tx.execute("DELETE FROM vault_chunks WHERE book = ?1", [book])?;
        tx.commit()?;
        Ok(n)
    }

    /// 检索通道：正文分块。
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
            "SELECT c.heading, c.content, c.chunk_key, bm25(vault_chunks_fts)
             FROM vault_chunks_fts
             JOIN vault_chunks c ON c.id = vault_chunks_fts.chunk_id
             WHERE vault_chunks_fts.card_name = ?2 AND vault_chunks_fts MATCH ?1
             ORDER BY bm25(vault_chunks_fts)
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(rusqlite::params![q, card_name, limit as i64], |row| {
            Ok(PromptHit {
                kind: "正文",
                title: row.get(0)?,
                content: row.get(1)?,
                score: row.get(3)?,
                key: Some(row.get::<_, String>(2)?),
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// 分块总数（自检用）。
    pub fn count(conn: &Connection) -> Result<usize> {
        Ok(
            conn.query_row("SELECT COUNT(*) FROM vault_chunks", [], |r| {
                r.get::<_, i64>(0)
            })? as usize,
        )
    }
}

/// 往事务里写分块。
fn insert_chunks(tx: &rusqlite::Transaction, chunks: &[VaultChunk]) -> Result<usize> {
    let mut n = 0usize;
    for chunk in chunks {
        tx.execute(
            "INSERT INTO vault_chunks (card_name, book, path, heading, chunk_key, content)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                chunk.card_name,
                chunk.book,
                chunk.path,
                chunk.heading,
                chunk.key,
                chunk.content
            ],
        )?;
        let id = tx.last_insert_rowid();
        let body = seg(&format!("{} {}", chunk.heading, chunk.content));
        tx.execute(
            "INSERT INTO vault_chunks_fts (chunk_id, card_name, body) VALUES (?1, ?2, ?3)",
            rusqlite::params![id, chunk.card_name, body],
        )?;
        n += 1;
    }
    Ok(n)
}
