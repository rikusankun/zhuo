//! chats 会话表读写：委派给 [`ChatRepo`](crate::repositories::ChatRepo)。

use anyhow::Result;

use super::MemoryStore;
use crate::repositories::chat_repo::ChatRepo;
use crate::types::ChatRecord;

impl MemoryStore {
    pub fn create_chat(&self, id: &str, card: &str, title: &str) -> Result<ChatRecord> {
        ChatRepo::create_chat(&self.conn, id, card, title)
    }

    pub fn get_chat(&self, id: &str) -> Result<Option<ChatRecord>> {
        ChatRepo::get_chat(&self.conn, id)
    }

    pub fn list_chats(&self, card: Option<&str>) -> Result<Vec<ChatRecord>> {
        ChatRepo::list_chats(&self.conn, card)
    }

    pub fn rename_chat(&self, id: &str, title: &str) -> Result<usize> {
        ChatRepo::rename_chat(&self.conn, id, title)
    }

    pub fn delete_chat(&self, id: &str) -> Result<usize> {
        ChatRepo::delete_chat(&self.conn, id)
    }

    pub fn add_chat_message(
        &self,
        chat_id: &str,
        card: &str,
        role: &str,
        content: &str,
    ) -> Result<()> {
        ChatRepo::add_chat_message(&self.conn, chat_id, card, role, content)
    }
}
