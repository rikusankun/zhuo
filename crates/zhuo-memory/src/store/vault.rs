//! vault_chunks 正文分块读写：委派给 [`VaultRepo`](crate::repositories::VaultRepo)。

use anyhow::Result;

use super::MemoryStore;
use crate::repositories::vault_repo::VaultRepo;
use crate::types::PromptHit;
use crate::vault::VaultChunk;

impl MemoryStore {
    /// 写入某个角色的正文分块（先清后写）。
    pub fn replace_vault_chunks(&self, card_name: &str, chunks: &[VaultChunk]) -> Result<usize> {
        VaultRepo::replace_chunks(&self.conn, card_name, chunks)
    }

    /// 只重建一本书的分块（其余书不动）。
    pub fn replace_vault_book_chunks(&self, book: &str, chunks: &[VaultChunk]) -> Result<usize> {
        VaultRepo::replace_book_chunks(&self.conn, book, chunks)
    }

    /// 索引里出现过的角色。
    pub fn vault_chunk_cards(&self) -> Result<Vec<String>> {
        VaultRepo::card_names(&self.conn)
    }

    /// 删掉一本书的分块。
    pub fn delete_vault_chunks(&self, book: &str) -> Result<usize> {
        VaultRepo::delete_book_chunks(&self.conn, book)
    }

    /// 检索通道：正文分块。
    pub fn search_vault_chunks(
        &self,
        card_name: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<PromptHit>> {
        VaultRepo::search_prompt_hits(&self.conn, card_name, query, limit)
    }

    /// 分块总数（自检用）。
    pub fn count_vault_chunks(&self) -> Result<usize> {
        VaultRepo::count(&self.conn)
    }
}
