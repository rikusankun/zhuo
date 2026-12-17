//! lore_entries 世界书读写：委派给 [`LoreRepo`](crate::repositories::LoreRepo)。

use anyhow::Result;
use zhuo_llm::Msg;

use super::MemoryStore;
use crate::repositories::lore_repo::LoreRepo;
use crate::types::{LoreEntry, PromptHit, RelationRow, ThreadRow};

impl MemoryStore {
    pub fn replace_lore_entries(&self, card_name: &str, entries: &[LoreEntry]) -> Result<()> {
        LoreRepo::replace_lore_entries(&self.conn, card_name, entries)
    }

    /// B3：从 `线索.md` 重建某本书的线索索引。
    pub fn replace_threads(&self, book: &str, threads: &[ThreadRow]) -> Result<()> {
        LoreRepo::replace_threads(&self.conn, book, threads)
    }

    pub fn list_threads(&self, book: &str) -> Result<Vec<ThreadRow>> {
        LoreRepo::list_threads(&self.conn, book)
    }

    pub fn list_open_threads(&self, book: &str) -> Result<Vec<ThreadRow>> {
        LoreRepo::list_open_threads(&self.conn, book)
    }

    /// B4：从 `关系.md` 重建某本书的关系索引。
    pub fn replace_relations(&self, book: &str, relations: &[RelationRow]) -> Result<()> {
        LoreRepo::replace_relations(&self.conn, book, relations)
    }

    pub fn list_relations(&self, book: &str) -> Result<Vec<RelationRow>> {
        LoreRepo::list_relations(&self.conn, book)
    }

    pub fn trigger_lore_entries(&self, card_name: &str, history: &[Msg]) -> Result<Vec<LoreEntry>> {
        LoreRepo::trigger_lore_entries(&self.conn, card_name, history)
    }

    pub fn search_prompt_context(&self, card_name: &str, query: &str) -> Result<Vec<PromptHit>> {
        LoreRepo::search_prompt_context(&self.conn, card_name, query)
    }

    pub fn memory_block(
        &self,
        card_name: &str,
        query: &str,
        max_chars: usize,
    ) -> Result<Option<String>> {
        LoreRepo::memory_block(&self.conn, card_name, query, max_chars)
    }
}
