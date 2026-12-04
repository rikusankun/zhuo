//! messages 表读写：委派给 [`MessageRepo`](crate::repositories::MessageRepo)。

use anyhow::Result;
use zhuo_llm::Msg;

use super::MemoryStore;
use crate::repositories::message_repo::MessageRepo;

impl MemoryStore {
    pub fn add_message(&self, card_name: &str, role: &str, content: &str) -> Result<()> {
        MessageRepo::add_message(&self.conn, card_name, role, content)
    }

    pub fn history(&self, card_name: &str, limit: usize) -> Result<Vec<Msg>> {
        MessageRepo::history(&self.conn, card_name, limit)
    }

    pub fn clear_messages(&self, card_name: &str) -> Result<usize> {
        MessageRepo::clear_messages(&self.conn, card_name)
    }

    pub fn chat_history(&self, chat_id: &str, limit: usize) -> Result<Vec<Msg>> {
        MessageRepo::chat_history(&self.conn, chat_id, limit)
    }

    pub fn clear_chat_messages(&self, chat_id: &str) -> Result<usize> {
        MessageRepo::clear_chat_messages(&self.conn, chat_id)
    }

    pub fn count_unprocessed(&self, card_name: &str) -> Result<usize> {
        MessageRepo::count_unprocessed(&self.conn, card_name)
    }

    pub fn unprocessed(&self, card_name: &str, limit: usize) -> Result<Vec<(i64, Msg)>> {
        MessageRepo::unprocessed(&self.conn, card_name, limit)
    }

    pub fn mark_processed(&self, card_name: &str, upto_id: i64) -> Result<usize> {
        MessageRepo::mark_processed(&self.conn, card_name, upto_id)
    }

    pub fn last_chat_message_id(&self, chat_id: &str) -> Result<i64> {
        MessageRepo::last_chat_message_id(&self.conn, chat_id)
    }
}
