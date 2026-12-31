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
use crate::types::{RelationRow, RelationWrite, ThreadRow, ThreadWrite};

/// 数据根目录下的默认库名。
pub const VAULT_DIR: &str = "vault";

pub(crate) const BODY_DIR: &str = "正文";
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

/// 「这本书被保留」的标记文件。
///
/// 程序不会删用户手写的书，但得让用户知道它为什么还在：目录里放一份说明，
/// 写清保留原因（没有会话标记 / 目录名和会话对不上）。文件以点开头，
/// Obsidian 默认不显示。
const KEEP_MARKER: &str = ".zhuo-kept.json";

/// 书目录键的最大长度（字符）。
///
/// 键的组成是「标题 slug + 会话 id」，标题那截留 80 字、会话 id 那截留 39 字，
/// 加起来正好 120。超长标题会被截断——目录名太长在 Windows 上本来也建不出来。
const BOOK_KEY_MAX: usize = 120;
/// 键里标题部分占的长度。
const BOOK_KEY_TITLE_MAX: usize = 80;
/// 键里会话 id 部分占的长度。
const BOOK_KEY_ID_MAX: usize = 39;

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

/// 书目录迁移的结果。
#[derive(Debug, Default, Clone)]
pub struct BookMigration {
    /// 已迁移的目录：旧目录名 → 新目录键。
    pub migrated: Vec<(String, String)>,
    /// 归属不明、留在原处的目录。
    pub kept: Vec<String>,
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

#[derive(Clone)]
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
    /// 角色显示名（frontmatter 的 `card`）
    pub card: String,
    /// 角色 id（frontmatter 的 `card_id`）：重建索引要靠它认卡
    pub card_id: String,
    /// 所在的书名（目录名）
    pub book: String,
    pub rows: Vec<MessageRow>,
    /// 文件指纹（mtime 毫秒 + 字节数）：H5 增量扫描据此跳过没动过的文件
    pub mtime_ms: u64,
    pub size: u64,
}

/// 一条实体笔记当前的事实行（已确认 / 待确认分开）。
///
/// 这是给前端「记忆」面板的只读视图。之前面板只能看到 `memories` 表里
/// 一整块提取文本，真正结构化的实体档案躺在 md 里，页面上一条都看不见，
/// 用户只能去 Obsidian 翻。
#[derive(Debug, Clone, Default, Serialize)]
pub struct EntityNote {
    pub category: String,
    pub name: String,
    /// `## 记忆` 区的行，形如 `[关系] 苏菲 效力于 主角 #角色`
    pub memory: Vec<String>,
    /// `## 话中` 区的行：角色说出口的话（`ZHUO_CLAIM_SPLIT` 打开后才会有）
    #[serde(default)]
    pub claims: Vec<String>,
    /// `## 待确认` 区的行
    pub pending: Vec<String>,
    /// `## 演化` 区的行：这篇笔记被合并 / 纠错 / 晋升过的轨迹
    pub evolution: Vec<String>,
}

/// 一次「自进化」整理里某篇笔记发生的动作。
#[derive(Debug, Clone, Default, Serialize)]
pub struct EvolveOutcome {
    pub category: String,
    pub name: String,
    /// 形如 `合并：「苏菲 是 学生」并入「苏菲 是 住在宿舍楼顶的学生」`
    pub actions: Vec<String>,
}

impl Vault {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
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

    /// 书里所有笔记的类目，**含「设定」桶**。给归档判定用：
    /// 新实体第一次出现时若被误判成设定，之后每轮都能靠这张表把它判回实体类目。
    /// 喂提取模型的名单仍用 `entity_index`（不含设定），别混着用。
    pub fn note_categories(&self, book: &str) -> Vec<(String, String)> {
        self.index_of(book, &["角色", "地点", "道具", "事件", "设定"])
    }

    /// 某个名字的笔记现在躺在哪个类目目录里。找不到返回 None。
    pub fn note_category(&self, book: &str, name: &str) -> Option<String> {
        let stem = safe_name(name, 60);
        let dir = self.book_dir(book);
        for cat in ["角色", "地点", "道具", "事件", "设定"] {
            if dir
                .join(safe_name(cat, 20))
                .join(format!("{stem}.md"))
                .is_file()
            {
                return Some(cat.to_string());
            }
        }
        None
    }

    /// 把实体笔记从一个类目搬到另一个：改 frontmatter 的 category 与 tags，再挪文件。
    ///
    /// 和 `move_to_category` 分开写是有意的：那个是给世界书条目用的，会把整份文件
    /// 按 lore 格式重写，实体笔记里的 `## 记忆` 会被冲掉。
    pub fn move_entity_note(&self, book: &str, name: &str, from: &str, to: &str) -> Result<bool> {
        if from == to || !CATEGORIES.contains(&to) {
            return Ok(false);
        }
        let dir = self.book_dir(book);
        let stem = safe_name(name, 60);
        let src = dir.join(safe_name(from, 20)).join(format!("{stem}.md"));
        if !src.is_file() {
            return Ok(false);
        }
        let target = dir.join(safe_name(to, 20)).join(format!("{stem}.md"));
        if target == src || target.exists() {
            return Ok(false);
        }
        let text = fs::read_to_string(&src)?;
        let next = text
            .replace(
                &format!("category: \"{}\"", escape(from)),
                &format!("category: \"{}\"", escape(to)),
            )
            .replace(
                &format!("[\"entity\", \"{}\",", escape(from)),
                &format!("[\"entity\", \"{}\",", escape(to)),
            );
        fs::create_dir_all(target.parent().unwrap_or(&dir))?;
        write_atomic(&target, next.as_bytes())?;
        fs::remove_file(&src)?;
        remove_empty_dirs(src.parent());
        self.remember_note(book, &mut self.read_state(book), format!("{to}/{stem}"))?;
        Ok(true)
    }

    /// 只收「有明确指称」的类目里的笔记名：角色 / 地点 / 道具 / 事件，字典序去重。
    ///
    /// 刻意不含「设定」：那是个兜底桶（`normalize_cat` 认不出类目时全丢进去），
    /// 里面混着角色卡自身的元信息——「第二人称」「创造模式」「NPC状态栏」
    /// 「信息面板」「当前时间」。把这些当成书里的实体名喂给提取模型，
    /// 模型会顺着继续往这个方向提，把垃圾固化成"书中的角色"。
    pub fn entity_names(&self, book: &str) -> Vec<String> {
        self.entity_index(book)
            .into_iter()
            .map(|(name, _)| name)
            .collect()
    }

    /// 书里已有实体，带所属类目：`[("苏菲", "角色"), ("冬堡", "地点")]`。
    ///
    /// 用途：归档类目（cat）不再让模型判断，改由主体查这张表。
    /// 「苏菲是学生」该进 `角色/苏菲.md` 是因为苏菲是角色，不是因为这句子
    /// 讲的是身份 —— 类目是实体的属性，不是事实的属性，模型没必要为它做一次猜测。
    ///
    /// 不含「设定」：设定不是实体，是按条目组织的内容，见 `docs/架构方案.md` 第 2.3 节。
    pub fn entity_index(&self, book: &str) -> Vec<(String, String)> {
        self.index_of(book, &["角色", "地点", "道具", "事件"])
    }

    fn index_of(&self, book: &str, cats: &[&str]) -> Vec<(String, String)> {
        let dir = self.book_dir(book);
        let mut out: Vec<(String, String)> = Vec::new();
        for cat in cats {
            let Ok(files) = fs::read_dir(dir.join(cat)) else {
                continue;
            };
            for file in files.flatten() {
                let p = file.path();
                if p.extension().and_then(|s| s.to_str()) != Some("md") {
                    continue;
                }
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    out.push((stem.to_string(), cat.to_string()));
                }
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// 列出这本书所有实体笔记及其事实行，供前端「记忆」面板展示。
    ///
    /// 只读：不碰账本、不改文件、不记墓碑 —— 纯展示用。
    pub fn list_entity_notes(&self, book: &str) -> Vec<EntityNote> {
        let dir = self.book_dir(book);
        let mut out = Vec::new();
        for cat in ["角色", "地点", "道具", "事件"] {
            let Ok(files) = fs::read_dir(dir.join(cat)) else {
                continue;
            };
            for file in files.flatten() {
                let p = file.path();
                if p.extension().and_then(|s| s.to_str()) != Some("md") {
                    continue;
                }
                let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                let Ok(text) = fs::read_to_string(&p) else {
                    continue;
                };
                let (memory, claims, pending) = split_note_sections(&text);
                if memory.is_empty() && claims.is_empty() && pending.is_empty() {
                    continue;
                }
                out.push(EntityNote {
                    category: cat.to_string(),
                    name: stem.to_string(),
                    memory,
                    claims,
                    pending,
                    evolution: split_note_evolution(&text),
                });
            }
        }
        out.sort_by(|a, b| a.category.cmp(&b.category).then(a.name.cmp(&b.name)));
        out
    }

    /// 对这本书的每篇实体笔记跑一轮「自进化」整理，返回发生了动作的笔记。
    ///
    /// 四类动作，全部是**可解释、可回滚**的文本整理，不调模型、不改正文层：
    ///
    /// 1. **晋升**：`## 待确认` 里已经能和 `## 记忆` 对上（同句或近义）的行，
    ///    说明这条已经被别处证实，直接并进记忆区，不再让读者手动点确认。
    /// 2. **合并**：`## 记忆` 内部近义重复（同一件事换个说法）只留信息量最大的
    ///    一条，其余并入它 —— 这就是演示里的「几条碎片合成一条更完整的事实」。
    /// 3. **纠错**：带 `@于` 时间戳的状态事实，同一槽位（同主谓）只留最新的
    ///    那条，旧值不再当有效事实留在记忆区。
    /// 4. **演化**：以上每一个动作都追加一行 `## 演化` 记录（带日期），
    ///    在 Obsidian 里能直接看到这篇笔记是怎么一步步变过来的。
    ///
    /// 全部动作都是幂等的：整理过的笔记再跑一遍不会产生新动作、也不会加行。
    pub fn evolve_book(&self, book: &str) -> Result<Vec<EvolveOutcome>> {
        let dir = self.book_dir(book);
        let mut out = Vec::new();
        for cat in ["角色", "地点", "道具", "事件"] {
            let Ok(files) = fs::read_dir(dir.join(cat)) else {
                continue;
            };
            for file in files.flatten() {
                let p = file.path();
                if p.extension().and_then(|s| s.to_str()) != Some("md") {
                    continue;
                }
                let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                let Ok(text) = fs::read_to_string(&p) else {
                    continue;
                };
                let (memory, pending) = split_note_facts(&text);
                if memory.is_empty() && pending.is_empty() {
                    continue;
                }
                let (kept_memory, kept_pending, actions) = evolve_note(&memory, &pending);
                if actions.is_empty() {
                    continue;
                }
                let mut next = replace_section(&text, "## 记忆", &kept_memory);
                next = replace_section(&next, PENDING_SECTION, &kept_pending);
                // 演化区：新动作放最上面（最近发生的最先看到），最多留 200 行
                let mut history = split_note_evolution(&next);
                let today = crate::freshness::today();
                let mut fresh: Vec<String> =
                    actions.iter().map(|a| format!("[{today}] {a}")).collect();
                fresh.extend(history);
                fresh.truncate(200);
                history = fresh;
                next = replace_section(&next, EVOLVE_SECTION, &history);
                self.write_entity_note(&p, stem, next)?;
                out.push(EvolveOutcome {
                    category: cat.to_string(),
                    name: stem.to_string(),
                    actions,
                });
            }
        }
        Ok(out)
    }

    /// 某条消息落在哪一卷里（`正文/卷N.md` 的 `<!-- id:N ... -->` 块头）。
    ///
    /// 引证位置要写成 `卷1#12`：卷号从这里来，找不到（比如还没落盘）就按第 1 卷算。
    pub fn volume_of_message(&self, book: &str, message_id: i64) -> usize {
        let dir = self.book_dir(book).join(BODY_DIR);
        let needle = format!("<!-- id:{message_id} ");
        let Ok(entries) = fs::read_dir(&dir) else {
            return 1;
        };
        let mut found: Option<usize> = None;
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(n) = volume_of(&path) else {
                continue;
            };
            if let Ok(text) = fs::read_to_string(&path) {
                if text.contains(&needle) {
                    found = Some(match found {
                        Some(prev) => prev.min(n),
                        None => n,
                    });
                }
            }
        }
        found.unwrap_or(1)
    }

    /// 线索账本的路径：`事件/线索.md`（B3）。
    pub fn threads_path(&self, book: &str) -> PathBuf {
        self.book_dir(book).join("事件").join(THREAD_FILE)
    }

    /// 读出一本书的线索（按文件顺序，同一线索折叠成最新状态）。
    ///
    /// 真相是 `事件/线索.md`：文件不存在或读不出来时返回空，不报错——没有线索也是正常状态。
    pub fn read_threads(&self, book: &str) -> Vec<ThreadRow> {
        match fs::read_to_string(self.threads_path(book)) {
            Ok(text) => parse_threads(&text, book),
            Err(_) => Vec::new(),
        }
    }

    /// 把一条线索写进 `事件/线索.md`。
    ///
    /// - `op = "open"`：在 `## 未了` 末尾追加 `- [承诺] 苏菲 答应 会回来 @开:第12轮`；
    ///   同一条已经 open 就不重复写（返回 [`ThreadWrite::Duplicate`]）。
    /// - `op = "close"`：只在 `## 已了` 追加一行 `… @结:第30轮`，**不删** `## 未了` 的原行；
    ///   找不到对应的未了线索 → 孤立的关闭指令，原文一字不动，返回 [`ThreadWrite::NoOpen`]。
    #[expect(
        clippy::too_many_arguments,
        reason = "kind/subject/relation/object/op/round 是线索行本身的六个字段，拆结构体反而绕"
    )]
    pub fn append_thread(
        &self,
        book: &str,
        kind: &str,
        subject: &str,
        relation: &str,
        object: &str,
        op: &str,
        round: i64,
    ) -> Result<ThreadWrite> {
        let kind = kind.trim();
        let subject = subject.trim();
        let relation = relation.trim();
        let object = object.trim();
        anyhow::ensure!(
            !kind.is_empty() && !subject.is_empty() && !object.is_empty(),
            "线索字段为空"
        );
        let dir = self.book_dir(book).join("事件");
        fs::create_dir_all(&dir)?;
        let path = dir.join(THREAD_FILE);
        let existing = fs::read_to_string(&path).unwrap_or_default();
        let text = if existing.trim().is_empty() {
            "# 线索\n\n## 未了\n\n## 已了\n".to_string()
        } else {
            existing
        };
        let current = parse_threads(&text, book);
        let key = crate::types::thread_key(kind, subject, relation, object);
        let closing = matches!(
            op.trim().to_ascii_lowercase().as_str(),
            "close" | "closed" | "关" | "关闭"
        );
        if closing {
            let Some(found) = current.iter().find(|t| t.key == key) else {
                return Ok(ThreadWrite::NoOpen);
            };
            if found.status != "open" {
                return Ok(ThreadWrite::NoOpen);
            }
            let body = render_thread_line(kind, subject, relation, object);
            let line = if round > 0 {
                format!("- {body} @结:第{round}轮")
            } else {
                format!("- {body}")
            };
            if text.lines().any(|l| l.trim() == line) {
                return Ok(ThreadWrite::Duplicate);
            }
            let next = insert_under_section(&text, THREAD_CLOSED_SECTION, &line);
            write_atomic(&path, next.as_bytes())?;
            return Ok(ThreadWrite::Closed);
        }
        if current.iter().any(|t| t.key == key && t.status == "open") {
            return Ok(ThreadWrite::Duplicate);
        }
        let body = render_thread_line(kind, subject, relation, object);
        let line = if round > 0 {
            format!("- {body} @开:第{round}轮")
        } else {
            format!("- {body}")
        };
        if text.lines().any(|l| l.trim() == line) {
            return Ok(ThreadWrite::Duplicate);
        }
        let next = insert_under_section(&text, THREAD_OPEN_SECTION, &line);
        write_atomic(&path, next.as_bytes())?;
        Ok(ThreadWrite::Opened)
    }

    /// 关系账本的路径：`事件/关系.md`（B4）。
    pub fn relations_path(&self, book: &str) -> PathBuf {
        self.book_dir(book).join("事件").join(RELATION_FILE)
    }

    /// 读出一本书的关系（同一对取文件里最后出现的那一行）。
    pub fn read_relations(&self, book: &str) -> Vec<RelationRow> {
        match fs::read_to_string(self.relations_path(book)) {
            Ok(text) => parse_relations(&text, book),
            Err(_) => Vec::new(),
        }
    }

    /// 把一对人的最新关系状态追加到 `事件/关系.md`（只追加，不删旧行；读取时最后一行生效）。
    ///
    /// 描述词先过白名单、去重、按档次排序并截到 6 个（超了丢最低档）。最新状态一字不差时
    /// 返回 [`RelationWrite::Duplicate`]，不写重复行。
    pub fn append_relation(
        &self,
        book: &str,
        a: &str,
        b: &str,
        words: &[(String, String)],
        date: &str,
    ) -> Result<RelationWrite> {
        let a = a.trim();
        let b = b.trim();
        anyhow::ensure!(
            !a.is_empty() && !b.is_empty() && a != b,
            "关系两方为空或同一人"
        );
        let words = crate::types::sanitize_relation_words(words.iter().cloned());
        anyhow::ensure!(!words.is_empty(), "关系描述词不在白名单里");
        let key = crate::types::relation_pair_key(a, b);
        if let Some(last) = self.read_relations(book).iter().find(|r| r.pair_key == key) {
            if last.descriptors == words && last.a == a && last.b == b {
                return Ok(RelationWrite::Duplicate);
            }
        }
        let dir = self.book_dir(book).join("事件");
        fs::create_dir_all(&dir)?;
        let path = dir.join(RELATION_FILE);
        let existing = fs::read_to_string(&path).unwrap_or_default();
        let mut text = if existing.trim().is_empty() {
            "# 关系\n\n".to_string()
        } else {
            existing
        };
        if !text.ends_with('\n') {
            text.push('\n');
        }
        let body = words
            .iter()
            .map(|w| format!("{}({})", w.word, w.level))
            .collect::<Vec<_>>()
            .join("、");
        let line = if date.trim().is_empty() {
            format!("- {a} ↔ {b}：{body}")
        } else {
            format!("- {a} ↔ {b}：{body} @于{}", date.trim())
        };
        text.push_str(&line);
        text.push('\n');
        write_atomic(&path, text.as_bytes())?;
        Ok(RelationWrite::Updated)
    }

    /// 书库体检（B7）：只读扫描五类问题——墓碑冲突、frontmatter 缺字段、
    /// 状态事实缺 `@于`、同槽位多条生效、已了线索正文已写明结果 / 世界状态撤销后又复活。
    /// **纯只读：不建文件、不改文件。**
    pub fn doctor(&self, book_filter: Option<&str>) -> DoctorReport {
        let mut report = DoctorReport {
            ok: true,
            files: 0,
            findings: Vec::new(),
        };
        let books: Vec<String> = match book_filter.map(|s| s.trim()).filter(|s| !s.is_empty()) {
            Some(one) => vec![one.to_string()],
            None => {
                let mut out = Vec::new();
                if let Ok(rd) = fs::read_dir(self.root()) {
                    for e in rd.flatten() {
                        let p = e.path();
                        if p.is_dir() {
                            if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                                if !name.starts_with('.') {
                                    out.push(name.to_string());
                                }
                            }
                        }
                    }
                }
                out.sort();
                out
            }
        };
        for book in books {
            let root = self.book_dir(&book);
            if !root.is_dir() {
                continue;
            }
            let rel = |p: &Path| {
                p.strip_prefix(self.root())
                    .unwrap_or(p)
                    .display()
                    .to_string()
            };
            // 1) 墓碑与文件冲突
            let state = self.read_state(&book);
            for key in &state.deleted {
                let p = root.join(format!("{key}.md"));
                if p.is_file() {
                    report.findings.push(DoctorFinding {
                        check: "tombstone".into(),
                        path: rel(&p),
                        message: format!("墓碑里记为已删，但文件又存在：{key}"),
                    });
                }
            }
            for key in &state.notes {
                let p = root.join(format!("{key}.md"));
                if !p.is_file() {
                    report.findings.push(DoctorFinding {
                        check: "tombstone".into(),
                        path: rel(&p),
                        message: format!("索引里记着这份笔记，但文件不存在：{key}"),
                    });
                }
            }
            // 2) frontmatter 缺字段；3) 状态事实缺日期；4) 同槽位多条生效
            let mut slot_map: std::collections::HashMap<(String, String), Vec<String>> =
                std::collections::HashMap::new();
            for category in CATEGORIES {
                let dir = root.join(category);
                let Ok(files) = fs::read_dir(&dir) else {
                    continue;
                };
                for file in files.flatten() {
                    let path = file.path();
                    if path.extension().and_then(|s| s.to_str()) != Some("md") {
                        continue;
                    }
                    let Ok(text) = fs::read_to_string(&path) else {
                        continue;
                    };
                    report.files += 1;
                    if let Some(rest) = text.strip_prefix("---\n") {
                        let front = rest.split_once("\n---").map(|(a, _)| a).unwrap_or("");
                        for key in ["type:", "book:", "category:", "name:", "date:", "ai-first:"] {
                            if !front.contains(key) {
                                report.findings.push(DoctorFinding {
                                    check: "frontmatter".into(),
                                    path: rel(&path),
                                    message: format!("frontmatter 缺少字段 {key}"),
                                });
                            }
                        }
                    } else {
                        report.findings.push(DoctorFinding {
                            check: "frontmatter".into(),
                            path: rel(&path),
                            message: "缺少 frontmatter".into(),
                        });
                    }
                    let mut in_memory = false;
                    for line in text.lines() {
                        let t = line.trim();
                        if t.starts_with("## ") {
                            in_memory = t == "## 记忆";
                            continue;
                        }
                        if !in_memory || !t.starts_with("- ") || crate::freshness::is_voided(line) {
                            continue;
                        }
                        let body = t.trim_start_matches("- ").trim();
                        if crate::vault::perspective_of(line) == Some("瞒") {
                            continue;
                        }
                        if body.starts_with("[状态]")
                            && !body.contains("@于")
                            && !body.contains("@恒")
                            && !body.contains("@源:")
                        {
                            report.findings.push(DoctorFinding {
                                check: "state_no_date".into(),
                                path: rel(&path),
                                message: format!("状态事实缺 @于 日期：{body}"),
                            });
                        }
                        if let Some(rest) = body.strip_prefix('[') {
                            if let Some((_ty, tail)) = rest.split_once("] ") {
                                let fields: Vec<&str> = tail.split_whitespace().collect();
                                if fields.len() >= 3 {
                                    let s = fields[0].to_string();
                                    let r = fields[1].to_string();
                                    let o = fields[2].to_string();
                                    let entry = slot_map.entry((s, r)).or_default();
                                    if !entry.contains(&o) {
                                        entry.push(o);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            for ((s, r), objs) in slot_map {
                if objs.len() > 1 {
                    report.findings.push(DoctorFinding {
                        check: "duplicate_slot".into(),
                        path: rel(&root),
                        message: format!("同槽位有多条生效：{s} {r} → {}", objs.join(" / ")),
                    });
                }
            }
            // 5a) 线索还开着，但正文已经写明结果
            let open_threads: Vec<ThreadRow> = self
                .read_threads(&book)
                .into_iter()
                .filter(|t| t.status == "open")
                .collect();
            if !open_threads.is_empty() {
                let body_dir = root.join("正文");
                if let Ok(files) = fs::read_dir(&body_dir) {
                    let mut corpus = String::new();
                    for file in files.flatten() {
                        if file.path().extension().and_then(|s| s.to_str()) == Some("md") {
                            if let Ok(t) = fs::read_to_string(file.path()) {
                                corpus.push_str(&t);
                                corpus.push('\n');
                            }
                        }
                    }
                    for t in &open_threads {
                        if corpus.contains(&t.object)
                            && ["已经", "找到了", "回来了", "查明", "完成了"]
                                .iter()
                                .any(|w| corpus.contains(w))
                        {
                            report.findings.push(DoctorFinding {
                                check: "thread_resolved".into(),
                                path: rel(&self.threads_path(&book)),
                                message: format!(
                                    "线索还开着，但正文似乎已写明结果：{} {}",
                                    t.subject, t.object
                                ),
                            });
                        }
                    }
                }
            }
            // 5b) 世界状态撤销后又复活：撤销行之后又出现了同样的值
            if let Ok(world_text) = fs::read_to_string(self.world_state_path(&book)) {
                let mut voided_values: Vec<(String, String, String)> = Vec::new();
                let mut undone_slots: Vec<(String, String)> = Vec::new();
                for line in world_text.lines() {
                    let clean = crate::freshness::strip_void(line);
                    let Some(parsed) = parse_world_line(&clean) else {
                        continue;
                    };
                    let slot = (parsed.subject.clone(), parsed.slot.clone());
                    if let (Some(v), true) = (&parsed.value, crate::freshness::is_voided(line)) {
                        voided_values.push((
                            parsed.subject.clone(),
                            parsed.slot.clone(),
                            v.clone(),
                        ));
                    }
                    if parsed.value.is_none() && !crate::freshness::is_voided(line) {
                        undone_slots.push(slot.clone());
                    }
                    if let Some(v) = &parsed.value {
                        if !crate::freshness::is_voided(line)
                            && undone_slots.contains(&slot)
                            && voided_values.iter().any(|(s, k, old)| {
                                s == &parsed.subject && k == &parsed.slot && old == v
                            })
                        {
                            report.findings.push(DoctorFinding {
                                check: "world_revived".into(),
                                path: rel(&self.world_state_path(&book)),
                                message: format!(
                                    "{}·{} 撤销后又复活为旧值：{v}",
                                    parsed.subject, parsed.slot
                                ),
                            });
                        }
                    }
                }
            }
        }
        report.ok = report.findings.is_empty();
        report
    }

    /// 正史路径：书根目录 `正史.md`（B7）。
    pub fn history_path(&self, book: &str) -> PathBuf {
        self.book_dir(book).join("正史.md")
    }

    /// 读正史；没有返回 None（纯只读）。
    pub fn read_history(&self, book: &str) -> Option<String> {
        fs::read_to_string(self.history_path(book))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// 写正史（手动生成或手改覆盖）。
    pub fn write_history(&self, book: &str, text: &str) -> Result<()> {
        let dir = self.book_dir(book);
        fs::create_dir_all(&dir)?;
        let body = format!("# 正史\n\n{}\n", text.trim());
        write_atomic(&self.history_path(book), body.as_bytes())
    }

    /// 读完一本书的已了线索条数（B7：正史生成门槛 ≥3）。
    pub fn closed_thread_count(&self, book: &str) -> usize {
        self.read_threads(book)
            .into_iter()
            .filter(|t| t.status == "closed")
            .count()
    }

    /// 世界状态流水的路径：`事件/世界状态.md`（B6）。
    pub fn world_state_path(&self, book: &str) -> PathBuf {
        self.book_dir(book).join("事件").join(WORLD_FILE)
    }

    /// 只读：按轮次折出当前世界状态。文件不存在就返回空，**绝不创建或修改文件**。
    pub fn read_world_state(&self, book: &str) -> Vec<WorldStateRow> {
        match fs::read_to_string(self.world_state_path(book)) {
            Ok(text) => fold_world_state(&text),
            Err(_) => Vec::new(),
        }
    }

    /// 追加一条世界状态变化：`- @第{round}轮 苏菲.位置 = 冬堡`。
    /// 当前值一样就不重复写（返回 false）。
    pub fn append_world_delta(
        &self,
        book: &str,
        round: i64,
        subject: &str,
        slot: &str,
        value: &str,
    ) -> Result<bool> {
        let subject = subject.trim();
        let slot = slot.trim();
        let value = value.trim();
        anyhow::ensure!(
            !subject.is_empty() && !slot.is_empty() && !value.is_empty(),
            "世界状态字段为空"
        );
        anyhow::ensure!(round > 0, "世界状态轮次必须大于 0");
        if self
            .read_world_state(book)
            .iter()
            .any(|r| r.subject == subject && r.slot == slot && r.value == value)
        {
            return Ok(false);
        }
        let dir = self.book_dir(book).join("事件");
        fs::create_dir_all(&dir)?;
        let path = dir.join(WORLD_FILE);
        let existing = fs::read_to_string(&path).unwrap_or_default();
        let mut text = if existing.trim().is_empty() {
            "# 世界状态\n\n".to_string()
        } else {
            existing
        };
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&format!("- @第{round}轮 {subject}.{slot} = {value}\n"));
        write_atomic(&path, text.as_bytes())?;
        Ok(true)
    }

    /// 重生成撤销（B6）：把 `from_round` 及之后的世界状态行打上 `@废:<reason>`，
    /// 并为受影响的槽位追加一行 `- @第{at_round}轮 苏菲.位置 ← 撤销（第{from_round}轮重写）`。
    /// 只追加不删行；返回被打上作废标记的行数。
    pub fn void_world_from_round(
        &self,
        book: &str,
        from_round: i64,
        at_round: i64,
        reason: &str,
    ) -> Result<usize> {
        let path = self.world_state_path(book);
        let Ok(existing) = fs::read_to_string(&path) else {
            return Ok(0); // 只读语义：文件不存在不创建
        };
        if existing.trim().is_empty() {
            return Ok(0);
        }
        let mut next_lines: Vec<String> = Vec::new();
        let mut slots: Vec<(String, String)> = Vec::new();
        let mut marked = 0usize;
        for line in existing.lines() {
            if let Some(parsed) = parse_world_line(line) {
                if parsed.round >= from_round && !crate::freshness::is_voided(line) {
                    if parsed.value.is_some()
                        && !slots
                            .iter()
                            .any(|(s, k)| s == &parsed.subject && k == &parsed.slot)
                    {
                        slots.push((parsed.subject.clone(), parsed.slot.clone()));
                    }
                    next_lines.push(crate::freshness::mark_void(line, reason));
                    marked += 1;
                    continue;
                }
            }
            next_lines.push(line.to_string());
        }
        if marked == 0 && slots.is_empty() {
            return Ok(0);
        }
        for (subject, slot) in slots {
            let undo = format!("- @第{at_round}轮 {subject}.{slot} ← 撤销（第{from_round}轮重写）");
            if !next_lines.iter().any(|l| l.trim() == undo) {
                next_lines.push(undo);
            }
        }
        let mut text = next_lines.join("\n");
        if !text.ends_with('\n') {
            text.push('\n');
        }
        write_atomic(&path, text.as_bytes())?;
        Ok(marked)
    }

    /// 重生成撤销（B6）：实体笔记里由这条消息派生的事实行打上 `@废:<reason>`。
    /// 认两种线索：`@证:…#{message_id}「…」`，或行里包含某条被作废记忆的正文。
    pub fn void_entity_notes_for(
        &self,
        book: &str,
        reason: &str,
        message_id: i64,
        summaries: &[String],
    ) -> Result<usize> {
        if summaries.is_empty() && message_id <= 0 {
            return Ok(0);
        }
        let root = self.book_dir(book);
        let mut changed = 0usize;
        let marker = format!("#{message_id}「");
        for category in CATEGORIES {
            let dir = root.join(category);
            let Ok(files) = fs::read_dir(&dir) else {
                continue;
            };
            for file in files.flatten() {
                let path = file.path();
                if path.extension().and_then(|s| s.to_str()) != Some("md") {
                    continue;
                }
                let Ok(text) = fs::read_to_string(&path) else {
                    continue;
                };
                let mut any = false;
                let mut out: Vec<String> = Vec::new();
                for line in text.lines() {
                    let trimmed = line.trim();
                    let hit = trimmed.starts_with("- ")
                        && !crate::freshness::is_voided(trimmed)
                        && ((trimmed.contains("@证:") && trimmed.contains(&marker))
                            || summaries
                                .iter()
                                .any(|s| !s.trim().is_empty() && trimmed.contains(s.trim())));
                    if hit {
                        out.push(crate::freshness::mark_void(line, reason));
                        any = true;
                        changed += 1;
                    } else {
                        out.push(line.to_string());
                    }
                }
                if any {
                    let mut next = out.join("\n");
                    if text.ends_with('\n') {
                        next.push('\n');
                    }
                    write_atomic(&path, next.as_bytes())?;
                }
            }
        }
        Ok(changed)
    }

    /// 把一条事实追加到实体笔记（`角色/苏菲.md`、`地点/冬堡.md` 这类）。
    ///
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
        let (category_dir, name, stem, path) = self.entity_target(book, category, name);
        let key = format!("{category_dir}/{stem}");
        let mut state = self.read_state(book);
        if state.deleted.iter().any(|k| k == &key) {
            tracing::debug!("[vault] 实体笔记已被删除，跳过重建: {book}/{key}");
            return Ok(false);
        }
        let bullet = format!("- {line}");
        if path.is_file() {
            let text = fs::read_to_string(&path)?;
            // 顺序很重要：先试「从待确认升级」。确认行和待确认行字面可能完全一样
            // （同一条事实、同一个类型标签），若先做整行查重会直接 return，
            // 那行就永远卡在待确认区里升不上来。
            //
            // 之前以「待确认」落过同一句，这一轮模型抄到了原文证据：把它从
            // 待确认区提到记忆区。少了这一步，待确认的行永远不会升级，
            // 后面每轮都会被去重拦下，读者只能自己手动搬。
            if let Some(next) = promote_from_pending(&text, &bullet, line) {
                self.write_entity_note(&path, &name, next)?;
                self.remember_note(book, &mut state, key)?;
                return Ok(true);
            }
            if text.contains(&bullet)
                || contains_same_fact(&text, line)
                || contains_near_fact(&text, line)
            {
                return Ok(false);
            }
            let mut next = text.trim_end().to_string();
            next.push('\n');
            next.push_str(&bullet);
            next.push('\n');
            self.write_entity_note(&path, &name, next)?;
            self.remember_note(book, &mut state, key)?;
            return Ok(true);
        }
        let body = format!(
            "---\ndate: {}\ntype: entity\nai-first: true\nbook: \"{}\"\ncategory: \"{}\"\ntags: [\"entity\", \"{}\", \"{}\"]\nname: \"{}\"\naliases: []\n---\n\n# {}\n\n## For future agent\n本页是《{}》里的{}实体「{}」：记它的身份、关系与状态。状态类事实带 `@于日期`，读到较早日期请以后一条为准；带 `@源:…` 的以出处原文为准。\n\n## 记忆\n\n{}\n",
            crate::freshness::today(),
            escape(book),
            escape(&category_dir),
            escape(&category_dir),
            escape(&name),
            escape(&name),
            name,
            escape(book),
            escape(category),
            escape(&name),
            bullet
        );
        self.write_entity_note(&path, &name, body)?;
        self.remember_note(book, &mut state, key)?;
        Ok(true)
    }

    /// 把一条「话中」追加到实体笔记的 `## 话中` 区块（老笔记没有这一段就新建）。
    ///
    /// 与 `append_entity_fact` 完全分开：话中只进 `## 话中`，永不进 `## 记忆`、
    /// 永不进 FTS；同一句话重复写会被整行去重拦下。返回 false = 已存在 / 已墓碑。
    pub fn append_entity_claim(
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
        let (category_dir, name, stem, path) = self.entity_target(book, category, name);
        let key = format!("{category_dir}/{stem}");
        let mut state = self.read_state(book);
        if state.deleted.iter().any(|k| k == &key) {
            return Ok(false);
        }
        let bullet = format!("- {line}");
        if path.is_file() {
            let text = fs::read_to_string(&path)?;
            if text.lines().any(|l| l.trim() == bullet) {
                return Ok(false);
            }
            let next = insert_claim_line(&text, &bullet);
            self.write_entity_note(&path, &name, next)?;
            self.remember_note(book, &mut state, key)?;
            return Ok(true);
        }
        let body = format!(
            "---\ndate: {}\ntype: entity\nai-first: true\nbook: \"{}\"\ncategory: \"{}\"\ntags: [\"entity\", \"{}\", \"{}\"]\nname: \"{}\"\naliases: []\n---\n\n# {}\n\n## For future agent\n本页是《{}》里的{}实体「{}」：记它的身份、关系与状态。`## 记忆` 是发生过的事；`## 话中` 只是角色说出口的话，不等于事实。\n\n## 记忆\n\n## 话中\n\n{}\n",
            crate::freshness::today(),
            escape(book),
            escape(&category_dir),
            escape(&category_dir),
            escape(&name),
            escape(&name),
            name,
            escape(book),
            escape(category),
            escape(&name),
            bullet
        );
        self.write_entity_note(&path, &name, body)?;
        self.remember_note(book, &mut state, key)?;
        Ok(true)
    }

    /// 待确认的事实落进同一条笔记的 `## 待确认` 区块。
    ///
    /// 模型报了一条事实、却没抄到对得上的原文（q 空或对不上），置信度记「中」。
    /// 以前 `write_entity_notes` 对这类直接 `continue`：实测每轮 3 条里有 2 条是
    /// 中置信，等于三分之二的产出白跑，下一轮还要把同一段重新抽一遍。
    /// 独立区块让它可见、可筛，又不污染「记忆」里的确定事实。
    pub fn append_entity_pending(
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
        let (category_dir, name, stem, path) = self.entity_target(book, category, name);
        let key = format!("{category_dir}/{stem}");
        let mut state = self.read_state(book);
        if state.deleted.iter().any(|k| k == &key) {
            tracing::debug!("[vault] 实体笔记已被删除，跳过重建: {book}/{key}");
            return Ok(false);
        }
        let text = if path.is_file() {
            fs::read_to_string(&path)?
        } else {
            format!(
                "---\ndate: {}\ntype: entity\nai-first: true\nbook: \"{}\"\ncategory: \"{}\"\ntags: [\"entity\", \"{}\", \"{}\"]\nname: \"{}\"\naliases: []\n---\n\n# {}\n\n## For future agent\n本页是《{}》里的{}实体「{}」：记它的身份、关系与状态。状态类事实带 `@于日期`；带 `@源:…` 的以出处原文为准。\n\n## 记忆\n",
                crate::freshness::today(),
                escape(book),
                escape(&category_dir),
                escape(&category_dir),
                escape(&name),
                escape(&name),
                name,
                escape(book),
                escape(&category_dir),
                escape(&name)
            )
        };
        // 待确认和已确认共用一套去重键：同一条事实被确认之后，旧的待确认行不会
        // 再把确认版挤掉，反之亦然 —— 库里永远只有一句话。
        if contains_same_fact(&text, line) || contains_near_fact(&text, line) {
            return Ok(false);
        }
        let bullet = format!("- {line}");
        let next = insert_under_section(&text, PENDING_SECTION, &bullet);
        self.write_entity_note(&path, &name, next)?;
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
            if category == BODY_DIR
                || category == SUMMARY_DIR
                || category == TRASH_DIR
                || category.starts_with('.')
            {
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

    /// 读笔记 frontmatter 里声明的别名（`aliases` / `alias` / `别名` 三种键名都认）。
    ///
    /// 写法兼容 Obsidian 的列表与手写逗号：
    /// `aliases: ["小苏", "师姐"]`、`alias: 小苏, 师姐`、`别名: 小苏、师姐`。
    /// 只在 frontmatter 区里找，正文提到「别名」两个字不算。
    pub fn parse_aliases(text: &str) -> Vec<String> {
        const MAX_ALIASES: usize = 8;
        let Some(rest) = text.strip_prefix("---") else {
            return Vec::new();
        };
        let Some(end) = rest.find("\n---") else {
            return Vec::new();
        };
        for line in rest[..end].lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            if !matches!(key.trim(), "aliases" | "alias" | "别名") {
                continue;
            }
            let value = value.trim().trim_start_matches('[').trim_end_matches(']');
            let mut out: Vec<String> = Vec::new();
            for part in value.split([',', '，', '、', ';', '；']) {
                let part = part
                    .trim()
                    .trim_matches(|c| matches!(c, '"' | '\'' | '“' | '”'));
                if !part.is_empty() && !out.iter().any(|a| a == part) {
                    out.push(part.to_string());
                }
                if out.len() >= MAX_ALIASES {
                    break;
                }
            }
            return out;
        }
        Vec::new()
    }

    /// 定一个实体的落点：同一个名字在整本书里只该有一页。
    ///
    /// 先看本类目有没有这张笔记；本类目没有，再去别的类目找同名/别名页，
    /// 找到就沿用那一页。以前只看本类目，于是「苏菲 喜欢 糖葫芦」（喜好）
    /// 和「苏菲 住在 冬堡」（设定）会长成 角色/苏菲.md 与 设定/苏菲.md
    /// 两份，同一个人分居两处，翻书的人得自己拼。类别只是文件夹，人只有一位。
    ///
    /// 返回 `(类目目录名, 笔记名, 文件名主干, 文件路径)`。
    fn entity_target(
        &self,
        book: &str,
        category: &str,
        name: &str,
    ) -> (String, String, String, PathBuf) {
        let category_dir = safe_name(category, 20);
        let dir = self.book_dir(book).join(&category_dir);
        let _ = fs::create_dir_all(&dir);
        let name = self
            .resolve_note_name(&dir, name)
            .unwrap_or_else(|| name.to_string());
        let stem = safe_name(&name, 60);
        let path = dir.join(format!("{stem}.md"));
        if path.is_file() {
            return (category_dir, name, stem, path);
        }
        // 本类目还没有这张笔记：别的类目里已经有人叫这个名字，就别再开第二份。
        // 顺序按 CATEGORIES 走（角色在最前），同名的几份里优先认「角色」那一页。
        let base = self.book_dir(book);
        for cat in CATEGORIES {
            if cat == category_dir.as_str() {
                continue;
            }
            let other = base.join(cat);
            if !other.is_dir() {
                continue;
            }
            let Some(found) = self.resolve_note_name(&other, name.trim()) else {
                continue;
            };
            let found_stem = safe_name(&found, 60);
            let found_path = other.join(format!("{found_stem}.md"));
            if found_path.is_file() {
                return (cat.to_string(), found, found_stem, found_path);
            }
        }
        (category_dir, name, stem, path)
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

    /// 一本书的目录：vault/<书键>
    ///
    /// 入参是**书键**（`标题_会话id`），不是裸标题。
    pub fn book_dir(&self, book: &str) -> PathBuf {
        let book = if book.trim().is_empty() {
            "未命名"
        } else {
            book
        };
        self.root.join(safe_name(book, BOOK_KEY_MAX))
    }

    /// 书目录键：标题 slug + 会话 id。
    ///
    /// 旧结构只用标题当目录名，同名会话（用户重开一个同名对话）会挤进同一个目录，
    /// 后写的会话直接覆盖先写的消息——剧情凭空消失。现在键里带上会话 id，
    /// 每条会话各自成书，互不干扰。
    ///
    /// 没有会话 id 时（还没落库的草稿）退回纯标题。
    pub fn book_key(title: &str, chat_id: &str) -> String {
        let title = if title.trim().is_empty() {
            "未命名"
        } else {
            title.trim()
        };
        let chat = chat_id.trim();
        if chat.is_empty() {
            return safe_name(title, BOOK_KEY_MAX);
        }
        let head = safe_name(title, BOOK_KEY_TITLE_MAX);
        let mut tail = safe_name(chat, BOOK_KEY_ID_MAX);
        // 键尾不能是 '-'：目录名会再过一次 safe_name，尾部的 '-' 会被削掉，
        // 键和目录名就对不上了。
        while tail.ends_with('-') {
            tail.pop();
        }
        if tail.is_empty() {
            return head;
        }
        format!("{head}_{tail}")
    }

    /// 迁移前的纯标题目录名。
    ///
    /// 只在两处用：认领旧目录（`migrate_book_dirs`）、反向导入时的旧键兜底。
    pub fn legacy_book_name(title: &str) -> String {
        let title = if title.trim().is_empty() {
            "未命名"
        } else {
            title.trim()
        };
        safe_name(title, 40)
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
    pub fn chat_file(&self, _card: &str, chat_id: &str, title: &str) -> PathBuf {
        self.body_file(&Self::book_key(title, chat_id))
    }

    /// 改名：目录跟着会话标题走。
    ///
    /// 目录名里带着会话 id，所以改名只在标题那一截上动：
    /// `标题_会话id` → `新标题_会话id`。旧结构（纯标题目录）也一并认。
    pub fn rename_book(&self, old: &str, new: &str, chat_id: &str) -> Result<()> {
        let to = self.book_dir(&Self::book_key(new, chat_id));
        // 优先搬新键目录；还没迁移的旧目录（纯标题）也算数
        let from = {
            let keyed = self.book_dir(&Self::book_key(old, chat_id));
            if keyed.is_dir() {
                keyed
            } else {
                let legacy = self.book_dir(&Self::legacy_book_name(old));
                if legacy.is_dir() {
                    legacy
                } else {
                    keyed
                }
            }
        };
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
    ///
    /// `card` 是角色显示名（写进 frontmatter 给人看），`card_id` 是角色 id
    /// （写进 frontmatter 给程序看：数据库丢了以后要靠它重建索引）。
    pub fn write_chat(
        &self,
        card: &str,
        card_id: &str,
        chat_id: &str,
        title: &str,
        rows: &[MessageRow],
    ) -> Result<PathBuf> {
        self.ensure()?;
        let key = Self::book_key(title, chat_id);
        self.ensure_book(&key)?;
        let path = self.body_file(&key);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        // 文件已经存在时先问一句归属：这是别人的书，不能整份盖掉
        if path.exists() {
            self.ensure_same_chat(&path, chat_id)?;
        }
        let volume = volume_of(&path).unwrap_or(1);
        let start = rows.first().map(|r| r.created_at.as_str()).unwrap_or("");
        let end = rows.last().map(|r| r.created_at.as_str()).unwrap_or("");
        let mut out = String::new();
        out.push_str(&header(
            card,
            card_id,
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
        card_id: &str,
        chat_id: &str,
        title: &str,
        rows: &[MessageRow],
    ) -> Result<PathBuf> {
        self.ensure()?;
        let key = Self::book_key(title, chat_id);
        self.ensure_book(&key)?;
        let path = self.body_file(&key);
        if rows.is_empty() {
            return Ok(path);
        }
        if !path.exists() {
            return self.write_chat(card, card_id, chat_id, title, rows);
        }
        // 追加时顺手刷新 frontmatter 的统计字段，Dataview 的数字才不会停在第一次导出。
        let text = fs::read_to_string(&path)
            .with_context(|| format!("read vault file: {}", path.display()))?;
        // 归属校验：这份正文属于别的会话，不能接着往里写。
        // 写错了不会丢消息，但会把两条剧情搅进同一本书里，越滚越乱。
        self.ensure_same_chat_text(&text, chat_id, &path)?;
        let (front, body) = split_front(&text);
        let parsed = parse_markdown(body);
        // 按 id 判重：正文块的 id 就是消息 id，同一个 id 已经在盘上就不再写第二遍。
        // 以前是闭眼追加，一次失败重放就会在 md 里留下重复块，反向导入时又被当成
        // 新消息写回库 —— 越同步越脏。
        //
        // 判重只看**这一本书**（= 这一条会话）里的 id：不同会话的消息 id 可以重号，
        // 各写各的，互不相干。
        let existing: std::collections::HashSet<i64> = parsed
            .iter()
            .map(|row| row.id)
            .filter(|id| *id > 0)
            .collect();
        let pending: Vec<&MessageRow> = rows
            .iter()
            .filter(|row| row.id <= 0 || !existing.contains(&row.id))
            .collect();
        if pending.is_empty() {
            return Ok(path); // 这一批已经全在盘上了，不重写文件
        }
        let before = front_field(front, "messages")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(parsed.len());
        let start = match front_field(front, "start") {
            Some(v) if !v.is_empty() => v.to_string(),
            _ => parsed
                .first()
                .map(|r| r.created_at.clone())
                .unwrap_or_default(),
        };
        let end = pending
            .last()
            .map(|r| r.created_at.clone())
            .unwrap_or_else(|| start.clone());
        let mut out = String::new();
        out.push_str(&header(
            card,
            card_id,
            chat_id,
            title,
            volume_of(&path).unwrap_or(1),
            &start,
            &end,
            before + pending.len(),
        ));
        out.push_str(body);
        for row in pending {
            out.push('\n');
            out.push_str(&block(row, card));
        }
        write_atomic(&path, out.as_bytes())?;
        Ok(path)
    }

    /// 校验这份正文是不是这条会话的。frontmatter 里的 `chat` 为空视为无主（老文件），
    /// 有值且不是本会话就拒绝写入。
    fn ensure_same_chat(&self, path: &Path, chat_id: &str) -> Result<()> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("read vault file: {}", path.display()))?;
        self.ensure_same_chat_text(&text, chat_id, path)
    }

    fn ensure_same_chat_text(&self, text: &str, chat_id: &str, path: &Path) -> Result<()> {
        let (front, _) = split_front(text);
        let owner = front_field(front, "chat").unwrap_or("").trim();
        if !owner.is_empty() && owner != chat_id {
            anyhow::bail!(
                "Markdown 书 {} 属于会话 {owner}，拒绝把会话 {chat_id} 的消息写进去",
                path.display()
            );
        }
        Ok(())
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
    ///
    /// 入参是会话标题 + 会话 id：目录键由两者拼出来，和正文目录是同一本。
    pub fn write_summary(
        &self,
        title: &str,
        chat_id: &str,
        upto: i64,
        updated: &str,
        content: &str,
    ) -> Result<PathBuf> {
        let key = Self::book_key(title, chat_id);
        self.ensure_book(&key)?;
        let path = self.book_dir(&key).join(SUMMARY_DIR).join("提要.md");
        let text = format!(
            "---\ntype: recap\nbook: \"{}\"\nchat: \"{}\"\nup_to_message: {}\nupdated: \"{}\"\n---\n\n{}\n",
            escape(&key),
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

    /// 把前情提要与分章提要一起写成 `<书>/摘要/提要.md`（§5.1 分章提要文件化）。
    ///
    /// 正文是滚动提要，`## 分章` 下每行一章「消息 a~b：内容」。
    /// 分章以前只活在 chat.db 里，删库重建会退化成一句话；
    /// 落在文件上，重建时能一章一章认回库里。
    pub fn write_summary_with_chapters(
        &self,
        title: &str,
        chat_id: &str,
        upto: i64,
        updated: &str,
        content: &str,
        chapters: &[(i64, i64, String)],
    ) -> Result<PathBuf> {
        let key = Self::book_key(title, chat_id);
        self.ensure_book(&key)?;
        let path = self.book_dir(&key).join(SUMMARY_DIR).join("提要.md");
        let mut body = content.trim().to_string();
        if !chapters.is_empty() {
            body.push_str("\n\n## 分章\n");
            for (a, b, text) in chapters {
                body.push_str(&format!("- 消息 {a}~{b}：{}\n", text.trim()));
            }
        }
        let text = format!(
            "---\ntype: recap\nbook: \"{}\"\nchat: \"{}\"\nup_to_message: {}\nupdated: \"{}\"\n---\n\n{}\n",
            escape(&key),
            escape(chat_id),
            upto,
            iso_time(updated),
            body
        );
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        write_atomic(&path, text.as_bytes())?;
        Ok(path)
    }

    /// 读这本书文件里的分章提要（`摘要/提要.md` 的 `## 分章` 小节），
    /// 供删库重建时把章节认回库里。文件里没有就空。
    pub fn read_chapters(&self, book: &str) -> Vec<(i64, i64, String)> {
        let path = self.book_dir(book).join(SUMMARY_DIR).join("提要.md");
        let Ok(text) = fs::read_to_string(path) else {
            return Vec::new();
        };
        let (_, body) = split_front(&text);
        let mut out: Vec<(i64, i64, String)> = Vec::new();
        let mut in_section = false;
        for line in body.lines() {
            let l = line.trim();
            if l == "## 分章" {
                in_section = true;
                continue;
            }
            if in_section && l.starts_with("## ") {
                break;
            }
            if !in_section {
                continue;
            }
            let Some(rest) = l.strip_prefix("- 消息 ") else {
                continue;
            };
            let Some((range, content)) = rest.split_once('：') else {
                continue;
            };
            let Some((a, b)) = range.split_once('~') else {
                continue;
            };
            let (Ok(a), Ok(b)) = (a.trim().parse::<i64>(), b.trim().parse::<i64>()) else {
                continue;
            };
            if a <= b && !content.trim().is_empty() {
                out.push((a, b, content.trim().to_string()));
            }
        }
        out
    }

    /// 读这本书的提要（`摘要/提要.md` 的正文，不含 `## 分章` 小节），没有就 None。
    ///
    /// 重建长期记忆时用：提要在 Markdown 里是「上一段发生了什么」的摘要，
    /// 库里的对应行是 `提要：…`，两边对得上才算重建完整。
    pub fn read_summary(&self, book: &str) -> Option<String> {
        let path = self.book_dir(book).join(SUMMARY_DIR).join("提要.md");
        let text = fs::read_to_string(path).ok()?;
        let (_, body) = split_front(&text);
        let body = body.split("\n## 分章").next().unwrap_or("").trim();
        if body.is_empty() {
            None
        } else {
            Some(body.to_string())
        }
    }

    // ---------- 图（C7/C8） ----------

    /// 这本书的正文篇数（章数）。图快照按它判断要不要重建（卷账）。
    pub fn body_count(&self, book: &str) -> usize {
        match fs::read_dir(self.book_dir(book).join(BODY_DIR)) {
            Ok(entries) => entries
                .flatten()
                .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("md"))
                .count(),
            Err(_) => 0,
        }
    }

    /// 图快照文件路径：`<书>/.zhuo-graph.json`（仅索引，删了可重建）。
    pub fn graph_path(&self, book: &str) -> PathBuf {
        self.book_dir(book).join(crate::graph::GRAPH_FILE)
    }

    /// 卷报告文件路径：`<书>/摘要/卷报告.md`（给人看）。
    pub fn volume_report_path(&self, book: &str) -> PathBuf {
        self.book_dir(book)
            .join(SUMMARY_DIR)
            .join(crate::graph::VOLUME_REPORT_FILE)
    }

    /// 读图快照；文件不存在或损坏返回 None（调用方决定要不要重建）。
    pub fn read_graph(&self, book: &str) -> Option<crate::graph::GraphSnapshot> {
        let text = fs::read_to_string(self.graph_path(book)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// 重建一本书的图与卷报告。没有可用的边时清掉旧快照，不留过期索引。
    pub fn rebuild_graph(&self, book: &str) -> Result<crate::graph::GraphBuildReport> {
        match crate::graph::build_snapshot(self, book) {
            Some(snap) => {
                let volumes = crate::graph::volumes_from_levels(&snap.nodes, &snap.levels);
                let report =
                    crate::graph::render_report(book, &snap, &volumes, &format::now_iso()[..10]);
                let json = serde_json::to_string_pretty(&snap)
                    .with_context(|| format!("serialize graph: {book}"))?;
                write_atomic(&self.graph_path(book), json.as_bytes())?;
                let path = self.volume_report_path(book);
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                write_atomic(&path, report.as_bytes())?;
                Ok(crate::graph::GraphBuildReport {
                    nodes: snap.nodes.len(),
                    edges: snap.edges.len(),
                    levels: snap.levels.len().saturating_sub(1),
                    volumes: volumes.iter().filter(|v| v.level == 1).count(),
                })
            }
            None => {
                let _ = fs::remove_file(self.graph_path(book));
                Ok(crate::graph::GraphBuildReport::default())
            }
        }
    }

    /// 章数没变就不重建（卷账：章数变了才重建）。返回是否真的重建过。
    pub fn rebuild_graph_if_stale(&self, book: &str) -> Result<bool> {
        let stale = match self.read_graph(book) {
            Some(snap) => snap.body_count != self.body_count(book),
            None => true,
        };
        if !stale {
            return Ok(false);
        }
        self.rebuild_graph(book).map(|_| true)
    }

    // ---------- 标记（C1/C3） ----------

    /// 每天一行标记：`标记/<日期>.md` 只增不删，同一行不重复写。
    ///
    /// C3 先猜再比打开时，每轮整理把「意外 X/Y · 实体 Z」记一行——
    /// 书库自己就是它自己的日记，Obsidian 里能直接翻到「哪天的对话最出人意料」。
    pub fn append_daily_mark(&self, book: &str, date: &str, line: &str) -> Result<PathBuf> {
        let dir = self.book_dir(book).join("标记");
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{date}.md"));
        let existing = fs::read_to_string(&path).unwrap_or_default();
        let body = format!("- {line}");
        if existing.lines().any(|l| l.trim() == body) {
            return Ok(path);
        }
        let mut text = existing;
        if !text.trim().is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&body);
        text.push('\n');
        write_atomic(&path, text.as_bytes())?;
        Ok(path)
    }

    // ---------- 规则（D1） ----------

    /// 追加「如果…就…」规则到 `设定/规则.md`（只增不删，同一条不重复写）。
    ///
    /// 文件即真相：Obsidian 里可以直接删掉某一行，下一轮聊天就不再带它。
    pub fn append_rules(&self, book: &str, rules: &[(String, String)]) -> Result<PathBuf> {
        let dir = self.book_dir(book).join("设定");
        fs::create_dir_all(&dir)?;
        let path = dir.join("规则.md");
        let mut text = fs::read_to_string(&path).unwrap_or_default();
        if !text.trim().is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        let mut changed = false;
        for (cond, then_) in rules {
            let cond = cond.trim();
            let then_ = then_.trim();
            if cond.is_empty() || then_.is_empty() {
                continue;
            }
            let line = format!("- 如果 {cond} → {then_}");
            if text.lines().any(|l| l.trim() == line) {
                continue;
            }
            text.push_str(&line);
            text.push('\n');
            changed = true;
        }
        if changed {
            write_atomic(&path, text.as_bytes())?;
        }
        Ok(path)
    }

    /// 追加玩家文风/叙事偏好到 `设定/偏好.md`（只增不删，同一条不重复写）。
    ///
    /// 借鉴 EverOS 的 SKILL.md 理念：把玩家反复修正的写作偏好沉淀成可开关的规则。
    /// 每行 `- 偏好内容`，由 D5（`ZHUO_PREFERENCES`）常驻注入【偏好】块。
    /// 文件即真相：Obsidian 里删掉某一行，下一轮就不再带它。
    pub fn append_preferences(&self, book: &str, prefs: &[String]) -> Result<PathBuf> {
        let dir = self.book_dir(book).join("设定");
        fs::create_dir_all(&dir)?;
        let path = dir.join("偏好.md");
        let mut text = fs::read_to_string(&path).unwrap_or_default();
        if !text.trim().is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        let mut changed = false;
        for pref in prefs {
            let pref = pref.trim();
            if pref.is_empty() {
                continue;
            }
            let line = format!("- {pref}");
            if text.lines().any(|l| l.trim() == line) {
                continue;
            }
            text.push_str(&line);
            text.push('\n');
            changed = true;
        }
        if changed {
            write_atomic(&path, text.as_bytes())?;
        }
        Ok(path)
    }

    // ---------- 目录结构迁移：纯标题目录 → 标题_会话id ----------

    /// 把旧的纯标题目录搬到新键上。
    ///
    /// 认领规则（宁可不认，也不能认错）：
    /// - frontmatter 的 `chat` 正好是这条会话 → 认领；
    /// - frontmatter 没有 `chat`（老文件）且这条标题下只有一条会话 → 认领；
    /// - 其余情况（归属不明、多条同名会话、`chat` 指向别的会话）→ 留在原处并告警。
    ///
    /// 入参是 `(会话 id, 会话标题)` 列表。
    pub fn migrate_book_dirs(&self, chats: &[(String, String)]) -> Result<BookMigration> {
        let mut report = BookMigration::default();
        if !self.root.is_dir() {
            return Ok(report);
        }
        // 新键 → 会话 id
        let mut keys: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        // 旧目录名 → 候选会话 id（同名会话会有多个候选）
        let mut legacy: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        for (id, title) in chats {
            keys.insert(Self::book_key(title, id), id.clone());
            legacy
                .entry(Self::legacy_book_name(title))
                .or_default()
                .push(id.clone());
        }
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Ok(report);
        };
        let dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        for dir in dirs {
            let Some(name) = dir
                .file_name()
                .and_then(|s| s.to_str())
                .map(|s| s.to_string())
            else {
                continue;
            };
            if name.starts_with('.') || name == TRASH_DIR {
                continue;
            }
            if keys.contains_key(&name) {
                continue; // 已经是新键
            }
            let Some(candidates) = legacy.get(&name) else {
                continue; // 不是任何会话的旧目录，不归这里管
            };
            let owners = self.dir_owners(&dir);
            let owner = match owners.len() {
                0 => None,
                1 => Some(owners[0].clone()),
                _ => {
                    tracing::warn!(
                        "[vault] 目录 {name} 里混着多条会话的正文（{owners:?}），归属不明，保留原处"
                    );
                    report.kept.push(name.clone());
                    continue;
                }
            };
            let target_id = match owner {
                Some(id) => {
                    if !candidates.iter().any(|c| c == &id) {
                        tracing::warn!(
                            "[vault] 目录 {name} 属于会话 {id}，但和这里的同名会话对不上，保留原处"
                        );
                        report.kept.push(name.clone());
                        continue;
                    }
                    id
                }
                None => {
                    if candidates.len() != 1 {
                        tracing::warn!(
                            "[vault] 目录 {name} 没有会话标记，又有 {} 条同名会话，归属不明，保留原处",
                            candidates.len()
                        );
                        report.kept.push(name.clone());
                        continue;
                    }
                    candidates[0].clone()
                }
            };
            let Some(title) = chats
                .iter()
                .find(|(id, _)| id == &target_id)
                .map(|(_, t)| t.clone())
            else {
                continue;
            };
            let new_key = Self::book_key(&title, &target_id);
            let to = self.book_dir(&new_key);
            if to == dir {
                continue;
            }
            if to.exists() {
                tracing::warn!("[vault] 新目录 {new_key} 已存在，目录 {name} 保留原处");
                report.kept.push(name.clone());
                continue;
            }
            if fs::rename(&dir, &to).is_err() {
                // 整体改名失败（Obsidian 占着目录）就逐个搬
                fs::create_dir_all(&to)?;
                let mut failed = 0usize;
                move_children(&dir, &to, &mut failed)?;
                prune_empty_dirs(&dir);
                if failed > 0 {
                    tracing::warn!("[vault] 目录 {name} 有 {failed} 个文件搬不动，保留原处");
                    report.kept.push(name.clone());
                    continue;
                }
            }
            // 目录改名了，里面的 frontmatter 也要跟着改：book 字段写的就是目录键
            self.rewrite_book_field(&to, &new_key);
            report.migrated.push((name.clone(), new_key.clone()));
            tracing::info!("[vault] 书目录 {name} → {new_key}");
        }
        Ok(report)
    }

    /// 目录里所有 markdown 声明的会话 id（去重）。
    fn dir_owners(&self, dir: &Path) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(cur) = stack.pop() {
            let Ok(entries) = fs::read_dir(&cur) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
                    if name.starts_with('.') || name == TRASH_DIR {
                        continue;
                    }
                    stack.push(path);
                    continue;
                }
                if path.extension().and_then(|s| s.to_str()) != Some("md") {
                    continue;
                }
                let Ok(text) = fs::read_to_string(&path) else {
                    continue;
                };
                let (front, _) = split_front(&text);
                let Some(chat) = front_field(front, "chat") else {
                    continue;
                };
                let chat = chat.trim();
                if chat.is_empty() || out.iter().any(|c| c == chat) {
                    continue;
                }
                out.push(chat.to_string());
            }
        }
        out
    }

    /// 把目录里所有 markdown 的 frontmatter `book` 字段改成新的目录键。
    fn rewrite_book_field(&self, dir: &Path, key: &str) {
        let mut stack = vec![dir.to_path_buf()];
        while let Some(cur) = stack.pop() {
            let Ok(entries) = fs::read_dir(&cur) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
                    if name.starts_with('.') || name == TRASH_DIR {
                        continue;
                    }
                    stack.push(path);
                    continue;
                }
                if path.extension().and_then(|s| s.to_str()) != Some("md") {
                    continue;
                }
                let Ok(text) = fs::read_to_string(&path) else {
                    continue;
                };
                let (front, body) = split_front(&text);
                if front_field(front, "book").is_none() {
                    continue;
                }
                let next = format!("{}{}", replace_front_field(front, "book", key), body);
                if next == text {
                    continue;
                }
                if let Err(e) = write_atomic(&path, next.as_bytes()) {
                    tracing::warn!("[vault] 改写 {} 的 book 字段失败: {e:#}", path.display());
                }
            }
        }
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
                    // H5：指纹 = mtime 毫秒 + 字节数。读不出来就填 0，视为「没指纹、要重扫」
                    let (mtime_ms, size) = fs::metadata(&path)
                        .map(|m| {
                            (
                                m.modified()
                                    .ok()
                                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                                    .map(|d| d.as_millis() as u64)
                                    .unwrap_or(0),
                                m.len(),
                            )
                        })
                        .unwrap_or((0, 0));
                    out.push(BodyFile {
                        path,
                        chat_id: front_field(front, "chat").unwrap_or("").to_string(),
                        title: front_field(front, "title").unwrap_or("").to_string(),
                        card: front_field(front, "card").unwrap_or("").to_string(),
                        card_id: front_field(front, "card_id").unwrap_or("").to_string(),
                        book,
                        rows,
                        mtime_ms,
                        size,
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

    /// 这本书声明的会话 id（frontmatter 的 `chat` 字段，去重）。
    ///
    /// 空列表 = 无主：目录里没有任何正文声明过归属 —— 用户在 Obsidian 里
    /// 自己写的书就是这样。程序对无主的书只能保留，不能删。
    pub fn book_owners(&self, book: &str) -> Vec<String> {
        self.dir_owners(&self.book_dir(book))
    }

    /// 给「保留不删」的书留一份说明：为什么留着、什么时候留的。
    ///
    /// 目录原地保留，路径不变 —— 用户在 Obsidian 里点开的还是同一个地方。
    /// 只写一个点开头的 json，Obsidian 默认不显示它。
    pub fn mark_kept(&self, book: &str, reason: &str) -> Result<()> {
        let dir = self.book_dir(book);
        if !dir.is_dir() {
            return Ok(());
        }
        let payload = serde_json::json!({
            "reason": reason,
            "note": "这本书没有可确认的会话归属，程序不会删除它；要删请自己删目录。",
            "at": iso_time(&now_iso()),
        });
        let path = dir.join(KEEP_MARKER);
        fs::write(&path, serde_json::to_vec_pretty(&payload)?)
            .with_context(|| format!("write keep marker: {}", path.display()))?;
        Ok(())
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

    /// 写一篇实体笔记：落盘前先把正文里的链接收成 `relations:` 类型化边。
    ///
    /// 所有实体笔记的写入都走这里，免得每个分支各写一遍。
    fn write_entity_note(&self, path: &Path, name: &str, text: String) -> Result<()> {
        let text = with_relations(&text, name).unwrap_or(text);
        write_atomic(path, text.as_bytes())
    }

    /// 把一篇旧实体笔记补成 OKM 格式，返回是否真的改了文件。
    ///
    /// 只加不改：缺 `date` / `ai-first` 补进 frontmatter，缺前置摘要补在标题后。
    /// 用户在 Obsidian 里手写的字段、顺序、正文一个字都不动。
    /// 幂等：合规的笔记直接返回 false，跑第二遍不会二次插入。
    pub fn upgrade_note_to_okm(
        &self,
        path: &Path,
        book: &str,
        category: &str,
        name: &str,
    ) -> Result<bool> {
        let Ok(text) = fs::read_to_string(path) else {
            return Ok(false);
        };
        // 只认自己的实体笔记：`type: chat` 的正文和别人的笔记一概不碰
        if !text.contains("type: entity") {
            return Ok(false);
        }
        // 顺带补上类型化边：正文里提过的链接收进 relations:
        let mut next = text;
        let mut changed = false;
        if let Some(n) = with_okm_fields(&next, book, category, name) {
            next = n;
            changed = true;
        }
        if let Some(n) = with_relations(&next, name) {
            next = n;
            changed = true;
        }
        if changed {
            write_atomic(path, next.as_bytes())?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// 全库回填：把所有旧实体笔记补齐 OKM 字段，返回改了多少篇。
    ///
    /// 这要写进用户的 Obsidian 库，所以只在启动时跑一次、只做加法。
    pub fn upgrade_notes_to_okm(&self) -> Result<usize> {
        let mut changed = 0;
        for (book, _) in self.list_books().unwrap_or_default() {
            let dir = self.book_dir(&book);
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for cat_dir in entries.flatten() {
                let path = cat_dir.path();
                let Some(category) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                // 正文目录、归档、回收站、隐藏目录都不是实体笔记
                if category.starts_with('_')
                    || category.starts_with('.')
                    || category == BODY_DIR
                    || category == TRASH_DIR
                    || !path.is_dir()
                {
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
                    let Some(name) = p.file_stem().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    match self.upgrade_note_to_okm(&p, &book, category, name) {
                        Ok(true) => changed += 1,
                        Ok(false) => {}
                        Err(e) => tracing::warn!("[okm] 回填 {} 失败(已跳过): {e:#}", p.display()),
                    }
                }
            }
        }
        Ok(changed)
    }
}

/// 演化轨迹的二级标题：只追加，不参与检索，是给人看的「这篇笔记怎么变过来的」。
const EVOLVE_SECTION: &str = "## 演化";

/// 一篇笔记一轮自进化：返回（整理后的记忆区、整理后的待确认区、动作清单）。
///
/// 输入输出都是行正文（不带 `- `），和 `split_note_facts` 的契约一致。
fn evolve_note(memory: &[String], pending: &[String]) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut actions: Vec<String> = Vec::new();
    let mut mem: Vec<String> = Vec::new();

    // —— 记忆区：去重复、近义合并、同槽位纠错 ——
    for line in memory {
        let body = fact_body(line);
        // 双链索引行不是事实，原样保留，不参与任何合并
        if !is_canonical_fact_line(line) {
            mem.push(line.clone());
            continue;
        }
        // 字面同句：直接去重，只留第一条
        if mem.iter().any(|k| fact_body(k) == body) {
            actions.push(format!("归档：重复事实行「{body}」只留一条"));
            continue;
        }
        // 同一槽位的状态事实（同主语同谓语）：旧值让位给新值
        if let Some(i) = mem
            .iter()
            .position(|k| is_canonical_fact_line(k) && same_slot(k, line))
        {
            if fact_is_newer(line, &mem[i]) {
                let old = mem[i].clone();
                mem[i] = line.clone();
                actions.push(format!("纠错：「{}」更新为「{}」", fact_body(&old), body));
            } else {
                actions.push(format!(
                    "纠错：「{body}」已被「{}」取代，只留最新",
                    fact_body(&mem[i])
                ));
            }
            continue;
        }
        // 近义事实：同一件事的两种说法，合成信息量更大的那一条
        if let Some(i) = mem
            .iter()
            .position(|k| is_canonical_fact_line(k) && near_same_fact(&fact_body(k), &body))
        {
            if fact_is_richer(line, &mem[i]) {
                let old = mem[i].clone();
                mem[i] = line.clone();
                actions.push(format!(
                    "合并：「{}」并入更完整的「{body}」",
                    fact_body(&old)
                ));
            } else {
                actions.push(format!(
                    "合并：「{body}」并入更完整的「{}」",
                    fact_body(&mem[i])
                ));
            }
            continue;
        }
        mem.push(line.clone());
    }

    // —— 待确认区：能和记忆区对上的，自动晋升 ——
    let mut pend: Vec<String> = Vec::new();
    for line in pending {
        let body = fact_body(line);
        // 字面同句已在记忆区：这条其实已经确认过，直接摘掉
        if mem.iter().any(|k| fact_body(k) == body) {
            actions.push(format!("晋升：「{body}」已在记忆区，摘掉待确认"));
            continue;
        }
        // 近义对上记忆区：信息更全就替换，否则并进已有的那条
        if let Some(i) = mem
            .iter()
            .position(|k| is_canonical_fact_line(k) && near_same_fact(&fact_body(k), &body))
        {
            if fact_is_richer(line, &mem[i]) {
                let old = mem[i].clone();
                mem[i] = line.clone();
                actions.push(format!(
                    "晋升：「{}」升级为更完整的「{body}」",
                    fact_body(&old)
                ));
            } else {
                actions.push(format!(
                    "晋升：「{body}」与「{}」同义，并入记忆区",
                    fact_body(&mem[i])
                ));
            }
            continue;
        }
        pend.push(line.clone());
    }

    (mem, pend, actions)
}

/// 两条状态事实是不是同一个槽位（同主语同谓语，值不同）。
fn same_slot(a: &str, b: &str) -> bool {
    let (pa, pb) = (crate::freshness::parse(a), crate::freshness::parse(b));
    if pa.text == pb.text {
        return false;
    }
    match (
        crate::freshness::slot(&pa.text),
        crate::freshness::slot(&pb.text),
    ) {
        (Some(sa), Some(sb)) => sa == sb,
        _ => false,
    }
}

/// 带时间戳的事实谁更新：日期 / 轮次按字符串比（ISO 日期和「第N轮」都单调）。
fn fact_is_newer(a: &str, b: &str) -> bool {
    let (pa, pb) = (crate::freshness::parse(a), crate::freshness::parse(b));
    match (pa.valid_from.trim(), pb.valid_from.trim()) {
        ("", "") => fact_is_richer(a, b),
        ("", _) => false,
        (_, "") => true,
        (va, vb) => va > vb || (va == vb && fact_is_richer(a, b)),
    }
}

/// 信息量更大的那一条：先看正文长度，再看有没有时间戳。
fn fact_is_richer(a: &str, b: &str) -> bool {
    let (ba, bb) = (fact_body(a), fact_body(b));
    if ba.chars().count() != bb.chars().count() {
        return ba.chars().count() > bb.chars().count();
    }
    crate::freshness::parse(a).freshness != crate::freshness::Freshness::Timeless
        && crate::freshness::parse(b).freshness == crate::freshness::Freshness::Timeless
}

/// 读 `## 演化` 区的行（不带 `- `）。
fn split_note_evolution(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_sec = false;
    for line in text.lines() {
        let t = line.trim_end();
        if t.starts_with("## ") {
            in_sec = t == EVOLVE_SECTION;
            continue;
        }
        if !in_sec {
            continue;
        }
        let Some(body) = t.trim().strip_prefix("- ") else {
            continue;
        };
        let body = body.trim();
        if !body.is_empty() {
            out.push(body.to_string());
        }
    }
    out
}

/// 整段替换一个 `##` 区块的列表行；行列表为空时连标题一起删掉。
///
/// 只动这几个受管区块（记忆 / 待确认 / 演化），frontmatter、`# 标题`、
/// `## For future agent` 以及用户自己加的小节一个字都不碰。
fn replace_section(text: &str, heading: &str, lines: &[String]) -> String {
    let mut out = String::with_capacity(text.len() + 64);
    let mut in_sec = false;
    let mut seen = false;
    for line in text.lines() {
        let t = line.trim_end();
        if t.starts_with("## ") {
            in_sec = false;
            if t == heading {
                seen = true;
                // 空列表 = 整块不要了（待确认清空时不留空标题）
                if lines.is_empty() {
                    in_sec = true;
                    continue;
                }
                out.push_str(heading);
                out.push('\n');
                out.push('\n');
                for l in lines {
                    out.push_str("- ");
                    out.push_str(l.trim());
                    out.push('\n');
                }
                in_sec = true;
                continue;
            }
        }
        if in_sec {
            // 旧列表行和紧跟着的空行都丢掉，新列表已经写过了
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if !seen && !lines.is_empty() {
        out.push('\n');
        out.push_str(heading);
        out.push('\n');
        out.push('\n');
        for l in lines {
            out.push_str("- ");
            out.push_str(l.trim());
            out.push('\n');
        }
    }
    // 相邻空行收敛成一个，别让反复整理把文件越撑越松
    while out.contains("\n\n\n") {
        out = out.replace("\n\n\n", "\n\n");
    }
    out
}

/// 把笔记正文按 `## 记忆` / `## 待确认` 拆成两组事实行。
///
/// 只认二级标题下的 `- ` 列表行；`# 苏菲` 这类一级标题和 frontmatter 都跳过。
/// 行首的 `- ` 丢掉，留下的正文和写入时传进去的 `line` 完全一致 ——
/// 前端拿它回来点「确认」时能原样喂回 `append_entity_fact`。
fn split_note_facts(text: &str) -> (Vec<String>, Vec<String>) {
    let (memory, _claims, pending) = split_note_sections(text);
    (memory, pending)
}

/// 把笔记正文按 `## 记忆` / `## 话中` / `## 待确认` 拆成三组。
fn split_note_sections(text: &str) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut memory = Vec::new();
    let mut claims = Vec::new();
    let mut pending = Vec::new();
    // 0 = 区块外，1 = 记忆区，2 = 待确认区，3 = 话中区
    let mut target = 0u8;
    for line in text.lines() {
        let t = line.trim_end();
        if t.starts_with("## ") {
            target = match t {
                "## 记忆" => 1,
                "## 待确认" => 2,
                CLAIM_SECTION => 3,
                _ => 0,
            };
            continue;
        }
        if target == 0 {
            continue;
        }
        let trimmed = t.trim();
        let Some(body) = trimmed.strip_prefix("- ") else {
            continue;
        };
        let body = body.trim();
        if body.is_empty() {
            continue;
        }
        // `- 亲吻 [[苏菲]]` 这类是反链索引行，不是事实；混进来前端会当成记忆条目展示
        if !body.starts_with('[') && body.contains("[[") {
            continue;
        }
        match target {
            1 => memory.push(body.to_string()),
            2 => pending.push(body.to_string()),
            _ => claims.push(body.to_string()),
        }
    }
    (memory, claims, pending)
}

/// 从实体笔记全文里读出 `## 话中` 区的行（给注入层用）。
pub fn split_claims(text: &str) -> Vec<String> {
    split_note_sections(text).1
}

/// 待确认事实的二级标题：单独一块，不和「记忆」里的确定事实混在一起。
const PENDING_SECTION: &str = "## 待确认";

/// 话中区块的二级标题（B1）。
const CLAIM_SECTION: &str = "## 话中";

/// 把一行话中插到 `## 话中` 下；老笔记没有这段，就建在 `## 待确认` 前面
///（保持「记忆 → 话中 → 待确认」的固定版式），连待确认也没有就接在文末。
fn insert_claim_line(text: &str, bullet: &str) -> String {
    if text.lines().any(|l| l.trim_end() == CLAIM_SECTION) {
        return insert_under_section(text, CLAIM_SECTION, bullet);
    }
    if let Some(pos) = text.find(PENDING_SECTION) {
        let (head, tail) = text.split_at(pos);
        let mut out = String::with_capacity(text.len() + bullet.len() + 32);
        out.push_str(head.trim_end());
        out.push_str("\n\n");
        out.push_str(CLAIM_SECTION);
        out.push_str("\n\n");
        out.push_str(bullet);
        out.push('\n');
        out.push('\n');
        out.push_str(tail);
        return out;
    }
    insert_under_section(text, CLAIM_SECTION, bullet)
}

/// 把一行补到指定 `##` 区块末尾；文件里没这个区块就在尾部新建一个。
///
/// `## 记忆` 是主体，`## 待确认` 排在它后面 —— 所以必须按行扫描定位，
/// 不能简单追加到文件末尾（那样待确认行会跑到标题外面去）。
fn insert_under_section(text: &str, heading: &str, bullet: &str) -> String {
    let mut out = String::with_capacity(text.len() + bullet.len() + 32);
    let mut in_section = false;
    let mut placed = false;
    for line in text.lines() {
        if line.starts_with("## ") {
            if in_section && !placed {
                out.push_str(bullet);
                out.push('\n');
                placed = true;
            }
            in_section = line.trim_end() == heading;
        }
        out.push_str(line);
        out.push('\n');
    }
    if in_section && !placed {
        out.push_str(bullet);
        out.push('\n');
        placed = true;
    }
    if !placed {
        out.push('\n');
        out.push_str(heading);
        out.push_str("\n\n");
        out.push_str(bullet);
        out.push('\n');
    }
    out
}

/// 把待确认区里的同一句提到「记忆」区；没找到返回 None。
///
/// 判据只看正文（`fact_body`），因为模型两次给的 `[类型]` 标签往往不一样 ——
/// 待确认时是「身份」，确认时可能改成「关系」，字面比对永远对不上。
/// 同一件事换个说法也算命中（`near_same_fact`）：待确认时记的是「苏菲 是 学生」，
/// 这轮抄到了原文、报的是「苏菲 是 住在宿舍楼顶的学生」，若按字面判，那条待确认
/// 永远升不上来，最后变成两条近似事实并排躺在笔记里。
fn promote_from_pending(text: &str, bullet: &str, line: &str) -> Option<String> {
    let (head, pending) = text.split_once(PENDING_SECTION)?;
    let want = fact_body(line);
    if want.is_empty() {
        return None;
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut hit = false;
    for l in pending.lines() {
        // 近义命中只认正规事实行：双链行不是「同一句话的另一种说法」
        if fact_body(l) == want
            || (is_canonical_fact_line(l) && near_same_fact(&fact_body(l), &want))
        {
            hit = true;
            continue;
        }
        if !l.trim().is_empty() {
            kept.push(l);
        }
    }
    if !hit {
        return None;
    }
    let mut out = String::with_capacity(text.len() + bullet.len());
    out.push_str(head.trim_end());
    out.push('\n');
    out.push('\n');
    out.push_str(bullet);
    out.push('\n');
    // 待确认区被搬空就整块删掉，别留一个空标题
    if !kept.is_empty() {
        out.push('\n');
        out.push_str(PENDING_SECTION);
        out.push_str("\n\n");
        for l in kept {
            out.push_str(l);
            out.push('\n');
        }
    }
    Some(out)
}

/// 事实行的正文：剥掉 `- [类型] ` 前缀、行尾 ` #类目` 标签与 `@证:` 引证尾巴。
/// 搬运模型经常把同一条事实换个类型再报一遍（`苏菲 效力于 主角` 依次被标成
/// 关系 / 身份 / 立场），而整行去重比的是带上类型标签的完整字符串，那种重复
/// 拦不住，库里就堆满同一句话。去重只认正文本体。
///
/// 引证尾巴也不参与比对：同一条事实开/关 `ZHUO_MEMORY_PROOF` 只是多了一段
/// 出处标记，不该因此被当成新的一条再写一遍。
fn fact_body(line: &str) -> String {
    let s = line.trim();
    let s = s.strip_prefix("- ").unwrap_or(s).trim();
    let s = match s.strip_prefix('[') {
        Some(rest) => rest.split_once("] ").map_or(s, |(_, body)| body.trim()),
        None => s,
    };
    let s = match s.rfind(" #") {
        Some(i) => s[..i].trim(),
        None => s,
    };
    split_proof(s).0.trim().to_string()
}

/// 事实行 → 记忆表正文：保留 `[类型] ` 前缀，只去掉行尾的 ` #类目` 标签。
///
/// 记忆表里存的是 `[关系] 苏菲 效力于 主角`（带类型、去标签），
/// 笔记里存的是 `[关系] 苏菲 效力于 主角 #角色`（多一个 Dataview 标签）。
/// 重建记忆时靠这个把笔记行还原成记忆表的正文，两边才对得上。
pub fn fact_summary(line: &str) -> String {
    let s = line.trim();
    let s = s.strip_prefix("- ").unwrap_or(s).trim();
    match s.rfind(" #") {
        Some(i) => s[..i].trim().to_string(),
        None => s.to_string(),
    }
}

/// 是不是能还原成记忆行的事实（`- [类型] 主语 谓语 客体 #类目`）。
///
/// 关系双链行（`- 效力于 [[主角]]`）不是事实：它没有类型标签，
/// 混进记忆表会被当成一条没有证据的猜测。
pub fn is_fact_line(line: &str) -> bool {
    let t = line.trim().trim_start_matches("- ").trim();
    t.starts_with('[') && t.contains(" #")
}

/// 近似事实的判定阈值：短句的字符二元组重合度。
///
/// 中文短事实换个说法，字面几乎不同（「苏菲 是 学生」vs「苏菲 是 住在宿舍
/// 楼顶的学生」），精确比对一定会放进两条。二元组重合度能抓住「主语+谓语
/// 相同、只多了一层定语」这种典型重复，又不会把「苏菲 担任 主角」和
/// 「苏菲 是 学生」当成一条（实测重合度 0.25）。
const NEAR_FACT_OVERLAP: f32 = 0.7;

/// 只留汉字、字母、数字，标点和空格不参与比对。
fn fact_chars(s: &str) -> Vec<char> {
    s.chars()
        .filter(|c| c.is_alphanumeric() && !c.is_whitespace())
        .collect()
}

fn fact_bigrams(chars: &[char]) -> std::collections::HashSet<(char, char)> {
    chars.windows(2).map(|w| (w[0], w[1])).collect()
}

/// 两句事实是否在说同一件事（字面不同、意思重合）。
///
/// 实体笔记与记忆表共用这一套判定，免得「笔记里算一条、检索里算两条」。
pub fn near_same_fact(a: &str, b: &str) -> bool {
    let (ca, cb) = (fact_chars(a), fact_chars(b));
    // 太短的句子（「苏菲」「昨晚」）重合度噪声太大，交给精确比对
    if ca.len() < 4 || cb.len() < 4 {
        return false;
    }
    if ca == cb {
        return true;
    }
    // 一句是另一句的子串：短的是长的缩写说法
    let (sa, sb): (String, String) = (ca.iter().collect(), cb.iter().collect());
    if sa.contains(&sb) || sb.contains(&sa) {
        return true;
    }
    let (ba, bb) = (fact_bigrams(&ca), fact_bigrams(&cb));
    if ba.is_empty() || bb.is_empty() {
        return false;
    }
    let inter = ba.intersection(&bb).count() as f32;
    // 用短句做分母（overlap coefficient）：长句多出来的定语不算「说了别的事」
    inter / ba.len().min(bb.len()) as f32 >= NEAR_FACT_OVERLAP
}

/// 是不是正规事实行（`- [类型] 主语 谓语 客体 #类目`）。
///
/// 关系双链行（`- 效力于 [[主角]]`）是刻意与事实行并存的两条记录，
/// 近义去重不能碰它 —— 否则「苏菲 效力于 主角」会把刚写下的双链吞掉。
fn is_canonical_fact_line(line: &str) -> bool {
    let t = line.trim().trim_start_matches("- ").trim();
    t.starts_with('[') && t.contains(" #")
}

/// 笔记里是否已有意思相同的事实行（字面可以不同）。
///
/// 只用来拦住「同一轮 / 重放整理」产生的近义重复；真要两条不同的事实，
/// 主语或谓语会不一样，重合度上不来。
fn contains_near_fact(text: &str, line: &str) -> bool {
    if !is_canonical_fact_line(line) {
        return false;
    }
    let want = fact_body(line);
    if want.is_empty() {
        return false;
    }
    text.lines()
        .filter(|l| {
            l.trim_start().starts_with("- ")
                && is_canonical_fact_line(l)
                && !crate::freshness::is_voided(l)
        })
        .any(|l| {
            let have = fact_body(l);
            have != want && near_same_fact(&have, &want)
        })
}

/// 笔记里是否已有正文相同的事实行（类型标签不计）。
fn contains_same_fact(text: &str, line: &str) -> bool {
    let want = fact_body(line);
    if want.is_empty() {
        return false;
    }
    text.lines()
        .filter(|l| l.trim_start().starts_with("- "))
        .any(|l| fact_body(l) == want)
}

// ---------- 线索账本（B3：`事件/线索.md`） ----------

const WORLD_FILE: &str = "世界状态.md";

/// 一条书库体检发现（B7）：只读扫描产出，绝不改文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorFinding {
    /// `tombstone` / `frontmatter` / `state_no_date` / `duplicate_slot` / `thread_resolved` / `world_revived`
    pub check: String,
    pub path: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub files: usize,
    pub findings: Vec<DoctorFinding>,
}

/// 世界状态流水折出来的一条当前值（B6）：`苏菲.位置 = 冬堡`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorldStateRow {
    pub subject: String,
    pub slot: String,
    pub value: String,
    pub round: i64,
}

const THREAD_FILE: &str = "线索.md";
const THREAD_OPEN_SECTION: &str = "## 未了";
const THREAD_CLOSED_SECTION: &str = "## 已了";

/// 一行线索的正文部分：`[承诺] 苏菲 答应 会回来`（不含 `@开:/@结:` 尾巴）。
fn render_thread_line(kind: &str, subject: &str, relation: &str, object: &str) -> String {
    let mut parts = vec![format!("[{kind}]"), subject.trim().to_string()];
    if !relation.trim().is_empty() {
        parts.push(relation.trim().to_string());
    }
    parts.push(object.trim().to_string());
    parts.join(" ")
}

/// 从 `第12轮` / `12` 这类片段里取轮次数字；取不到返回 0。
fn parse_round(s: &str) -> i64 {
    let t = s.trim();
    let rest = t.find('第').map(|i| &t[i + '第'.len_utf8()..]).unwrap_or(t);
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().unwrap_or(0)
}

/// 把 `线索.md` 全文解析成线索列表（同一条线索折叠成最后出现的状态）。
///
/// 格式（`##` 标题标状态，行尾标记轮次）：
/// ```text
/// ## 未了
/// - [承诺] 苏菲 答应 会回来 @开:第12轮
/// ## 已了
/// - [承诺] 苏菲 答应 会回来 @结:第30轮
/// ```
/// 读完 `## 已了` 的行不会删掉 `## 未了` 的原行；状态以文件里靠后的那一行为准。
/// 世界状态流水的一行（B6）：`- @第11轮 苏菲.位置 = 冬堡` 或 `- @第15轮 苏菲.位置 ← 撤销（第14轮重写）`。
#[derive(Debug, Clone)]
struct WorldLine {
    round: i64,
    subject: String,
    slot: String,
    /// `Some(值)` = 赋值；`None` = 撤销（`undo_from` 是被撤销的轮次）
    value: Option<String>,
    undo_from: Option<i64>,
}

fn parse_world_line(line: &str) -> Option<WorldLine> {
    let t = line.trim().strip_prefix("- ")?;
    let rest = t.strip_prefix("@第")?;
    let idx = rest.find("轮 ")?;
    let round: i64 = rest[..idx].trim().parse().ok()?;
    let body = rest[idx + "轮 ".len()..].trim();
    if let Some(pos) = body.find("← 撤销") {
        let slot_part = body[..pos].trim();
        let (subject, slot) = slot_part.rsplit_once('.')?;
        let undo_from = body[pos..].find("第").and_then(|i| {
            let tail = &body[pos + i + "第".len()..];
            tail.find("轮").and_then(|j| tail[..j].parse::<i64>().ok())
        });
        return Some(WorldLine {
            round,
            subject: subject.trim().to_string(),
            slot: slot.trim().to_string(),
            value: None,
            undo_from,
        });
    }
    let (slot_part, value) = body.split_once(" = ")?;
    let (subject, slot) = slot_part.trim().rsplit_once('.')?;
    Some(WorldLine {
        round,
        subject: subject.trim().to_string(),
        slot: slot.trim().to_string(),
        value: Some(value.trim().to_string()),
        undo_from: None,
    })
}

/// 按文件顺序折出当前世界状态：跳过带 `@废` 的行；遇到 `← 撤销` 时，
/// 把该槽位此前在目标轮次及之后的赋值全部丢掉，退回到目标轮次之前最近的一条。
/// 撤销只影响它所在行之前的历史，行之后的新赋值照常生效。
fn fold_world_state(text: &str) -> Vec<WorldStateRow> {
    let mut histories: Vec<((String, String), Vec<WorldStateRow>)> = Vec::new();
    for line in text.lines() {
        if crate::freshness::is_voided(line) {
            continue;
        }
        let Some(parsed) = parse_world_line(line) else {
            continue;
        };
        let key = (parsed.subject.clone(), parsed.slot.clone());
        let idx = match histories.iter().position(|(k, _)| k == &key) {
            Some(i) => i,
            None => {
                histories.push((key, Vec::new()));
                histories.len() - 1
            }
        };
        match &parsed.value {
            Some(v) => histories[idx].1.push(WorldStateRow {
                subject: parsed.subject,
                slot: parsed.slot,
                value: v.clone(),
                round: parsed.round,
            }),
            None => {
                if let Some(from) = parsed.undo_from {
                    histories[idx].1.retain(|r| r.round < from);
                }
            }
        }
    }
    let mut out: Vec<WorldStateRow> = histories
        .into_iter()
        .filter_map(|(_, rows)| rows.into_iter().max_by_key(|r| r.round))
        .collect();
    out.sort_by(|a, b| {
        a.round
            .cmp(&b.round)
            .then(a.subject.cmp(&b.subject))
            .then(a.slot.cmp(&b.slot))
    });
    out
}

fn parse_threads(text: &str, book: &str) -> Vec<ThreadRow> {
    let mut out: Vec<ThreadRow> = Vec::new();
    let mut section = 0u8; // 0 = 区块外，1 = 未了，2 = 已了
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("## ") {
            section = if t.starts_with(THREAD_OPEN_SECTION) {
                1
            } else if t.starts_with(THREAD_CLOSED_SECTION) {
                2
            } else {
                0
            };
            continue;
        }
        if section == 0 {
            continue;
        }
        let Some(rest) = t.strip_prefix("- ") else {
            continue;
        };
        let rest = rest.trim();
        let Some(after) = rest.strip_prefix('[') else {
            continue;
        };
        let Some((kind, after_kind)) = after.split_once(']') else {
            continue;
        };
        let kind = kind.trim();
        let mut body = after_kind.trim().to_string();
        let mut round = 0i64;
        // 行尾标记：当前区块对应的标记优先；另一种也顺手剥掉，免得被当成客体的一部分
        for marker in ["@开:", "@结:"] {
            if let Some(pos) = body.find(marker) {
                let tail = body[pos + marker.len()..].trim().to_string();
                if marker == "@开:" && section == 1 || marker == "@结:" && section == 2 {
                    round = parse_round(&tail);
                }
                body = body[..pos].trim().to_string();
                break;
            }
        }
        let parts: Vec<&str> = body.split_whitespace().collect();
        if kind.is_empty() || parts.len() < 2 {
            continue;
        }
        let (subject, relation, object) = if parts.len() == 2 {
            (parts[0].to_string(), String::new(), parts[1].to_string())
        } else {
            (
                parts[0].to_string(),
                parts[1].to_string(),
                parts[2..].join(" "),
            )
        };
        let key = crate::types::thread_key(kind, &subject, &relation, &object);
        if let Some(existing) = out.iter_mut().find(|x| x.key == key) {
            if section == 1 {
                existing.status = "open".to_string();
                if round > 0 {
                    existing.open_round = round;
                }
                existing.close_round = 0;
            } else {
                existing.status = "closed".to_string();
                if round > 0 {
                    existing.close_round = round;
                }
            }
            continue;
        }
        out.push(ThreadRow {
            key,
            kind: kind.to_string(),
            subject,
            relation,
            object,
            status: if section == 1 { "open" } else { "closed" }.to_string(),
            open_round: if section == 1 { round } else { 0 },
            close_round: if section == 2 { round } else { 0 },
            book: book.to_string(),
        });
    }
    out
}

// ---------- 关系账本（B4：`事件/关系.md`） ----------

pub(crate) const RELATION_FILE: &str = "关系.md";

/// 把 `关系.md` 全文解析成关系列表（同一对折叠成文件中最后出现的那一行）。
///
/// 行格式：`- 苏菲 ↔ 陆山君：信任(高)、依赖(中)、愧疚(低) @于2026-12-17`。
/// 不在白名单里的词、档位不认识的一律跳过；最后统一去重、排序、截到 6 个。
fn parse_relations(text: &str, book: &str) -> Vec<RelationRow> {
    let mut out: Vec<RelationRow> = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        let Some(rest) = t.strip_prefix("- ") else {
            continue;
        };
        let Some((pair_part, words_part)) = rest.split_once('：').or_else(|| rest.split_once(':'))
        else {
            continue;
        };
        let Some((a, b)) = pair_part.split_once('↔') else {
            continue;
        };
        let (a, b) = (a.trim(), b.trim());
        if a.is_empty() || b.is_empty() {
            continue;
        }
        let (words_part, date) = match words_part.rsplit_once("@于") {
            Some((w, d)) => (w.trim(), d.trim().to_string()),
            None => (words_part.trim(), String::new()),
        };
        let mut pairs: Vec<(String, String)> = Vec::new();
        for part in words_part.split('、') {
            let part = part.trim();
            let Some(open) = part.find('(').or_else(|| part.find('（')) else {
                continue;
            };
            let word = part[..open].trim();
            let level = part[open + 1..]
                .trim()
                .trim_end_matches(')')
                .trim_end_matches('）')
                .trim();
            pairs.push((word.to_string(), level.to_string()));
        }
        let descriptors = crate::types::sanitize_relation_words(pairs);
        if descriptors.is_empty() {
            continue;
        }
        let key = crate::types::relation_pair_key(a, b);
        let row = RelationRow {
            pair_key: key.clone(),
            book: book.to_string(),
            a: a.to_string(),
            b: b.to_string(),
            descriptors,
            updated_at: date,
        };
        if let Some(slot) = out.iter_mut().find(|r| r.pair_key == key) {
            *slot = row;
        } else {
            out.push(row);
        }
    }
    out
}

/// 读一行实体事实的视角标签（B5）：`[知]`（亲眼见）/ `[信]`（被告知）/ `[瞒]`（隐瞒）。
///
/// 只认行首（`- ` 之后）紧挨着的那个标签；没标签返回 `None`。
/// 老的 `[身份]` `[关系]` 这类类型标签不是视角标签，返回 `None`。
pub fn perspective_of(line: &str) -> Option<&'static str> {
    let t = line.trim().trim_start_matches("- ").trim_start();
    for tag in ["知", "信", "瞒"] {
        let mark = format!("[{tag}]");
        if t.starts_with(&mark) {
            return Some(tag);
        }
    }
    None
}

pub(crate) mod chunks;
pub(crate) mod format;
#[cfg(test)]
mod tests;

pub use chunks::{chunk_chat_markdown, VaultChunk, CHUNK_MAX_CHARS};
pub(crate) use format::split_proof;
use format::*;
pub use format::{attach_proof, parse_markdown, strip_wikilinks};
