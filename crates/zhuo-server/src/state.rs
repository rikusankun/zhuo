//! 服务端状态与配置：全部来自环境变量，默认值对齐本地 Ollama。

use anyhow::Result;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use zhuo_card::Card;
use zhuo_memory::{Layout, MemoryStore, StoreHub};

#[derive(Clone)]
pub struct ServerState {
    pub cards_dir: Arc<PathBuf>,
    pub world: Arc<String>,
    pub include_usage: bool,
    /// 数据根目录（全局库 + 每会话 chat.db）
    pub layout: Arc<Layout>,
    /// 存储入口：全局库 + 会话库连接池
    pub hub: Arc<StoreHub>,
    /// 全局库句柄（设置、世界书、长期记忆、角色状态）
    ///
    /// 全局库是**单连接 + 单锁**：`rusqlite::Connection` 是 `Send` 不是 `Sync`，
    /// `RwLock` 用不上，并发读只能靠第二条连接（见 `memory_reader`）。
    /// 这里不做连接池：SQLite 本来就只允许一个写者，连接池加不出写并发，
    /// 而全局库上的操作都是短读（取设置、列记忆、FTS 检索），
    /// 临界区都在毫秒级；真正会卡住的是**阻塞 IO**（SQLite busy_timeout 5 秒
    /// 加 Markdown 落盘），那部分已经挪进 `spawn_blocking` 了
    /// （见 `services::context::persist::commit_turn_blocking`）。
    ///
    /// 使用约束：锁只在一次读写里持有，不跨 `hub.*` 调用、不跨 prompt 组装、
    /// 不跨 `await`。`services::context::view::with_memory` 是这条约束的落点。
    pub memory: Arc<Mutex<MemoryStore>>,
    /// 全局库的只读连接：读路径走它，写路径走 `memory`。
    ///
    /// 有了它，后台提取写记忆时，聊天请求读设置/读记忆不用排队。
    /// 开不出来时（比如内存测试库）退回到 `memory`，行为不变。
    pub memory_reader: Option<Arc<Mutex<MemoryStore>>>,
    /// 触发提取的未处理消息条数阈值（ZHUO_SUMMARY_ROUNDS，默认 20）
    ///
    /// 20 条消息约等于 10 轮一问一答。调低会让搬运频繁抢占模型（每次 30 秒起），
    /// 调高则最近一段对话迟迟不落盘。每次真正搬多少条由 `run_extraction` 里的
    /// 单轮上限决定，跟这个阈值是两件事。
    pub summary_rounds: usize,
    /// per-card 提取防并发：正在提取的卡集合
    extracting: Arc<Mutex<HashSet<String>>>,
    /// 正在进行的聊天请求数（聊天优先于后台搬运，见 ChatPriorityGuard）
    inflight_chat: Arc<std::sync::atomic::AtomicUsize>,
    /// 最后一条聊天结束的时间（搬运要等玩家安静一会儿才动）
    last_chat_end: Arc<Mutex<Option<std::time::Instant>>>,
    /// 走 Ollama 原生 /api/chat（默认 true），否则走 /v1/chat/completions
    pub ollama_native: bool,
    /// .env 是否显式配置了 ZHUO_API_KEY（决定连接设置的优先级与来源标注）
    pub env_api_key: bool,
    /// 角色卡索引：目录签名不变就不重新解析卡文件
    cards_cache: Arc<Mutex<CardCache>>,
    /// 设定回读缓存：书目录签名不变就不重读 md
    pub book_cache: Arc<Mutex<BookCache>>,
    /// 每张卡上一次写进 lore 索引的内容指纹。
    ///
    /// `replace_lore_entries` 自己会做一次全表比较，但那要先把整表（含几万字设定）
    /// 读出来；内容没变时，光这次读+比较就够一次请求的开销。指纹相同直接跳过整段。
    pub lore_fp: Arc<Mutex<std::collections::HashMap<String, u64>>>,
    /// 每个会话的历史窗口锚点：窗口第一条消息的指纹（前 48 字 + 总字数）。
    ///
    /// 历史窗口如果是「最近 N 条」，每来一条新消息整段就往后平移一格，prompt 的
    /// 前缀跟着全变，llama-server 的前缀缓存一个 token 也复用不上。记住窗口是从
    /// 哪一条开始的，下一轮就从同一条接着往后取，中间这些轮次都是纯追加。
    pub prompt_anchor: Arc<Mutex<std::collections::HashMap<String, (String, usize)>>>,
}

/// 角色卡目录的解析结果缓存。
///
/// 卡目录里放十来张卡时，每次请求都 `read_dir` + 逐个解析 JSON（PNG 还要抽
/// `chara` 块）是纯浪费；卡文件里还带着几万字的 description。这里用
/// 「文件名 + 修改时间 + 字节数」当签名，签名没变就直接复用上次解析好的卡。
#[derive(Default)]
struct CardCache {
    sig: Vec<(String, u64, u64)>,
    /// (文件名去扩展名, 卡)
    cards: Vec<(String, Card)>,
}

/// 一本书的设定回读缓存：按书目录里每个 md 的修改时间做签名。
///
/// 苏菲18 那种书有三十来个 md、合计近 200KB，每轮都全读一遍再解析 YAML 头，
/// 在首字链里是实打实的开销；内容没改过就该直接复用。
#[derive(Default)]
pub struct BookCache {
    pub book: String,
    pub sig: Vec<(String, u64, u64)>,
    pub entries: Vec<zhuo_memory::vault::BookEntry>,
}

pub struct ExtractionGuard {
    state: ServerState,
    card: String,
}

impl Drop for ExtractionGuard {
    fn drop(&mut self) {
        self.state.end_extract(&self.card);
    }
}

/// 聊天在跑期间的凭证：存在即表示「场上有玩家请求，后台搬运要让路」。
pub struct ChatPriorityGuard {
    state: ServerState,
}

impl Drop for ChatPriorityGuard {
    fn drop(&mut self) {
        self.state
            .inflight_chat
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        *self
            .state
            .last_chat_end
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
    }
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.into())
}

/// 角色卡目录：显式环境变量 > data/global/characters > 兼容旧的 examples/
fn resolve_cards_dir(layout: &Layout) -> PathBuf {
    if let Ok(dir) = std::env::var("ZHUO_CARDS_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    let preferred = layout.characters_dir();
    if dir_has_cards(&preferred) {
        return preferred;
    }
    let legacy = PathBuf::from("examples");
    if dir_has_cards(&legacy) {
        tracing::info!(
            "[cards] {} 暂未放卡，继续读取 examples/（把角色卡移入该目录即可切到新布局）",
            preferred.display()
        );
        return legacy;
    }
    preferred
}

fn dir_has_cards(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        let p = e.path();
        matches!(
            p.extension()
                .and_then(|s| s.to_str())
                .map(|s| s.to_ascii_lowercase())
                .as_deref(),
            Some("json" | "png")
        ) && p.file_stem().and_then(|s| s.to_str()) != Some("world")
    })
}

fn env_flag(key: &str, default: bool) -> bool {
    match std::env::var(key) {
        Ok(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        ),
        Err(_) => default,
    }
}

/// H5 增量扫描：开机回灌只重扫 mtime/大小变过的正文文件（默认关，关了走全量）。
pub(crate) fn incremental_import() -> bool {
    env_flag("ZHUO_INCREMENTAL_IMPORT", false)
}

impl ServerState {
    pub fn from_env() -> Result<Self> {
        let layout = Layout::from_env_or_default();
        let legacy_db = PathBuf::from(env_or("ZHUO_DB", zhuo_memory::DEFAULT_DB));
        let hub = Arc::new(StoreHub::open(layout.clone(), &legacy_db)?);
        let cards_dir = resolve_cards_dir(&layout);

        let world_path = PathBuf::from(env_or("ZHUO_WORLD", "examples/world.json"));
        let world = std::fs::read_to_string(&world_path)
            .map(|raw| {
                serde_json::from_str::<serde_json::Value>(&raw)
                    .map(|v| crate::prompt::world_text(&v))
                    .unwrap_or_else(|_| raw)
            })
            .unwrap_or_default();

        let memory = hub.global_store();
        // 读路径的第二条连接：后台提取写记忆时，聊天读设置不用排在写后面。
        // 开不出来也不影响功能（读路径退回主连接）。
        let memory_reader = match MemoryStore::open_reader(layout.global_db()) {
            Ok(reader) => Some(Arc::new(Mutex::new(reader))),
            Err(e) => {
                tracing::warn!("[store] 全局库只读连接开不出来(读路径退回主连接): {e:#}");
                None
            }
        };

        Ok(Self {
            cards_dir: Arc::new(cards_dir),
            world: Arc::new(world),
            include_usage: std::env::var("ZHUO_NO_USAGE").is_err(),
            layout: Arc::new(layout),
            hub,
            memory,
            memory_reader,
            summary_rounds: std::env::var("ZHUO_SUMMARY_ROUNDS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(20),
            extracting: Arc::new(Mutex::new(HashSet::new())),
            inflight_chat: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            last_chat_end: Arc::new(Mutex::new(None)),
            ollama_native: env_flag("ZHUO_OLLAMA_NATIVE", true),
            env_api_key: std::env::var("ZHUO_API_KEY")
                .map(|v| !v.trim().is_empty())
                .unwrap_or(false),
            cards_cache: Arc::new(Mutex::new(CardCache::default())),
            book_cache: Arc::new(Mutex::new(BookCache::default())),
            lore_fp: Arc::new(Mutex::new(std::collections::HashMap::new())),
            prompt_anchor: Arc::new(Mutex::new(std::collections::HashMap::new())),
        })
    }

    /// 自动提取是否开启。`summary_model` 留空表示**跟随主模型**，不是关闭；
    /// 只有主模型也空着（从没配过模型）才视为关闭。
    /// 走 `connection_settings` 这唯一来源，不再自己解析一遍 settings 表。
    pub fn summary_enabled(&self) -> bool {
        !crate::config::connection_settings(self)
            .extraction_model()
            .is_empty()
    }

    /// 尝试占用某卡的提取通道；已在提取中返回 false（防并发重复触发）
    pub fn try_begin_extract(&self, card: &str) -> bool {
        self.extracting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(card.to_string())
    }

    /// G2 仪表：正在进行的聊天请求数
    pub fn inflight_chats(&self) -> usize {
        self.inflight_chat
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// G2 仪表：正在整理的卡数（后台搬运的排队数）
    pub fn extracting_now(&self) -> usize {
        self.extracting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    pub fn extraction_guard(&self, card: &str) -> Option<ExtractionGuard> {
        self.try_begin_extract(card).then(|| ExtractionGuard {
            state: self.clone(),
            card: card.to_string(),
        })
    }

    pub fn end_extract(&self, card: &str) {
        self.extracting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(card);
    }

    /// 标记一个聊天请求正在跑；drop 时自动减。聊天优先于后台搬运。
    pub fn chat_priority(&self) -> ChatPriorityGuard {
        self.inflight_chat
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        ChatPriorityGuard {
            state: self.clone(),
        }
    }

    pub fn inflight_chat(&self) -> usize {
        self.inflight_chat.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 距离最后一条聊天结束过了多久；从没聊过返回 None。
    pub fn chat_quiet_for(&self) -> Option<std::time::Duration> {
        self.last_chat_end
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map(|t| t.elapsed())
    }

    /// 按 id → 显示名 → 文件名解析卡（同名卡靠 id 消歧）。
    fn resolve_card(&self, s: &str) -> Option<Card> {
        self.all_cards()
            .into_iter()
            .find(|(stem, c)| c.id == s || c.name == s || stem == s)
            .map(|(_, c)| c)
    }

    /// 卡目录里的全部卡（文件名去扩展名 + 卡），按目录签名缓存。
    fn all_cards(&self) -> Vec<(String, Card)> {
        let sig = self.card_signature();
        if let Ok(cache) = self.cards_cache.lock() {
            if cache.sig == sig && !cache.cards.is_empty() {
                return cache.cards.clone();
            }
        }
        let cards = self.scan_cards();
        if let Ok(mut cache) = self.cards_cache.lock() {
            cache.sig = sig;
            cache.cards = cards.clone();
        }
        cards
    }

    /// 目录签名：只做 stat，不读文件内容。文件增删、改名、内容变动都会变。
    fn card_signature(&self) -> Vec<(String, u64, u64)> {
        let Ok(rd) = std::fs::read_dir(&*self.cards_dir) else {
            return Vec::new();
        };
        let mut sig: Vec<(String, u64, u64)> = rd
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                let ext = p.extension()?.to_str()?.to_ascii_lowercase();
                if !matches!(ext.as_str(), "json" | "png") {
                    return None;
                }
                let meta = e.metadata().ok()?;
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0);
                let name = p.file_name()?.to_str()?.to_string();
                Some((name, mtime, meta.len()))
            })
            .collect();
        sig.sort();
        sig
    }

    fn scan_cards(&self) -> Vec<(String, Card)> {
        let Ok(rd) = std::fs::read_dir(&*self.cards_dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for e in rd.flatten() {
            let p = e.path();
            if !matches!(
                p.extension()
                    .and_then(|s| s.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .as_deref(),
                Some("json" | "png")
            ) {
                continue;
            }
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if stem == "world" {
                continue; // world.json 不是卡
            }
            if let Ok(c) = zhuo_card::load_card(&p) {
                out.push((stem.to_string(), c));
            }
        }
        out
    }

    /// 找卡（不存在则报错）。chat 主路径用。
    pub fn find_card(&self, s: &str) -> Result<Card> {
        self.resolve_card(s)
            .ok_or_else(|| anyhow::anyhow!("card not found: {s}"))
    }

    /// 解析存储键（卡 id）；找不到卡时原样返回字符串（兼容旧数据键）。
    pub fn card_key(&self, s: &str) -> String {
        self.resolve_card(s)
            .map(|c| c.id)
            .unwrap_or_else(|| s.to_string())
    }

    pub fn list_cards(&self) -> Vec<Card> {
        let mut out: Vec<Card> = self.all_cards().into_iter().map(|(_, c)| c).collect();
        out.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        out.dedup_by(|a, b| a.id == b.id);
        out
    }

    pub fn card_source_paths(&self, id: &str) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(&*self.cards_dir) else {
            return Vec::new();
        };
        let mut paths: Vec<_> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                matches!(
                    p.extension()
                        .and_then(|s| s.to_str())
                        .map(|s| s.to_ascii_lowercase())
                        .as_deref(),
                    Some("json" | "png")
                ) && zhuo_card::load_card(p).map(|c| c.id == id).unwrap_or(false)
            })
            .collect();
        paths.sort_by_key(|p| {
            (
                p.extension()
                    .is_none_or(|ext| !ext.eq_ignore_ascii_case("png")),
                p.clone(),
            )
        });
        paths
    }

    pub fn card_source_path(&self, id: &str) -> Option<PathBuf> {
        self.card_source_paths(id).into_iter().next()
    }
}

#[cfg(test)]
impl ServerState {
    /// 全内存的测试实例：不读环境变量、不碰磁盘，给需要 `ServerState` 的单元测试用。
    pub fn for_test() -> Self {
        Self {
            cards_dir: Arc::new(PathBuf::from("examples")),
            world: Arc::new(String::new()),
            include_usage: true,
            layout: Arc::new(Layout::new("data")),
            hub: Arc::new(StoreHub::in_memory().expect("in-memory hub")),
            memory: Arc::new(Mutex::new(
                MemoryStore::open_in_memory().expect("in-memory store"),
            )),
            memory_reader: None,
            summary_rounds: 20,
            extracting: Arc::new(Mutex::new(HashSet::new())),
            inflight_chat: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            last_chat_end: Arc::new(Mutex::new(None)),
            ollama_native: true,
            env_api_key: false,
            cards_cache: Arc::new(Mutex::new(CardCache::default())),
            book_cache: Arc::new(Mutex::new(BookCache::default())),
            lore_fp: Arc::new(Mutex::new(std::collections::HashMap::new())),
            prompt_anchor: Arc::new(Mutex::new(std::collections::HashMap::new())),
        }
    }

    /// 指定 hub 的测试实例：库落在磁盘上时用得上（内存库测不了落盘那几步）。
    pub fn for_test_with_hub(hub: Arc<StoreHub>) -> Self {
        let memory = hub.global_store();
        Self {
            cards_dir: Arc::new(PathBuf::from("examples")),
            world: Arc::new(String::new()),
            include_usage: true,
            layout: Arc::new(hub.layout().clone()),
            hub,
            memory,
            memory_reader: None,
            summary_rounds: 20,
            extracting: Arc::new(Mutex::new(HashSet::new())),
            inflight_chat: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            last_chat_end: Arc::new(Mutex::new(None)),
            ollama_native: true,
            env_api_key: false,
            cards_cache: Arc::new(Mutex::new(CardCache::default())),
            book_cache: Arc::new(Mutex::new(BookCache::default())),
            lore_fp: Arc::new(Mutex::new(std::collections::HashMap::new())),
            prompt_anchor: Arc::new(Mutex::new(std::collections::HashMap::new())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_connection_models_override_environment_defaults() {
        let memory = MemoryStore::open_in_memory().unwrap();
        memory
            .set_setting(
                "connection",
                r#"{"model":"selected-main","summary_model":"selected-summary","num_gpu":27}"#,
            )
            .unwrap();
        let hub = StoreHub::in_memory().unwrap();
        hub.global()
            .set_setting(
                "connection",
                r#"{"model":"selected-main","summary_model":"selected-summary","num_gpu":27}"#,
            )
            .unwrap();
        let state = ServerState {
            cards_dir: Arc::new(PathBuf::from("examples")),
            world: Arc::new(String::new()),
            include_usage: true,
            layout: Arc::new(Layout::new("data")),
            hub: Arc::new(hub),
            memory: Arc::new(Mutex::new(memory)),
            memory_reader: None,
            summary_rounds: 4,
            extracting: Arc::new(Mutex::new(HashSet::new())),
            inflight_chat: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            last_chat_end: Arc::new(Mutex::new(None)),
            ollama_native: true,
            env_api_key: false,
            cards_cache: Arc::new(Mutex::new(CardCache::default())),
            book_cache: Arc::new(Mutex::new(BookCache::default())),
            lore_fp: Arc::new(Mutex::new(std::collections::HashMap::new())),
            prompt_anchor: Arc::new(Mutex::new(std::collections::HashMap::new())),
        };

        let connection = crate::config::connection_settings(&state);
        assert_eq!(connection.model, "selected-main");
        assert_eq!(connection.summary_model, "selected-summary");
        assert_eq!(connection.num_gpu, Some(27));
        assert!(state.summary_enabled());
    }

    /// 后台提取模型留空时由主模型兜底：不再要求用户把同一个模型名抄第二遍。
    #[test]
    fn summary_enabled_falls_back_to_main_model() {
        let memory = MemoryStore::open_in_memory().unwrap();
        memory
            .set_setting("connection", r#"{"model":"glm-4.7-flash","num_gpu":12}"#)
            .unwrap();
        let state = ServerState {
            cards_dir: Arc::new(PathBuf::from("examples")),
            world: Arc::new(String::new()),
            include_usage: true,
            layout: Arc::new(Layout::new("data")),
            hub: Arc::new(StoreHub::in_memory().unwrap()),
            memory: Arc::new(Mutex::new(memory)),
            memory_reader: None,
            summary_rounds: 4,
            extracting: Arc::new(Mutex::new(HashSet::new())),
            inflight_chat: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            last_chat_end: Arc::new(Mutex::new(None)),
            ollama_native: true,
            env_api_key: false,
            cards_cache: Arc::new(Mutex::new(CardCache::default())),
            book_cache: Arc::new(Mutex::new(BookCache::default())),
            lore_fp: Arc::new(Mutex::new(std::collections::HashMap::new())),
            prompt_anchor: Arc::new(Mutex::new(std::collections::HashMap::new())),
        };

        let connection = crate::config::connection_settings(&state);
        assert_eq!(connection.summary_model, "", "留空态应保持为空");
        assert_eq!(connection.extraction_model(), "glm-4.7-flash");
        assert!(state.summary_enabled(), "留空应跟随主模型，提取保持开启");
    }

    #[test]
    fn native_channel_defaults_on() {
        assert!(env_flag("ZHUO_NON_EXISTENT_FLAG_XYZ", true));
        assert!(!env_flag("ZHUO_NON_EXISTENT_FLAG_XYZ", false));
    }

    #[test]
    fn chat_priority_marks_busy_then_records_quiet_time() {
        let memory = MemoryStore::open_in_memory().unwrap();
        let state = ServerState {
            cards_dir: Arc::new(PathBuf::from("examples")),
            world: Arc::new(String::new()),
            include_usage: true,
            layout: Arc::new(Layout::new("data")),
            hub: Arc::new(StoreHub::in_memory().unwrap()),
            memory: Arc::new(Mutex::new(memory)),
            memory_reader: None,
            summary_rounds: 4,
            extracting: Arc::new(Mutex::new(HashSet::new())),
            inflight_chat: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            last_chat_end: Arc::new(Mutex::new(None)),
            ollama_native: true,
            env_api_key: false,
            cards_cache: Arc::new(Mutex::new(CardCache::default())),
            book_cache: Arc::new(Mutex::new(BookCache::default())),
            lore_fp: Arc::new(Mutex::new(std::collections::HashMap::new())),
            prompt_anchor: Arc::new(Mutex::new(std::collections::HashMap::new())),
        };

        assert_eq!(state.inflight_chat(), 0, "初始场上无玩家");
        assert!(
            state.chat_quiet_for().is_none(),
            "从没聊过时 quiet 为 None，搬运不必等"
        );

        {
            let _guard = state.chat_priority();
            assert_eq!(state.inflight_chat(), 1, "聊天在跑时计数为 1");
        }
        assert_eq!(state.inflight_chat(), 0, "聊天结束计数归零");
        let quiet = state.chat_quiet_for().expect("结束时记下安静起点");
        assert!(quiet.as_secs() < 1, "刚结束，安静时间应接近 0");
    }
}
