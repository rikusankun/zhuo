//! StoreHub：全局库 + 每会话库的统一入口。
//!
//! - 全局库（settings / chats 索引 / 长期记忆 / 世界书 / 角色状态）只有一个连接；
//! - 会话库按需打开并缓存，每条剧情一个 chat.db，互不干扰；
//! - 所有方法都是同步的，服务端在短临界区内调用，不跨 await 持锁。

use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use zhuo_llm::Msg;

use crate::chat_store::ChatStore;
use crate::layout::Layout;
use crate::migrate;
use crate::store::MemoryStore;
use crate::types::ChatRecord;

pub struct StoreHub {
    layout: Layout,
    global: Arc<Mutex<MemoryStore>>,
    chats: Mutex<HashMap<String, Arc<Mutex<ChatStore>>>>,
}

impl StoreHub {
    /// 打开数据根目录：建目录 → 旧库迁移（若需要）→ 打开全局库。
    pub fn open(layout: Layout, legacy_db: &Path) -> Result<Self> {
        layout.ensure_dirs()?;
        let outcome = migrate::migrate_if_needed(&layout, legacy_db)?;
        if let Some(report) = outcome.report() {
            eprintln!("[migrate] {report}");
        }
        let global = MemoryStore::open(layout.global_db())
            .with_context(|| format!("open global db: {}", layout.global_db().display()))?;
        Ok(Self {
            layout,
            global: Arc::new(Mutex::new(global)),
            chats: Mutex::new(HashMap::new()),
        })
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

    fn cached(&self, chat_id: &str) -> Option<Arc<Mutex<ChatStore>>> {
        self.chats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(chat_id)
            .cloned()
    }

    /// 取会话库句柄（不存在则按布局打开/新建对应 chat.db）。
    pub fn chat(&self, chat_id: &str) -> Result<Arc<Mutex<ChatStore>>> {
        if let Some(handle) = self.cached(chat_id) {
            return Ok(handle);
        }
        let store = ChatStore::open(self.layout.chat_db(chat_id))?;
        let handle = Arc::new(Mutex::new(store));
        self.chats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(chat_id.to_string(), handle.clone());
        Ok(handle)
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
        let n = self.global().rename_chat(id, title)?;
        let _ = self.with_chat(id, |chat| chat.set_title(title));
        if let Some(old) = old {
            if old != title {
                let _ = self.vault().rename_book(&old, title);
            }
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
            if let Err(e) = self.vault().trash_book(&title) {
                eprintln!("[vault] 会话已删，但 Markdown 书没移进回收站：{e:#}");
            }
        }
        Ok(n)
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
                let _ = std::fs::remove_dir_all(&dir);
            }
            let _ = self.vault().trash_book(&chat.title);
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
        self.with_chat(chat_id, |chat| {
            chat.commit_turn(card, user, assistant, expected_last_id, regenerate)
        })?;

        let global = self.global();
        if regenerate {
            // 被重写的那条回复可能已产出记忆：同步失效，避免污染后续提示词
            global.invalidate_memories_from(card, chat_id, expected_last_id)?;
        }
        global.touch_chat(chat_id)?;
        drop(global);

        // 原文层同步：失败只记日志，绝不阻断对话落库
        if let Err(e) = self.sync_vault_turn(chat_id, card, regenerate) {
            eprintln!("[vault] {chat_id}: 同步 Markdown 失败(已跳过): {e:#}");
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
        let label = self.card_label(&card);
        let vault = self.vault();
        vault.ensure()?;
        let path = vault.write_chat(&label, chat_id, &title, &rows)?;
        // 提要跟着书一起走，全量导出不会把它漏掉
        if let Err(e) = self.sync_vault_recap(chat_id) {
            eprintln!("[vault] 提要落盘失败(已跳过): {e:#}");
        }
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
        vault.append_rows(&label, chat_id, &title, &rows)?;
        Ok(())
    }

    /// 前情提要落进 Markdown：`<书>/摘要/提要.md`。失败只记日志，不影响聊天。
    pub fn sync_vault_recap(&self, chat_id: &str) -> Result<()> {
        let (title, summary) = self.with_chat(chat_id, |c| {
            let meta = c.meta()?.context("chat 元数据缺失")?;
            Ok((meta.chat_title, meta.summary))
        })?;
        if summary.trim().is_empty() {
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
            .write_summary(&title, chat_id, upto, &updated, &summary)?;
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
        let vault = self.vault();
        let files = vault.read_body_files()?;
        let records = self.list_chats(None)?;
        let mut report = ImportReport::default();
        let mut touched_books: Vec<String> = Vec::new();
        for file in files {
            let target = records
                .iter()
                .find(|c| !file.chat_id.is_empty() && c.id == file.chat_id)
                .or_else(|| {
                    let book = crate::vault::Vault::book_name(&file.title);
                    records
                        .iter()
                        .find(|c| crate::vault::Vault::book_name(&c.title) == book)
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
                    if inserted > 0 || updated > 0 {
                        self.global().touch_chat(&chat.id)?;
                    }
                }
                Err(e) => report.failed.push(format!("{}: {e:#}", file.book)),
            }
            let book = crate::vault::Vault::book_name(&chat.title);
            if !book.is_empty() && !touched_books.contains(&book) {
                touched_books.push(book);
            }
        }
        // 正文读不出内容（比如库里只有实体笔记）的书，也要结算笔记账本
        for (book, _) in vault.list_books().unwrap_or_default() {
            if !touched_books.contains(&book) {
                touched_books.push(book);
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
    pub fn card_unprocessed_rows(&self, card: &str, limit: usize) -> Result<Vec<UnprocessedRow>> {
        let mut out = Vec::new();
        for chat in self.card_chats(card)? {
            if out.len() >= limit {
                break;
            }
            let rows = self.with_chat(&chat.id, |c| c.unprocessed(limit - out.len()))?;
            out.extend(rows.into_iter().map(|(id, msg)| UnprocessedRow {
                chat_id: chat.id.clone(),
                message_id: id,
                msg,
            }));
        }
        out.sort_by(|a, b| {
            a.chat_id
                .cmp(&b.chat_id)
                .then(a.message_id.cmp(&b.message_id))
        });
        out.truncate(limit);
        Ok(out)
    }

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
            eprintln!("[vault] {chat_id}: 同步开场白失败(已跳过): {e:#}");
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
}

impl ImportReport {
    pub fn changed(&self) -> bool {
        self.inserted > 0 || self.updated > 0
    }

    /// 笔记账本有没有变化（删掉 / 恢复）。
    pub fn notes_changed(&self) -> bool {
        !self.deleted.is_empty() || !self.restored.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnprocessedRow {
    pub chat_id: String,
    pub message_id: i64,
    pub msg: Msg,
}

/// 会话库内的消息（供上层做快照对比）。
pub fn chat_snapshot(rows: &[UnprocessedRow]) -> Vec<(String, Vec<(i64, Msg)>)> {
    let mut grouped: HashMap<String, Vec<(i64, Msg)>> = HashMap::new();
    for row in rows {
        grouped
            .entry(row.chat_id.clone())
            .or_default()
            .push((row.message_id, row.msg.clone()));
    }
    grouped.into_iter().collect()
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
    fn unprocessed_rows_span_all_chats_of_a_card() {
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

        assert_eq!(hub.card_unprocessed_count("card").unwrap(), 2);
        let rows = hub.card_unprocessed_rows("card", 10).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.chat_id != "chat-other"));
        let _ = std::fs::remove_dir_all(layout.root());
    }
}
