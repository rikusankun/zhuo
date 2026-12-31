//! 注入台账读写：委派给 [`InjectionRepo`](crate::repositories::InjectionRepo)。

use anyhow::Result;

use super::MemoryStore;
use crate::repositories::extraction_job_repo::ExtractionJobRepo;
use crate::repositories::injection_repo::InjectionRepo;
use crate::types::{InjectionEntry, InjectionLogRow};

impl MemoryStore {
    /// F3 开机补账：把卡在 `running` 超过一小时的任务认领回 `pending`
    /// （上次进程中途退出时，任务没机会走到 completed/failed）。
    pub fn reset_stale_extraction_jobs(&self) -> Result<usize> {
        ExtractionJobRepo::reset_stale_running(&self.conn)
    }

    /// 记一轮注入台账（同轮幂等覆盖，自动保留最近 200 轮）。
    pub fn record_injection_log(
        &self,
        chat_id: &str,
        round: i64,
        entries: &[InjectionEntry],
    ) -> Result<usize> {
        InjectionRepo::record(&self.conn, chat_id, round, entries)
    }

    /// 读最近 `limit_rounds` 轮台账（新的在前）。
    pub fn list_injection_log(
        &self,
        chat_id: &str,
        limit_rounds: usize,
    ) -> Result<Vec<InjectionLogRow>> {
        InjectionRepo::list(&self.conn, chat_id, limit_rounds)
    }

    pub fn clear_injection_log(&self, chat_id: &str) -> Result<usize> {
        InjectionRepo::clear(&self.conn, chat_id)
    }
}
