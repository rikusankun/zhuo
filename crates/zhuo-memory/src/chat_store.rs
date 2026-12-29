//! 单会话库：一个 chat.db 只装一条剧情的原始消息与衍生记忆。
//!
//! 与全局库物理隔离，导出剧情 = 直接复制这个文件。

use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use std::path::Path;
use zhuo_llm::Msg;

use crate::config::CHAT_SCHEMA_SQL;

/// 会话元数据（chat.db 里只存一行）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMeta {
    pub chat_id: String,
    pub character_id: String,
    pub chat_title: String,
    pub scene: String,
    pub relationship: String,
    pub summary: String,
}

/// 1.5B 提取出的候选事实。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageRow {
    pub id: i64,
    pub role: String,
    pub content: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedFact {
    pub fact_id: i64,
    pub source_message_id: Option<i64>,
    pub category: String,
    pub content: String,
    pub status: String,
    pub created_at: String,
}

/// 清道夫四旋钮的判断依据（C9）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JanitorStats {
    /// 库里一共有多少条没被软删的消息
    pub total: usize,
    /// 最大的消息 id
    pub max_id: i64,
    /// 还没被整理过的最小 id（= 已整理与未整理的分界线；None = 全部已整理）
    pub first_unprocessed: Option<i64>,
    /// 这条会话最后活跃时间（chat_meta.updated_at，`YYYY-MM-DD HH:MM:SS` 本地时间）
    pub last_active: String,
}

pub struct ChatStore {
    pub(crate) conn: Connection,
}

impl ChatStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("create chat dir: {}", parent.display()))?;
            }
        }
        let conn =
            Connection::open(path).with_context(|| format!("open chat db: {}", path.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA busy_timeout=5000;
             PRAGMA cache_size=-32768;
             PRAGMA temp_store=memory;
             PRAGMA mmap_size=268435456;
             PRAGMA wal_autocheckpoint=1000;
             PRAGMA journal_size_limit=67108864;",
        )?;
        let me = Self { conn };
        me.init_schema()?;
        Ok(me)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA busy_timeout=5000;
             PRAGMA cache_size=-32768;
             PRAGMA temp_store=memory;
             PRAGMA wal_autocheckpoint=1000;
             PRAGMA journal_size_limit=67108864;",
        )?;
        let me = Self { conn };
        me.init_schema()?;
        Ok(me)
    }

    pub fn init_schema(&self) -> Result<()> {
        self.conn
            .execute_batch(CHAT_SCHEMA_SQL)
            .context("init chat schema (需 FTS5 支持)")?;
        Ok(())
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    // ---------- chat_meta ----------

    pub fn meta(&self) -> Result<Option<ChatMeta>> {
        let row = self.conn.query_row(
            "SELECT chat_id, character_id, chat_title, scene, relationship, summary
             FROM chat_meta WHERE id = 1",
            [],
            |r| {
                Ok(ChatMeta {
                    chat_id: r.get(0)?,
                    character_id: r.get(1)?,
                    chat_title: r.get(2)?,
                    scene: r.get(3)?,
                    relationship: r.get(4)?,
                    summary: r.get(5)?,
                })
            },
        );
        match row {
            Ok(meta) => Ok(Some(meta)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// 首次创建或修正元数据（幂等，不覆盖已有场景/关系）。
    pub fn ensure_meta(&self, chat_id: &str, card: &str, title: &str) -> Result<ChatMeta> {
        self.conn.execute(
            "INSERT INTO chat_meta (id, chat_id, character_id, chat_title)
             VALUES (1, ?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET
                 chat_id = excluded.chat_id,
                 character_id = excluded.character_id",
            params![chat_id, card, title],
        )?;
        self.meta()?.context("chat_meta missing after insert")
    }

    pub fn update_meta(&self, scene: Option<&str>, relationship: Option<&str>) -> Result<()> {
        if let Some(scene) = scene {
            self.conn.execute(
                "UPDATE chat_meta SET scene = ?1, updated_at = datetime('now','localtime') WHERE id = 1",
                [scene],
            )?;
        }
        if let Some(relationship) = relationship {
            self.conn.execute(
                "UPDATE chat_meta SET relationship = ?1, updated_at = datetime('now','localtime') WHERE id = 1",
                [relationship],
            )?;
        }
        Ok(())
    }

    pub fn set_title(&self, title: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE chat_meta SET chat_title = ?1, updated_at = datetime('now','localtime') WHERE id = 1",
            [title],
        )?;
        Ok(())
    }

    pub fn set_summary(&self, summary: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE chat_meta SET summary = ?1, updated_at = datetime('now','localtime') WHERE id = 1",
            [summary],
        )?;
        Ok(())
    }

    // ---------- messages ----------

    pub fn add_message(&self, card: &str, role: &str, content: &str) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO messages (card_name, chat_id, role, content)
             VALUES (?1, COALESCE((SELECT chat_id FROM chat_meta WHERE id = 1), ''), ?2, ?3)",
            params![card, role, content],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn history(&self, limit: usize) -> Result<Vec<Msg>> {
        let mut stmt = self.conn.prepare(
            "SELECT role, content FROM (
                 SELECT role, content, id FROM messages
                 WHERE is_deleted = 0 ORDER BY id DESC LIMIT ?1
             ) ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([limit as i64], |r| {
            Ok(Msg::new(r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn last_message_id(&self) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COALESCE(MAX(id), 0) FROM messages WHERE is_deleted = 0",
            [],
            |r| r.get(0),
        )?)
    }

    pub fn clear(&self) -> Result<usize> {
        Ok(self.conn.execute("DELETE FROM messages", [])?)
    }

    /// 软删除：剧情回溯用，不物理丢数据。
    pub fn soft_delete(&self, id: i64) -> Result<usize> {
        Ok(self
            .conn
            .execute("UPDATE messages SET is_deleted = 1 WHERE id = ?1", [id])?)
    }

    /// 带 id 与时间的历史：供前端做单条编辑/删除。
    pub fn messages_with_ids(&self, limit: usize) -> Result<Vec<MessageRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, role, content, created_at FROM (
                 SELECT id, role, content, created_at FROM messages
                 WHERE is_deleted = 0 ORDER BY id DESC LIMIT ?1
             ) ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([limit as i64], |r| {
            Ok(MessageRow {
                id: r.get(0)?,
                role: r.get(1)?,
                content: r.get(2)?,
                created_at: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// 改写单条消息正文（编辑已生成的台词）。
    pub fn update_content(&self, id: i64, content: &str) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE messages SET content = ?2 WHERE id = ?1 AND is_deleted = 0",
            params![id, content],
        )?)
    }

    /// 一轮对话落库。regenerate 时替换最后一轮回复。
    pub fn commit_turn(
        &self,
        card: &str,
        user: &str,
        assistant: &str,
        expected_last_id: i64,
        regenerate: bool,
    ) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let meta = tx
            .query_row("SELECT character_id FROM chat_meta WHERE id = 1", [], |r| {
                r.get::<_, String>(0)
            })
            .context("chat metadata missing")?;
        ensure!(meta == card, "chat belongs to a different card");
        let last: i64 = tx.query_row(
            "SELECT COALESCE(MAX(id), 0) FROM messages WHERE is_deleted = 0",
            [],
            |r| r.get(0),
        )?;
        ensure!(
            last == expected_last_id,
            "conversation changed during generation; please reload"
        );
        if regenerate {
            let mut stmt = tx.prepare(
                "SELECT role, content FROM (
                     SELECT role, content, id FROM messages
                     WHERE is_deleted = 0 ORDER BY id DESC LIMIT 2
                 ) ORDER BY id ASC",
            )?;
            let tail: Vec<Msg> = stmt
                .query_map([], |r| {
                    Ok(Msg::new(r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            ensure!(
                tail.len() == 2
                    && tail[0].role == "user"
                    && tail[0].content == user
                    && tail[1].role == "assistant",
                "only the latest completed turn can be regenerated"
            );
            // 用户消息保留，重写助手回复
            tx.execute("DELETE FROM messages WHERE id = ?1", [expected_last_id])?;
        } else {
            tx.execute(
                "INSERT INTO messages (card_name, chat_id, role, content)
                 VALUES (?1, COALESCE((SELECT chat_id FROM chat_meta WHERE id = 1), ''), 'user', ?2)",
                params![card, user],
            )?;
        }
        tx.execute(
            "INSERT INTO messages (card_name, chat_id, role, content)
             VALUES (?1, COALESCE((SELECT chat_id FROM chat_meta WHERE id = 1), ''), 'assistant', ?2)",
            params![card, assistant],
        )?;
        tx.execute(
            "UPDATE chat_meta SET updated_at = datetime('now','localtime') WHERE id = 1",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }

    // ---------- 未处理游标（1.5B 提取用） ----------

    pub fn count_unprocessed(&self) -> Result<usize> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE processed = 0 AND is_deleted = 0",
            [],
            |r| r.get::<_, i64>(0),
        )? as usize)
    }

    pub fn unprocessed(&self, limit: usize) -> Result<Vec<(i64, Msg)>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, role, content FROM messages
             WHERE processed = 0 AND is_deleted = 0
             ORDER BY id ASC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit as i64], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                Msg::new(r.get::<_, String>(1)?, r.get::<_, String>(2)?),
            ))
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn mark_processed(&self, upto_id: i64) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE messages SET processed = 1
             WHERE processed = 0 AND is_deleted = 0 AND id <= ?1",
            [upto_id],
        )?)
    }

    // ---------- 清道夫（C9） ----------

    pub fn janitor_stats(&self) -> Result<JanitorStats> {
        let (total, max_id) = self.conn.query_row(
            "SELECT COUNT(*), COALESCE(MAX(id), 0) FROM messages WHERE is_deleted = 0",
            [],
            |r| Ok((r.get::<_, i64>(0)? as usize, r.get::<_, i64>(1)?)),
        )?;
        let first_unprocessed: Option<i64> = self.conn.query_row(
            "SELECT MIN(id) FROM messages WHERE processed = 0 AND is_deleted = 0",
            [],
            |r| r.get(0),
        )?;
        let last_active: String = self
            .conn
            .query_row(
                "SELECT COALESCE(updated_at, '') FROM chat_meta WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .unwrap_or_default();
        Ok(JanitorStats {
            total,
            max_id,
            first_unprocessed,
            last_active,
        })
    }

    /// 清道夫（C9）：数一数 `cutoff` 以内有多少条「已整理」的消息可裁（不真删）。
    ///
    /// 旋钮 ③「至少清多少」用它做判断：可删的不足就不动，断缓存比脏更贵。
    pub fn prune_candidates(&self, cutoff: i64) -> Result<usize> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM messages
             WHERE processed = 1 AND is_deleted = 0 AND id <= ?1",
            [cutoff],
            |r| r.get::<_, i64>(0),
        )? as usize)
    }

    /// 清道夫旋钮 ④「不动谁」（C9）：最后活跃距今不足 `protect_secs` 秒就是「还在动」。
    ///
    /// 判断交给 SQLite 的 `datetime` 比较；时间串解析不了的会按字典序落在「未来」，
    /// 同样算活跃——宁可不清，不可误删。
    pub fn recently_active(&self, protect_secs: i64) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT COALESCE(
                 (SELECT updated_at FROM chat_meta WHERE id = 1)
                 > datetime('now','localtime', printf('-%d seconds', ?1)), 1)",
            [protect_secs],
            |r| r.get::<_, i64>(0),
        )? != 0)
    }

    /// 清道夫（C9）：删掉「已经整理过、且 id ≤ cutoff」的旧消息。
    ///
    /// 没整理过的消息永远不碰——那是还没搬进书库的原文，删了就是丢账。
    /// 书库（Markdown）不在这里动，只裁会话库。
    pub fn prune_messages(&self, cutoff: i64) -> Result<usize> {
        Ok(self.conn.execute(
            "DELETE FROM messages
             WHERE processed = 1 AND is_deleted = 0 AND id <= ?1",
            [cutoff],
        )?)
    }

    // ---------- Markdown 回灌 ----------

    /// 把 Markdown 里的消息块合并进会话库（只增不删，冲突以 Markdown 为准）。
    ///
    /// - 库里没有的 id：按原 id 插入，保留时间，标记为已处理（手写内容不触发抽取）；
    /// - 内容不一致：用 Markdown 覆盖正文；
    /// - 已被软删除的 id：跳过，不在用户不知情时"复活"。
    ///
    /// 返回 (新增, 更新, 跳过)。
    pub fn merge_markdown(&self, card: &str, rows: &[MessageRow]) -> Result<(usize, usize, usize)> {
        let chat_id: String = self
            .conn
            .query_row(
                "SELECT COALESCE(chat_id, '') FROM chat_meta WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .unwrap_or_default();
        let tx = self.conn.unchecked_transaction()?;
        let (mut inserted, mut updated, mut skipped) = (0usize, 0usize, 0usize);
        for row in rows {
            if row.content.trim().is_empty() || !matches!(row.role.as_str(), "user" | "assistant") {
                skipped += 1;
                continue;
            }
            let existing: Option<(String, i64)> = tx
                .query_row(
                    "SELECT content, is_deleted FROM messages WHERE id = ?1",
                    [row.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .ok();
            match existing {
                None => {
                    tx.execute(
                        "INSERT INTO messages (id, card_name, chat_id, role, content, processed, created_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, 1,
                                 CASE WHEN ?6 = '' THEN datetime('now','localtime') ELSE ?6 END)",
                        params![row.id, card, chat_id, row.role, row.content, row.created_at],
                    )?;
                    inserted += 1;
                }
                Some((_, 1)) => skipped += 1,
                Some((content, _)) if content != row.content => {
                    tx.execute(
                        "UPDATE messages SET content = ?2, processed = 1 WHERE id = ?1",
                        params![row.id, row.content],
                    )?;
                    updated += 1;
                }
                Some(_) => {}
            }
        }
        tx.commit()?;
        Ok((inserted, updated, skipped))
    }

    // ---------- extracted_facts ----------

    pub fn add_fact(
        &self,
        source_message_id: Option<i64>,
        category: &str,
        content: &str,
    ) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO extracted_facts (source_message_id, category, content)
             VALUES (?1, ?2, ?3)",
            params![source_message_id, category, content],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn list_facts(&self, status: Option<&str>) -> Result<Vec<ExtractedFact>> {
        let sql = if status.is_some() {
            "SELECT fact_id, source_message_id, category, content, status, created_at
             FROM extracted_facts WHERE status = ?1 ORDER BY fact_id DESC"
        } else {
            "SELECT fact_id, source_message_id, category, content, status, created_at
             FROM extracted_facts ORDER BY fact_id DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let map = |r: &rusqlite::Row<'_>| {
            Ok(ExtractedFact {
                fact_id: r.get(0)?,
                source_message_id: r.get(1)?,
                category: r.get(2)?,
                content: r.get(3)?,
                status: r.get(4)?,
                created_at: r.get(5)?,
            })
        };
        let rows = match status {
            Some(s) => stmt.query_map([s], map)?,
            None => stmt.query_map([], map)?,
        };
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn set_fact_status(&self, fact_id: i64, status: &str) -> Result<usize> {
        ensure!(
            matches!(status, "candidate" | "accepted" | "ignored"),
            "illegal fact status: {status}"
        );
        Ok(self.conn.execute(
            "UPDATE extracted_facts SET status = ?2 WHERE fact_id = ?1",
            params![fact_id, status],
        )?)
    }

    pub fn accepted_facts(&self, limit: usize) -> Result<Vec<ExtractedFact>> {
        let mut stmt = self.conn.prepare(
            "SELECT fact_id, source_message_id, category, content, status, created_at
             FROM extracted_facts WHERE status = 'accepted' ORDER BY fact_id ASC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit as i64], |r| {
            Ok(ExtractedFact {
                fact_id: r.get(0)?,
                source_message_id: r.get(1)?,
                category: r.get(2)?,
                content: r.get(3)?,
                status: r.get(4)?,
                created_at: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    // ---------- memory_summaries（分章提要） ----------
    //
    // 一章 = 一段消息区间（range_start..=range_end）对应的一段提要。
    // 以前只留「最新一段」，第三章那会儿发生过什么就查不到了；改成每整理
    // 一批留一章，各章互不顶替，读的时候按需要取最近几章。

    /// 追加一章提要。同一段区间重复整理时不写第二份（返回 `None`）。
    pub fn append_chapter(
        &self,
        range_start: i64,
        range_end: i64,
        content: &str,
    ) -> Result<Option<i64>> {
        if content.trim().is_empty() {
            return Ok(None);
        }
        let exists: bool = self
            .conn
            .query_row(
                "SELECT 1 FROM memory_summaries
                  WHERE range_start = ?1 AND range_end = ?2 LIMIT 1",
                params![range_start, range_end],
                |_| Ok(true),
            )
            .unwrap_or(false);
        if exists {
            return Ok(None);
        }
        self.conn.execute(
            "INSERT INTO memory_summaries (range_start, range_end, content)
             VALUES (?1, ?2, ?3)",
            params![range_start, range_end, content.trim()],
        )?;
        Ok(Some(self.conn.last_insert_rowid()))
    }

    /// 最近 `limit` 章，按消息区间正序返回（最早的在前面）。
    pub fn recent_chapters(&self, limit: usize) -> Result<Vec<(i64, i64, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT range_start, range_end, content FROM memory_summaries
             ORDER BY summary_id DESC LIMIT ?1",
        )?;
        let mut rows = stmt
            .query_map([limit as i64], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows.reverse();
        Ok(rows)
    }

    /// 清掉所有章（用户手写清空前情时用，等下次整理重新分章）。
    pub fn clear_chapters(&self) -> Result<usize> {
        Ok(self.conn.execute("DELETE FROM memory_summaries", [])?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seeded() -> ChatStore {
        let s = ChatStore::open_in_memory().unwrap();
        s.ensure_meta("chat-1", "card-a", "初遇").unwrap();
        s
    }

    #[test]
    fn meta_roundtrip_and_updates() {
        let s = seeded();
        let meta = s.meta().unwrap().unwrap();
        assert_eq!(meta.chat_id, "chat-1");
        assert_eq!(meta.character_id, "card-a");
        s.update_meta(Some("雨夜客栈"), Some("旧识")).unwrap();
        s.set_summary("两人在客栈重逢。").unwrap();
        let meta = s.meta().unwrap().unwrap();
        assert_eq!(meta.scene, "雨夜客栈");
        assert_eq!(meta.relationship, "旧识");
        assert_eq!(meta.summary, "两人在客栈重逢。");
    }

    #[test]
    fn turn_commit_appends_and_regenerates() {
        let s = seeded();
        s.commit_turn("card-a", "在吗", "在。", 0, false).unwrap();
        let last = s.last_message_id().unwrap();
        assert_eq!(s.history(10).unwrap().len(), 2);
        s.commit_turn("card-a", "在吗", "换个说法。", last, true)
            .unwrap();
        let h = s.history(10).unwrap();
        assert_eq!(h.len(), 2);
        assert_eq!(h[1].content, "换个说法。");
    }

    #[test]
    fn turn_commit_rejects_foreign_chat_and_stale_cursor() {
        let s = seeded();
        assert!(s.commit_turn("card-b", "q", "a", 0, false).is_err());
        s.commit_turn("card-a", "q", "a", 0, false).unwrap();
        assert!(s.commit_turn("card-a", "q2", "a2", 0, false).is_err());
        assert_eq!(s.history(10).unwrap().len(), 2);
    }

    #[test]
    fn unprocessed_cursor_and_soft_delete() {
        let s = seeded();
        s.add_message("card-a", "user", "一").unwrap();
        s.add_message("card-a", "assistant", "二").unwrap();
        assert_eq!(s.count_unprocessed().unwrap(), 2);
        let rows = s.unprocessed(10).unwrap();
        s.mark_processed(rows[1].0).unwrap();
        assert_eq!(s.count_unprocessed().unwrap(), 0);

        s.add_message("card-a", "user", "三").unwrap();
        let id = s.last_message_id().unwrap();
        s.soft_delete(id).unwrap();
        assert_eq!(s.history(10).unwrap().len(), 2);
        assert_eq!(s.count_unprocessed().unwrap(), 0);
    }

    #[test]
    fn facts_carry_status_lifecycle() {
        let s = seeded();
        let a = s
            .add_fact(Some(1), "event", "主角在客栈打碎了一只杯子")
            .unwrap();
        let b = s.add_fact(Some(2), "emotion", "主角有些不安").unwrap();
        assert_eq!(s.list_facts(None).unwrap().len(), 2);
        s.set_fact_status(a, "accepted").unwrap();
        s.set_fact_status(b, "ignored").unwrap();
        assert_eq!(s.accepted_facts(10).unwrap().len(), 1);
        assert_eq!(s.list_facts(Some("candidate")).unwrap().len(), 0);
        assert!(s.set_fact_status(a, "bogus").is_err());
    }

    #[test]
    fn chapters_accumulate_instead_of_replacing() {
        let s = seeded();
        let a = s.append_chapter(1, 20, "第一章：初遇").unwrap();
        let b = s.append_chapter(21, 40, "第二章：试炼").unwrap();
        assert!(a.is_some() && b.is_some());
        let chapters = s.recent_chapters(10).unwrap();
        assert_eq!(chapters.len(), 2, "两章都在，谁也没顶掉谁");
        assert_eq!(chapters[0].2, "第一章：初遇");
        assert_eq!(chapters[1].2, "第二章：试炼");

        // 同一段区间重复整理：不写第二份
        assert!(s
            .append_chapter(1, 20, "第一章：初遇（重跑）")
            .unwrap()
            .is_none());
        assert_eq!(s.recent_chapters(10).unwrap().len(), 2);

        // 只要最近一章时按需取
        let last = s.recent_chapters(1).unwrap();
        assert_eq!(last.len(), 1);
        assert_eq!(last[0].2, "第二章：试炼");

        // 空提要不算一章
        assert!(s.append_chapter(41, 60, "   ").unwrap().is_none());
    }
}
