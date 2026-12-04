//! MemoryStore：SQLite 连接持有者与跨表事务协调器。
//!
//! 各表的读写通过 [`repositories`](crate::repositories) 下的仓储完成，本门面只做
//! 一行转发；按表拆分的 impl 块见同目录子模块。

use anyhow::{Context, Result};
use rusqlite::Connection;
use std::path::Path;

use crate::config::{INDEX_MIGRATIONS, MIGRATIONS, SCHEMA_SQL};

mod chats;
mod lore;
mod memories;
mod messages;
mod settings_state;
mod transactions;

#[cfg(test)]
mod tests;

pub struct MemoryStore {
    pub(crate) conn: Connection,
}

impl MemoryStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("create db dir: {}", parent.display()))?;
            }
        }
        let conn =
            Connection::open(path).with_context(|| format!("open sqlite: {}", path.display()))?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000;")
            .context("configure sqlite concurrency")?;
        let me = Self { conn };
        me.init_schema()?;
        Ok(me)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("open in-memory sqlite")?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000;")
            .context("configure in-memory sqlite")?;
        let me = Self { conn };
        me.init_schema()?;
        Ok(me)
    }

    pub fn init_schema(&self) -> Result<()> {
        self.conn
            .execute_batch(SCHEMA_SQL)
            .context("init zhuo schema (需 FTS5 支持)")?;
        for m in MIGRATIONS {
            let toks: Vec<&str> = m.split_whitespace().collect();
            if toks.len() < 6 || !toks[0].eq_ignore_ascii_case("ALTER") {
                continue;
            }
            let table = toks[2];
            let col = toks[5];
            let have: i64 = self.conn.query_row(
                &format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = ?1"),
                [col],
                |r| r.get(0),
            )?;
            if have == 0 {
                self.conn
                    .execute(m, [])
                    .with_context(|| format!("migration: {m}"))?;
            }
        }
        self.conn
            .execute_batch(INDEX_MIGRATIONS)
            .context("create message and memory indexes")?;
        self.conn.execute_batch(
            "INSERT OR IGNORE INTO chats (id, card_name, title, created_at, updated_at)
             SELECT 'legacy-' || card_name, card_name, '迁移的对话', MIN(created_at), MAX(created_at)
             FROM messages WHERE chat_id = '' GROUP BY card_name;
             UPDATE messages SET chat_id = 'legacy-' || card_name WHERE chat_id = '';",
        )?;
        Ok(())
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }
}
