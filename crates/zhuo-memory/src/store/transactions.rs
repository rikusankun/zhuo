//! 跨表事务：一轮对话落库、记忆失效、整卡清理。

use anyhow::{ensure, Context, Result};

use super::MemoryStore;
use crate::repositories::{chat_repo::ChatRepo, message_repo::MessageRepo};

impl MemoryStore {
    pub fn commit_chat_turn(
        &self,
        chat_id: &str,
        card: &str,
        user: &str,
        assistant: &str,
        expected_last_id: i64,
        regenerate: bool,
    ) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let chat = ChatRepo::get_chat(&tx, chat_id)?.context("chat was deleted")?;
        ensure!(chat.card == card, "chat belongs to a different card");
        ensure!(
            MessageRepo::last_chat_message_id(&tx, chat_id)? == expected_last_id,
            "conversation changed during generation; please reload"
        );
        if regenerate {
            let history = MessageRepo::chat_history(&tx, chat_id, 2)?;
            ensure!(
                history.len() == 2
                    && history[0].role == "user"
                    && history[0].content == user
                    && history[1].role == "assistant",
                "only the latest completed turn can be regenerated"
            );
            let checkpoint: i64 = tx.query_row(
                "SELECT COALESCE(MAX(source_message_id), 0) FROM memories
                 WHERE card_name = ?1 AND source_message_id < ?2",
                rusqlite::params![card, expected_last_id],
                |r| r.get(0),
            )?;
            tx.execute(
                "DELETE FROM memories_fts WHERE mem_id IN (
                SELECT id FROM memories WHERE card_name = ?1 AND source_message_id >= ?2)",
                rusqlite::params![card, expected_last_id],
            )?;
            tx.execute(
                "DELETE FROM memories WHERE card_name = ?1 AND source_message_id >= ?2",
                rusqlite::params![card, expected_last_id],
            )?;
            tx.execute(
                "UPDATE messages SET processed = 0 WHERE card_name = ?1 AND id > ?2",
                rusqlite::params![card, checkpoint],
            )?;
            tx.execute("DELETE FROM messages WHERE id = ?1", [expected_last_id])?;
        } else {
            tx.execute(
                "INSERT INTO messages (card_name, chat_id, role, content) VALUES (?1, ?2, 'user', ?3)",
                rusqlite::params![card, chat_id, user],
            )?;
        }
        tx.execute(
            "INSERT INTO messages (card_name, chat_id, role, content) VALUES (?1, ?2, 'assistant', ?3)",
            rusqlite::params![card, chat_id, assistant],
        )?;
        tx.execute(
            "UPDATE chats SET updated_at = datetime('now','localtime') WHERE id = ?1",
            [chat_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// 重新生成回复后，让该消息之后派生的长期记忆失效（FTS 索引同步清掉）。
    /// `chat_id` 为空表示旧版单库（消息与记忆同库）。
    pub fn invalidate_memories_from(
        &self,
        card_name: &str,
        chat_id: &str,
        message_id: i64,
    ) -> Result<usize> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM memories_fts WHERE mem_id IN (
                SELECT id FROM memories
                WHERE card_name = ?1 AND source_chat_id = ?2 AND source_message_id >= ?3)",
            rusqlite::params![card_name, chat_id, message_id],
        )?;
        let n = tx.execute(
            "DELETE FROM memories
             WHERE card_name = ?1 AND source_chat_id = ?2 AND source_message_id >= ?3",
            rusqlite::params![card_name, chat_id, message_id],
        )?;
        tx.commit()?;
        Ok(n)
    }

    /// 会话时间戳（全局索引里维护，用于会话列表排序）。
    pub fn touch_chat(&self, chat_id: &str) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE chats SET updated_at = datetime('now','localtime') WHERE id = ?1",
            [chat_id],
        )?)
    }

    pub fn delete_card_data(&self, card_name: &str, legacy_name: Option<&str>) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let legacy_name = legacy_name.unwrap_or(card_name);
        tx.execute(
            "DELETE FROM memories_fts WHERE mem_id IN (SELECT id FROM memories WHERE card_name IN (?1, ?2))",
            rusqlite::params![card_name, legacy_name],
        )?;
        tx.execute(
            "DELETE FROM lore_entries_fts WHERE lore_id IN (SELECT id FROM lore_entries WHERE card_name IN (?1, ?2))",
            rusqlite::params![card_name, legacy_name],
        )?;
        tx.execute(
            "DELETE FROM memories WHERE card_name IN (?1, ?2)",
            rusqlite::params![card_name, legacy_name],
        )?;
        tx.execute(
            "DELETE FROM lore_entries WHERE card_name IN (?1, ?2)",
            rusqlite::params![card_name, legacy_name],
        )?;
        tx.execute(
            "DELETE FROM messages WHERE card_name IN (?1, ?2)",
            rusqlite::params![card_name, legacy_name],
        )?;
        tx.execute(
            "DELETE FROM chats WHERE card_name IN (?1, ?2)",
            rusqlite::params![card_name, legacy_name],
        )?;
        tx.execute(
            "DELETE FROM character_state WHERE card_name IN (?1, ?2)",
            rusqlite::params![card_name, legacy_name],
        )?;
        tx.commit()?;
        Ok(())
    }
}
