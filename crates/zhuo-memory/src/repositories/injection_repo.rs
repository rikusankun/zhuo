//! 注入台账 `injection_log`：每轮喂给模型的条目流水（B2）。
//!
//! 只追加、只按会话保留最近 200 轮；不改提示词，也不参与检索。

use anyhow::Result;
use rusqlite::Connection;

use crate::types::{InjectionEntry, InjectionLogRow};

pub struct InjectionRepo;

impl InjectionRepo {
    /// 每个会话最多保留多少轮台账。
    pub const KEEP_ROUNDS: i64 = 200;

    /// 记一轮：同 (chat, round) 先删再写（重放幂等），随后裁掉超过 200 轮的老记录。
    /// 返回写入条数；`entries` 为空时不写任何东西。
    pub fn record(
        conn: &Connection,
        chat_id: &str,
        round: i64,
        entries: &[InjectionEntry],
    ) -> Result<usize> {
        let chat_id = chat_id.trim();
        if chat_id.is_empty() || round <= 0 || entries.is_empty() {
            return Ok(0);
        }
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM injection_log WHERE chat_id = ?1 AND round = ?2",
            rusqlite::params![chat_id, round],
        )?;
        let mut insert = tx.prepare(
            "INSERT INTO injection_log (chat_id, round, channel, hit_key, title, chars)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        let mut written = 0usize;
        for e in entries {
            insert.execute(rusqlite::params![
                chat_id,
                round,
                e.channel.trim(),
                e.hit_key.trim(),
                e.title.trim(),
                e.chars as i64,
            ])?;
            written += 1;
        }
        drop(insert);
        // 只留最近 200 轮：按 round 倒序取前 200 个不同的轮次，其余整轮删掉。
        tx.execute(
            "DELETE FROM injection_log
              WHERE chat_id = ?1
                AND round NOT IN (
                    SELECT round FROM injection_log
                     WHERE chat_id = ?1
                     GROUP BY round
                     ORDER BY round DESC
                     LIMIT ?2
                )",
            rusqlite::params![chat_id, Self::KEEP_ROUNDS],
        )?;
        tx.commit()?;
        Ok(written)
    }

    /// 读最近 `limit_rounds` 轮的台账（新的在前；同轮内保持写入顺序）。
    pub fn list(
        conn: &Connection,
        chat_id: &str,
        limit_rounds: usize,
    ) -> Result<Vec<InjectionLogRow>> {
        let chat_id = chat_id.trim();
        if chat_id.is_empty() {
            return Ok(Vec::new());
        }
        let limit = limit_rounds.clamp(1, Self::KEEP_ROUNDS as usize) as i64;
        let mut stmt = conn.prepare(
            "SELECT round, channel, hit_key, title, chars, created_at
               FROM injection_log
              WHERE chat_id = ?1
                AND round IN (
                    SELECT DISTINCT round FROM injection_log
                     WHERE chat_id = ?1
                     ORDER BY round DESC
                     LIMIT ?2
                )
              ORDER BY round DESC, id ASC",
        )?;
        let rows = stmt.query_map(rusqlite::params![chat_id, limit], |r| {
            Ok(InjectionLogRow {
                round: r.get(0)?,
                channel: r.get(1)?,
                hit_key: r.get(2)?,
                title: r.get(3)?,
                chars: r.get::<_, i64>(4)? as usize,
                created_at: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// 清掉某个会话的台账（删会话时一起清）。
    pub fn clear(conn: &Connection, chat_id: &str) -> Result<usize> {
        Ok(conn.execute("DELETE FROM injection_log WHERE chat_id = ?1", [chat_id])?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(channel: &str, key: &str, chars: usize) -> InjectionEntry {
        InjectionEntry {
            channel: channel.into(),
            hit_key: key.into(),
            title: key.into(),
            chars,
        }
    }

    fn open() -> crate::store::MemoryStore {
        crate::store::MemoryStore::open_in_memory().unwrap()
    }

    #[test]
    fn record_and_list_round_trip() {
        let store = open();
        let conn = store.conn();
        let entries = vec![
            entry("前情提要", "recap", 30),
            entry("检索命中", "fact-key", 12),
        ];
        assert_eq!(
            InjectionRepo::record(conn, "chat-1", 7, &entries).unwrap(),
            2
        );

        let rows = InjectionRepo::list(conn, "chat-1", 20).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.round == 7));
        assert_eq!(rows[0].channel, "前情提要");
        assert_eq!(rows[1].hit_key, "fact-key");
        assert_eq!(rows[1].chars, 12);
    }

    #[test]
    fn same_round_is_replaced_not_duplicated() {
        let store = open();
        let conn = store.conn();
        InjectionRepo::record(conn, "chat-1", 7, &[entry("前情提要", "recap", 30)]).unwrap();
        InjectionRepo::record(conn, "chat-1", 7, &[entry("检索命中", "k", 9)]).unwrap();
        let rows = InjectionRepo::list(conn, "chat-1", 20).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].channel, "检索命中");
    }

    #[test]
    fn keeps_only_latest_200_rounds() {
        let store = open();
        let conn = store.conn();
        for round in 1..=205 {
            InjectionRepo::record(conn, "chat-1", round, &[entry("检索命中", "k", 1)]).unwrap();
        }
        let rows = InjectionRepo::list(conn, "chat-1", 500).unwrap();
        let rounds: Vec<i64> = {
            let mut r: Vec<i64> = rows.iter().map(|x| x.round).collect();
            r.sort_unstable();
            r.dedup();
            r
        };
        assert_eq!(rounds.len(), 200, "只留最近 200 轮");
        assert_eq!(rounds.first(), Some(&6), "1..=5 被裁掉");
        assert_eq!(rounds.last(), Some(&205));
    }

    #[test]
    fn chats_are_isolated() {
        let store = open();
        let conn = store.conn();
        InjectionRepo::record(conn, "chat-a", 1, &[entry("前情提要", "recap", 5)]).unwrap();
        InjectionRepo::record(conn, "chat-b", 1, &[entry("检索命中", "k", 5)]).unwrap();
        assert_eq!(InjectionRepo::list(conn, "chat-a", 20).unwrap().len(), 1);
        assert_eq!(
            InjectionRepo::list(conn, "chat-a", 20).unwrap()[0].channel,
            "前情提要"
        );
    }

    #[test]
    fn empty_entries_write_nothing() {
        let store = open();
        let conn = store.conn();
        assert_eq!(InjectionRepo::record(conn, "chat-1", 1, &[]).unwrap(), 0);
        assert!(InjectionRepo::list(conn, "chat-1", 20).unwrap().is_empty());
    }
}
