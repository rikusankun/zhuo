//! 旧版单库 (`zhuo.db`) → `data/global` + 每会话 `chat.db` 的无损迁移。
//!
//! 做法是「整体克隆 + 按会话切分」而不是逐表重灌：
//! 1. 先把旧库 checkpoint 后整文件复制成全局库，设置、世界书、记忆、FTS 索引原样保留；
//! 2. 再按 `chat_id` 把 messages 切进各自的会话库（保留原 message id，记忆溯源不失效）；
//! 3. 全局库里的 messages 清空，之后只说「已完成」，重复启动不会重复迁。
//!
//! 旧库文件本身保持不动，出问题可原样回退。

use anyhow::{Context, Result};
use rusqlite::Connection;
use std::path::{Path, PathBuf};

use crate::chat_store::ChatStore;
use crate::layout::Layout;
use crate::store::MemoryStore;

/// 迁移完成标记（存在即不再迁）。
const MARKER: &str = ".legacy-migrated";

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MigrateReport {
    pub chats: usize,
    pub messages: usize,
}

pub enum MigrateOutcome {
    /// 没有旧库，走全新布局
    Nothing,
    /// 之前已迁移过，或目标库已非空
    Skipped,
    Done(MigrateReport),
}

impl MigrateOutcome {
    pub fn report(&self) -> Option<String> {
        match self {
            Self::Done(r) => Some(format!(
                "旧库已迁移：{} 个会话、{} 条消息拆分为独立 chat.db",
                r.chats, r.messages
            )),
            _ => None,
        }
    }
}

pub fn migrate_if_needed(layout: &Layout, legacy_db: &Path) -> Result<MigrateOutcome> {
    if layout.root().join(MARKER).is_file() {
        return Ok(MigrateOutcome::Skipped);
    }
    if !legacy_db.is_file() {
        return Ok(MigrateOutcome::Nothing);
    }
    if layout.global_db().is_file() {
        // 全局库已存在但没标记 = 上一次迁移中途断了（进程被杀、磁盘写失败、断电）。
        // 以前这里直接写标记跳过，等于「放弃剩下的会话」：没切到的会话只有索引没有
        // chat.db，前端点进去就是空对话，用户看到的是「剧情没了」。
        //
        // 续做是安全的：split_chat 自己按 chat.db 是否存在判重，清空 messages 和写标记
        // 都是幂等的，重复跑不会二次导入。
        tracing::warn!(
            "[migrate] 发现 {} 但没有完成标记，按「上次中断」续做剩余会话",
            layout.global_db().display()
        );
        let report = finish(layout, legacy_db)?;
        return Ok(MigrateOutcome::Done(report));
    }
    Ok(MigrateOutcome::Done(run(layout, legacy_db)?))
}

fn run(layout: &Layout, legacy_db: &Path) -> Result<MigrateReport> {
    checkpoint(legacy_db)?;
    backup_legacy(layout, legacy_db)?;
    std::fs::create_dir_all(layout.global_dir())?;
    std::fs::copy(legacy_db, layout.global_db()).with_context(|| {
        format!(
            "复制旧库 {} → {}",
            legacy_db.display(),
            layout.global_db().display()
        )
    })?;
    finish(layout, legacy_db)
}

/// 切分会话 → 清空全局库里的消息 → 写完成标记。
///
/// 这几步每一步都能重跑：`split_chat` 见到已有 chat.db 就跳过，`DELETE FROM messages`
/// 和写标记都是幂等的。所以中断后直接再调一次就能从断点续上。
fn finish(layout: &Layout, legacy_db: &Path) -> Result<MigrateReport> {
    let global = MemoryStore::open(layout.global_db())?;
    let mut report = MigrateReport::default();

    let chats = read_chats(&global)?;
    for chat in &chats {
        split_chat(layout, chat, &mut report)?;
    }

    // 兜底：没有任何 chats 行、但 messages 里有卡片的旧库
    let orphans = orphan_cards(&global)?;
    for card in orphans {
        let id = format!("legacy-{card}");
        let chat = ChatRow {
            id: id.clone(),
            card: card.clone(),
            title: "迁移的对话".to_string(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        if !chats.iter().any(|c| c.id == id) {
            global.create_chat(&id, &card, &chat.title)?;
            split_chat(layout, &chat, &mut report)?;
        }
    }

    global
        .conn()
        .execute("DELETE FROM messages", [])
        .context("清空全局库中的 messages")?;
    write_marker(layout, legacy_db)?;
    Ok(report)
}

/// 迁移前把旧库再存一份：整库复制是不可逆操作里最容易「复制到一半」的一步，
/// 而旧库本身我们只读取不删，多一份拷贝的成本远低于事后捞数据。
fn backup_legacy(layout: &Layout, legacy_db: &Path) -> Result<PathBuf> {
    let dir = layout.root().join("_backup");
    std::fs::create_dir_all(&dir)?;
    let to = dir.join(format!("before-migrate-{}.db", now()));
    std::fs::copy(legacy_db, &to)
        .with_context(|| format!("迁移前备份旧库失败：{}", to.display()))?;
    tracing::info!("[migrate] 迁移前已备份旧库 → {}", to.display());
    Ok(to)
}

fn checkpoint(path: &Path) -> Result<()> {
    let conn = Connection::open(path).with_context(|| format!("打开旧库 {}", path.display()))?;
    // WAL 里的新数据不 checkpoint 就不在 .db 文件里，复制会丢最近对话。
    // 这里以前是 `let _ =`：checkpoint 失败（旧进程还占着库）也照做，等于静默丢最新几条。
    conn.execute_batch("PRAGMA busy_timeout=5000; PRAGMA wal_checkpoint(TRUNCATE);")
        .with_context(|| {
            format!(
                "旧库 checkpoint 失败（可能有进程还占着 {}），为避免丢最近对话已中止迁移",
                path.display()
            )
        })?;
    Ok(())
}

#[derive(Debug, Clone)]
struct ChatRow {
    id: String,
    card: String,
    title: String,
    created_at: String,
    updated_at: String,
}

fn read_chats(global: &MemoryStore) -> Result<Vec<ChatRow>> {
    let mut stmt = global.conn().prepare(
        "SELECT id, card_name, title, COALESCE(created_at,''), COALESCE(updated_at,'')
         FROM chats",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(ChatRow {
            id: r.get(0)?,
            card: r.get(1)?,
            title: r.get(2)?,
            created_at: r.get(3)?,
            updated_at: r.get(4)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// messages 里出现过、但 chats 索引里没有对应会话的卡片。
fn orphan_cards(global: &MemoryStore) -> Result<Vec<String>> {
    let mut stmt = global.conn().prepare(
        "SELECT DISTINCT card_name FROM messages
         WHERE chat_id = '' OR chat_id LIKE 'legacy-%'",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

fn split_chat(layout: &Layout, chat: &ChatRow, report: &mut MigrateReport) -> Result<()> {
    let db_path: PathBuf = layout.chat_db(&chat.id);
    if db_path.is_file() {
        return Ok(()); // 已切分过
    }
    let store = ChatStore::open(&db_path)?;
    store.ensure_meta(&chat.id, &chat.card, &chat.title)?;
    // 保留旧会话的创建/更新时间，会话列表排序不乱。
    // 失败不阻断迁移（时间戳错了最多排序乱），但要留痕
    if !chat.created_at.is_empty() {
        if let Err(e) = store.conn().execute(
            "UPDATE chat_meta SET created_at = ?1, updated_at = ?2 WHERE id = 1",
            rusqlite::params![
                chat.created_at,
                if chat.updated_at.is_empty() {
                    &chat.created_at
                } else {
                    &chat.updated_at
                }
            ],
        ) {
            tracing::warn!("[migrate] 会话 {} 时间戳回填失败: {e:#}", chat.id);
        }
    }

    let conn = Connection::open(layout.global_db())?;
    let mut stmt = conn.prepare(
        "SELECT id, card_name, role, content, processed, COALESCE(created_at, datetime('now','localtime'))
         FROM messages
         WHERE chat_id = ?1 OR (chat_id = '' AND 'legacy-' || card_name = ?1)
         ORDER BY id ASC",
    )?;
    let rows = stmt.query_map([&chat.id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, String>(5)?,
        ))
    })?;

    let chat_conn = store.conn();
    let tx = chat_conn.unchecked_transaction()?;
    let mut moved = 0usize;
    for row in rows {
        let (id, card, role, content, processed, created_at) = row?;
        tx.execute(
            "INSERT INTO messages (id, card_name, chat_id, role, content, processed, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![id, card, chat.id, role, content, processed, created_at],
        )?;
        moved += 1;
    }
    tx.commit()?;
    report.chats += 1;
    report.messages += moved;
    Ok(())
}

fn write_marker(layout: &Layout, legacy_db: &Path) -> Result<()> {
    let marker = layout.root().join(MARKER);
    std::fs::write(
        &marker,
        format!(
            "source={}\nmigrated_at_unix={}\n",
            legacy_db.display(),
            now()
        ),
    )?;
    Ok(())
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    fn temp_root(tag: &str) -> Layout {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_migrate_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        Layout::new(p)
    }

    fn legacy_db(layout: &Layout) -> PathBuf {
        layout.root().join("zhuo.db")
    }

    /// 造一个旧版单库：两张卡、两条会话、四条消息、一条记忆、一条设置。
    fn seed_legacy(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let store = MemoryStore::open(path).unwrap();
        store
            .set_setting("connection", r#"{"model":"qwen2.5:3b"}"#)
            .unwrap();
        store.create_chat("chat-a", "card-a", "甲线").unwrap();
        store.create_chat("chat-b", "card-b", "乙线").unwrap();
        store
            .add_chat_message("chat-a", "card-a", "user", "甲的第一句")
            .unwrap();
        store
            .add_chat_message("chat-a", "card-a", "assistant", "甲的回复")
            .unwrap();
        store
            .add_chat_message("chat-b", "card-b", "user", "乙的第一句")
            .unwrap();
        store.add_memory("card-a", "甲喜欢雨夜", "偏好", 1).unwrap();
    }

    #[test]
    fn legacy_db_is_split_without_losing_anything() {
        let layout = temp_root("split");
        layout.ensure_dirs().unwrap();
        seed_legacy(&legacy_db(&layout));

        let outcome = migrate_if_needed(&layout, &legacy_db(&layout)).unwrap();
        let report = match outcome {
            MigrateOutcome::Done(r) => r,
            _ => panic!("应当执行迁移"),
        };
        assert_eq!(report.chats, 2);
        assert_eq!(report.messages, 3);

        assert!(layout.global_db().is_file());
        assert!(layout.chat_db("chat-a").is_file());
        assert!(layout.chat_db("chat-b").is_file());

        let a = ChatStore::open(layout.chat_db("chat-a")).unwrap();
        assert_eq!(a.history(10).unwrap().len(), 2);
        assert_eq!(a.meta().unwrap().unwrap().chat_title, "甲线");

        let b = ChatStore::open(layout.chat_db("chat-b")).unwrap();
        assert_eq!(b.history(10).unwrap()[0].content, "乙的第一句");

        // 全局库保留了设置与记忆，且消息已清空
        let global = MemoryStore::open(layout.global_db()).unwrap();
        assert!(global.get_setting("connection").unwrap().is_some());
        assert_eq!(global.count_memories("card-a").unwrap(), 1);
        assert_eq!(global.list_chats(None).unwrap().len(), 2);
        let leftover: i64 = global
            .conn()
            .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))
            .unwrap();
        assert_eq!(leftover, 0);

        // 旧库文件没被动过
        assert!(legacy_db(&layout).is_file());
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn second_run_is_idempotent() {
        let layout = temp_root("idem");
        layout.ensure_dirs().unwrap();
        seed_legacy(&legacy_db(&layout));
        assert!(matches!(
            migrate_if_needed(&layout, &legacy_db(&layout)).unwrap(),
            MigrateOutcome::Done(_)
        ));
        assert!(matches!(
            migrate_if_needed(&layout, &legacy_db(&layout)).unwrap(),
            MigrateOutcome::Skipped
        ));
        let a = ChatStore::open(layout.chat_db("chat-a")).unwrap();
        assert_eq!(a.history(10).unwrap().len(), 2, "不得重复导入");
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn missing_legacy_db_is_noop() {
        let layout = temp_root("none");
        layout.ensure_dirs().unwrap();
        assert!(matches!(
            migrate_if_needed(&layout, &legacy_db(&layout)).unwrap(),
            MigrateOutcome::Nothing
        ));
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn messages_without_chat_index_are_kept_as_legacy_chat() {
        let layout = temp_root("orphan");
        layout.ensure_dirs().unwrap();
        std::fs::create_dir_all(layout.root()).unwrap();
        let store = MemoryStore::open(legacy_db(&layout)).unwrap();
        store
            .conn()
            .execute(
                "INSERT INTO messages (card_name, role, content) VALUES (?1, 'user', ?2)",
                params!["card-x", "没有会话索引的老消息"],
            )
            .unwrap();
        drop(store);

        migrate_if_needed(&layout, &legacy_db(&layout)).unwrap();
        let chat = ChatStore::open(layout.chat_db("legacy-card-x")).unwrap();
        assert_eq!(chat.history(10).unwrap()[0].content, "没有会话索引的老消息");
        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 进程在「复制完旧库、还没切分会话」时被杀：以前会写标记永久放弃，
    /// 用户点进没切到的会话就是空对话。现在必须续做。
    #[test]
    fn interrupted_migration_is_resumed_instead_of_abandoned() {
        let layout = temp_root("resume");
        layout.ensure_dirs().unwrap();
        // 造中断现场：旧库已整份复制成全局库，但一个会话都没切、也没写 marker
        seed_legacy(&legacy_db(&layout));
        std::fs::copy(legacy_db(&layout), layout.global_db()).unwrap();

        assert!(matches!(
            migrate_if_needed(&layout, &legacy_db(&layout)).unwrap(),
            MigrateOutcome::Done(_)
        ));

        let a = ChatStore::open(layout.chat_db("chat-a")).unwrap();
        assert_eq!(a.history(10).unwrap().len(), 2, "中断前没切到的会话要补上");
        let global = MemoryStore::open(layout.global_db()).unwrap();
        let leftover: i64 = global
            .conn()
            .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))
            .unwrap();
        assert_eq!(leftover, 0, "续做后全局库里的消息要清空");
        assert!(layout.root().join(".legacy-migrated").is_file());
        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 迁移前必须留一份旧库拷贝：整库复制是这一步里最容易出事的动作。
    #[test]
    fn migration_backs_up_the_legacy_db_first() {
        let layout = temp_root("backup");
        layout.ensure_dirs().unwrap();
        seed_legacy(&legacy_db(&layout));

        migrate_if_needed(&layout, &legacy_db(&layout)).unwrap();

        let backup_dir = layout.root().join("_backup");
        let backups: Vec<_> = std::fs::read_dir(&backup_dir)
            .expect("应当建出 _backup 目录")
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("before-migrate-")
            })
            .collect();
        assert_eq!(backups.len(), 1, "迁移前应当恰好留一份旧库备份");
        let size = backups[0].metadata().unwrap().len();
        assert!(size > 0, "备份文件不能是空的");
        let _ = std::fs::remove_dir_all(layout.root());
    }
}
