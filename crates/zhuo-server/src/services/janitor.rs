//! C9 清道夫：四个旋钮裁掉会话库里已经搬进书库的旧历史。
//!
//! 边界很硬：只删 chat.db 里 `processed=1` 的旧消息；Markdown 书库一个字节都不动。
//! 已经整理过的消息在书库里有一份（`正文/卷N.md`），删库里的只是清理缓存；
//! 没整理过的消息只有库里这一份，删了就是丢账。
//!
//! 四旋钮：
//! ① 何时清   `ZHUO_JANITOR_WHEN`  总数超过它才考虑（默认 4000）
//! ② 留多少   `ZHUO_JANITOR_KEEP`  永远保留最新的这么多条（默认 2000）
//! ③ 至少清多少 `ZHUO_JANITOR_MIN_FREE` 可删不足这个数就不动（默认 200）——断缓存比脏更贵
//! ④ 不动谁   `ZHUO_JANITOR_PROTECT_SECS` 最近活跃的会话不碰（默认 600 秒）
//!            没整理过的消息永远不碰（硬边界，不算旋钮）

use crate::state::ServerState;

/// 扫一遍所有会话，按四旋钮决定裁不裁。返回（裁了几个会话，一共裁了多少条）。
///
/// 开关 `ZHUO_JANITOR` 默认关——关着时立即返回 (0, 0)，与引入前行为一致。
pub fn sweep(st: &ServerState) -> (usize, usize) {
    if !crate::config::env_truthy(crate::config::ENV_JANITOR) {
        return (0, 0);
    }
    let when = crate::config::env_usize_or(crate::config::ENV_JANITOR_WHEN, 4000);
    let keep = crate::config::env_usize_or(crate::config::ENV_JANITOR_KEEP, 2000);
    let min_free = crate::config::env_usize_or(crate::config::ENV_JANITOR_MIN_FREE, 200);
    let protect_secs = crate::config::env_usize_or(crate::config::ENV_JANITOR_PROTECT_SECS, 600);

    let chats = match st.hub.list_chats(None) {
        Ok(chats) => chats,
        Err(e) => {
            tracing::warn!("[janitor] 读会话列表失败(已跳过): {e:#}");
            return (0, 0);
        }
    };
    let mut pruned_chats = 0usize;
    let mut pruned_rows = 0usize;
    for chat in chats {
        match st.hub.with_chat(&chat.id, |c| {
            let stats = c.janitor_stats()?;
            // ① 何时清：没到门槛不动
            if stats.total <= when {
                return Ok(None);
            }
            // ④ 不动谁：最近活跃的会话不碰（可能正在聊天 / 正在被整理）
            if c.recently_active(protect_secs as i64)? {
                return Ok(None);
            }
            // ② 留多少 + 硬边界：裁到「未整理分界线」为止，且永远保留最新 keep 条
            let unprocessed_bound = stats
                .first_unprocessed
                .map(|u| u.saturating_sub(1))
                .unwrap_or(stats.max_id);
            let keep_bound = stats.max_id.saturating_sub(keep as i64);
            let cutoff = unprocessed_bound.min(keep_bound);
            if cutoff < 1 {
                return Ok(None);
            }
            // ③ 至少清多少：可裁的不足就不动——断缓存比脏更贵
            let candidates = c.prune_candidates(cutoff)?;
            if candidates < min_free {
                return Ok(None);
            }
            let deleted = c.prune_messages(cutoff)?;
            Ok(Some(deleted))
        }) {
            Ok(Some(n)) => {
                tracing::info!(
                    chat_id = %chat.id,
                    freed = n,
                    when,
                    keep,
                    min_free,
                    protect_secs,
                    "清道夫：会话库里已裁掉旧历史（书库未动）"
                );
                pruned_chats += 1;
                pruned_rows += n;
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(chat_id = %chat.id, "清道夫：单会话处理失败(已跳过): {e:#}");
            }
        }
    }
    (pruned_chats, pruned_rows)
}

#[cfg(test)]
mod tests {

    fn temp_chat(tag: &str) -> (zhuo_memory::ChatStore, std::path::PathBuf) {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_janitor_chat_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        let store = zhuo_memory::ChatStore::open(p.join("chat.db")).unwrap();
        store.ensure_meta("chat-1", "卡A", "会话").unwrap();
        (store, p)
    }

    fn push(store: &zhuo_memory::ChatStore, n: usize, role: &str) {
        let conn = store.conn();
        for _ in 0..n {
            conn.execute(
                "INSERT INTO messages (card_name, chat_id, role, content) VALUES ('卡A','chat-1',?1,'x')",
                [role],
            )
            .unwrap();
        }
    }

    #[test]
    fn prune_touches_only_processed_messages_below_cutoff() {
        let (store, p) = temp_chat("prune");
        push(&store, 100, "user");
        // 前 60 条已整理，后面 40 条还没整理
        store.mark_processed(60).unwrap();
        let stats = store.janitor_stats().unwrap();
        assert_eq!(stats.total, 100);
        assert_eq!(stats.max_id, 100);
        assert_eq!(stats.first_unprocessed, Some(61));

        // cutoff 60：可裁 60，未整理的一条不碰
        assert_eq!(store.prune_candidates(60).unwrap(), 60);
        assert_eq!(store.prune_messages(60).unwrap(), 60);
        assert_eq!(store.janitor_stats().unwrap().total, 40);
        assert_eq!(store.janitor_stats().unwrap().first_unprocessed, Some(61));

        // 再裁：cutoff 60 没有可裁的了（未整理的仍受保护）
        assert_eq!(store.prune_candidates(60).unwrap(), 0);
        assert_eq!(store.prune_messages(60).unwrap(), 0);
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn recently_active_uses_sqlite_clock_and_guards_garbage() {
        let (store, p) = temp_chat("recent");
        // ensure_meta 刚写过 updated_at = now → 600 秒内必然「还在动」
        assert!(store.recently_active(600).unwrap(), "刚刚活跃必须保护");
        // 手工把时间改成一小时前
        store
            .conn()
            .execute(
                "UPDATE chat_meta SET updated_at = datetime('now','localtime','-1 hour') WHERE id = 1",
                [],
            )
            .unwrap();
        assert!(!store.recently_active(600).unwrap(), "一小时前的可以不保护");
        // 时间串是垃圾：按活跃处理（宁可不清，不可误删）
        store
            .conn()
            .execute(
                "UPDATE chat_meta SET updated_at = '随便写的' WHERE id = 1",
                [],
            )
            .unwrap();
        assert!(store.recently_active(600).unwrap(), "解析不了的按活跃处理");
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn cutoff_respects_keep_and_unprocessed_bounds() {
        let (store, p) = temp_chat("cutoff");
        push(&store, 100, "user");
        store.mark_processed(70).unwrap();
        let stats = store.janitor_stats().unwrap();
        // keep 90 → keep_bound = 10；未整理分界 = 70 → cutoff = min(70, 10) = 10
        let keep_bound = stats.max_id - 90;
        let unprocessed_bound = stats.first_unprocessed.unwrap() - 1;
        assert_eq!(unprocessed_bound.min(keep_bound), 10);
        // keep 10 → keep_bound = 90；cutoff = min(70, 90) = 70
        let keep_bound = stats.max_id - 10;
        assert_eq!(unprocessed_bound.min(keep_bound), 70);
        let _ = std::fs::remove_dir_all(&p);
    }
}
