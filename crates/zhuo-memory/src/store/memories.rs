//! memories 记忆表读写：委派给 [`MemoryRepo`](crate::repositories::MemoryRepo)。

use anyhow::Result;

use super::MemoryStore;
use crate::repositories::memory_repo::MemoryRepo;
use crate::types::{MemoryHit, MemoryRow};

impl MemoryStore {
    pub fn add_memory(
        &self,
        card_name: &str,
        summary: &str,
        keywords: &str,
        source_round: i64,
    ) -> Result<i64> {
        MemoryRepo::add_memory(&self.conn, card_name, summary, keywords, source_round)
    }

    pub fn commit_memory_batch(
        &self,
        card_name: &str,
        summary: &str,
        upto_message_id: i64,
    ) -> Result<bool> {
        MemoryRepo::commit_memory_batch(&self.conn, card_name, summary, upto_message_id)
    }

    /// 会话维度提取入库：幂等键含 chat_id，跨会话消息 id 不会互相顶掉。
    /// 一次写多行（每条事实一行 + 一条提要），返回真正插入的条数。
    pub fn commit_memory_batch_in(
        &self,
        card_name: &str,
        chat_id: &str,
        rows: &[MemoryRow],
        upto_message_id: i64,
    ) -> Result<usize> {
        MemoryRepo::commit_memory_batch_in(&self.conn, card_name, chat_id, rows, upto_message_id)
    }

    pub fn search(&self, card_name: &str, query: &str, limit: usize) -> Result<Vec<MemoryHit>> {
        MemoryRepo::search(&self.conn, card_name, query, limit)
    }

    pub fn count_memories(&self, card_name: &str) -> Result<usize> {
        MemoryRepo::count_memories(&self.conn, card_name)
    }

    /// 中置信（带〔待确认〕）条数。
    pub fn count_uncertain(&self, card_name: &str) -> Result<usize> {
        MemoryRepo::count_uncertain(&self.conn, card_name)
    }

    pub fn clear_memories(&self, card_name: &str) -> Result<usize> {
        MemoryRepo::clear_memories(&self.conn, card_name)
    }

    pub fn delete_memory(&self, card_name: &str, id: i64) -> Result<usize> {
        MemoryRepo::delete_memory(&self.conn, card_name, id)
    }

    pub fn list_memories(&self, card_name: &str, limit: usize) -> Result<Vec<MemoryHit>> {
        MemoryRepo::list_memories(&self.conn, card_name, limit)
    }

    /// B6 重生成撤销：给这条消息及之后派生的记忆打 `@废`，返回被作废的原正文。
    pub fn void_memories_from(
        &self,
        card_name: &str,
        chat_id: &str,
        message_id: i64,
        reason: &str,
    ) -> Result<Vec<String>> {
        MemoryRepo::void_memories_from(&self.conn, card_name, chat_id, message_id, reason)
    }

    /// B6 恢复：去掉 `@废` 标记，确认过的记忆重新写回 FTS。
    pub fn restore_memory(&self, card_name: &str, id: i64) -> Result<bool> {
        MemoryRepo::restore_memory(&self.conn, card_name, id)
    }

    /// 按稳定事实键找一条生效记忆（带引证），给面板「看原文」用。
    pub fn find_memory_evidence(
        &self,
        card_name: &str,
        fact_key: &str,
    ) -> Result<Option<MemoryHit>> {
        MemoryRepo::find_evidence(&self.conn, card_name, fact_key)
    }
}
