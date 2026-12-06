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
    pub memory: Arc<Mutex<MemoryStore>>,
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

        Ok(Self {
            cards_dir: Arc::new(cards_dir),
            world: Arc::new(world),
            include_usage: std::env::var("ZHUO_NO_USAGE").is_err(),
            layout: Arc::new(layout),
            hub,
            memory,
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
        let rd = std::fs::read_dir(&*self.cards_dir).ok()?;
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
                if c.id == s || c.name == s || stem == s {
                    return Some(c);
                }
            }
        }
        None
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
        let mut out = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&*self.cards_dir) {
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
                if p.file_stem().and_then(|s| s.to_str()) == Some("world") {
                    continue;
                }
                if let Ok(c) = zhuo_card::load_card(&p) {
                    out.push(c);
                }
            }
        }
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
            summary_rounds: 20,
            extracting: Arc::new(Mutex::new(HashSet::new())),
            inflight_chat: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            last_chat_end: Arc::new(Mutex::new(None)),
            ollama_native: true,
            env_api_key: false,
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
            summary_rounds: 4,
            extracting: Arc::new(Mutex::new(HashSet::new())),
            inflight_chat: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            last_chat_end: Arc::new(Mutex::new(None)),
            ollama_native: true,
            env_api_key: false,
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
            summary_rounds: 4,
            extracting: Arc::new(Mutex::new(HashSet::new())),
            inflight_chat: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            last_chat_end: Arc::new(Mutex::new(None)),
            ollama_native: true,
            env_api_key: false,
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
            summary_rounds: 4,
            extracting: Arc::new(Mutex::new(HashSet::new())),
            inflight_chat: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            last_chat_end: Arc::new(Mutex::new(None)),
            ollama_native: true,
            env_api_key: false,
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
