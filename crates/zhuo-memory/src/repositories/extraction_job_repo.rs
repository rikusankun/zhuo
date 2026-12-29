//! 持久化记忆提取任务队列：替代内存中的提取调度，避免重启丢失任务。

use anyhow::Result;
use rusqlite::{params, Connection, Row};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractionJob {
    pub id: i64,
    pub card_name: String,
    pub chat_id: String,
    pub force: bool,
    pub status: JobStatus,
    pub priority: i64,
    pub error_message: String,
    pub created_at: String,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobStatus {
    Pending,
    Running,
    Completed,
    Failed,
}

impl JobStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            JobStatus::Pending => "pending",
            JobStatus::Running => "running",
            JobStatus::Completed => "completed",
            JobStatus::Failed => "failed",
        }
    }
}

impl From<&str> for JobStatus {
    fn from(s: &str) -> Self {
        match s {
            "pending" => JobStatus::Pending,
            "running" => JobStatus::Running,
            "completed" => JobStatus::Completed,
            "failed" => JobStatus::Failed,
            _ => JobStatus::Pending,
        }
    }
}

fn now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    // SQLite 的 datetime('now','localtime') 格式：YYYY-MM-DD HH:MM:SS
    // 这里用 UTC 时间，方便跨时区
    let dt = chrono::DateTime::<chrono::Utc>::from_timestamp(secs as i64, 0).unwrap_or_default();
    dt.format("%Y-%m-%d %H:%M:%S").to_string()
}

pub struct ExtractionJobRepo;

impl ExtractionJobRepo {
    /// 入队一个提取任务。若同 (card, chat) 已有 pending/running 任务则不重复入队（幂等）。
    pub fn enqueue(
        conn: &Connection,
        card: &str,
        chat_id: &str,
        force: bool,
        priority: i64,
    ) -> Result<Option<i64>> {
        // 先查是否已有未完成的同任务
        let existing: Option<i64> = conn
            .query_row(
                "SELECT id FROM extraction_jobs
                 WHERE card_name = ?1 AND chat_id = ?2
                   AND status IN ('pending','running')
                 ORDER BY priority DESC, created_at LIMIT 1",
                params![card, chat_id],
                |r| r.get(0),
            )
            .ok();
        if existing.is_some() {
            return Ok(None);
        }
        let force_i = if force { 1 } else { 0 };
        conn.execute(
            "INSERT INTO extraction_jobs (card_name, chat_id, force, priority, status, created_at)
             VALUES (?1, ?2, ?3, ?4, 'pending', datetime('now','localtime'))",
            params![card, chat_id, force_i, priority],
        )?;
        Ok(Some(conn.last_insert_rowid()))
    }

    /// 取下一个待执行任务（按优先级、创建时间），并标记为 running。
    pub fn claim_next(conn: &Connection) -> Result<Option<ExtractionJob>> {
        let tx = conn.unchecked_transaction()?;
        let job_id: Option<i64> = tx
            .query_row(
                "SELECT id FROM extraction_jobs
                 WHERE status = 'pending'
                 ORDER BY priority DESC, created_at LIMIT 1",
                [],
                |r| r.get(0),
            )
            .ok();
        let Some(id) = job_id else {
            return Ok(None);
        };
        let now = now_iso();
        tx.execute(
            "UPDATE extraction_jobs SET status = 'running', started_at = ?1 WHERE id = ?2",
            params![now, id],
        )?;
        let job = Self::row_to_job(&tx.query_row(
            "SELECT id, card_name, chat_id, force, status, priority, error_message,
                    created_at, started_at, completed_at
             FROM extraction_jobs WHERE id = ?1",
            [id],
            Self::map_row,
        )?)?;
        tx.commit()?;
        Ok(Some(job))
    }

    /// 标记任务完成。
    pub fn mark_completed(conn: &Connection, id: i64) -> Result<()> {
        let now = now_iso();
        conn.execute(
            "UPDATE extraction_jobs SET status = 'completed', completed_at = ?1, error_message = '' WHERE id = ?2",
            params![now, id],
        )?;
        Ok(())
    }

    /// 标记任务失败（保留错误信息，便于排查与重试）。
    pub fn mark_failed(conn: &Connection, id: i64, error: &str) -> Result<()> {
        let now = now_iso();
        conn.execute(
            "UPDATE extraction_jobs SET status = 'failed', completed_at = ?1, error_message = ?2 WHERE id = ?3",
            params![now, error, id],
        )?;
        Ok(())
    }

    /// 重置卡名下所有 failed 任务为 pending（用于手动重试）。
    pub fn reset_failed(conn: &Connection, card: &str) -> Result<usize> {
        Ok(conn.execute(
            "UPDATE extraction_jobs SET status = 'pending', error_message = '', started_at = NULL, completed_at = NULL
             WHERE card_name = ?1 AND status = 'failed'",
            [card],
        )?)
    }

    /// 获取某卡的所有任务状态（面板展示用）。
    pub fn list_by_card(conn: &Connection, card: &str, limit: usize) -> Result<Vec<ExtractionJob>> {
        let mut stmt = conn.prepare(
            "SELECT id, card_name, chat_id, force, status, priority, error_message,
                    created_at, started_at, completed_at
             FROM extraction_jobs
             WHERE card_name = ?1
             ORDER BY created_at DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![card, limit as i64], Self::map_row)?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// 获取全局 pending/running 计数（调度器心跳用）。
    pub fn pending_count(conn: &Connection) -> Result<usize> {
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM extraction_jobs WHERE status IN ('pending','running')",
            [],
            |r| Ok(r.get::<_, i64>(0)? as usize),
        )?)
    }

    /// F3 开机补账：把卡在 `running` 超过一小时的任务认领回 `pending`。
    ///
    /// 进程崩溃时任务没机会走到 completed/failed；重启后这些「没做完的账」
    /// 要能被继续认领，而不是永远挂在 running 上。
    pub fn reset_stale_running(conn: &Connection) -> Result<usize> {
        Ok(conn.execute(
            "UPDATE extraction_jobs
             SET status = 'pending', started_at = NULL,
                 error_message = '上次进程中断，开机认领'
             WHERE status = 'running' AND started_at IS NOT NULL
               AND started_at < datetime('now','localtime','-1 hour')",
            [],
        )?)
    }

    /// 清理已完成/失败超过 N 天的旧任务（防止表膨胀）。
    pub fn prune_old(conn: &Connection, days: i64) -> Result<usize> {
        Ok(conn.execute(
            "DELETE FROM extraction_jobs
             WHERE status IN ('completed','failed')
               AND completed_at < datetime('now', printf('-%d days', ?1))",
            [days],
        )?)
    }

    fn map_row(row: &Row) -> rusqlite::Result<ExtractionJob> {
        let status_str: String = row.get(4)?;
        Ok(ExtractionJob {
            id: row.get(0)?,
            card_name: row.get(1)?,
            chat_id: row.get(2)?,
            force: row.get::<_, i64>(3)? != 0,
            status: JobStatus::from(status_str.as_str()),
            priority: row.get(5)?,
            error_message: row.get(6)?,
            created_at: row.get(7)?,
            started_at: row.get(8)?,
            completed_at: row.get(9)?,
        })
    }

    fn row_to_job(job: &ExtractionJob) -> rusqlite::Result<ExtractionJob> {
        Ok(job.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemoryStore;

    #[test]
    fn enqueue_and_claim_roundtrip() {
        let store = MemoryStore::open_in_memory().unwrap();
        let conn = store.conn();

        // 入队两个任务，优先级不同
        let id1 = ExtractionJobRepo::enqueue(conn, "卡A", "chat-1", false, 1)
            .unwrap()
            .unwrap();
        let id2 = ExtractionJobRepo::enqueue(conn, "卡A", "chat-2", true, 10)
            .unwrap()
            .unwrap();

        // 先拿到高优先级的
        let job = ExtractionJobRepo::claim_next(conn).unwrap().unwrap();
        assert_eq!(job.id, id2);
        assert_eq!(job.priority, 10);
        assert_eq!(job.status, JobStatus::Running);

        // 标记完成
        ExtractionJobRepo::mark_completed(conn, job.id).unwrap();

        // 再拿低优先级的
        let job = ExtractionJobRepo::claim_next(conn).unwrap().unwrap();
        assert_eq!(job.id, id1);
        assert_eq!(job.priority, 1);
    }

    #[test]
    fn enqueue_idempotent_for_same_card_chat() {
        let store = MemoryStore::open_in_memory().unwrap();
        let conn = store.conn();

        let id1 = ExtractionJobRepo::enqueue(conn, "卡A", "chat-1", false, 1)
            .unwrap()
            .unwrap();
        let id2 = ExtractionJobRepo::enqueue(conn, "卡A", "chat-1", false, 1).unwrap();
        assert_eq!(id2, None, "同卡同会话未完成时不重复入队");

        // 完成后可再入队
        ExtractionJobRepo::mark_completed(conn, id1).unwrap();
        let id3 = ExtractionJobRepo::enqueue(conn, "卡A", "chat-1", false, 1)
            .unwrap()
            .unwrap();
        assert_ne!(id3, id1);
    }

    #[test]
    fn failed_jobs_can_be_reset() {
        let store = MemoryStore::open_in_memory().unwrap();
        let conn = store.conn();

        let _id = ExtractionJobRepo::enqueue(conn, "卡A", "chat-1", false, 1)
            .unwrap()
            .unwrap();
        let job = ExtractionJobRepo::claim_next(conn).unwrap().unwrap();
        ExtractionJobRepo::mark_failed(conn, job.id, "模型超时").unwrap();

        let reset = ExtractionJobRepo::reset_failed(conn, "卡A").unwrap();
        assert_eq!(reset, 1);

        let jobs = ExtractionJobRepo::list_by_card(conn, "卡A", 10).unwrap();
        assert_eq!(jobs[0].status, JobStatus::Pending);
        assert_eq!(jobs[0].error_message, "");
    }
}
