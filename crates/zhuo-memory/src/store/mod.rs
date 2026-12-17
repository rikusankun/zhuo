//! MemoryStore：SQLite 连接持有者与跨表事务协调器。
//!
//! 各表的读写通过 [`repositories`](crate::repositories) 下的仓储完成，本门面只做
//! 一行转发；按表拆分的 impl 块见同目录子模块。

use anyhow::{Context, Result};
use rusqlite::Connection;
use std::path::Path;

use crate::config::{INDEX_MIGRATIONS, MIGRATIONS, SCHEMA_SQL};
use crate::types::MemoryRow;

mod chats;
mod injection;
mod lore;
mod memories;
mod messages;
mod settings_state;
mod transactions;
mod vault;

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
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA busy_timeout=5000;
             PRAGMA cache_size=-32768;
             PRAGMA temp_store=memory;
             PRAGMA mmap_size=268435456;
             PRAGMA wal_autocheckpoint=1000;
             PRAGMA journal_size_limit=67108864;",
        )
        .context("configure sqlite concurrency")?;
        let me = Self { conn };
        me.init_schema()?;
        Ok(me)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("open in-memory sqlite")?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA busy_timeout=5000;
             PRAGMA cache_size=-32768;
             PRAGMA temp_store=memory;
             PRAGMA wal_autocheckpoint=1000;
             PRAGMA journal_size_limit=67108864;",
        )
        .context("configure in-memory sqlite")?;
        let me = Self { conn };
        me.init_schema()?;
        Ok(me)
    }

    /// 只读连接：给「读」再开一个句柄，读写不再互相排队。
    ///
    /// 全局库是单连接 + 单锁（`Arc<Mutex<MemoryStore>>`）。rusqlite 的
    /// `Connection` 是 `Send` 但不是 `Sync`，所以 `RwLock` 用不上，
    /// 要并发读只能靠第二条连接。WAL 模式下读者不挡写者、写者不挡读者；
    /// 写仍然是单写者（SQLite 本身的限制，连接池也改不了）。
    ///
    /// 这个连接只读：不建表、不迁移、不写。`journal_mode` 也不动——
    /// 它是库文件头里的持久属性，主连接已经设成 WAL 了。
    pub fn open_reader(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let conn = Connection::open(path)
            .with_context(|| format!("open sqlite reader: {}", path.display()))?;
        conn.execute_batch(
            "PRAGMA busy_timeout=5000;
             PRAGMA cache_size=-32768;
             PRAGMA temp_store=memory;
             PRAGMA mmap_size=268435456;",
        )
        .context("configure sqlite reader")?;
        Ok(Self { conn })
    }

    /// 把 WAL 里的内容落回主库文件。
    ///
    /// 导出或备份之前必须先做这一步：库里开了 WAL，最近写的数据还躺在
    /// `zhuo-global.db-wal` 里，只拷 `.db` 文件会丢掉这些数据。
    /// TRUNCATE 顺手把 WAL 文件清空，备份目录里不会留一堆碎片。
    pub fn checkpoint(&self) -> Result<()> {
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .context("wal checkpoint")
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
        self.normalize_legacy_memories()?;
        Ok(())
    }

    /// 把旧版「一行装整张卡片」的记忆摊成一条事实一行，幂等。
    ///
    /// 旧库里的 `summary` 是多行文本：几行 `[类型] 主语 谓语 客体`，末尾一行
    /// `提要：…`。整段一起被检索、一起注入，带〔待确认〕的猜测也会跟着进提示词。
    /// 拆完之后原行只留提要（kind 保持 summary），事实各自成行。
    fn normalize_legacy_memories(&self) -> Result<()> {
        let mut stmt = self.conn.prepare(
            "SELECT id, card_name, summary, source_message_id, source_chat_id, source_round
             FROM memories
             WHERE kind = 'summary'
               AND (summary LIKE '%（%' OR instr(summary, char(10)) > 0)",
        )?;
        let legacy: Vec<(i64, String, String, Option<i64>, String, i64)> = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(stmt);
        tracing::info!("[migrate] 旧记忆卡片 {} 条待摊开", legacy.len());
        if legacy.is_empty() {
            return Ok(());
        }

        for (id, card, summary, message_id, chat_id, round) in legacy {
            let (fact_lines, recaps) = split_legacy_card(&summary);
            if fact_lines.is_empty() {
                continue;
            }
            let facts: Vec<MemoryRow> = fact_lines
                .iter()
                .map(|l| MemoryRow::fact(l, !l.contains(crate::types::UNCERTAIN_TAG), ""))
                .collect();
            for fact in &facts {
                let fact_key = fact.key();
                let added = self.conn.execute(
                    "INSERT INTO memories
                        (card_name, summary, source_round, source_message_id, source_chat_id,
                         kind, confirmed, fact_key)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'fact', ?6, ?7)
                     ON CONFLICT DO NOTHING",
                    rusqlite::params![
                        card,
                        fact.summary.trim(),
                        round,
                        message_id,
                        chat_id,
                        fact.confirmed as i64,
                        fact_key
                    ],
                )?;
                if added == 0 || !fact.confirmed {
                    continue;
                }
                let new_id = self.conn.last_insert_rowid();
                let indexed: i64 = self.conn.query_row(
                    "SELECT COUNT(*) FROM memories_fts WHERE mem_id = ?1",
                    [new_id],
                    |r| r.get(0),
                )?;
                if indexed == 0 {
                    self.conn.execute(
                        "INSERT INTO memories_fts (mem_id, card_name, body) VALUES (?1, ?2, ?3)",
                        rusqlite::params![new_id, card, crate::jieba::seg(&fact.summary)],
                    )?;
                }
            }

            let recap = recaps.join(" ");
            if recap.trim().is_empty() {
                self.conn
                    .execute("DELETE FROM memories WHERE id = ?1", [id])?;
                self.conn
                    .execute("DELETE FROM memories_fts WHERE mem_id = ?1", [id])?;
                continue;
            }
            // 原行降级成纯提要：不含〔待确认〕，可检索
            let recap = recaps.join(" ");
            let recap = recap.trim();
            if recap.is_empty() {
                self.conn
                    .execute("DELETE FROM memories WHERE id = ?1", [id])?;
                self.conn
                    .execute("DELETE FROM memories_fts WHERE mem_id = ?1", [id])?;
                continue;
            }
            self.conn.execute(
                "UPDATE memories SET summary = ?2, confirmed = 1, fact_key = '' WHERE id = ?1",
                rusqlite::params![id, recap],
            )?;
            self.conn
                .execute("DELETE FROM memories_fts WHERE mem_id = ?1", [id])?;
            self.conn.execute(
                "INSERT INTO memories_fts (mem_id, card_name, body) VALUES (?1, ?2, ?3)",
                rusqlite::params![id, card, crate::jieba::seg(recap)],
            )?;
        }

        // 剩下的单行里还带标记的（旧的一行一条），同样降级不许注入
        let demoted = self.conn.execute(
            "UPDATE memories SET confirmed = 0
             WHERE confirmed = 1 AND instr(summary, ?1) > 0",
            [crate::types::UNCERTAIN_TAG],
        )?;
        tracing::info!(
            "[migrate] 旧记忆卡片已摊开，{} 条带〔待确认〕的行降级为不注入",
            demoted
        );
        Ok(())
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }
}

/// 旧版 `render_card` 写的是单行拼接：`苏菲 询问 主角（事件）〔待确认〕 苏菲 描述 昨晚（事件） 提要：…`。
/// 也有多行版本和 `[类型] 主语 谓语 客体` 的新版格式，三种都要能拆。
fn split_legacy_card(summary: &str) -> (Vec<String>, Vec<String>) {
    let mut facts = Vec::new();
    let mut recaps = Vec::new();
    for line in summary.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (head, tail) = match line.split_once("提要：") {
            Some((h, t)) => (h, Some(t.trim())),
            None => (line, None),
        };
        let head = head.trim();
        if !head.is_empty() {
            // 新版格式自带类型前缀，整行就是一条事实
            if head.starts_with('[') && head.split_once("] ").is_some() {
                facts.push(head.to_string());
            } else {
                collect_blocks(head, &mut facts, &mut recaps);
            }
        }
        if let Some(t) = tail {
            if !t.is_empty() {
                recaps.push(format!("提要：{t}"));
            }
        }
    }
    (facts, recaps)
}

/// 以 `（类型）` 收尾的事实块逐个切出来，块外剩下的文本算提要。
fn collect_blocks(text: &str, facts: &mut Vec<String>, recaps: &mut Vec<String>) {
    let mut depth = 0usize;
    let mut last_end = 0usize;
    let mut i = 0usize;
    while i < text.len() {
        let ch = text[i..].chars().next().unwrap_or(' ');
        if ch == '（' {
            depth += 1;
        } else if ch == '）' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                let mut end = i + ch.len_utf8();
                if text[end..].starts_with(crate::types::UNCERTAIN_TAG) {
                    end += crate::types::UNCERTAIN_TAG.len();
                }
                let block = text[last_end..end].trim();
                if !block.is_empty() {
                    facts.push(block.to_string());
                }
                last_end = end;
            }
        }
        i += ch.len_utf8();
    }
    let rest = text[last_end..].trim();
    if !rest.is_empty() {
        recaps.push(rest.to_string());
    }
}
