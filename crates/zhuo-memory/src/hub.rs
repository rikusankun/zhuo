//! StoreHub：全局库 + 每会话库的统一入口。
//!
//! - 全局库（settings / chats 索引 / 长期记忆 / 世界书 / 角色状态）只有一个连接；
//! - 会话库按需打开并缓存，每条剧情一个 chat.db，互不干扰；
//! - 所有方法都是同步的，服务端在短临界区内调用，不跨 await 持锁。

use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::chat_store::ChatStore;
use crate::layout::Layout;
use crate::migrate;
use crate::store::MemoryStore;
use crate::types::ChatRecord;
use crate::vault::{chunk_chat_markdown, VaultChunk};

/// 同时缓存的会话库上限。
///
/// 每个 chat.db 是一条 SQLite 连接，聊天多了（几十个会话、多个角色）
/// 全部常驻会把文件句柄和内存吃满。这里定一个硬上限。
const MAX_CACHED_CHATS: usize = 32;

/// 空闲多久后回收句柄（秒）。
const CHAT_IDLE_TIMEOUT: Duration = Duration::from_secs(600);

/// 缓存里的一条会话库句柄。
struct CachedChat {
    handle: Arc<Mutex<ChatStore>>,
    /// 最后一次被取用的时刻，用于 LRU 淘汰与空闲回收。
    last_used: Instant,
}

pub struct StoreHub {
    layout: Layout,
    global: Arc<Mutex<MemoryStore>>,
    chats: Mutex<HashMap<String, CachedChat>>,
}

impl StoreHub {
    /// 打开数据根目录：建目录 → 旧库迁移（若需要）→ 打开全局库。
    pub fn open(layout: Layout, legacy_db: &Path) -> Result<Self> {
        layout.ensure_dirs()?;
        let outcome = migrate::migrate_if_needed(&layout, legacy_db)?;
        if let Some(report) = outcome.report() {
            tracing::warn!("[migrate] {report}");
        }
        let global = MemoryStore::open(layout.global_db())
            .with_context(|| format!("open global db: {}", layout.global_db().display()))?;
        let hub = Self {
            layout,
            global: Arc::new(Mutex::new(global)),
            chats: Mutex::new(HashMap::new()),
        };
        // 书目录结构升级：旧结构按标题分目录，同名会话会互相覆盖，
        // 这里把旧目录搬到「标题_会话id」的新键上。失败只记日志，不阻断启动。
        if let Err(e) = hub.migrate_book_dirs() {
            tracing::warn!("[vault] 书目录迁移失败(已跳过): {e:#}");
        }
        Ok(hub)
    }

    /// 测试/内存模式：不碰磁盘布局。
    pub fn in_memory() -> Result<Self> {
        Ok(Self {
            layout: Layout::new(std::env::temp_dir().join("zhuo-test-data")),
            global: Arc::new(Mutex::new(MemoryStore::open_in_memory()?)),
            chats: Mutex::new(HashMap::new()),
        })
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    pub fn global_store(&self) -> Arc<Mutex<MemoryStore>> {
        self.global.clone()
    }

    pub fn global(&self) -> MutexGuard<'_, MemoryStore> {
        self.global.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 取会话库句柄（不存在则按布局打开/新建对应 chat.db）。
    ///
    /// 缓存有上限：超了按 LRU 淘汰，空闲超过 10 分钟的也会回收。
    /// 只回收**没有外部持有者**的句柄 —— 别人还攥着 Arc 的连接不能从底下抽走。
    pub fn chat(&self, chat_id: &str) -> Result<Arc<Mutex<ChatStore>>> {
        let now = Instant::now();
        {
            let mut map = self.chats.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = map.get_mut(chat_id) {
                entry.last_used = now;
                return Ok(entry.handle.clone());
            }
        }
        let store = ChatStore::open(self.layout.chat_db(chat_id))?;
        let handle = Arc::new(Mutex::new(store));
        {
            let mut map = self.chats.lock().unwrap_or_else(|e| e.into_inner());
            map.insert(
                chat_id.to_string(),
                CachedChat {
                    handle: handle.clone(),
                    last_used: now,
                },
            );
        }
        self.prune_chats();
        Ok(handle)
    }

    /// 回收多余的句柄：先清空闲的，再按 LRU 砍到上限。
    ///
    /// 有外部 Arc 持有的条目一律跳过 —— 强行抽走会让正在跑的对话失去连接。
    fn prune_chats(&self) {
        let mut map = self.chats.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        map.retain(|_, entry| {
            let idle = now.duration_since(entry.last_used) < CHAT_IDLE_TIMEOUT;
            let held = Arc::strong_count(&entry.handle) > 1;
            idle || held
        });
        while map.len() > MAX_CACHED_CHATS {
            // 找最久没用、且没有外部持有者的那一条
            let victim = map
                .iter()
                .filter(|(_, entry)| Arc::strong_count(&entry.handle) == 1)
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(id, _)| id.clone());
            let Some(id) = victim else { break };
            map.remove(&id);
        }
    }

    /// 当前缓存里的会话库数量（诊断/测试用）。
    pub fn cached_chat_count(&self) -> usize {
        self.chats.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn with_chat<T>(
        &self,
        chat_id: &str,
        f: impl FnOnce(&ChatStore) -> Result<T>,
    ) -> Result<T> {
        let handle = self.chat(chat_id)?;
        let store = handle.lock().unwrap_or_else(|e| e.into_inner());
        f(&store)
    }

    pub fn close_chat(&self, chat_id: &str) {
        self.chats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(chat_id);
    }

    // ---------- 会话索引（全局库） ----------

    pub fn list_chats(&self, card: Option<&str>) -> Result<Vec<ChatRecord>> {
        self.global().list_chats(card)
    }

    pub fn get_chat(&self, chat_id: &str) -> Result<Option<ChatRecord>> {
        self.global().get_chat(chat_id)
    }

    /// 新建会话：先建会话库 chat_meta，再写全局索引（锁顺序统一为 会话 → 全局）。
    pub fn create_chat(&self, id: &str, card: &str, title: &str) -> Result<ChatRecord> {
        self.with_chat(id, |chat| chat.ensure_meta(id, card, title).map(|_| ()))
            .context("初始化会话库失败")?;
        let record = self.global().create_chat(id, card, title)?;
        Ok(record)
    }

    pub fn rename_chat(&self, id: &str, title: &str) -> Result<usize> {
        let old = self.global().get_chat(id).ok().flatten().map(|c| c.title);
        // 先改 Markdown 目录，再改库里的标题。顺序不能反：
        // 目录改名是最容易失败的一步（Obsidian 常占着文件），放前面失败就整笔放弃，
        // 用户看到的还是旧标题，库和盘上仍然一致。
        // 反过来的话，标题改了、目录没改，下一轮 sync_vault_turn 按新标题 ensure_book，
        // 会再建一本书，旧目录变孤儿 —— 同一个会话出现两本书。
        if let Some(old) = &old {
            if old != title {
                self.vault()
                    .rename_book(old, title, id)
                    .context("重命名 Markdown 书目录失败，标题未修改")?;
            }
        }
        let n = self.global().rename_chat(id, title)?;
        // 会话库里的标题是缓存：写不进去不影响使用（下次 ensure_meta 会再写），
        // 但必须留痕，否则排查「两处标题不一致」时无从下手
        if let Err(e) = self.with_chat(id, |chat| chat.set_title(title)) {
            tracing::warn!("[hub] 会话 {id} 局部标题未更新: {e:#}");
        }
        Ok(n)
    }

    /// 删除会话：全局索引 + 会话库目录一起清掉，Markdown 里的书移进回收站。
    pub fn delete_chat(&self, id: &str) -> Result<usize> {
        let title = self.global().get_chat(id).ok().flatten().map(|c| c.title);
        self.close_chat(id);
        let n = self.global().delete_chat(id)?;
        let dir = self.layout().chat_dir(id);
        if dir.is_dir() {
            std::fs::remove_dir_all(&dir)
                .with_context(|| format!("remove chat dir: {}", dir.display()))?;
        }
        if let Some(title) = title {
            if let Err(e) = self.trash_books_of(id, &title) {
                tracing::warn!("[vault] 会话已删，但 Markdown 书没移进回收站：{e:#}");
            }
        }
        Ok(n)
    }

    /// 把一条会话对应的 Markdown 书移进回收站。
    ///
    /// 新键目录（`标题_会话id`）是该删就删；迁移前的纯标题目录里可能还压着
    /// 同名会话的正文，只有确认没有别的同名会话时才敢一起收走。
    fn trash_books_of(&self, id: &str, title: &str) -> Result<()> {
        let vault = self.vault();
        let key = crate::vault::Vault::book_key(title, id);
        vault.trash_book(&key)?;
        let legacy = crate::vault::Vault::legacy_book_name(title);
        if legacy == key {
            return Ok(());
        }
        let others = self
            .global()
            .list_chats(None)?
            .iter()
            .filter(|c| c.id != id && crate::vault::Vault::legacy_book_name(&c.title) == legacy)
            .count();
        if others == 0 {
            vault.trash_book(&legacy)?;
        } else {
            tracing::warn!("[hub] 旧目录 {legacy} 里可能还有 {others} 条同名会话的正文，保留原处");
        }
        Ok(())
    }

    /// 角色被删：连同该角色所有会话库目录。
    pub fn delete_card_chats(&self, card: &str, legacy_name: &str) -> Result<usize> {
        let chats = self.global().list_chats(None)?;
        let mut removed = 0;
        for chat in chats
            .iter()
            .filter(|c| c.card == card || c.card == legacy_name)
        {
            self.close_chat(&chat.id);
            let dir = self.layout().chat_dir(&chat.id);
            if dir.is_dir() {
                // 删不掉会在磁盘上留一个索引里已经没有的目录，下次扫目录会当成脏数据
                if let Err(e) = std::fs::remove_dir_all(&dir) {
                    tracing::warn!(
                        "[hub] 会话目录删除失败，稍后需手动清理: {e:#} ({})",
                        dir.display()
                    );
                }
            }
            if let Err(e) = self.trash_books_of(&chat.id, &chat.title) {
                tracing::warn!("[hub] 会话已删，但 Markdown 书没移进回收站: {e:#}");
            }
            removed += 1;
        }
        Ok(removed)
    }

    // ---------- 对话写入 ----------

    /// 一轮对话落库：先写会话库（含 last id 校验），再更新全局索引时间与记忆失效。
    pub fn commit_chat_turn(
        &self,
        chat_id: &str,
        card: &str,
        user: &str,
        assistant: &str,
        expected_last_id: i64,
        regenerate: bool,
    ) -> Result<()> {
        self.commit_chat_turn_mode(
            chat_id,
            card,
            user,
            assistant,
            expected_last_id,
            regenerate,
            world_delta_enabled(),
        )
    }

    /// 同 [`Self::commit_chat_turn`]，但显式指定 B6 的「作废不删除」模式（测试用）。
    #[expect(
        clippy::too_many_arguments,
        reason = "commit_chat_turn 原有六个参数 + B6 开关布尔，拆结构体改动面更大"
    )]
    pub fn commit_chat_turn_mode(
        &self,
        chat_id: &str,
        card: &str,
        user: &str,
        assistant: &str,
        expected_last_id: i64,
        regenerate: bool,
        world_delta: bool,
    ) -> Result<()> {
        self.with_chat(chat_id, |chat| {
            chat.commit_turn(card, user, assistant, expected_last_id, regenerate)
        })?;

        let global = self.global();
        let mut voided_summaries: Vec<String> = Vec::new();
        if regenerate {
            if world_delta {
                // B6：重生成撤销不物理删除，旧记忆打 `@废:第N轮重写`，不再进检索/注入，可恢复
                let reason = format!("第{expected_last_id}轮重写");
                match global.void_memories_from(card, chat_id, expected_last_id, &reason) {
                    Ok(rows) => voided_summaries = rows,
                    Err(e) => tracing::warn!("[vault] {chat_id}: 记忆作废标记失败(已跳过): {e:#}"),
                }
            } else {
                // 被重写的那条回复可能已产出记忆：同步失效，避免污染后续提示词
                global.invalidate_memories_from(card, chat_id, expected_last_id)?;
            }
        }
        global.touch_chat(chat_id)?;
        drop(global);

        // 原文层同步：失败只记日志，绝不阻断对话落库
        if let Err(e) = self.sync_vault_turn(chat_id, card, regenerate) {
            tracing::warn!("[vault] {chat_id}: 同步 Markdown 失败(已跳过): {e:#}");
        }
        if regenerate && world_delta {
            let book = self
                .with_chat(chat_id, |c| c.meta())
                .ok()
                .flatten()
                .map(|m| crate::vault::Vault::book_key(&m.chat_title, chat_id));
            if let Some(book) = book.filter(|b| !b.trim().is_empty()) {
                let reason = format!("第{expected_last_id}轮重写");
                let vault = self.vault();
                if let Err(e) =
                    vault.void_entity_notes_for(&book, &reason, expected_last_id, &voided_summaries)
                {
                    tracing::warn!("[vault] {book}: 笔记作废标记失败(已跳过): {e:#}");
                }
                if let Err(e) =
                    vault.void_world_from_round(&book, expected_last_id, expected_last_id, &reason)
                {
                    tracing::warn!("[vault] {book}: 世界状态撤销失败(已跳过): {e:#}");
                }
            }
        }
        Ok(())
    }

    // ---------- Markdown 库（原文层） ----------

    /// 库根目录：设置 `vault_path` 优先，否则 <数据根>/vault。
    pub fn vault_root(&self) -> std::path::PathBuf {
        self.global()
            .get_setting("vault_path")
            .ok()
            .flatten()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| self.layout.root().join(crate::vault::VAULT_DIR))
    }

    pub fn vault(&self) -> crate::vault::Vault {
        crate::vault::Vault::new(self.vault_root())
    }

    /// 书目录结构迁移：把旧的纯标题目录搬到「标题_会话id」的新键上。
    ///
    /// 旧结构按标题分目录，同名会话会互相覆盖；新结构每条会话一本。
    /// 归属不明的目录不认领，留在原处并告警。
    pub fn migrate_book_dirs(&self) -> Result<()> {
        let chats = self.global().list_chats(None)?;
        let list: Vec<(String, String)> = chats
            .iter()
            .map(|c| (c.id.clone(), c.title.clone()))
            .collect();
        let vault = self.vault();
        let report = vault.migrate_book_dirs(&list)?;
        for (old, new) in &report.migrated {
            tracing::info!("[vault] 书目录 {old} → {new}");
        }
        Ok(())
    }

    /// 清理孤儿书：会话已经不在了，库里的目录移进回收站。
    ///
    /// 只清**能证明属于已删会话**的书。三种情况分开处理：
    /// - 目录名对得上某条会话（新键或旧标题）→ 留着；
    /// - 目录里有会话标记，但那些会话都不在索引里了 → 移进 `_回收站`；
    /// - 目录里没有任何会话标记（用户在 Obsidian 里手写的书）→ **一律不删**，
    ///   只在目录里留一份说明（`.zhuo-kept.json`），路径原样保留。
    ///
    /// 手写的书被当成孤儿清掉过一次：程序只认目录名，不认内容，用户在
    /// Obsidian 里新建的目录当场消失。现在没有归属证据就不动它。
    ///
    /// 会话索引为空时（数据库刚被删/重建）什么也不清：这时候「不在索引里」
    /// 说明不了任何事，宁可留着垃圾也不能把用户的书删了。
    pub fn prune_orphan_books(&self) -> Result<PruneReport> {
        let mut report = PruneReport::default();
        let vault = self.vault();
        let chats = self.list_chats(None)?;
        if chats.is_empty() {
            // 索引空了：分不清「书是孤儿」和「索引丢了」，全部保留并标记
            for (name, _) in vault.list_books().unwrap_or_default() {
                if let Err(e) = vault.mark_kept(&name, "no-index") {
                    tracing::warn!("[vault] 给 {name} 写保留标记失败: {e:#}");
                }
                report.kept.push(name);
            }
            return Ok(report);
        }
        let live: HashSet<String> = chats.iter().map(|c| c.id.clone()).collect();
        let mut expected: Vec<String> = Vec::new();
        for c in &chats {
            expected.push(crate::vault::Vault::book_key(&c.title, &c.id));
            // 迁移前的纯标题目录也算数：还没迁移完的书不该被当成孤儿收走
            expected.push(crate::vault::Vault::legacy_book_name(&c.title));
        }
        for (name, _) in vault.list_books().unwrap_or_default() {
            if expected.iter().any(|e| e == &name) {
                continue;
            }
            let owners = vault.book_owners(&name);
            if owners.is_empty() {
                // 无主 = 手写：不动它，只留个标记说明为什么还在
                if let Err(e) = vault.mark_kept(&name, "no-owner") {
                    tracing::warn!("[vault] 给 {name} 写保留标记失败: {e:#}");
                }
                report.kept.push(name);
                continue;
            }
            if owners.iter().all(|o| !live.contains(o)) {
                // 属于已删会话：移进回收站，随时能翻回去
                match vault.trash_book(&name) {
                    Ok(true) => report.trashed.push(name),
                    Ok(false) => {}
                    Err(e) => tracing::warn!("[vault] 旧书 {name} 没能移进 _回收站：{e:#}"),
                }
                continue;
            }
            // 会话还在，只是目录名对不上（用户自己改过目录名）：保留 + 标记
            if let Err(e) = vault.mark_kept(&name, "renamed") {
                tracing::warn!("[vault] 给 {name} 写保留标记失败: {e:#}");
            }
            report.kept.push(name);
        }
        Ok(report)
    }

    /// 角色显示名：优先记录在设置里的卡名，缺失时回落 id（保证目录名可读）。
    pub fn card_label(&self, card: &str) -> String {
        self.global()
            .get_setting(&format!("card_name:{card}"))
            .ok()
            .flatten()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| card.to_string())
    }

    /// 建会话时记下卡名，Markdown 目录才能用「苏菲」而不是哈希 id。
    pub fn remember_card_label(&self, card: &str, name: &str) -> Result<()> {
        if name.trim().is_empty() {
            return Ok(());
        }
        self.global()
            .set_setting(&format!("card_name:{card}"), name.trim())
    }

    /// 全量导出一条会话到 Markdown，返回 (文件路径, 消息条数)。
    pub fn export_chat_md(&self, chat_id: &str) -> Result<(std::path::PathBuf, usize)> {
        let (title, card, rows) = self.with_chat(chat_id, |c| {
            let meta = c.meta()?.context("chat 元数据缺失")?;
            let rows = c.messages_with_ids(i64::MAX as usize)?;
            Ok((meta.chat_title, meta.character_id, rows))
        })?;
        // 导出前先把 WAL 落回主库文件：备份脚本拷的是 .db，WAL 里没落盘的数据不在里面
        if let Err(e) = self.global().checkpoint() {
            tracing::warn!("[vault] 导出前 checkpoint 失败(继续导出): {e:#}");
        }
        let label = self.card_label(&card);
        let vault = self.vault();
        vault.ensure()?;
        let path = vault.write_chat(&label, &card, chat_id, &title, &rows)?;
        // 提要跟着书一起走，全量导出不会把它漏掉
        if let Err(e) = self.sync_vault_recap(chat_id) {
            tracing::warn!("[vault] 提要落盘失败(已跳过): {e:#}");
        }
        // 正文改了，正文分块索引跟着更新
        self.refresh_book_index_of(&path);
        Ok((path, rows.len()))
    }

    /// 一轮落库后同步：正常对话追加，重新生成时整文件重写（id 会变）。
    pub fn sync_vault_turn(&self, chat_id: &str, card: &str, regenerate: bool) -> Result<()> {
        if regenerate {
            self.export_chat_md(chat_id)?;
            return Ok(());
        }
        let (title, rows) = self.with_chat(chat_id, |c| {
            let meta = c.meta()?.context("chat 元数据缺失")?;
            Ok((meta.chat_title, c.messages_with_ids(2)?))
        })?;
        let label = self.card_label(card);
        let vault = self.vault();
        vault.ensure()?;
        let path = vault.append_rows(&label, card, chat_id, &title, &rows)?;
        // 正文追加了，正文分块索引跟着更新
        self.refresh_book_index_of(&path);
        Ok(())
    }

    /// 按正文文件所在的书重建分块索引（失败只记日志：检索是增强，不是前置条件）。
    fn refresh_book_index_of(&self, path: &Path) {
        let Some(book) = path
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .map(|s| s.to_string())
        else {
            return;
        };
        if let Err(e) = self.refresh_vault_book_index(&book) {
            tracing::warn!("[vault] 正文分块索引更新失败(已跳过): {e:#}");
        }
    }

    /// 前情提要落进 Markdown：`<书>/摘要/提要.md`（含 `## 分章` 小节，§5.1）。
    /// 失败只记日志，不影响聊天。
    pub fn sync_vault_recap(&self, chat_id: &str) -> Result<()> {
        let (title, summary, chapters) = self.with_chat(chat_id, |c| {
            let meta = c.meta()?.context("chat 元数据缺失")?;
            let chapters = c.recent_chapters(i64::MAX as usize)?;
            Ok((meta.chat_title, meta.summary, chapters))
        })?;
        if summary.trim().is_empty() && chapters.is_empty() {
            return Ok(());
        }
        let (upto, updated) = self.with_chat(chat_id, |c| {
            let rows = c.messages_with_ids(1)?;
            let last = rows.last();
            Ok((
                last.map(|r| r.id).unwrap_or(0),
                last.map(|r| r.created_at.clone()).unwrap_or_default(),
            ))
        })?;
        self.vault()
            .write_summary_with_chapters(&title, chat_id, upto, &updated, &summary, &chapters)?;
        Ok(())
    }

    /// 全库导出：返回 (会话数, 消息数)。
    pub fn export_all_md(&self) -> Result<(usize, usize)> {
        let records = self.list_chats(None)?;
        let mut chats = 0;
        let mut messages = 0;
        for record in &records {
            if let Ok((_, n)) = self.export_chat_md(&record.id) {
                chats += 1;
                messages += n;
            }
        }
        Ok((chats, messages))
    }

    /// 反向同步：把 `vault/` 里改过、加过的正文合并回索引。
    ///
    /// 只做「补齐」和「覆盖」，不删库里的消息——在 Obsidian 里手滑删掉一段，
    /// 不该把剧情从聊天里抹掉。认不回来的书（找不到对应会话）列出来，不猜。
    ///
    /// 设定与实体笔记本来就是每轮直接读文件（文件即数据库），这里只结算
    /// 笔记账本：盘上没了的实体笔记记墓碑，下次提取不再重建。
    pub fn import_from_vault(&self) -> Result<ImportReport> {
        self.import_from_vault_impl(false)
    }

    /// H5 增量扫描：只重扫指纹（mtime 毫秒 + 字节数）变过的正文文件。
    /// 手动触发的 `/api/vault/import` 仍走全量 `import_from_vault`，这条只给开机回灌用。
    pub fn import_from_vault_incremental(&self) -> Result<ImportReport> {
        self.import_from_vault_impl(true)
    }

    fn import_from_vault_impl(&self, incremental: bool) -> Result<ImportReport> {
        let vault = self.vault();
        let files = vault.read_body_files()?;
        let records = self.list_chats(None)?;
        let mut report = ImportReport {
            incremental,
            ..Default::default()
        };
        // H5：上一次回灌的文件指纹。键=文件路径，值="mtime毫秒:字节数"。
        let mut fps: HashMap<String, String> = if incremental {
            self.global()
                .get_setting("import_fp")?
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default()
        } else {
            HashMap::new()
        };
        // 盘上还活着的路径：保存指纹时只留这些，删掉的文件顺手清指纹
        let alive: HashSet<String> = files
            .iter()
            .map(|f| f.path.to_string_lossy().to_string())
            .collect();
        let mut touched_books: Vec<String> = Vec::new();
        for file in files {
            let path_str = file.path.to_string_lossy().to_string();
            let sig = format!("{}:{}", file.mtime_ms, file.size);
            if incremental
                && file.mtime_ms != 0
                && fps.get(&path_str).map(String::as_str) == Some(sig.as_str())
            {
                report.stale_skipped += 1;
                continue;
            }
            // 两级兜底：先按 frontmatter 里的会话 id 认（最准），
            // 认不到再按新目录键认，最后才按旧目录名（纯标题）认。
            let target = records
                .iter()
                .find(|c| !file.chat_id.is_empty() && c.id == file.chat_id)
                .or_else(|| {
                    records
                        .iter()
                        .find(|c| crate::vault::Vault::book_key(&c.title, &c.id) == file.book)
                })
                .or_else(|| {
                    // 旧目录（纯标题）：只有唯一一条同名会话时才认，
                    // 否则宁可报「认不出来」，也不把剧情塞进别人的会话。
                    let mut same = records
                        .iter()
                        .filter(|c| crate::vault::Vault::legacy_book_name(&c.title) == file.book);
                    let first = same.next()?;
                    if same.next().is_some() {
                        None
                    } else {
                        Some(first)
                    }
                });
            let Some(chat) = target else {
                report.unmatched.push(if file.book.is_empty() {
                    file.path.to_string_lossy().to_string()
                } else {
                    file.book.clone()
                });
                continue;
            };
            let card = chat.card.clone();
            let result = self.with_chat(&chat.id, |c| c.merge_markdown(&card, &file.rows));
            match result {
                Ok((inserted, updated, skipped)) => {
                    report.files += 1;
                    report.inserted += inserted;
                    report.updated += updated;
                    report.skipped += skipped;
                    // 成功回灌就把指纹记下：全量回灌顺手更新基线，增量下次好比对
                    fps.insert(path_str, sig);
                    if inserted > 0 || updated > 0 {
                        self.global().touch_chat(&chat.id)?;
                    }
                }
                Err(e) => report.failed.push(format!("{}: {e:#}", file.book)),
            }
            let book = crate::vault::Vault::book_key(&chat.title, &chat.id);
            if !book.is_empty() && !touched_books.contains(&book) {
                touched_books.push(book);
            }
        }
        // 每次回灌都把指纹基线刷新一遍：全量回灌顺手记账，
        // 增量回灌只认「这次盘上还活着」的文件（删掉的指纹顺手清掉）。
        fps.retain(|k, _| alive.contains(k));
        self.global()
            .set_setting("import_fp", &serde_json::to_string(&fps)?)?;
        // 正文读不出内容（比如库里只有实体笔记）的书，也要结算笔记账本
        for (book, _) in vault.list_books().unwrap_or_default() {
            if !touched_books.contains(&book) {
                touched_books.push(book);
            }
        }
        // §5.1 分章提要文件化：chat.db 里的章空了、文件里有（删库重建过）时认回来。
        for chat in &records {
            let book = crate::vault::Vault::book_key(&chat.title, &chat.id);
            let chapters = vault.read_chapters(&book);
            if chapters.is_empty() {
                continue;
            }
            match self.with_chat(&chat.id, |c| {
                if !c.recent_chapters(1)?.is_empty() {
                    return Ok(0usize);
                }
                let mut n = 0usize;
                for (a, b, text) in &chapters {
                    if c.append_chapter(*a, *b, text)?.is_some() {
                        n += 1;
                    }
                }
                Ok(n)
            }) {
                Ok(0) => {}
                Ok(n) => {
                    report.chapters_restored += n;
                    tracing::info!(book, chapters = n, "分章提要已从文件认回库里");
                }
                Err(e) => report.failed.push(format!("{book}: 分章提要 {e:#}")),
            }
        }
        for book in touched_books {
            match vault.sync_note_state(&book) {
                Ok(note) => {
                    report
                        .deleted
                        .extend(note.deleted.into_iter().map(|k| format!("{book}/{k}")));
                    report
                        .restored
                        .extend(note.restored.into_iter().map(|k| format!("{book}/{k}")));
                }
                Err(e) => report.failed.push(format!("{book}: 笔记账本 {e:#}")),
            }
        }
        Ok(report)
    }

    // ---------- 从 Markdown 重建（库被删掉时的恢复路径） ----------

    /// 从 Markdown 重建会话索引：库里没有的会话按 frontmatter 补回来。
    ///
    /// 长期记忆和会话索引都只存在 `zhuo-global.db` 里，库没了就一起没了。
    /// Markdown 是唯一真相，所以恢复路径只能是「按盘上的文件把索引重搭一遍」。
    /// frontmatter 里的 `chat` / `title` / `card_id` 就是为此准备的。
    ///
    /// 已经存在的会话不碰：重建是补缺，不是覆盖用户在库里改过的东西。
    pub fn rebuild_chat_index_from_vault(&self) -> Result<IndexRebuildReport> {
        let vault = self.vault();
        let files = vault.read_body_files()?;
        let mut report = IndexRebuildReport::default();
        for file in files {
            let chat_id = file.chat_id.trim().to_string();
            if chat_id.is_empty() {
                continue;
            }
            if self.global().get_chat(&chat_id)?.is_some() {
                continue;
            }
            // 卡 id 优先；老书只有显示名，先按显示名记下，交给上层翻译成 id
            let card = if file.card_id.trim().is_empty() {
                file.card.trim().to_string()
            } else {
                file.card_id.trim().to_string()
            };
            if card.is_empty() {
                report.skipped.push(chat_id);
                continue;
            }
            let title = if file.title.trim().is_empty() {
                file.book.clone()
            } else {
                file.title.trim().to_string()
            };
            // 会话库也要补：没有 chat.db 的话正文回灌无处可落
            self.with_chat(&chat_id, |c| c.ensure_meta(&chat_id, &card, &title))?;
            self.global().create_chat(&chat_id, &card, &title)?;
            report.created += 1;
            report.chats.push(chat_id);
        }
        Ok(report)
    }

    /// 从 Markdown 重建长期记忆表。
    ///
    /// 记忆的事实本体在实体笔记里（`## 记忆` / `## 待确认` 两区），
    /// 提要在 `摘要/提要.md`。这两处合起来就是记忆表的全部内容。
    ///
    /// 写入用 `source_message_id = 0`：唯一索引 (卡, 会话, 消息, 事实) 仍然成立，
    /// 所以重建跑第二遍不会写出重复行。
    pub fn rebuild_memories_from_vault(&self) -> Result<MemoryRebuildReport> {
        let vault = self.vault();
        let files = vault.read_body_files()?;
        let chats = self.list_chats(None)?;
        let chat_card: HashMap<String, String> = chats
            .iter()
            .map(|c| (c.id.clone(), c.card.clone()))
            .collect();
        // 书 → (会话 id, 卡 id)
        let mut book_owner: HashMap<String, (String, String)> = HashMap::new();
        for file in &files {
            let card = if file.card_id.trim().is_empty() {
                chat_card.get(&file.chat_id).cloned().unwrap_or_default()
            } else {
                file.card_id.trim().to_string()
            };
            book_owner
                .entry(file.book.clone())
                .or_insert((file.chat_id.trim().to_string(), card));
        }
        let mut report = MemoryRebuildReport::default();
        for (book, _) in vault.list_books().unwrap_or_default() {
            report.books += 1;
            let (mut chat_id, mut card) = book_owner
                .get(&book)
                .cloned()
                .unwrap_or_else(|| (String::new(), String::new()));
            if chat_id.is_empty() {
                // 没有正文文件时，书键尾部的会话 id 还能认出来
                chat_id = chat_id_of_book(&book);
            }
            if card.is_empty() && !chat_id.is_empty() {
                card = chat_card.get(&chat_id).cloned().unwrap_or_default();
            }
            if card.is_empty() {
                report.unmatched.push(book);
                continue;
            }
            let mut rows: Vec<crate::types::MemoryRow> = Vec::new();
            for note in vault.list_entity_notes(&book) {
                for line in note.memory {
                    if !crate::vault::is_fact_line(&line) {
                        continue;
                    }
                    let mut row =
                        crate::types::MemoryRow::from_line(&line, true, note.name.clone());
                    // B5：`[瞒]` 是角色自己藏着的事——从笔记重建时也不能算「已确认」，
                    // 否则它会进 FTS，转头从检索通道漏进提示词。
                    // B6：带 `@废` 的行已被重生成撤销，同样不置确认，交给面板「已作废」区。
                    if crate::vault::perspective_of(&line) == Some("瞒")
                        || crate::freshness::is_voided(&line)
                    {
                        row.confirmed = false;
                    }
                    rows.push(row);
                }
                for line in note.pending {
                    if !crate::vault::is_fact_line(&line) {
                        continue;
                    }
                    // 待确认标记继续留在正文里：面板按它分组、`count_uncertain`
                    // 按它计数，去掉了这两处就都瞎了。
                    let mut row =
                        crate::types::MemoryRow::from_line(&line, false, note.name.clone());
                    row.summary = format!("{} {}", row.summary, crate::types::UNCERTAIN_TAG);
                    rows.push(row);
                }
            }
            if let Some(recap) = vault.read_summary(&book) {
                rows.push(crate::types::MemoryRow::batch_summary(format!(
                    "提要：{recap}"
                )));
            }
            if rows.is_empty() {
                continue;
            }
            match self
                .global()
                .commit_memory_batch_in(&card, &chat_id, &rows, 0)
            {
                Ok(n) => report.inserted += n,
                Err(e) => report.failed.push(format!("{book}: {e:#}")),
            }
        }
        Ok(report)
    }

    /// 从 Markdown 线索账本（`事件/线索.md`）重建 `threads` 索引表（B3）。
    ///
    /// 和记忆索引一样：Markdown 是唯一真相，索引坏了可以整套重灌；返回写入的线索行数。
    pub fn rebuild_threads_from_vault(&self) -> Result<usize> {
        let vault = self.vault();
        let books = vault.list_books().unwrap_or_default();
        let mut total = 0usize;
        for (book, _) in books {
            let rows = vault.read_threads(&book);
            total += rows.len();
            self.global().replace_threads(&book, &rows)?;
        }
        Ok(total)
    }

    /// 从 Markdown 关系账本（`事件/关系.md`）重建 `relation_state` 索引表（B4）。
    pub fn rebuild_relations_from_vault(&self) -> Result<usize> {
        let vault = self.vault();
        let books = vault.list_books().unwrap_or_default();
        let mut total = 0usize;
        for (book, _) in books {
            let rows = vault.read_relations(&book);
            total += rows.len();
            self.global().replace_relations(&book, &rows)?;
        }
        Ok(total)
    }

    /// 全量重建：会话索引 → 正文回灌 → 长期记忆 → 线索索引 → 关系索引 → 正文分块索引。
    ///
    /// 顺序有讲究：先把索引搭起来，回灌才有会话可认；正文回灌完，
    /// 记忆才有「消息 id」可挂。少一步都会留下半截状态。
    pub fn rebuild_from_vault(&self) -> Result<RebuildReport> {
        let index = self.rebuild_chat_index_from_vault()?;
        let import = self.import_from_vault()?;
        let memories = self.rebuild_memories_from_vault()?;
        let _threads = self.rebuild_threads_from_vault()?;
        let _relations = self.rebuild_relations_from_vault()?;
        let chunks = self.rebuild_vault_index()?;
        Ok(RebuildReport {
            index,
            import,
            memories,
            chunks,
        })
    }

    // ---------- OKM 新鲜度体检 ----------

    /// 扫一遍实体笔记，挑出「一写就过期的裸状态断言」。
    ///
    /// 规范只认三种事实：永恒 / 带时间戳 / 指针。`苏菲 位于 冬堡` 不带日期
    /// 就是违规——今天为真、明天是谎话，可它读起来仍像真话。
    ///
    /// 只体检不改写：自动补日期会把「哪天的状态」编出来，那是伪造证据。
    /// 交给用户在 Obsidian 里补，或者下一轮抽取时被新的状态自然顶掉。
    pub fn okm_lint(&self) -> Result<OkmLintReport> {
        let vault = self.vault();
        let mut report = OkmLintReport::default();
        for (book, _) in vault.list_books().unwrap_or_default() {
            for note in vault.list_entity_notes(&book) {
                for line in note.memory.iter().chain(note.pending.iter()) {
                    if !crate::vault::is_fact_line(line) {
                        continue;
                    }
                    report.checked += 1;
                    let body = crate::vault::fact_summary(line);
                    if crate::freshness::is_violation(&body) {
                        report
                            .violations
                            .push(format!("{book}/{}/{}: {body}", note.category, note.name));
                    }
                }
            }
        }
        Ok(report)
    }

    // ---------- 正文分块索引（检索层的第三个通道） ----------

    /// 正文分块索引重建：把 vault 里的正文（`type: chat`）切块写进全局库。
    ///
    /// 索引是缓存，Markdown 是唯一真相：全局库被删了，用这个接口重建。
    ///
    /// 只索引正文。设定已经在 `lore_entries` 表里，实体事实已经是长期记忆，
    /// 再索引一遍就是同一个东西在两个通道里各算一次分，RRF 会把这个偏差
    /// 当成「更相关」。
    pub fn rebuild_vault_index(&self) -> Result<VaultIndexReport> {
        let vault = self.vault();
        let files = vault.read_body_files()?;
        let mut report = VaultIndexReport::default();
        let mut by_card: std::collections::BTreeMap<String, Vec<VaultChunk>> = Default::default();
        for file in &files {
            report.files += 1;
            let Some(card) = self.card_of_body(file)? else {
                report
                    .unmatched
                    .push(file.path.to_string_lossy().to_string());
                continue;
            };
            let rel = relative_path(vault.root(), &file.path);
            let text = std::fs::read_to_string(&file.path)
                .with_context(|| format!("read vault body: {}", file.path.display()))?;
            let chunks = chunk_chat_markdown(&text, &card, &file.book, &rel);
            report.chunks += chunks.len();
            by_card.entry(card).or_default().extend(chunks);
        }
        for (card, chunks) in &by_card {
            self.global().replace_vault_chunks(card, chunks)?;
            report.cards += 1;
        }
        // 已经没有正文来源的角色，旧分块要清掉：留着就是召不回源的幽灵条目
        for card in self.stale_chunk_cards(&by_card)? {
            self.global().replace_vault_chunks(&card, &[])?;
        }
        Ok(report)
    }

    /// 重建一本书的正文分块（每轮追加正文后调用）。
    ///
    /// 整库重建太重：一轮对话只多了一段正文，重建这一本就够了。
    pub fn refresh_vault_book_index(&self, book: &str) -> Result<usize> {
        let vault = self.vault();
        let files = vault.read_body_files()?;
        let mut chunks: Vec<VaultChunk> = Vec::new();
        for file in files.iter().filter(|f| f.book == book) {
            let Some(card) = self.card_of_body(file)? else {
                continue;
            };
            let rel = relative_path(vault.root(), &file.path);
            let text = std::fs::read_to_string(&file.path)
                .with_context(|| format!("read vault body: {}", file.path.display()))?;
            chunks.extend(chunk_chat_markdown(&text, &card, &file.book, &rel));
        }
        self.global().replace_vault_book_chunks(book, &chunks)?;
        Ok(chunks.len())
    }

    /// 一条正文归属哪个角色：frontmatter 的卡 id → 会话 id → 会话标题。
    ///
    /// 三条都认不出来就不猜：宁可这一段不参与检索，也不要算到别人头上。
    fn card_of_body(&self, file: &crate::vault::BodyFile) -> Result<Option<String>> {
        let card_id = file.card_id.trim();
        if !card_id.is_empty() {
            return Ok(Some(card_id.to_string()));
        }
        if !file.chat_id.trim().is_empty() {
            if let Some(chat) = self.global().get_chat(file.chat_id.trim())? {
                return Ok(Some(chat.card));
            }
        }
        let records = self.list_chats(None)?;
        let matched = records
            .iter()
            .find(|c| c.title == file.title)
            .or_else(|| records.iter().find(|c| c.title == file.book));
        Ok(matched.map(|c| c.card.clone()))
    }

    /// 索引里还留着、但已经没有正文来源的角色。
    fn stale_chunk_cards(
        &self,
        by_card: &std::collections::BTreeMap<String, Vec<VaultChunk>>,
    ) -> Result<Vec<String>> {
        let mut stale = Vec::new();
        for card in self.global().vault_chunk_cards()? {
            if !by_card.contains_key(&card) {
                stale.push(card);
            }
        }
        Ok(stale)
    }

    // ---------- 提取游标（跨会话聚合到角色） ----------

    /// 该角色名下所有会话中未处理的消息条数。
    pub fn card_unprocessed_count(&self, card: &str) -> Result<usize> {
        let mut total = 0;
        for chat in self.card_chats(card)? {
            total += self.with_chat(&chat.id, |c| c.count_unprocessed())?;
        }
        Ok(total)
    }

    /// 按时间顺序取未处理消息，附带来源会话 id。
    ///
    /// 注意：提取是**按书（会话）**跑的，不跨会话混装——每本书的实体笔记、全书主角
    /// 都不同，混在一起写会把两本书的事实串味。需要跨会话的只有「还剩多少条没处理」
    /// 这个计数，见 `card_unprocessed_count`。
    pub fn mark_processed(&self, chat_id: &str, upto_id: i64) -> Result<usize> {
        self.with_chat(chat_id, |c| c.mark_processed(upto_id))
    }

    /// 清空某条会话的原始对话（保留会话库文件与衍生记忆）。
    pub fn clear_chat_messages(&self, chat_id: &str) -> Result<usize> {
        self.with_chat(chat_id, |c| c.clear())
    }

    /// 清空某角色名下所有会话的原始对话。
    pub fn clear_card_messages(&self, card: &str) -> Result<usize> {
        let mut total = 0;
        for chat in self.card_chats(card)? {
            total += self.with_chat(&chat.id, |c| c.clear())?;
        }
        Ok(total)
    }

    fn card_chats(&self, card: &str) -> Result<Vec<ChatRecord>> {
        self.list_chats(Some(card))
    }

    /// 会把原文直接落到会话库（供首条消息等场景）。
    pub fn add_chat_message(
        &self,
        chat_id: &str,
        card: &str,
        role: &str,
        content: &str,
    ) -> Result<()> {
        self.with_chat(chat_id, |chat| {
            if let Some(meta) = chat.meta()? {
                anyhow::ensure!(
                    meta.character_id == card,
                    "chat belongs to a different card"
                );
            }
            chat.add_message(card, role, content).map(|_| ())
        })?;
        self.global().touch_chat(chat_id)?;
        // 开场白同样落进 Markdown 库
        if let Err(e) = self.sync_vault_turn(chat_id, card, false) {
            tracing::warn!("[vault] {chat_id}: 同步开场白失败(已跳过): {e:#}");
        }
        Ok(())
    }

    /// 带 id 的消息列表（前端编辑/删除用）。
    pub fn chat_messages(
        &self,
        chat_id: &str,
        limit: usize,
    ) -> Result<Vec<crate::chat_store::MessageRow>> {
        self.with_chat(chat_id, |chat| chat.messages_with_ids(limit))
    }

    pub fn update_chat_message(&self, chat_id: &str, id: i64, content: &str) -> Result<usize> {
        let n = self.with_chat(chat_id, |chat| chat.update_content(id, content))?;
        self.global().touch_chat(chat_id)?;
        Ok(n)
    }

    pub fn delete_chat_message(&self, chat_id: &str, id: i64) -> Result<usize> {
        let n = self.with_chat(chat_id, |chat| chat.soft_delete(id))?;
        self.global().touch_chat(chat_id)?;
        Ok(n)
    }
}

/// 清理孤儿书的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruneReport {
    /// 移进 `_回收站` 的书（能证明属于已删会话）
    pub trashed: Vec<String>,
    /// 留在原处的书（无主的手写书 / 目录名和会话对不上）
    pub kept: Vec<String>,
}

impl PruneReport {
    /// 这次有没有动过盘上的书。
    pub fn changed(&self) -> bool {
        !self.trashed.is_empty() || !self.kept.is_empty()
    }
}

/// 从 Markdown 重建会话索引的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexRebuildReport {
    /// 补回索引的会话数
    pub created: usize,
    /// 补回的会话 id
    pub chats: Vec<String>,
    /// 认不出卡归属、没补的会话
    pub skipped: Vec<String>,
}

/// 从 Markdown 重建长期记忆的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryRebuildReport {
    /// 写回记忆表的事实条数
    pub inserted: usize,
    /// 扫过的书数
    pub books: usize,
    /// 认不出归属的书（既没有卡 id，也没有对应会话）
    pub unmatched: Vec<String>,
    /// 写失败的书
    pub failed: Vec<String>,
}

/// OKM 新鲜度体检的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OkmLintReport {
    /// 扫过的事实行数
    pub checked: usize,
    /// 违规行：`书/类目/笔记: 正文`
    pub violations: Vec<String>,
}

/// 全量重建的结果。
#[derive(Debug, Clone, Default)]
pub struct RebuildReport {
    pub index: IndexRebuildReport,
    pub import: ImportReport,
    pub memories: MemoryRebuildReport,
    pub chunks: VaultIndexReport,
}

/// 正文分块索引重建的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VaultIndexReport {
    /// 扫过的正文文件数
    pub files: usize,
    /// 写进索引的分块数
    pub chunks: usize,
    /// 写进索引的角色数
    pub cards: usize,
    /// 认不出归属的正文（既没有会话 id，也认不到卡）
    pub unmatched: Vec<String>,
}

/// 书键尾部的会话 id：`标题_会话id` → `会话id`。
///
/// 认不出就返回空串：宁可少认一条，也不要把别的会话的消息算到自己头上。
fn chat_id_of_book(book: &str) -> String {
    match book.rsplit_once('_') {
        Some((_, tail)) => tail.to_string(),
        None => String::new(),
    }
}

/// 相对 vault 根的路径，统一用 `/` 分隔：跨平台比对同一份分块标识时才不会打架。
fn relative_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join("/")
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// 成功回灌的文件数
    pub files: usize,
    pub inserted: usize,
    pub updated: usize,
    /// 跳过的块：手写的空块、非法角色、库里已软删除的 id
    pub skipped: usize,
    /// 找不到对应会话的书名（不猜，交给用户判断）
    pub unmatched: Vec<String>,
    pub failed: Vec<String>,
    /// 这次判定为用户删掉的实体笔记（`书/类目/标题`），程序不再复活
    pub deleted: Vec<String>,
    /// 墓碑被撤销的实体笔记（用户把文件放回来了）
    pub restored: Vec<String>,
    /// §5.1 分章提要文件化：库里的章空了、从 `摘要/提要.md` 认回来的章数
    pub chapters_restored: usize,
    /// H5 增量扫描：指纹没变、直接跳过的文件数（全量扫描时恒为 0）
    pub stale_skipped: usize,
    /// H5 增量扫描：这次走的是不是增量模式
    pub incremental: bool,
}

impl ImportReport {
    pub fn changed(&self) -> bool {
        self.inserted > 0 || self.updated > 0 || self.chapters_restored > 0
    }
}

/// B6 开关：世界状态流水 + 重生成撤销（默认关）。
fn world_delta_enabled() -> bool {
    matches!(
        std::env::var("ZHUO_WORLD_DELTA")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "on" | "yes"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_layout(tag: &str) -> Layout {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_hub_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        Layout::new(p)
    }

    /// 在库里放一本书：正文 frontmatter 声明它属于哪个会话。
    fn write_book(hub: &StoreHub, book: &str, chat: &str, title: &str) -> std::path::PathBuf {
        let vault = hub.vault();
        let dir = vault.book_dir(book);
        std::fs::create_dir_all(dir.join("正文")).unwrap();
        let path = dir.join("正文").join("卷1.md");
        let text = format!(
            "---\ntype: chat\nbook: \"{book}\"\nchat: \"{chat}\"\ntitle: \"{title}\"\ncard: \"卡\"\n---\n\n# {title}\n"
        );
        std::fs::write(&path, text).unwrap();
        path
    }

    /// 造一份「库里的记忆」：事实进实体笔记，提要进摘要文件。
    ///
    /// 这就是提取流程落到盘上的样子——重建要能从这些文件把记忆还原回来。
    fn seed_vault_memories(hub: &StoreHub, book: &str, title: &str, chat: &str) {
        let vault = hub.vault();
        vault
            .append_entity_fact(book, "角色", "苏菲", "[关系] 苏菲 效力于 主角 #角色")
            .unwrap();
        vault
            .append_entity_pending(book, "角色", "苏菲", "[身份] 苏菲 是 学生 #角色")
            .unwrap();
        vault
            .write_summary(title, chat, 1, "2026-12-08T10:00:00", "苏菲刚登场")
            .unwrap();
    }

    /// 库被删掉以后，长期记忆要能从 Markdown 还原。
    ///
    /// 记忆只存在 `zhuo-global.db` 里，库没了就一起没了。现在实体笔记与摘要文件
    /// 就是备份：重跑一次重建，事实、待确认事实、提要都要回到记忆表里。
    #[test]
    fn memories_are_rebuilt_from_markdown() {
        let layout = temp_layout("rebuild_mem");
        let hub = StoreHub::open(layout.clone(), Path::new("/nonexistent/zhuo.db")).unwrap();
        hub.create_chat("chat-a", "card-1", "甲").unwrap();
        hub.add_chat_message("chat-a", "card-1", "user", "第一句")
            .unwrap();
        let book = crate::vault::Vault::book_key("甲", "chat-a");
        seed_vault_memories(&hub, &book, "甲", "chat-a");

        // 模拟「库被删掉」：记忆表清空、会话索引清空，Markdown 不动
        hub.global().clear_memories("card-1").unwrap();
        hub.global().delete_chat("chat-a").unwrap();
        assert_eq!(hub.global().count_memories("card-1").unwrap(), 0);

        let report = hub.rebuild_from_vault().unwrap();
        assert_eq!(
            report.index.created, 1,
            "会话索引要补回来：{:?}",
            report.index
        );
        assert!(
            hub.list_chats(None)
                .unwrap()
                .iter()
                .any(|c| c.id == "chat-a"),
            "重建后会话要重新出现在索引里"
        );

        let memories = hub.global().list_memories("card-1", 50).unwrap();
        assert_eq!(memories.len(), 3, "两条事实 + 一条提要：{memories:?}");
        let texts: Vec<String> = memories.iter().map(|m| m.summary.clone()).collect();
        assert!(
            texts.iter().any(|t| t == "[关系] 苏菲 效力于 主角"),
            "确认过的事实要还原：{texts:?}"
        );
        assert!(
            texts
                .iter()
                .any(|t| t.starts_with("[身份] 苏菲 是 学生")
                    && t.contains(crate::types::UNCERTAIN_TAG)),
            "待确认的事实也要还原（带待确认标记）：{texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "提要：苏菲刚登场"),
            "提要要从摘要文件还原：{texts:?}"
        );

        // 再跑一遍不会写出重复行（唯一索引兜着）
        hub.rebuild_from_vault().unwrap();
        assert_eq!(
            hub.global().count_memories("card-1").unwrap(),
            3,
            "重建要幂等"
        );

        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// H5：增量扫描只看指纹——没动过的文件直接跳过，动过的才重扫。
    #[test]
    fn incremental_import_skips_unchanged_and_rescans_touched() {
        let layout = temp_layout("incr_import");
        let hub = StoreHub::open(layout.clone(), Path::new("/nonexistent/zhuo.db")).unwrap();
        hub.create_chat("chat-a", "card-1", "甲").unwrap();
        let book = crate::vault::Vault::book_key("甲", "chat-a");
        let dir = hub.vault().book_dir(&book);
        std::fs::create_dir_all(dir.join("正文")).unwrap();
        let path = dir.join("正文").join("卷1.md");
        std::fs::write(
            &path,
            format!(
                "---\ntype: chat\nbook: \"{book}\"\nchat: \"chat-a\"\ntitle: \"甲\"\ncard: \"卡\"\n---\n\n# 甲\n\n<!-- id:1 role:user time:2026-12-29T10:00:00 -->\n\n你好\n"
            ),
        )
        .unwrap();

        // 第一遍全量：入库 + 顺手记下指纹基线
        let first = hub.import_from_vault().unwrap();
        assert_eq!(first.files, 1);
        assert_eq!(first.inserted, 1);

        // 第二遍增量：文件没动过，直接跳过
        let second = hub.import_from_vault_incremental().unwrap();
        assert!(second.incremental);
        assert_eq!(second.stale_skipped, 1, "没动过的文件要跳过");
        assert_eq!(second.files, 0);
        assert_eq!(second.inserted, 0);

        // 文件真的改了：指纹（mtime 毫秒 + 字节数）变化，要重扫
        std::fs::write(
            &path,
            format!(
                "---\ntype: chat\nbook: \"{book}\"\nchat: \"chat-a\"\ntitle: \"甲\"\ncard: \"卡\"\n---\n\n# 甲\n\n<!-- id:1 role:user time:2026-12-29T10:00:00 -->\n\n你好\n\n<!-- id:2 role:user time:2026-12-29T10:01:00 -->\n\n第二句在这\n"
            ),
        )
        .unwrap();
        let third = hub.import_from_vault_incremental().unwrap();
        assert_eq!(third.stale_skipped, 0);
        assert_eq!(third.files, 1, "改过的文件要重扫");
        assert!(third.inserted >= 1, "新句子要入库：{third:?}");

        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 索引空了也能从 Markdown 把会话找回来。
    #[test]
    fn chat_index_is_rebuilt_from_markdown() {
        let layout = temp_layout("rebuild_idx");
        let hub = StoreHub::open(layout.clone(), Path::new("/nonexistent/zhuo.db")).unwrap();
        hub.create_chat("chat-a", "card-1", "甲").unwrap();
        hub.add_chat_message("chat-a", "card-1", "user", "你好")
            .unwrap();
        hub.global().delete_chat("chat-a").unwrap();
        assert!(hub.list_chats(None).unwrap().is_empty());

        let report = hub.rebuild_chat_index_from_vault().unwrap();
        assert_eq!(report.created, 1);
        let chats = hub.list_chats(None).unwrap();
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].id, "chat-a");
        assert_eq!(chats[0].card, "card-1", "卡要认回来，不能靠显示名猜");
        assert_eq!(chats[0].title, "甲");

        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 在库里放一本**带消息**的正文：分块器要认得 `<!-- id:… -->` 标记。
    fn write_body_with_messages(hub: &StoreHub, book: &str, chat: &str, title: &str) {
        let vault = hub.vault();
        let dir = vault.book_dir(book);
        std::fs::create_dir_all(dir.join("正文")).unwrap();
        let text = format!(
            "---\ntype: chat\nbook: \"{book}\"\nchat: \"{chat}\"\ntitle: \"{title}\"\ncard: \"card-1\"\n---\n\n# {title}\n\n<!-- id:1 role:assistant time:2026-12-08 10:00:00 -->\n**苏菲**\n\n黄昏时我打算去买糖葫芦。\n"
        );
        std::fs::write(dir.join("正文").join("卷1.md"), text).unwrap();
    }

    /// 正文分块索引住在**全局库**里，而且能从 Markdown 重建。
    ///
    /// 备份清单里有 `data/global`（全局库）与 `data/chats`（会话库），
    /// 检索层的第三个通道（正文分块）跟着全局库走——所以它必须在全局库里，
    /// 否则备份漏了它，回滚之后正文就召不回了。
    ///
    /// 分块是缓存、Markdown 是唯一真相：全局库被清空后，
    /// `rebuild_vault_index()` 要能把分块重新切出来。
    #[test]
    fn chunk_index_lives_in_the_global_database_and_is_rebuildable() {
        let layout = temp_layout("chunk_global");
        let hub = StoreHub::open(layout.clone(), Path::new("/nonexistent/zhuo.db")).unwrap();
        hub.create_chat("chat-a", "card-1", "甲").unwrap();
        let book = crate::vault::Vault::book_key("甲", "chat-a");
        write_body_with_messages(&hub, &book, "chat-a", "甲");

        let report = hub.rebuild_vault_index().unwrap();
        assert_eq!(report.chunks, 1, "一条消息切一块：{report:?}");
        assert!(
            layout.global_db().is_file(),
            "全局库文件要落在 data/global 下（备份清单指的就是它）"
        );

        let count = |hub: &StoreHub| -> i64 {
            hub.global()
                .conn()
                .query_row("SELECT COUNT(*) FROM vault_chunks", [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(
            count(&hub),
            1,
            "分块要写进全局库：备份只带 data/global，分块不在那儿就漏了"
        );

        // 回滚路径：全局库被清空后，重建要把分块一起切回来
        hub.global().replace_vault_chunks("card-1", &[]).unwrap();
        assert_eq!(count(&hub), 0, "清空后不该还剩分块");
        hub.rebuild_vault_index().unwrap();
        assert_eq!(
            count(&hub),
            1,
            "重建要把分块一起重建（/api/vault/rebuild 走的就是这条路径）"
        );

        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn hand_written_books_are_never_deleted() {
        let layout = temp_layout("orphan");
        let hub = StoreHub::open(layout.clone(), Path::new("/nonexistent/zhuo.db")).unwrap();
        hub.create_chat("chat-a", "card", "甲").unwrap();

        // 用户在 Obsidian 里手写的书：目录里有笔记，但没有会话标记
        let hand = hub.vault().book_dir("手写书");
        std::fs::create_dir_all(hand.join("角色")).unwrap();
        std::fs::write(
            hand.join("角色").join("苏菲.md"),
            "---\ntype: entity\nbook: \"手写书\"\ncategory: \"角色\"\nname: \"苏菲\"\n---\n\n# 苏菲\n\n## 记忆\n\n- [关系] 苏菲 喜欢 咖啡 #角色\n",
        )
        .unwrap();

        let report = hub.prune_orphan_books().unwrap();
        assert!(
            hand.join("角色").join("苏菲.md").is_file(),
            "手写的书不能被当成孤儿删掉"
        );
        assert!(
            report.kept.iter().any(|k| k == "手写书"),
            "手写的书要留在报告的保留名单里：{:?}",
            report.kept
        );
        assert!(
            report.trashed.is_empty(),
            "没有任何书该被移进回收站：{:?}",
            report.trashed
        );
        // 保留要有痕迹：目录里留一份说明，路径原样不动
        assert!(
            hand.join(".zhuo-kept.json").is_file(),
            "保留的书要留下标记，说明为什么没删"
        );

        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn books_of_deleted_chats_are_trashed() {
        let layout = temp_layout("deadchat");
        let hub = StoreHub::open(layout.clone(), Path::new("/nonexistent/zhuo.db")).unwrap();
        hub.create_chat("chat-a", "card", "甲").unwrap();
        // 一本属于已经不在索引里的会话的书（会话被删，书没被移走）
        write_book(&hub, "旧书_chat-gone", "chat-gone", "旧书");

        let report = hub.prune_orphan_books().unwrap();
        assert!(
            report.trashed.iter().any(|t| t == "旧书_chat-gone"),
            "已删会话的书要移进回收站：{:?}",
            report.trashed
        );
        assert!(
            !hub.vault().book_dir("旧书_chat-gone").is_dir(),
            "书目录应该已经不在原处"
        );
        assert!(
            hub.vault().root().join("_回收站").is_dir(),
            "回收站里应该找得到这本书"
        );

        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn empty_chat_index_keeps_every_book() {
        let layout = temp_layout("noindex");
        let hub = StoreHub::open(layout.clone(), Path::new("/nonexistent/zhuo.db")).unwrap();
        // 索引空 = 数据库可能刚被删掉：这时候「不在索引里」说明不了任何事
        write_book(&hub, "某书_chat-x", "chat-x", "某书");

        let report = hub.prune_orphan_books().unwrap();
        assert!(
            hub.vault().book_dir("某书_chat-x").is_dir(),
            "索引为空时一本书都不能删"
        );
        assert!(report.trashed.is_empty(), "不该有书被清掉");
        assert!(
            report.kept.iter().any(|k| k == "某书_chat-x"),
            "书要留在保留名单里：{:?}",
            report.kept
        );

        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn chats_live_in_separate_files() {
        let layout = temp_layout("split");
        let hub = StoreHub::open(layout.clone(), Path::new("/nonexistent/zhuo.db")).unwrap();
        hub.create_chat("chat-a", "card", "甲").unwrap();
        hub.create_chat("chat-b", "card", "乙").unwrap();
        hub.add_chat_message("chat-a", "card", "user", "只属于甲的台词")
            .unwrap();
        hub.add_chat_message("chat-b", "card", "user", "只属于乙的台词")
            .unwrap();

        assert!(layout.chat_db("chat-a").is_file());
        assert!(layout.chat_db("chat-b").is_file());

        let a = hub.with_chat("chat-a", |c| c.history(10)).unwrap();
        let b = hub.with_chat("chat-b", |c| c.history(10)).unwrap();
        assert_eq!(a[0].content, "只属于甲的台词");
        assert_eq!(b[0].content, "只属于乙的台词");

        // 删一条不影响另一条
        hub.delete_chat("chat-a").unwrap();
        assert!(!layout.chat_dir("chat-a").is_dir());
        assert!(layout.chat_dir("chat-b").is_dir());
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn vault_edits_flow_back_into_the_index() {
        let layout = temp_layout("import");
        let hub = StoreHub::open(layout.clone(), Path::new("/nonexistent/zhuo.db")).unwrap();
        hub.create_chat("chat-a", "card", "甲").unwrap();
        hub.add_chat_message("chat-a", "card", "user", "第一句")
            .unwrap();
        hub.add_chat_message("chat-a", "card", "assistant", "第二句")
            .unwrap();

        let (path, _) = hub.export_chat_md("chat-a").unwrap();
        // 在 Obsidian 里改一句、再手写补一段
        let text = std::fs::read_to_string(&path).unwrap();
        let text = text.replace("第二句", "第二句（改过）");
        let text = format!(
            "{text}\n<!-- id:99 role:user time:2026-12-04 10:00:00 -->\n**我**\n\n手写补的一段\n"
        );
        std::fs::write(&path, text).unwrap();

        let report = hub.import_from_vault().unwrap();
        assert_eq!(report.files, 1);
        assert_eq!(report.inserted, 1, "手写的块要补进库");
        assert_eq!(report.updated, 1, "改过的正文要覆盖回库");

        let rows = hub.chat_messages("chat-a", 10).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1].content, "第二句（改过）");
        assert_eq!(rows[2].id, 99);
        assert_eq!(rows[2].content, "手写补的一段");

        // 再导一次不该重复插入，也不该把库里多出来的消息删掉
        let again = hub.import_from_vault().unwrap();
        assert_eq!(again.inserted, 0);
        assert_eq!(again.updated, 0);
        assert_eq!(hub.chat_messages("chat-a", 10).unwrap().len(), 3);

        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn unprocessed_count_spans_all_chats_of_a_card() {
        let layout = temp_layout("span");
        let hub = StoreHub::open(layout.clone(), Path::new("/nonexistent/zhuo.db")).unwrap();
        hub.create_chat("chat-a", "card", "甲").unwrap();
        hub.create_chat("chat-b", "card", "乙").unwrap();
        hub.create_chat("chat-other", "card-2", "别人").unwrap();
        hub.add_chat_message("chat-a", "card", "user", "一")
            .unwrap();
        hub.add_chat_message("chat-b", "card", "user", "二")
            .unwrap();
        hub.add_chat_message("chat-other", "card-2", "user", "别人家的")
            .unwrap();

        // 计数是角色级的（前端「还剩多少条没处理」用它），但只算自己角色的会话
        assert_eq!(hub.card_unprocessed_count("card").unwrap(), 2);
        assert_eq!(hub.card_unprocessed_count("card-2").unwrap(), 1);

        // 推进一条的游标只影响它自己那本书
        hub.mark_processed("chat-a", 1).unwrap();
        assert_eq!(hub.card_unprocessed_count("card").unwrap(), 1);
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn chat_cache_is_bounded_and_evicted_chats_reopen() {
        let layout = temp_layout("lru");
        let hub = StoreHub::open(layout.clone(), Path::new("/nonexistent/zhuo.db")).unwrap();
        for i in 0..40 {
            hub.create_chat(&format!("chat-{i}"), "card", &format!("标题{i}"))
                .unwrap();
        }
        assert!(
            hub.cached_chat_count() <= 32,
            "会话库缓存不能无上限增长：{}",
            hub.cached_chat_count()
        );
        assert!(
            hub.cached_chat_count() < 40,
            "40 个会话必须有淘汰发生：{}",
            hub.cached_chat_count()
        );

        // 被淘汰的会话要能重新打开，数据还在（淘汰只丢连接，不丢文件）
        let meta = hub.with_chat("chat-0", |c| c.meta()).unwrap().unwrap();
        assert_eq!(meta.chat_id, "chat-0");
        assert_eq!(meta.chat_title, "标题0");

        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn idle_chat_handles_are_reclaimed() {
        let layout = temp_layout("idle");
        let hub = StoreHub::open(layout.clone(), Path::new("/nonexistent/zhuo.db")).unwrap();
        hub.create_chat("chat-a", "card", "甲").unwrap();
        assert_eq!(hub.cached_chat_count(), 1);

        // 假装这条已经闲置超过 10 分钟
        {
            let mut map = hub.chats.lock().unwrap_or_else(|e| e.into_inner());
            let entry = map.get_mut("chat-a").expect("刚建的会话应在缓存里");
            entry.last_used = Instant::now() - CHAT_IDLE_TIMEOUT - Duration::from_secs(1);
        }
        // 触发一次回收
        hub.with_chat("chat-b", |_| Ok(())).unwrap();
        assert_eq!(hub.cached_chat_count(), 1, "闲置的句柄要被回收掉");

        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn same_title_chats_keep_their_own_vault_books() {
        let layout = temp_layout("sametitle");
        let hub = StoreHub::open(layout.clone(), Path::new("/nonexistent/zhuo.db")).unwrap();
        hub.create_chat("chat-a", "card", "苏菲18").unwrap();
        hub.create_chat("chat-b", "card", "苏菲18").unwrap();
        hub.add_chat_message("chat-a", "card", "user", "甲的台词")
            .unwrap();
        hub.add_chat_message("chat-b", "card", "user", "乙的台词")
            .unwrap();

        let vault = hub.vault();
        let a = vault.book_dir(&crate::vault::Vault::book_key("苏菲18", "chat-a"));
        let b = vault.book_dir(&crate::vault::Vault::book_key("苏菲18", "chat-b"));
        assert_ne!(a, b, "同名会话必须是两本不同的书");
        assert!(a.is_dir() && b.is_dir());

        // 反向导入：两份正文都要回到各自的会话里。
        // 先改一本书的正文：改过的内容必须回到原来那条会话，不能串到同名的另一条。
        let body_a = a.join("正文").join("卷1.md");
        let text = std::fs::read_to_string(&body_a).unwrap();
        std::fs::write(&body_a, text.replace("甲的台词", "甲改过的台词")).unwrap();

        let report = hub.import_from_vault().unwrap();
        assert_eq!(report.files, 2);
        assert_eq!(report.updated, 1, "改过的正文要覆盖回原来那条会话");
        assert!(
            report.unmatched.is_empty(),
            "两份正文都要认得回家：{:?}",
            report.unmatched
        );
        let rows_a = hub.chat_messages("chat-a", 10).unwrap();
        let rows_b = hub.chat_messages("chat-b", 10).unwrap();
        assert_eq!(rows_a.len(), 1);
        assert_eq!(rows_b.len(), 1);
        assert_eq!(rows_a[0].content, "甲改过的台词");
        assert_eq!(rows_b[0].content, "乙的台词");

        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// B2 验收：`vault rebuild` 后引证仍在。
    ///
    /// 事实行上的 `@证:卷1#12「原文」` 是引证在笔记里的唯一载体：从笔记重建记忆表时，
    /// 必须还原回 `memories.evidence / evidence_ref` 两列。
    #[test]
    fn vault_rebuild_keeps_evidence() {
        let layout = temp_layout("rebuild_evidence");
        let hub = StoreHub::open(layout.clone(), Path::new("/nonexistent/zhuo.db")).unwrap();
        hub.create_chat("chat-e", "card-1", "甲").unwrap();
        let book = crate::vault::Vault::book_key("甲", "chat-e");
        write_book(&hub, &book, "chat-e", "甲");

        let vault = hub.vault();
        let line = crate::vault::attach_proof("[身份] 苏菲 是 学徒 #角色", "卷1#12", "苏菲是学徒");
        vault
            .append_entity_fact(&book, "角色", "苏菲", &line)
            .unwrap();
        let note =
            std::fs::read_to_string(vault.book_dir(&book).join("角色").join("苏菲.md")).unwrap();
        assert!(
            note.contains("@证:卷1#12「苏菲是学徒」"),
            "笔记里应带引证标记：{note}"
        );

        // 模拟库被删：记忆表清空，笔记不动，再走 vault rebuild（重建记忆表）
        hub.global().clear_memories("card-1").unwrap();
        let report = hub.rebuild_memories_from_vault().unwrap();
        assert!(report.inserted >= 1, "重建应写回事实：{report:?}");

        let memories = hub.global().list_memories("card-1", 50).unwrap();
        let found = memories
            .iter()
            .find(|m| m.summary.contains("苏菲 是 学徒"))
            .unwrap_or_else(|| panic!("重建后事实应在：{memories:?}"));
        assert_eq!(found.evidence, "苏菲是学徒", "引证原文应随重建还原");
        assert_eq!(found.evidence_ref, "卷1#12", "引证位置应随重建还原");

        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// B5 验收：`[瞒]` 行从笔记重建后仍是未确认（不进 FTS，检索漏不出去）。
    #[test]
    fn vault_rebuild_keeps_perspective_secret_unconfirmed() {
        let layout = temp_layout("rebuild_secret");
        let hub = StoreHub::open(layout.clone(), Path::new("/nonexistent/zhuo.db")).unwrap();
        hub.create_chat("chat-s", "card-1", "甲").unwrap();
        let book = crate::vault::Vault::book_key("甲", "chat-s");
        write_book(&hub, &book, "chat-s", "甲");

        let vault = hub.vault();
        vault
            .append_entity_fact(&book, "角色", "苏菲", "[知] [身份] 苏菲 是 学徒 #角色")
            .unwrap();
        vault
            .append_entity_fact(&book, "角色", "苏菲", "[瞒] [秘密] 苏菲 是 王国间谍 #角色")
            .unwrap();

        hub.global().clear_memories("card-1").unwrap();
        hub.rebuild_memories_from_vault().unwrap();
        let memories = hub.global().list_memories("card-1", 50).unwrap();
        assert!(
            memories.iter().any(|m| m.summary.contains("学徒")),
            "知 行应重建"
        );
        assert!(
            memories.iter().any(|m| m.summary.contains("王国间谍")),
            "瞒 行也要留档给面板"
        );
        let confirmed_of = |like: &str| -> i64 {
            hub.global()
                .conn()
                .query_row(
                    "SELECT confirmed FROM memories WHERE card_name = 'card-1' AND summary LIKE ?1 LIMIT 1",
                    [like],
                    |r| r.get(0),
                )
                .unwrap()
        };
        assert_eq!(confirmed_of("%学徒%"), 1, "`[知]` 照常确认");
        assert_eq!(confirmed_of("%王国间谍%"), 0, "`[瞒]` 必须未确认");

        let fts: i64 = hub
            .global()
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM memories_fts WHERE body LIKE '%王国间谍%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(fts, 0, "`[瞒]` 绝不能进 FTS");

        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// B6 验收：重生成后旧记忆带 `@废` 且不再能检索/注入；恢复后复活。
    #[test]
    fn regenerate_voids_memories_notes_world_and_restore_revives() {
        let layout = temp_layout("regen_void");
        let hub = StoreHub::open(layout.clone(), Path::new("/nonexistent/zhuo.db")).unwrap();
        hub.create_chat("chat-r", "card-1", "甲").unwrap();
        hub.commit_chat_turn_mode("chat-r", "card-1", "你好", "旧回复", 0, false, true)
            .unwrap();
        let book = crate::vault::Vault::book_key("甲", "chat-r");
        write_book(&hub, &book, "chat-r", "甲");
        let vault = hub.vault();
        vault
            .append_world_delta(&book, 1, "苏菲", "位置", "冬堡")
            .unwrap();
        vault
            .append_world_delta(&book, 2, "苏菲", "位置", "雪原")
            .unwrap();
        vault
            .append_entity_fact(
                &book,
                "角色",
                "苏菲",
                "[身份] 苏菲 是 学徒 #角色 @证:卷1#2「我是学徒」",
            )
            .unwrap();

        {
            let global = hub.global();
            global
                .commit_memory_batch_in(
                    "card-1",
                    "chat-r",
                    &[crate::types::MemoryRow::fact(
                        "[身份] 苏菲 是 学徒",
                        true,
                        "苏菲 学徒",
                    )],
                    2,
                )
                .unwrap();
            assert_eq!(global.search("card-1", "学徒", 5).unwrap().len(), 1);
        }

        // 重新生成第 2 轮（助手消息 id=2）
        hub.commit_chat_turn_mode("chat-r", "card-1", "你好", "新回复", 2, true, true)
            .unwrap();

        let memories = hub.global().list_memories("card-1", 20).unwrap();
        let hit = memories
            .iter()
            .find(|m| m.summary.contains("苏菲 是 学徒"))
            .expect("作废后仍留档");
        assert!(hit.summary.contains("@废:第2轮重写"), "{:?}", hit.summary);
        assert!(
            hub.global().search("card-1", "学徒", 5).unwrap().is_empty(),
            "带 @废 的旧记忆不能再被检索到"
        );

        let note =
            std::fs::read_to_string(vault.book_dir(&book).join("角色").join("苏菲.md")).unwrap();
        assert!(
            note.contains("@废:第2轮重写"),
            "笔记行也要带作废标记：{note}"
        );
        let world = std::fs::read_to_string(vault.world_state_path(&book)).unwrap();
        assert!(
            world.contains("- @第2轮 苏菲.位置 = 雪原 @废:第2轮重写"),
            "{world}"
        );
        assert!(world.contains("← 撤销（第2轮重写）"), "{world}");
        let state = vault.read_world_state(&book);
        assert_eq!(state.len(), 1);
        assert_eq!(state[0].value, "冬堡", "世界状态应退回重写前的值");

        // 恢复可复活：去掉标记后重新能检索到
        let restored = hub.global().restore_memory("card-1", hit.id).unwrap();
        assert!(restored);
        let again = hub.global().list_memories("card-1", 20).unwrap();
        let hit2 = again.iter().find(|m| m.id == hit.id).unwrap();
        assert!(!hit2.summary.contains("@废:"), "{:?}", hit2.summary);
        assert_eq!(
            hub.global().search("card-1", "学徒", 5).unwrap().len(),
            1,
            "恢复后记忆应重新被检索到"
        );

        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 同一事实开/关引证标记都算同一条：不因多出 `@证:` 尾巴写出第二行。
    #[test]
    fn proof_marker_does_not_duplicate_the_same_fact() {
        let layout = temp_layout("proof_dedupe");
        let hub = StoreHub::open(layout.clone(), Path::new("/nonexistent/zhuo.db")).unwrap();
        let vault = hub.vault();
        vault.ensure().unwrap();
        vault
            .append_entity_fact("书", "角色", "苏菲", "[身份] 苏菲 是 学徒 #角色")
            .unwrap();
        let marked =
            crate::vault::attach_proof("[身份] 苏菲 是 学徒 #角色", "卷1#12", "苏菲是学徒");
        assert!(
            !vault
                .append_entity_fact("书", "角色", "苏菲", &marked)
                .unwrap(),
            "带引证标记的同一事实应算重复、返回 false（已存在）"
        );
        let note =
            std::fs::read_to_string(vault.book_dir("书").join("角色").join("苏菲.md")).unwrap();
        assert_eq!(
            note.matches("[身份] 苏菲 是 学徒").count(),
            1,
            "不该写重：{note}"
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// B3 验收：`threads` 索引能从 `事件/线索.md` 全量重建，状态以 Markdown 为准。
    #[test]
    fn threads_index_is_rebuilt_from_vault() {
        let layout = temp_layout("rebuild_threads");
        let hub = StoreHub::open(layout.clone(), Path::new("/nonexistent/zhuo.db")).unwrap();
        let vault = hub.vault();
        vault.ensure().unwrap();
        let book = "承诺线";
        let w1 = vault
            .append_thread(book, "承诺", "苏菲", "答应", "会回来", "open", 12)
            .unwrap();
        assert_eq!(w1, crate::types::ThreadWrite::Opened);
        let w2 = vault
            .append_thread(book, "承诺", "苏菲", "答应", "会回来", "close", 30)
            .unwrap();
        assert_eq!(w2, crate::types::ThreadWrite::Closed);
        let w3 = vault
            .append_thread(book, "疑问", "陆山君", "想知道", "师父的死因", "open", 9)
            .unwrap();
        assert_eq!(w3, crate::types::ThreadWrite::Opened);

        // 模拟索引丢失：表清空后再重建
        hub.global().replace_threads(book, &[]).unwrap();
        let n = hub.rebuild_threads_from_vault().unwrap();
        assert_eq!(n, 2, "两条线索都应从 Markdown 重建回来");

        let rows = hub.global().list_threads(book).unwrap();
        let promise = rows
            .iter()
            .find(|t| t.kind == "承诺")
            .unwrap_or_else(|| panic!("承诺线索缺失：{rows:?}"));
        assert_eq!(promise.status, "closed");
        assert_eq!(promise.open_round, 12);
        assert_eq!(promise.close_round, 30);
        let question = rows.iter().find(|t| t.kind == "疑问").unwrap();
        assert_eq!(question.status, "open");
        assert_eq!(question.open_round, 9);

        // 重建跑第二遍幂等，不写重
        hub.rebuild_threads_from_vault().unwrap();
        assert_eq!(hub.global().list_threads(book).unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// B4 验收：`relation_state` 索引能从 `事件/关系.md` 全量重建。
    #[test]
    fn relations_index_is_rebuilt_from_vault() {
        let layout = temp_layout("rebuild_relations");
        let hub = StoreHub::open(layout.clone(), Path::new("/nonexistent/zhuo.db")).unwrap();
        let vault = hub.vault();
        vault.ensure().unwrap();
        let book = "关系线";
        vault
            .append_relation(
                book,
                "苏菲",
                "陆山君",
                &[
                    ("信任".into(), "高".into()),
                    ("依赖".into(), "中".into()),
                    ("愧疚".into(), "低".into()),
                ],
                "2026-12-17",
            )
            .unwrap();
        vault
            .append_relation(
                book,
                "苏菲",
                "师父",
                &[("敬畏".into(), "高".into())],
                "2026-12-10",
            )
            .unwrap();

        hub.global().replace_relations(book, &[]).unwrap();
        let n = hub.rebuild_relations_from_vault().unwrap();
        assert_eq!(n, 2, "两对应从 Markdown 重建回来");
        let rows = hub.global().list_relations(book).unwrap();
        let pair = rows
            .iter()
            .find(|r| r.pair_key == crate::types::relation_pair_key("苏菲", "陆山君"))
            .unwrap_or_else(|| panic!("缺少苏菲↔陆山君：{rows:?}"));
        assert_eq!(pair.descriptors.len(), 3);
        assert_eq!(pair.descriptors[0].word, "信任");
        assert_eq!(pair.updated_at, "2026-12-17");
        hub.rebuild_relations_from_vault().unwrap();
        assert_eq!(
            hub.global().list_relations(book).unwrap().len(),
            2,
            "重建幂等"
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }
}
