//! Markdown 库（vault）：原文与设定的可读落盘层。
//!
//! 设计原则：**Markdown 是唯一真相，SQLite 只做可重建的索引缓存。**
//!
//! **一个对话 = 一本书 = 一个世界**：
//!
//! ```text
//! vault/
//! └─ 苏菲18/                 # 一本书（= 一条会话）
//!    ├─ 正文/卷一.md          # 剧情原文，追加写入，满 2MB 自动开卷二
//!    ├─ 角色/苏菲.md          # 世界里的角色
//!    ├─ 道具/那本书.md        # 道具、武器同层
//!    ├─ 地点/
//!    ├─ 事件/
//!    ├─ 设定/                # 导入的世界书条目先落这里
//!    └─ 摘要/卷一.md          # 折叠层写入
//! ```
//!
//! 条目 frontmatter 保留 SillyTavern 世界书的触发字段，导出时可按书合成 json。
//! 消息块用 HTML 注释标记 id，Obsidian 阅读视图里不显示，解析时逐块读取。

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

use crate::chat_store::MessageRow;
use crate::layout::Layout;

/// 数据根目录下的默认库名。
pub const VAULT_DIR: &str = "vault";

const BODY_DIR: &str = "正文";
const SUMMARY_DIR: &str = "摘要";
/// 删掉的会话放这里，不直接抹盘。
const TRASH_DIR: &str = "_回收站";
/// 每本书默认建好的分类目录；用户可自行增删。
pub const CATEGORIES: [&str; 5] = ["角色", "道具", "地点", "事件", "设定"];
/// 单卷上限：超过就开下一卷，避免一个 md 越写越大。
const VOLUME_LIMIT_BYTES: u64 = 2 * 1024 * 1024;
/// 每本书的程序状态：记录程序写过哪些实体笔记、用户删掉了哪些。
/// 放在书目录里随库一起走，Obsidian 默认不显示点开头的文件。
const STATE_FILE: &str = ".zhuo-state.json";

/// 一本书的笔记账本。
///
/// `notes` 是程序写过（或收编过）的实体笔记，`deleted` 是用户删掉、
/// 程序答应不再复活的笔记。删掉一个笔记等于「这条记忆不再参与对话」，
/// 但数据不抹：文件进 Obsidian 回收站，账本里留个名字，想恢复就自己新建同名笔记。
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct BookState {
    /// 形如 `角色/苏菲`（类目目录名 / 文件名去扩展名）。
    #[serde(default)]
    notes: Vec<String>,
    #[serde(default)]
    deleted: Vec<String>,
}

/// 一次笔记账本结算的结果。
#[derive(Debug, Default, Clone)]
pub struct NoteSync {
    /// 这次判定为用户删掉的笔记（程序不再复活）。
    pub deleted: Vec<String>,
    /// 用户把笔记放回来了、墓碑被撤销的笔记。
    pub restored: Vec<String>,
    /// 用户自己建、被程序收编进账本的笔记条数。
    pub adopted: usize,
}

/// 一条世界书条目在 Markdown 里的样子（对应 SillyTavern 的一条 entry）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookEntry {
    pub title: String,
    /// 分类即目录名：角色 / 地点 / 道具 / 事件 …（用户可自由改）
    pub category: String,
    pub keys: Vec<String>,
    pub secondary_keys: Vec<String>,
    pub content: String,
    pub constant: bool,
    pub selective: bool,
    pub order: i64,
    pub depth: Option<i64>,
    pub enabled: bool,
}

pub struct Vault {
    root: PathBuf,
}

/// 一个正文文件：归属信息 + 解析出的消息块。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyFile {
    pub path: PathBuf,
    /// frontmatter 里的会话 id，用来把文件认回某条对话
    pub chat_id: String,
    pub title: String,
    /// 所在的书名（目录名）
    pub book: String,
    pub rows: Vec<MessageRow>,
}

impl Vault {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// 默认位置：<数据根>/vault
    pub fn under(layout: &Layout) -> Self {
        Self::new(layout.root().join(VAULT_DIR))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 建好库根目录（书按需自动创建）。
    pub fn ensure(&self) -> Result<()> {
        fs::create_dir_all(&self.root)
            .with_context(|| format!("create vault dir: {}", self.root.display()))?;
        Ok(())
    }

    /// 把一条已被拆出来的设定移到另一类目：改 frontmatter 的 category/tags，再把文件挪到新目录。
    /// 目标文件已存在时不动，返回 false。
    pub fn move_to_category(&self, book: &str, title: &str, category: &str) -> Result<bool> {
        if !CATEGORIES.contains(&category) {
            return Ok(false);
        }
        let Some((entry, path)) = self
            .read_book_with_paths(book)?
            .into_iter()
            .find(|(e, _)| e.title == title)
        else {
            return Ok(false);
        };
        if entry.category == category {
            return Ok(false);
        }
        let mut next = entry.clone();
        next.category = category.to_string();
        let block = lore_block(book, category, &next);
        let old = fs::read_to_string(&path)?;
        // 手写的「## 相关」双链段原样接回去
        let block = with_kept_links(&block, &old);
        let dir = self.book_dir(book).join(safe_name(category, 20));
        fs::create_dir_all(&dir)?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("条目.md")
            .to_string();
        let target = dir.join(&name);
        if target.exists() && target != path {
            return Ok(false);
        }
        write_atomic(&target, block.as_bytes())?;
        if target != path {
            fs::remove_file(&path)?;
            remove_empty_dirs(path.parent());
        }
        Ok(true)
    }

    /// 给书里所有条目补 `tags:` 行（老文件没有标签时用），正文与「## 相关」段不动。
    /// 返回补了几份。
    pub fn ensure_tags(&self, book: &str) -> Result<usize> {
        let mut fixed = 0;
        for (entry, path) in self.read_book_with_paths(book)? {
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let Some(end) = text.find("\n---") else {
                continue;
            };
            let (front, rest) = text.split_at(end);
            if front.contains("\ntags:") {
                continue;
            }
            let tags = format!("tags: {}\n", lore_tags(&entry.category, &entry));
            let next = match front.find("\ncategory:") {
                Some(pos) => {
                    let line_end = front[pos..]
                        .find('\n')
                        .map(|i| pos + i + 1)
                        .unwrap_or(front.len());
                    format!(
                        "{}{}{}{}",
                        &front[..line_end],
                        tags,
                        &front[line_end..],
                        rest
                    )
                }
                None => format!("{}{}{}", front, tags, rest),
            };
            write_atomic(&path, next.as_bytes())?;
            fixed += 1;
        }
        Ok(fixed)
    }

    /// 这本书里已经存在的笔记标题（设定条目 + 实体笔记 + 正文外的所有 md 文件名），
    /// 用来判断一条关系能不能连到真实存在的节点，避免造空链接。
    pub fn note_titles(&self, book: &str) -> std::collections::HashSet<String> {
        let mut out = std::collections::HashSet::new();
        let dir = self.book_dir(book);
        let Ok(entries) = fs::read_dir(&dir) else {
            return out;
        };
        for sub in entries.flatten() {
            let path = sub.path();
            if !path.is_dir() {
                continue;
            }
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if name == BODY_DIR || name == SUMMARY_DIR || name.starts_with('.') {
                continue;
            }
            let Ok(files) = fs::read_dir(&path) else {
                continue;
            };
            for file in files.flatten() {
                let p = file.path();
                if p.extension().and_then(|s| s.to_str()) != Some("md") {
                    continue;
                }
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    out.insert(stem.to_string());
                }
            }
        }
        // 设定文件的标题可能和文件名不同（文件名会被 safe_name 处理），补一遍
        if let Ok(list) = self.read_book(book) {
            for e in list {
                out.insert(e.title);
            }
        }
        out
    }

    /// 把一条事实追加到实体笔记（`角色/苏菲.md`、`地点/冬堡.md` 这类）。
    /// 写入前先做一次别名归一：同一类目里已有高度相似的笔记，就并进去，不另开一份。
    /// 同一句话只写一次；返回 false 表示已存在、没动文件。
    ///
    /// 用户在 Obsidian 里删掉的笔记会进墓碑：同一个实体再被提到也不重建，
    /// 否则「删了又自己回来」等于没删。想恢复就在书里新建同名笔记。
    pub fn append_entity_fact(
        &self,
        book: &str,
        category: &str,
        name: &str,
        line: &str,
    ) -> Result<bool> {
        let line = line.trim();
        let name = name.trim();
        if name.is_empty() || line.is_empty() {
            return Ok(false);
        }
        let category_dir = safe_name(category, 20);
        let dir = self.book_dir(book).join(&category_dir);
        fs::create_dir_all(&dir)?;
        let name = self
            .resolve_note_name(&dir, name)
            .unwrap_or_else(|| name.to_string());
        let stem = safe_name(&name, 60);
        let key = format!("{category_dir}/{stem}");
        let mut state = self.read_state(book);
        if state.deleted.iter().any(|k| k == &key) {
            eprintln!("[vault] 实体笔记已被删除，跳过重建: {book}/{key}");
            return Ok(false);
        }
        let path = dir.join(format!("{stem}.md"));
        let bullet = format!("- {line}");
        if path.is_file() {
            let text = fs::read_to_string(&path)?;
            if text.contains(&bullet) {
                return Ok(false);
            }
            let mut next = text.trim_end().to_string();
            next.push('\n');
            next.push_str(&bullet);
            next.push('\n');
            write_atomic(&path, next.as_bytes())?;
            self.remember_note(book, &mut state, key)?;
            return Ok(true);
        }
        let body = format!(
            "---\ntype: entity\nbook: \"{}\"\ncategory: \"{}\"\ntags: [\"entity\", \"{}\", \"{}\"]\nname: \"{}\"\n---\n\n# {}\n\n## 记忆\n\n{}\n",
            escape(book),
            escape(category),
            escape(category),
            escape(&name),
            escape(&name),
            name,
            bullet
        );
        write_atomic(&path, body.as_bytes())?;
        self.remember_note(book, &mut state, key)?;
        Ok(true)
    }

    /// 结算一本书的笔记账本：盘上没有的记墓碑，墓碑上的笔记回来了就撤销。
    ///
    /// 这一步在「从 Markdown 补回」和启动时的自动补回里跑，是删除语义的
    /// 唯一判定点——只有在这里才把「文件没了」解释成「用户删了」。
    pub fn sync_note_state(&self, book: &str) -> Result<NoteSync> {
        let mut state = self.read_state(book);
        let disk = self.entity_note_keys(book);
        let mut report = NoteSync::default();
        let before = (state.notes.clone(), state.deleted.clone());

        let mut kept = Vec::with_capacity(state.notes.len());
        for key in std::mem::take(&mut state.notes) {
            if disk.contains(&key) {
                kept.push(key);
            } else {
                report.deleted.push(key.clone());
                state.deleted.push(key);
            }
        }
        state.notes = kept;

        state.deleted.retain(|key| {
            if disk.contains(key) {
                report.restored.push(key.clone());
                false
            } else {
                true
            }
        });

        for key in &disk {
            if !state.notes.contains(key) && !state.deleted.contains(key) {
                state.notes.push(key.clone());
                report.adopted += 1;
            }
        }

        state.notes.sort();
        state.notes.dedup();
        state.deleted.sort();
        state.deleted.dedup();
        report.deleted.sort();
        report.restored.sort();
        if before != (state.notes.clone(), state.deleted.clone()) {
            self.write_state(book, &state)?;
        }
        Ok(report)
    }

    fn remember_note(&self, book: &str, state: &mut BookState, key: String) -> Result<()> {
        if state.notes.iter().any(|k| k == &key) {
            return Ok(());
        }
        state.notes.push(key);
        state.notes.sort();
        self.write_state(book, state)
    }

    fn state_path(&self, book: &str) -> PathBuf {
        self.book_dir(book).join(STATE_FILE)
    }

    fn read_state(&self, book: &str) -> BookState {
        fs::read_to_string(self.state_path(book))
            .ok()
            .and_then(|text| serde_json::from_str::<BookState>(&text).ok())
            .unwrap_or_default()
    }

    fn write_state(&self, book: &str, state: &BookState) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(state)?;
        let path = self.state_path(book);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        write_atomic(&path, &bytes)
    }

    /// 盘上真实存在的实体笔记，键为 `类目/文件名`。正文、摘要和隐藏目录不算。
    fn entity_note_keys(&self, book: &str) -> std::collections::HashSet<String> {
        let mut out = std::collections::HashSet::new();
        let root = self.book_dir(book);
        let Ok(dirs) = fs::read_dir(&root) else {
            return out;
        };
        for dir in dirs.flatten() {
            let path = dir.path();
            if !path.is_dir() {
                continue;
            }
            let Some(category) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if category == BODY_DIR || category == SUMMARY_DIR || category.starts_with('.') {
                continue;
            }
            let Ok(files) = fs::read_dir(&path) else {
                continue;
            };
            for file in files.flatten() {
                let p = file.path();
                if p.extension().and_then(|s| s.to_str()) != Some("md") {
                    continue;
                }
                let Ok(text) = fs::read_to_string(&p) else {
                    continue;
                };
                if !text.contains("type: entity") {
                    continue;
                }
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    out.insert(format!("{category}/{stem}"));
                }
            }
        }
        out
    }

    /// 在同目录的已有笔记里找同一实体的别名：
    /// 完全相同 → 用它；一个是另一个的前缀（都 ≥2 字）→ 用已有的；
    /// 编辑距离 ≤1 且两边都 ≥3 字 → 用已有的。找不到返回 None（新开一份）。
    /// 不比对「主角」「对方」这类占位名。
    fn resolve_note_name(&self, dir: &Path, name: &str) -> Option<String> {
        const PLACEHOLDERS: [&str; 4] = ["主角", "对方", "用户", "我"];
        if PLACEHOLDERS.contains(&name) {
            return None;
        }
        let mut best: Option<String> = None;
        let Ok(files) = fs::read_dir(dir) else {
            return None;
        };
        for file in files.flatten() {
            let p = file.path();
            if p.extension().and_then(|s| s.to_str()) != Some("md") {
                continue;
            }
            let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let existing = stem.trim();
            if existing.is_empty() || PLACEHOLDERS.contains(&existing) {
                continue;
            }
            let hit = existing == name
                || (existing.chars().count() >= 2
                    && name.chars().count() >= 2
                    && (existing.starts_with(name) || name.starts_with(existing)))
                || (existing.chars().count() >= 3
                    && name.chars().count() >= 3
                    && edit_distance(existing, name) <= 1);
            if hit {
                // 已有笔记优先：并入老文件，避免同一实体长成两份；多命中取最短标题
                let shorter = best
                    .as_ref()
                    .map(|b| existing.chars().count() < b.chars().count())
                    .unwrap_or(true);
                if shorter {
                    best = Some(existing.to_string());
                }
            }
        }
        best
    }

    /// 给整个库拍一份快照，放在库的上级目录（不会出现在 Obsidian 的库里）。
    /// 只保留最近 `keep` 份，超出的从旧到新删掉。
    pub fn snapshot(&self, keep: usize) -> Result<Option<PathBuf>> {
        if !self.root.is_dir() {
            return Ok(None);
        }
        let parent = self.root.parent().unwrap_or_else(|| Path::new("."));
        let dir = parent.join(SNAPSHOT_DIR);
        fs::create_dir_all(&dir)?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        // 同一秒内重复拍快照时加序号，别用 unique_path（那个会给文件名补 .md）
        let mut target = dir.join(stamp.to_string());
        let mut n = 2;
        while target.exists() {
            target = dir.join(format!("{stamp}-{n}"));
            n += 1;
        }
        copy_dir_skipping(&self.root, &target)?;
        prune_snapshots(&dir, keep);
        Ok(Some(target))
    }

    /// 一本书的目录：vault/<标题>
    pub fn book_dir(&self, book: &str) -> PathBuf {
        let book = if book.trim().is_empty() {
            "未命名"
        } else {
            book
        };
        self.root.join(safe_name(book, 40))
    }

    /// 会话标题 → 目录名（供上层比对孤儿目录）。
    pub fn book_name(book: &str) -> String {
        let book = if book.trim().is_empty() {
            "未命名"
        } else {
            book
        };
        safe_name(book, 40)
    }

    /// 建好一本书的内部结构（幂等）。
    pub fn ensure_book(&self, book: &str) -> Result<PathBuf> {
        let dir = self.book_dir(book);
        for sub in [BODY_DIR, SUMMARY_DIR] {
            fs::create_dir_all(dir.join(sub))?;
        }
        for cat in CATEGORIES {
            fs::create_dir_all(dir.join(cat))?;
        }
        Ok(dir)
    }

    /// 正文文件：<书>/正文/卷第N.md；当前卷写满就换下一卷。
    pub fn body_file(&self, book: &str) -> PathBuf {
        let dir = self.book_dir(book).join(BODY_DIR);
        let mut current = 1usize;
        let mut max = 0usize;
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if let Some(n) = volume_of(&entry.path()) {
                    max = max.max(n);
                }
            }
        }
        if max > 0 {
            current = max;
            let path = dir.join(format!("卷{current}.md"));
            let full = path
                .metadata()
                .map(|m| m.len() > VOLUME_LIMIT_BYTES)
                .unwrap_or(false);
            if full {
                current = max + 1;
            }
        }
        dir.join(format!("卷{current}.md"))
    }

    /// 兼容旧签名：会话文件就是该书当前卷的正文。
    pub fn chat_file(&self, _card: &str, _chat_id: &str, title: &str) -> PathBuf {
        self.body_file(title)
    }

    /// 改名：目录跟着会话标题走。
    pub fn rename_book(&self, old: &str, new: &str) -> Result<()> {
        let from = self.book_dir(old);
        let to = self.book_dir(new);
        if !from.is_dir() || from == to || to.exists() {
            return Ok(());
        }
        if fs::rename(&from, &to).is_ok() {
            return Ok(());
        }
        // 目录被占用时逐个搬
        fs::create_dir_all(&to)?;
        let mut failed = 0usize;
        move_children(&from, &to, &mut failed)?;
        prune_empty_dirs(&from);
        Ok(())
    }

    /// 删会话：书移进 `vault/_回收站/`，不直接抹掉，随时能翻回去。
    pub fn trash_book(&self, book: &str) -> Result<bool> {
        let from = self.book_dir(book);
        if !from.is_dir() {
            return Ok(false);
        }
        let trash = self.root.join(TRASH_DIR);
        fs::create_dir_all(&trash)?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let name = from
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("未命名")
            .to_string();
        let mut to = trash.join(format!("{name} {stamp}"));
        let mut i = 2;
        while to.exists() {
            to = trash.join(format!("{name} {stamp} ({i})"));
            i += 1;
        }
        // 首选整体改名；Obsidian 常会占住目录导致改名被拒，那就逐个文件搬过去。
        if fs::rename(&from, &to).is_ok() {
            return Ok(true);
        }
        fs::create_dir_all(&to)?;
        let mut failed = 0usize;
        move_children(&from, &to, &mut failed)?;
        // 搬空的目录自底向上删掉
        prune_empty_dirs(&from);
        if failed > 0 {
            anyhow::bail!("{failed} 个文件被占用，留在原处：{}", from.display());
        }
        Ok(true)
    }

    /// 全量写入（首次导出、或重新生成某轮时用）。
    pub fn write_chat(
        &self,
        card: &str,
        chat_id: &str,
        title: &str,
        rows: &[MessageRow],
    ) -> Result<PathBuf> {
        self.ensure()?;
        self.ensure_book(title)?;
        let path = self.chat_file(card, chat_id, title);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let volume = volume_of(&path).unwrap_or(1);
        let start = rows.first().map(|r| r.created_at.as_str()).unwrap_or("");
        let end = rows.last().map(|r| r.created_at.as_str()).unwrap_or("");
        let mut out = String::new();
        out.push_str(&header(
            card,
            chat_id,
            title,
            volume,
            start,
            end,
            rows.len(),
        ));
        for row in rows {
            out.push('\n');
            out.push_str(&block(row, card));
        }
        write_atomic(&path, out.as_bytes())?;
        Ok(path)
    }

    /// 追加若干条（正常对话用）。文件不存在则退化为全量写入。
    pub fn append_rows(
        &self,
        card: &str,
        chat_id: &str,
        title: &str,
        rows: &[MessageRow],
    ) -> Result<PathBuf> {
        self.ensure()?;
        self.ensure_book(title)?;
        let path = self.chat_file(card, chat_id, title);
        if rows.is_empty() {
            return Ok(path);
        }
        if !path.exists() {
            return self.write_chat(card, chat_id, title, rows);
        }
        // 追加时顺手刷新 frontmatter 的统计字段，Dataview 的数字才不会停在第一次导出。
        let text = fs::read_to_string(&path)
            .with_context(|| format!("read vault file: {}", path.display()))?;
        let (front, body) = split_front(&text);
        let before = front_field(front, "messages")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or_else(|| parse_markdown(body).len());
        let start = match front_field(front, "start") {
            Some(v) if !v.is_empty() => v.to_string(),
            _ => parse_markdown(body)
                .first()
                .map(|r| r.created_at.clone())
                .unwrap_or_default(),
        };
        let end = rows
            .last()
            .map(|r| r.created_at.clone())
            .unwrap_or_else(|| start.clone());
        let mut out = String::new();
        out.push_str(&header(
            card,
            chat_id,
            title,
            volume_of(&path).unwrap_or(1),
            &start,
            &end,
            before + rows.len(),
        ));
        out.push_str(body);
        for row in rows {
            out.push('\n');
            out.push_str(&block(row, card));
        }
        write_atomic(&path, out.as_bytes())?;
        Ok(path)
    }

    /// 解析单个 Markdown 文件为消息块。
    pub fn parse_file(path: &Path) -> Result<Vec<MessageRow>> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("read vault file: {}", path.display()))?;
        Ok(parse_markdown(&text))
    }

    /// 扫全库（给后续索引层用）：返回 (文件, 消息块)。
    pub fn scan(&self) -> Result<Vec<(PathBuf, Vec<MessageRow>)>> {
        let mut out = Vec::new();
        if !self.root.is_dir() {
            return Ok(out);
        }
        let mut stack = vec![self.root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    // 回收站、Obsidian 配置不参与统计
                    let skip = path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .map(|n| n.starts_with('.') || n == TRASH_DIR)
                        .unwrap_or(false);
                    if !skip {
                        stack.push(path);
                    }
                } else if path.extension().and_then(|s| s.to_str()) == Some("md") {
                    if let Ok(rows) = Self::parse_file(&path) {
                        if !rows.is_empty() {
                            out.push((path, rows));
                        }
                    }
                }
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }

    // ---------- 折叠层：一书的提要 ----------

    /// 把前情提要写成 `<书>/摘要/提要.md`。
    ///
    /// 提要由主模型滚动生成，这里只负责落盘，让「一本书」在 Obsidian 里
    /// 自己说得出「前面发生了什么」。
    pub fn write_summary(
        &self,
        book: &str,
        chat_id: &str,
        upto: i64,
        updated: &str,
        content: &str,
    ) -> Result<PathBuf> {
        self.ensure_book(book)?;
        let path = self.book_dir(book).join(SUMMARY_DIR).join("提要.md");
        let text = format!(
            "---\ntype: recap\nbook: \"{}\"\nchat: \"{}\"\nup_to_message: {}\nupdated: \"{}\"\n---\n\n{}\n",
            escape(&Self::book_name(book)),
            escape(chat_id),
            upto,
            iso_time(updated),
            content.trim()
        );
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        write_atomic(&path, text.as_bytes())?;
        Ok(path)
    }

    // ---------- 反向同步：Markdown → 索引 ----------
    /// 读库里所有「正文」文件（frontmatter `type: chat`），带归属信息。
    /// 用户在 Obsidian 里改过、加过的内容，靠这个回灌进 SQLite。
    pub fn read_body_files(&self) -> Result<Vec<BodyFile>> {
        let mut out = Vec::new();
        if !self.root.is_dir() {
            return Ok(out);
        }
        let mut stack = vec![self.root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    let skip = path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .map(|n| n.starts_with('.') || n == TRASH_DIR)
                        .unwrap_or(false);
                    if !skip {
                        stack.push(path);
                    }
                } else if path.extension().and_then(|s| s.to_str()) == Some("md") {
                    let Ok(text) = fs::read_to_string(&path) else {
                        continue;
                    };
                    let (front, body) = split_front(&text);
                    // 只有剧情正文参与回灌；设定条目（type: lore）走世界书那条路
                    if front_field(front, "type") != Some("chat") {
                        continue;
                    }
                    let rows = parse_markdown(body);
                    if rows.is_empty() {
                        continue;
                    }
                    let book = path
                        .parent()
                        .and_then(|p| p.parent())
                        .and_then(|p| p.file_name())
                        .and_then(|s| s.to_str())
                        .unwrap_or_default()
                        .to_string();
                    out.push(BodyFile {
                        path,
                        chat_id: front_field(front, "chat").unwrap_or("").to_string(),
                        title: front_field(front, "title").unwrap_or("").to_string(),
                        book,
                        rows,
                    });
                }
            }
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    // ---------- 世界设定：一条条目 = 一条 SillyTavern 世界书 entry ----------

    /// 把条目写进这本书的分类目录，返回写入条数。
    /// 已存在的同名条目原地更新；用户自己加的文件不动。
    pub fn write_book(&self, book: &str, entries: &[BookEntry]) -> Result<usize> {
        let dir = self.ensure_book(book)?;
        // 已有条目按标题建索引：用户把文件挪到别的分类目录后，原地更新而不是再写一份
        let mut existing: std::collections::HashMap<String, PathBuf> =
            std::collections::HashMap::new();
        if let Ok(rows) = self.read_book_with_paths(book) {
            for (entry, path) in rows {
                existing.entry(entry.title).or_insert(path);
            }
        }
        for entry in entries {
            if let Some(path) = existing.get(&entry.title) {
                let category = path
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|s| s.to_str())
                    .unwrap_or("设定");
                let mut block = lore_block(book, category, entry);
                // 文件里手写的「## 相关」双链段不归程序管，原样接回去
                if let Ok(old) = fs::read_to_string(path) {
                    if same_ignoring_links(&block, &old) {
                        // 内容没变（或只差双链）：保留文件原样，链接和手写段落都不动
                        continue;
                    }
                    block = with_kept_links(&block, &old);
                }
                write_atomic(path, block.as_bytes())?;
                continue;
            }
            let category = safe_name(
                if entry.category.trim().is_empty() {
                    "设定"
                } else {
                    &entry.category
                },
                20,
            );
            let cat_dir = dir.join(&category);
            fs::create_dir_all(&cat_dir)?;
            let path = unique_path(&cat_dir, &safe_name(&entry.title, 60));
            write_atomic(&path, lore_block(book, &category, entry).as_bytes())?;
        }
        Ok(entries.len())
    }

    /// 读回一本书的设定条目（供导出成 SillyTavern 世界书 JSON）。
    pub fn read_book(&self, book: &str) -> Result<Vec<BookEntry>> {
        Ok(self
            .read_book_with_paths(book)?
            .into_iter()
            .map(|(entry, _)| entry)
            .collect())
    }

    fn read_book_with_paths(&self, book: &str) -> Result<Vec<(BookEntry, PathBuf)>> {
        let dir = self.book_dir(book);
        let mut out = Vec::new();
        if !dir.is_dir() {
            return Ok(out);
        }
        let mut stack = vec![dir.clone()];
        while let Some(cur) = stack.pop() {
            let Ok(entries) = fs::read_dir(&cur) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    // 正文与摘要是剧情，不是设定
                    let skip = path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .map(|n| n == BODY_DIR || n == SUMMARY_DIR)
                        .unwrap_or(false);
                    if !skip {
                        stack.push(path);
                    }
                } else if path.extension().and_then(|s| s.to_str()) == Some("md") {
                    if let Ok(text) = fs::read_to_string(&path) {
                        if let Some(parsed) = parse_lore(&text) {
                            out.push((parsed, path));
                        }
                    }
                }
            }
        }
        out.sort_by(|a, b| a.0.order.cmp(&b.0.order).then(a.0.title.cmp(&b.0.title)));
        Ok(out)
    }

    /// 书架上有什么书：(书名, 设定条目数)。只认真正的书，不把旧目录/隐藏目录算进去。
    pub fn list_books(&self) -> Result<Vec<(String, usize)>> {
        let shelf = &self.root;
        let mut out = Vec::new();
        let Ok(entries) = fs::read_dir(shelf) else {
            return Ok(out);
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            if name.starts_with('.') || name == TRASH_DIR {
                continue;
            }
            // 书里一定有正文目录或某个分类目录；旧结构（会话/书架）没有
            let is_book =
                path.join(BODY_DIR).is_dir() || CATEGORIES.iter().any(|c| path.join(c).is_dir());
            if !is_book {
                continue;
            }
            let count = self.read_book(&name).map(|v| v.len()).unwrap_or(0);
            out.push((name, count));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }
}

// ---------- 序列化 ----------

/// 正文文件的 frontmatter。字段固定下来后，Obsidian 的 Dataview 就能直接
/// 按 book / volume / start / end / messages / characters 查询和排序。
fn header(
    card: &str,
    chat_id: &str,
    title: &str,
    volume: usize,
    start: &str,
    end: &str,
    messages: usize,
) -> String {
    let book = Vault::book_name(title);
    let characters = if card.trim().is_empty() {
        "[]".to_string()
    } else {
        format!("[\"{}\"]", escape(card))
    };
    format!(
        "---\ntype: chat\nbook: \"{}\"\nchat: \"{}\"\ntitle: \"{}\"\ncard: \"{}\"\nvolume: {}\nstart: \"{}\"\nend: \"{}\"\nmessages: {}\ncharacters: {}\n---\n\n# {}\n",
        escape(&book),
        escape(chat_id),
        escape(title),
        escape(card),
        volume,
        iso_time(start),
        iso_time(end),
        messages,
        characters,
        title
    )
}

/// 时间写成 ISO（`2026-12-03T21:14:00`），Dataview 才认成日期类型。
fn iso_time(t: &str) -> String {
    let t = t.trim();
    if t.len() > 10 && t.as_bytes()[10] == b' ' {
        let mut out = String::with_capacity(t.len());
        out.push_str(&t[..10]);
        out.push('T');
        out.push_str(&t[11..]);
        out
    } else {
        t.to_string()
    }
}

/// 切出 frontmatter（含首尾 `---`）与正文；没有 frontmatter 时前半为空。
fn split_front(text: &str) -> (&str, &str) {
    let Some(rest) = text.strip_prefix("---") else {
        return ("", text);
    };
    let Some(idx) = rest.find("\n---") else {
        return ("", text);
    };
    let Some(nl) = rest[idx + 4..].find('\n') else {
        return (text, "");
    };
    let end = 3 + idx + 4 + nl + 1;
    (&text[..end], &text[end..])
}

/// 读 frontmatter 里的单个标量字段（去掉包裹的引号）。
fn front_field<'a>(front: &'a str, key: &str) -> Option<&'a str> {
    for line in front.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        if k.trim() == key {
            return Some(v.trim().trim_matches('"'));
        }
    }
    None
}

fn block(row: &MessageRow, card: &str) -> String {
    let speaker = if row.role == "assistant" { card } else { "我" };
    format!(
        "<!-- id:{} role:{} time:{} -->\n**{}**\n\n{}\n",
        row.id,
        row.role,
        row.created_at,
        speaker,
        row.content.trim_end()
    )
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// 解析：以 `<!-- id:... -->` 为块边界，跳过首行的说话人。
pub fn parse_markdown(text: &str) -> Vec<MessageRow> {
    let mut out = Vec::new();
    let mut cur: Option<(i64, String, String, String)> = None;

    for line in text.lines() {
        if let Some(rest) = line.trim_start().strip_prefix("<!-- id:") {
            if let Some(done) = cur.take() {
                out.push(finish(done));
            }
            let attrs = rest.trim_end_matches("-->").trim();
            let mut id = 0i64;
            let mut role = String::new();
            let mut time = String::new();
            for (i, part) in attrs.split_whitespace().enumerate() {
                if i == 0 {
                    id = part.parse().unwrap_or(0);
                    continue;
                }
                if let Some((k, v)) = part.split_once(':') {
                    match k {
                        "role" => role = v.to_string(),
                        "time" => time = v.to_string(),
                        _ => {}
                    }
                }
            }
            cur = Some((id, role, time, String::new()));
            continue;
        }
        if let Some(slot) = cur.as_mut() {
            slot.3.push_str(line);
            slot.3.push('\n');
        }
    }
    if let Some(done) = cur.take() {
        out.push(finish(done));
    }
    out
}

fn finish((id, role, time, body): (i64, String, String, String)) -> MessageRow {
    let mut content = body.trim().to_string();
    // 去掉开头一行 **说话人**
    if content.starts_with("**") {
        if let Some((first, rest)) = content.split_once('\n') {
            if first.trim().ends_with("**") && first.matches("**").count() == 2 {
                content = rest.trim().to_string();
            }
        }
    }
    MessageRow {
        id,
        role,
        content,
        created_at: time,
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("md.tmp");
    fs::write(&tmp, bytes).with_context(|| format!("write tmp: {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("rename to: {}", path.display()))?;
    Ok(())
}

/// 同名文件已存在时加序号，绝不覆盖别人的笔记。
fn unique_path(dir: &Path, stem: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.md"));
    if !first.exists() {
        return first;
    }
    for n in 2..1000 {
        let candidate = dir.join(format!("{stem} {n}.md"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem}-{}.md", short_hash(stem)))
}

/// 一条世界书条目的 Markdown 形态：frontmatter 保留 ST 的全部触发字段。
fn lore_block(book: &str, category: &str, entry: &BookEntry) -> String {
    let keys = serde_json::to_string(&entry.keys).unwrap_or_else(|_| "[]".into());
    let secondary = serde_json::to_string(&entry.secondary_keys).unwrap_or_else(|_| "[]".into());
    let depth = entry
        .depth
        .map(|d| d.to_string())
        .unwrap_or_else(|| "null".to_string());
    format!(
        "---\ntype: lore\nbook: \"{}\"\ncategory: \"{}\"\ntags: {}\nkeys: {}\nsecondary_keys: {}\nconstant: {}\nselective: {}\norder: {}\ndepth: {}\nenabled: {}\n---\n\n{}\n",
        escape(book),
        escape(category),
        lore_tags(category, entry),
        keys,
        secondary,
        entry.constant,
        entry.selective,
        entry.order,
        depth,
        entry.enabled,
        entry.content.trim()
    )
}

/// 世界书条目的标签：`[lore, 类目, 标题]`，Obsidian 里能直接按类目筛。
/// YAML 数组元素加引号，避免标题里的冒号/括号把 frontmatter 弄坏。
fn lore_tags(category: &str, entry: &BookEntry) -> String {
    let title = entry
        .keys
        .first()
        .map(|k| k.as_str())
        .filter(|k| !k.trim().is_empty())
        .unwrap_or(entry.title.as_str());
    let mut out = String::from("[\"lore\"");
    for tag in [category, title] {
        let tag = tag.trim();
        if tag.is_empty() || tag.contains(['"', '\n', '\r', '[', ']']) {
            continue;
        }
        out.push_str(", \"");
        out.push_str(tag);
        out.push('"');
    }
    out.push(']');
    out
}

/// 编辑距离（按字符算，中文友好）。用于实体别名归一的「差一个字」判断。
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

fn remove_empty_dirs(mut dir: Option<&std::path::Path>) {
    while let Some(d) = dir {
        if fs::read_dir(d)
            .map(|mut i| i.next().is_none())
            .unwrap_or(false)
        {
            if fs::remove_dir(d).is_err() {
                return;
            }
        } else {
            return;
        }
        dir = d.parent();
    }
}

/// 去掉正文里的 Obsidian 双链，只留显示文字：`[[灵根]]` → `灵根`，`[[a|b]]` → `b`。
/// 设定文件用双链做关系图，但进提示词时要还原成纯文本。
pub fn strip_wikilinks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("[[") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("]]") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let inner = &after[..end];
        out.push_str(inner.rsplit('|').next().unwrap_or(inner));
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

/// 快照目录名，放在库的上级目录，Obsidian 不会把它当笔记扫进来。
const SNAPSHOT_DIR: &str = "_vault_snapshots";

/// 递归复制库；跳过隐藏目录和回收站，免得快照一份备份又套一份。
fn copy_dir_skipping(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || name == "_回收站" || name == SNAPSHOT_DIR {
            continue;
        }
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if src.is_dir() {
            copy_dir_skipping(&src, &dst)?;
        } else {
            fs::copy(&src, &dst).with_context(|| format!("copy {}", src.display()))?;
        }
    }
    Ok(())
}

/// 只留最近 `keep` 份快照（目录名是 unix 秒，按名排序即按时间）。
fn prune_snapshots(dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    // 目录名是 unix 秒；按数值排，避免 "100" 排在 "1764..." 后面
    names.sort_by_key(|n| {
        n.split('-')
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0)
    });
    let keep = keep.max(1);
    while names.len() > keep {
        let oldest = names.remove(0);
        let _ = fs::remove_dir_all(dir.join(oldest));
    }
}

/// 手写关系段的标题；这一段只给人看，不进提示词。
const LINKS_HEADING: &str = "## 相关";

/// 摘掉文件末尾的「## 相关」段（读进库时用，避免双链说明混进提示词）。
fn strip_link_section(text: &str) -> &str {
    match text.find(LINKS_HEADING) {
        Some(i) if i == 0 || text[..i].ends_with('\n') => text[..i].trim_end(),
        _ => text,
    }
}

/// 只差双链、只差「相关」段时视为同一份内容 —— 这种情况不重写文件，
/// 免得把 Obsidian 里手写的链接和关系说明冲掉。
fn same_ignoring_links(new_block: &str, old_text: &str) -> bool {
    let normalize = |s: &str| -> String {
        let body = s.split_once("\n---").map(|(_, b)| b).unwrap_or(s);
        strip_wikilinks(strip_link_section(body))
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    normalize(new_block) == normalize(old_text)
}

/// 导出重写正文时，把原文件里手写的「## 相关」段接回去，避免一次导出就丢双链。
fn with_kept_links(new_block: &str, old_text: &str) -> String {
    if new_block.contains(LINKS_HEADING) {
        return new_block.to_string();
    }
    let Some(i) = old_text.find(LINKS_HEADING) else {
        return new_block.to_string();
    };
    if i != 0 && !old_text[..i].ends_with('\n') {
        return new_block.to_string();
    }
    format!("{}\n\n{}\n", new_block.trim_end(), old_text[i..].trim_end())
}

/// 解析一条世界书条目；不是 lore 文件返回 None。
fn parse_lore(text: &str) -> Option<BookEntry> {
    let rest = text.strip_prefix("---")?;
    let (front, body) = rest.split_once("\n---")?;
    let mut category = String::from("条目");
    let mut keys: Vec<String> = Vec::new();
    let mut secondary: Vec<String> = Vec::new();
    let mut constant = false;
    let mut selective = false;
    let mut order = 0i64;
    let mut depth: Option<i64> = None;
    let mut enabled = true;
    let mut is_lore = false;

    for line in front.lines() {
        let line = line.trim();
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let v = v.trim();
        let unquoted = v.trim_matches('"').replace("\\\"", "\"");
        match k.trim() {
            "type" => is_lore = unquoted == "lore",
            "category" => {
                category = if unquoted.is_empty() {
                    "条目".into()
                } else {
                    unquoted
                }
            }
            "keys" => keys = serde_json::from_str(v).unwrap_or_default(),
            "secondary_keys" => secondary = serde_json::from_str(v).unwrap_or_default(),
            "constant" => constant = v == "true",
            "selective" => selective = v == "true",
            "order" => order = v.parse().unwrap_or(0),
            "depth" => depth = v.parse().ok(),
            "enabled" => enabled = v != "false",
            _ => {}
        }
    }
    if !is_lore {
        return None;
    }

    let title = keys
        .first()
        .cloned()
        .filter(|k| !k.trim().is_empty())
        .unwrap_or_else(|| {
            body.trim()
                .chars()
                .take(12)
                .collect::<String>()
                .replace('\n', " ")
        });

    Some(BookEntry {
        title,
        category,
        keys,
        secondary_keys: secondary,
        // 双链留在库内容里，导出才能原样写回；进提示词前再剥（见 retrieval_block）
        content: strip_link_section(body.trim_start_matches('\n').trim_end()).to_string(),
        constant,
        selective,
        order,
        depth,
        enabled,
    })
}

/// 文件名安全化：保留中英文、数字、空格、下划线、短横线，其余换成 '-'。
fn safe_name(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars().take(max_chars) {
        let ok = ch.is_alphanumeric() || ch == ' ' || ch == '_' || ch == '-';
        out.push(if ok && ch != '/' && ch != '\\' {
            ch
        } else {
            '-'
        });
    }
    let trimmed = out.trim().trim_matches('-').to_string();
    if trimmed.is_empty() {
        "未命名".to_string()
    } else {
        trimmed
    }
}

/// 目录改名被占用时的退路：逐个把文件和子目录搬到目标，搬不动的留下并计数。
fn move_children(from: &Path, to: &Path, failed: &mut usize) -> Result<()> {
    let Ok(entries) = fs::read_dir(from) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if src.is_dir() {
            fs::create_dir_all(&dst)?;
            move_children(&src, &dst, failed)?;
            let _ = fs::remove_dir(&src);
        } else if fs::rename(&src, &dst).is_err() {
            // 跨盘或被占用：复制后删源，删不掉也算失败（源还在，不会丢）
            match fs::copy(&src, &dst) {
                Ok(_) => {
                    if fs::remove_file(&src).is_err() {
                        *failed += 1;
                    }
                }
                Err(_) => *failed += 1,
            }
        }
    }
    Ok(())
}

/// 自底向上删掉空目录（非空就留着）。
fn prune_empty_dirs(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            prune_empty_dirs(&path);
        }
    }
    let _ = fs::remove_dir(dir);
}

fn short_hash(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut hasher);
    hasher.finish() & 0xffff
}

/// 从「卷3.md」里取出卷号。
fn volume_of(path: &Path) -> Option<usize> {
    let stem = path.file_stem()?.to_str()?;
    let digits = stem.strip_prefix('卷')?;
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: i64, role: &str, content: &str) -> MessageRow {
        MessageRow {
            id,
            role: role.into(),
            content: content.into(),
            created_at: "2026-12-03 21:14:00".into(),
        }
    }

    #[test]
    fn round_trip_preserves_messages() {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_vault_{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        let vault = Vault::new(&p);
        vault.ensure().unwrap();

        let rows = vec![
            row(1, "user", "你还记得那件事吗？"),
            row(2, "assistant", "记得。\n\n那本你不该碰的书。"),
        ];
        let path = vault
            .write_chat("苏菲", "chat-1794867732162-1", "苏菲18", &rows)
            .unwrap();
        assert!(path.exists());
        assert!(path.to_string_lossy().contains("苏菲18"));

        let parsed = Vault::parse_file(&path).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].id, 1);
        assert_eq!(parsed[0].content, "你还记得那件事吗？");
        assert_eq!(parsed[1].role, "assistant");
        assert!(parsed[1].content.contains("那本你不该碰的书"));

        // 追加只增不改
        vault
            .append_rows(
                "苏菲",
                "chat-1794867732162-1",
                "苏菲18",
                &[row(3, "user", "晚安")],
            )
            .unwrap();
        let parsed = Vault::parse_file(&path).unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[2].content, "晚安");

        // frontmatter 要留成 Dataview 能查的形状，且追加后统计字段同步更新
        let text = fs::read_to_string(&path).unwrap();
        let (front, _) = split_front(&text);
        assert_eq!(front_field(front, "type"), Some("chat"));
        assert_eq!(front_field(front, "book"), Some("苏菲18"));
        assert_eq!(front_field(front, "chat"), Some("chat-1794867732162-1"));
        assert_eq!(front_field(front, "volume"), Some("1"));
        assert_eq!(front_field(front, "start"), Some("2026-12-03T21:14:00"));
        assert_eq!(front_field(front, "messages"), Some("3"));
        assert_eq!(front_field(front, "characters"), Some("[\"苏菲\"]"));

        let _ = fs::remove_dir_all(&p);
    }

    #[test]
    fn book_entries_round_trip() {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_shelf_{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        let vault = Vault::new(&p);
        vault.ensure().unwrap();

        let entries = vec![BookEntry {
            title: "苏菲".into(),
            category: "角色".into(),
            keys: vec!["苏菲".into(), "sophie".into()],
            secondary_keys: vec!["学院".into()],
            content: "冬堡学院的学生，怕黑。".into(),
            constant: false,
            selective: true,
            order: 100,
            depth: Some(4),
            enabled: true,
        }];
        vault.write_book("冬堡学院", &entries).unwrap();

        let path = p.join("冬堡学院").join("角色").join("苏菲.md");
        assert!(path.exists(), "分类目录应自动建好");
        assert!(
            p.join("冬堡学院").join("正文").is_dir(),
            "每本书要有正文目录"
        );
        assert!(p.join("冬堡学院").join("道具").is_dir());

        let back = vault.read_book("冬堡学院").unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].title, "苏菲");
        assert_eq!(back[0].category, "角色");
        assert_eq!(back[0].keys, vec!["苏菲", "sophie"]);
        assert_eq!(back[0].order, 100);
        assert!(back[0].content.contains("怕黑"));

        let books = vault.list_books().unwrap();
        assert_eq!(books, vec![("冬堡学院".to_string(), 1)]);

        let _ = fs::remove_dir_all(&p);
    }

    #[test]
    fn recap_lands_in_summary_dir() {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_recap_{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        let vault = Vault::new(&p);
        vault.ensure().unwrap();

        let path = vault
            .write_summary(
                "苏菲18",
                "chat-1",
                42,
                "2026-12-03 21:14:00",
                "两人从冬堡走到镇上。",
            )
            .unwrap();
        assert!(path.ends_with("摘要/提要.md") || path.ends_with("摘要\\提要.md"));

        let text = fs::read_to_string(&path).unwrap();
        let (front, body) = split_front(&text);
        assert_eq!(front_field(front, "type"), Some("recap"));
        assert_eq!(front_field(front, "book"), Some("苏菲18"));
        assert_eq!(front_field(front, "up_to_message"), Some("42"));
        assert_eq!(front_field(front, "updated"), Some("2026-12-03T21:14:00"));
        assert!(body.contains("冬堡"));

        let _ = fs::remove_dir_all(&p);
    }

    #[test]
    fn wikilinks_stay_in_store_and_strip_on_prompt() {
        let lore = "---\ntype: lore\nbook: \"苏菲18\"\ncategory: \"设定\"\nkeys: [\"灵根\"]\nsecondary_keys: []\nconstant: true\nselective: true\norder: 0\ndepth: null\nenabled: true\n---\n\n[[灵根]]分五行，[[修真境界|境界]]共九层，见 [[万界大陆]]。\n";
        let entry = parse_lore(lore).unwrap();
        // 进库时保留双链，这样导出写回文件不会丢关系
        assert_eq!(
            entry.content,
            "[[灵根]]分五行，[[修真境界|境界]]共九层，见 [[万界大陆]]。"
        );
        // 进提示词前才剥成纯文字
        assert_eq!(
            strip_wikilinks(&entry.content),
            "灵根分五行，境界共九层，见 万界大陆。"
        );
        // 没有闭合的括号原样保留，不吞字
        assert_eq!(strip_wikilinks("前 [[未闭合"), "前 [[未闭合");
    }

    #[test]
    fn manual_link_section_survives_reimport_and_reexport() {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_links_{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        let vault = Vault::new(&p);
        vault.ensure().unwrap();

        let entry = BookEntry {
            title: "灵根".into(),
            category: "设定".into(),
            keys: vec!["灵根".into()],
            secondary_keys: vec![],
            content: "灵根分五行。".into(),
            constant: true,
            selective: true,
            order: 0,
            depth: None,
            enabled: true,
        };
        vault
            .write_book("测试书", std::slice::from_ref(&entry))
            .unwrap();
        let path = vault.book_dir("测试书").join("设定").join("灵根.md");
        let mut text = fs::read_to_string(&path).unwrap();
        text.push_str("\n## 相关\n\n- [[修真境界]] — 境界进阶的前提\n");
        fs::write(&path, &text).unwrap();

        // 读进库：关系段不进 content，双链保留
        let read = vault.read_book("测试书").unwrap();
        assert_eq!(read[0].content, "灵根分五行。");

        // 再导出：手写的关系段必须还在
        vault.write_book("测试书", &read).unwrap();
        let after = fs::read_to_string(&path).unwrap();
        assert!(after.contains("## 相关"), "导出后丢掉了相关段");
        assert!(after.contains("[[修真境界]]"), "导出后丢掉了双链");
        assert!(after.contains("灵根分五行。"));

        // 正文里带双链时，导出也不能把它们抹掉
        let mut with_inline = read[0].clone();
        with_inline.content = "灵根分五行，见 [[修真境界]]。".into();
        let mut body = fs::read_to_string(&path).unwrap();
        body = body.replace("灵根分五行。", "灵根分五行，见 [[修真境界]]。");
        fs::write(&path, &body).unwrap();
        vault
            .write_book("测试书", std::slice::from_ref(&with_inline))
            .unwrap();
        let after_inline = fs::read_to_string(&path).unwrap();
        assert!(
            after_inline.contains("见 [[修真境界]]。"),
            "导出把正文里的双链抹掉了"
        );

        let _ = fs::remove_dir_all(&p);
    }

    #[test]
    fn snapshot_copies_books_and_prunes_old_ones() {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_snap_{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        let vault = Vault::new(p.join("vault"));
        vault.ensure().unwrap();
        let book = vault.book_dir("测试书").join("设定");
        fs::create_dir_all(&book).unwrap();
        fs::write(book.join("灵根.md"), "---\ntype: lore\n---\n\n灵根分五行。").unwrap();

        // 造假的三份旧快照；新的一份进来后最老的 100 被裁掉
        let snaps = p.join(SNAPSHOT_DIR);
        for old in ["100", "200", "300"] {
            fs::create_dir_all(snaps.join(old)).unwrap();
        }
        let created = vault.snapshot(3).unwrap().unwrap();
        assert!(created.join("测试书").join("设定").join("灵根.md").exists());
        assert!(!snaps.join("100").exists(), "最老的快照应被裁掉");
        assert!(snaps.join("200").exists() && snaps.join("300").exists());
        assert_eq!(
            fs::read_dir(&snaps).unwrap().flatten().count(),
            3,
            "快照数量应被裁到 keep 份"
        );

        let _ = fs::remove_dir_all(&p);
    }

    #[test]
    fn aliases_merge_into_existing_note() {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_alias_{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        let vault = Vault::new(p.join("vault"));
        vault.ensure().unwrap();
        let dir = vault.book_dir("测试书").join("角色");
        fs::create_dir_all(&dir).unwrap();

        assert!(vault
            .append_entity_fact("测试书", "角色", "维尔", "- [关系] 维尔 是 导师 #角色")
            .unwrap());
        // 前缀包含 → 并入「维尔」
        assert!(vault
            .append_entity_fact(
                "测试书",
                "角色",
                "维尔老师",
                "- [关系] 维尔老师 教 魔法 #角色"
            )
            .unwrap());
        // 两个字差一个字：保守不合并（可能是两个人），另开一份
        assert!(vault
            .append_entity_fact("测试书", "角色", "维乐", "- [身份] 维乐 是 商贩 #角色")
            .unwrap());
        let mut names: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec!["维乐.md".to_string(), "维尔.md".to_string()],
            "两字名不合并: {names:?}"
        );
        let text = fs::read_to_string(dir.join("维尔.md")).unwrap();
        assert!(text.contains("维尔老师 教 魔法"));

        // 完全不同的名字照旧新开
        assert!(vault
            .append_entity_fact("测试书", "角色", "苏菲", "- [身份] 苏菲 是 学生 #角色")
            .unwrap());
        assert!(dir.join("苏菲.md").is_file());

        let _ = fs::remove_dir_all(&p);
    }

    #[test]
    fn edit_distance_is_char_based() {
        assert_eq!(edit_distance("维尔", "维乐"), 1);
        assert_eq!(edit_distance("冬堡", "冬堡城"), 1);
        assert_eq!(edit_distance("苏菲", "苏菲儿"), 1);
        assert_eq!(edit_distance("苏菲", "维尔"), 2);
    }

    #[test]
    fn entity_facts_append_once_per_file() {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_entity_{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        let vault = Vault::new(p.join("vault"));
        vault.ensure().unwrap();

        assert!(vault
            .append_entity_fact("测试书", "角色", "苏菲", "苏菲 是 冬堡学院的学生")
            .unwrap());
        // 同一句不重复写
        assert!(!vault
            .append_entity_fact("测试书", "角色", "苏菲", "苏菲 是 冬堡学院的学生")
            .unwrap());
        assert!(vault
            .append_entity_fact("测试书", "角色", "苏菲", "苏菲 住在 冬堡")
            .unwrap());

        let path = vault.book_dir("测试书").join("角色").join("苏菲.md");
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("type: entity"));
        assert!(text.contains("category: \"角色\""));
        assert_eq!(text.matches("冬堡学院的学生").count(), 1);
        assert!(text.contains("苏菲 住在 冬堡"));
        // 实体笔记不是世界书条目，不该被当成设定读回来
        assert!(vault.read_book("测试书").unwrap().is_empty());

        let _ = fs::remove_dir_all(&p);
    }

    #[test]
    fn reclassify_moves_file_and_keeps_links() {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_reclass_{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        let vault = Vault::new(p.join("vault"));
        vault.ensure().unwrap();

        let entry = BookEntry {
            title: "灵根".into(),
            category: "设定".into(),
            keys: vec!["灵根".into()],
            secondary_keys: vec![],
            content: "灵根分五行，见 [[修真境界]]。".into(),
            constant: true,
            selective: true,
            order: 0,
            depth: None,
            enabled: true,
        };
        vault.write_book("测试书", &[entry]).unwrap();
        let text =
            fs::read_to_string(vault.book_dir("测试书").join("设定").join("灵根.md")).unwrap();
        assert!(
            text.contains("tags: [\"lore\", \"设定\", \"灵根\"]"),
            "{text}"
        );

        assert!(vault.move_to_category("测试书", "灵根", "道具").unwrap());
        let moved = vault.book_dir("测试书").join("道具").join("灵根.md");
        assert!(moved.is_file());
        assert!(!vault
            .book_dir("测试书")
            .join("设定")
            .join("灵根.md")
            .exists());
        let text = fs::read_to_string(&moved).unwrap();
        assert!(text.contains("category: \"道具\""));
        assert!(text.contains("tags: [\"lore\", \"道具\", \"灵根\"]"));
        assert!(text.contains("[[修真境界]]"), "双链不能丢");
        // 读回来还是同一条，只是类目变了
        let back = vault.read_book("测试书").unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].category, "道具");
        // 类目不在五类里就不动
        assert!(!vault
            .move_to_category("测试书", "灵根", "乱七八糟")
            .unwrap());

        let _ = fs::remove_dir_all(&p);
    }

    #[test]
    fn unsafe_names_stay_on_disk_safely() {
        assert!(!safe_name("../etc/passwd", 40).contains('/'));
        assert_ne!(safe_name("", 10), "");
        assert_eq!(safe_name("苏菲18", 10), "苏菲18");
    }

    #[test]
    fn deleted_entity_note_is_not_resurrected() {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_tomb_{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        let vault = Vault::new(p.join("vault"));
        vault.ensure().unwrap();

        assert!(vault
            .append_entity_fact("测试书", "角色", "维尔", "[关系] 维尔 是 苏菲的导师")
            .unwrap());
        let path = vault.book_dir("测试书").join("角色").join("维尔.md");
        assert!(path.is_file());

        // 用户在 Obsidian 里删掉这份档案
        fs::remove_file(&path).unwrap();
        let sync = vault.sync_note_state("测试书").unwrap();
        assert_eq!(sync.deleted, vec!["角色/维尔".to_string()]);
        assert!(sync.restored.is_empty());

        // 下一轮提取又提到维尔：不再重建，等于删除生效
        assert!(!vault
            .append_entity_fact("测试书", "角色", "维尔", "[关系] 维尔 是 苏菲的导师")
            .unwrap());
        assert!(!path.exists(), "删掉的笔记不该被复活");

        // 换一条内容也不行，墓碑是按实体而不是按句子记的
        assert!(!vault
            .append_entity_fact("测试书", "角色", "维尔", "[事件] 维尔 离开了北境")
            .unwrap());
        assert!(!path.exists());

        let _ = fs::remove_dir_all(&p);
    }

    #[test]
    fn restored_entity_note_clears_tombstone() {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_restore_{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        let vault = Vault::new(p.join("vault"));
        vault.ensure().unwrap();

        vault
            .append_entity_fact("测试书", "地点", "冬堡", "[设定] 冬堡 在 北境")
            .unwrap();
        let path = vault.book_dir("测试书").join("地点").join("冬堡.md");
        let original = fs::read_to_string(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(
            vault.sync_note_state("测试书").unwrap().deleted,
            vec!["地点/冬堡".to_string()]
        );

        // 用户自己把笔记放回来（内容照旧）
        fs::write(&path, &original).unwrap();
        let sync = vault.sync_note_state("测试书").unwrap();
        assert_eq!(sync.restored, vec!["地点/冬堡".to_string()]);
        assert!(sync.deleted.is_empty());

        // 恢复之后又能正常追加
        assert!(vault
            .append_entity_fact("测试书", "地点", "冬堡", "[设定] 冬堡 有座法师学院")
            .unwrap());
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("法师学院"), "{text}");

        let _ = fs::remove_dir_all(&p);
    }

    #[test]
    fn user_written_entity_notes_are_adopted_once() {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_adopt_{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        let vault = Vault::new(p.join("vault"));
        vault.ensure().unwrap();

        let dir = vault.book_dir("测试书").join("事件");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("雪夜.md"),
            "---\ntype: entity\ncategory: \"事件\"\n---\n\n# 雪夜\n\n## 记忆\n\n- 维尔的剑断在雪里\n",
        )
        .unwrap();

        let first = vault.sync_note_state("测试书").unwrap();
        assert_eq!(first.adopted, 1);
        assert!(first.deleted.is_empty());
        // 收编过的笔记，用户删掉也能被记账
        fs::remove_file(dir.join("雪夜.md")).unwrap();
        assert_eq!(
            vault.sync_note_state("测试书").unwrap().deleted,
            vec!["事件/雪夜".to_string()]
        );

        let _ = fs::remove_dir_all(&p);
    }
}
