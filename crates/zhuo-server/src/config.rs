//! 连接配置与模型提供商判定：供 routes 与 services 共同使用。
//! 服务层不应依赖路由层，故此处下沉所有与连接设置相关的纯函数。

use crate::state::ServerState;
use serde::{Deserialize, Serialize};

/// 环境变量开关是否为真：`1/true/on/yes`（大小写不敏感），其余或没设都是假。
///
/// 记忆架构 V2 的批次开关全走这里，默认全部关闭——关掉时行为与引入前逐字节一致。
pub(crate) fn env_truthy(key: &str) -> bool {
    matches!(
        std::env::var(key)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "on" | "yes"
    )
}

/// 话中话分离（B1）：解析 `claims` 并写进实体笔记的 `## 话中`。默认关。
pub(crate) const ENV_CLAIM_SPLIT: &str = "ZHUO_CLAIM_SPLIT";

/// 话中是否进提示词（B1 注入侧）。默认关。
pub(crate) const ENV_INJECT_CLAIMS: &str = "ZHUO_INJECT_CLAIMS";

/// 线索（B3）：解析 `threads`、写 `事件/线索.md` + `threads` 表，并注入【未完的事】。默认关。
pub(crate) const ENV_THREADS: &str = "ZHUO_THREADS";

/// 关系账本（B4）：解析 `relations`、写 `事件/关系.md` + `relation_state` 表，并注入【关系】。默认关。
pub(crate) const ENV_RELATIONS: &str = "ZHUO_RELATIONS";

/// 偏好常驻（D5）：读 `设定/偏好.md` 每轮注入【偏好】块（约 100 token 封顶）。默认关。
pub(crate) const ENV_PREFERENCES: &str = "ZHUO_PREFERENCES";

/// 图谱（C7/C8/D1）：整理后重建 `.zhuo-graph.json` + 卷报告，聊天时按句中实体注入【图谱】块。默认关。
pub(crate) const ENV_GRAPH: &str = "ZHUO_GRAPH";

/// 语义切段（C2）：整理时先按话题边界把一批对话切成几段再逐段提取。默认关。
pub(crate) const ENV_SEGMENTER: &str = "ZHUO_SEGMENTER";

/// 先猜再比（C3）：提取前先预测这段会说什么，提取后把没猜中的标为「意外」并记进 `标记/`。默认关。
pub(crate) const ENV_PREDICTOR: &str = "ZHUO_PREDICTOR";

/// 规则通道（D1 第五路）：提取 `rules` 写 `设定/规则.md`，聊天时消息命中条件词才注入【规则】块。默认关。
pub(crate) const ENV_RULES: &str = "ZHUO_RULES";

/// 文风偏好（借鉴 EverOS SKILL.md）：提取玩家对叙事/文风的持久偏好（如「不要翻译腔」
/// 「多描写环境氛围、少替主角做决定」）写 `设定/偏好.md`，由 D5 常驻注入。默认关。
pub(crate) const ENV_STYLE: &str = "ZHUO_STYLE";

/// 渐进式披露（借鉴 EverOS）：实体档案两段式——没被点名的弱命中笔记只给一句话定位，
/// 点名才展开全文事实，省 token 又保 KV 缓存。默认关。
pub(crate) const ENV_DISCLOSURE: &str = "ZHUO_DISCLOSURE";

/// 清道夫（C9）：总开关，默认关。打开后按四旋钮裁会话库里的旧历史，书库文件不动。
pub(crate) const ENV_JANITOR: &str = "ZHUO_JANITOR";

/// 清道夫旋钮 ① 何时清：消息总数超过这个数才考虑裁（默认 4000）。
pub(crate) const ENV_JANITOR_WHEN: &str = "ZHUO_JANITOR_WHEN";

/// 清道夫旋钮 ② 留多少：永远保留最新的这么多条（默认 2000）。
pub(crate) const ENV_JANITOR_KEEP: &str = "ZHUO_JANITOR_KEEP";

/// 清道夫旋钮 ③ 至少清多少：可删的不足这个数就不动（默认 200）——断缓存比脏更贵。
pub(crate) const ENV_JANITOR_MIN_FREE: &str = "ZHUO_JANITOR_MIN_FREE";

/// 清道夫旋钮 ④ 不动谁：最后活跃距今不足这些秒的会话不碰（默认 600）。
pub(crate) const ENV_JANITOR_PROTECT_SECS: &str = "ZHUO_JANITOR_PROTECT_SECS";

/// 读一个非负整数环境变量，解析失败回退默认值。
pub(crate) fn env_usize_or(key: &str, default: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(default)
}

/// 视角与秘密（B5）：事实可带 `p=知/信/瞒`，写进实体笔记 `[知]/[信]/[瞒]` 标签。默认关。
pub(crate) const ENV_PERSPECTIVE: &str = "ZHUO_PERSPECTIVE";

/// 世界状态流水 + 重生成撤销（B6）：提取 `world` 写 `事件/世界状态.md`，重生成改打 `@废`。默认关。
pub(crate) const ENV_WORLD_DELTA: &str = "ZHUO_WORLD_DELTA";

/// 约束解码（B8）：提取请求带 JSON Schema 的 response_format / Ollama format；不支持的模型自动回退纯提示词。默认关。
pub(crate) const ENV_JSON_SCHEMA: &str = "ZHUO_JSON_SCHEMA";

/// 引证标记落盘（B2）：打开后在事实行尾写 `@证:<位置>「<原文>」`。默认关。
pub(crate) const ENV_MEMORY_PROOF: &str = "ZHUO_MEMORY_PROOF";

/// 注入台账（B2）：默认开（不设=开），显式设 0/false/off/no 才关。只写日志。
pub(crate) const ENV_INJECT_LOG: &str = "ZHUO_INJECT_LOG";

/// 默认开的开关：没设算开，设了按 `env_truthy` 的字面规则判断。
pub(crate) fn env_truthy_default_on(key: &str) -> bool {
    match std::env::var(key) {
        Ok(v) => matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "on" | "yes"
        ),
        Err(_) => true,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionSettings {
    #[serde(default = "default_provider")]
    pub provider: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub summary_model: String,
    /// 后台提取模型单独的服务地址（空 = 跟主模型用同一个）；主模型走云端时填本机 Ollama。
    #[serde(default)]
    pub summary_base_url: String,
    /// 后台提取模型的 GPU 层数（0 = 纯 CPU，空 = 0）；主模型不占显存时可以调满。
    #[serde(default)]
    pub summary_num_gpu: Option<i64>,
    #[serde(default)]
    pub num_gpu: Option<i64>,
    #[serde(default = "default_temperature")]
    pub temperature: f32,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    #[serde(default = "default_top_p")]
    pub top_p: f32,
    #[serde(default)]
    pub frequency_penalty: f32,
    #[serde(default)]
    pub presence_penalty: f32,
    #[serde(default = "default_repetition_penalty")]
    pub repetition_penalty: f32,
    /// 模型上下文窗口（token），用于换算提示词预算；空 = 4096。
    #[serde(default)]
    pub context_tokens: Option<u32>,
}

fn default_provider() -> String {
    String::new()
}
fn default_temperature() -> f32 {
    0.0
}
fn default_max_tokens() -> u32 {
    // 推理型云端模型（如 step-5）会先吐大段 thinking，400 常被思考吃光、正文为空，
    // 所以默认放到 1200；本地 30B 生成也够用，真嫌慢可在设置里调回去。
    1200
}
fn default_top_p() -> f32 {
    0.0
}
/// 不能是 0：Ollama 会把 `repeat_penalty: 0` 当成非法参数直接 400，
/// 而「面板存过但没这个字段」的老数据会一路吃默认值，等于每轮聊天都挂。
fn default_repetition_penalty() -> f32 {
    1.1
}

pub fn ollama_root(base_url: &str) -> String {
    base_url
        .trim()
        .trim_end_matches('/')
        .strip_suffix("/v1")
        .unwrap_or(base_url.trim().trim_end_matches('/'))
        .trim_end_matches('/')
        .to_string()
}

pub fn api_base_url(connection: &ConnectionSettings, ollama_native: bool) -> String {
    let base = connection.base_url.trim_end_matches('/');
    let want_v1 = match connection.provider.as_str() {
        // 本地 Ollama 走原生 /api/chat 时不需要 /v1；走兼容层时补
        "ollama" => !ollama_native,
        // llama-server 只有 OpenAI 兼容端点
        "llamacpp" => true,
        _ => false,
    };
    if want_v1 && !base.ends_with("/v1") {
        format!("{base}/v1")
    } else {
        base.to_string()
    }
}

pub fn uses_native_ollama(connection: &ConnectionSettings, enabled: bool) -> bool {
    enabled && connection.provider == "ollama"
}

/// 闲置后不立刻卸载模型。18GB 权重重读要 20~27 秒，比生成一轮还慢，
/// 所以聊天、提取、预热三处必须用同一个值——**keep_alive 不同也会触发重载**。
pub const OLLAMA_KEEP_ALIVE: &str = "30m";

/// 没填 GPU 层数时回落到 12 层：本地 Ollama 必须显式下发 `num_gpu`，
/// 留空不会「让 Ollama 自己决定」，而是整条请求退回 `/v1/chat/completions`——
/// 那条通道没有 `options`、也没有 `think`，思考模型会把预算烧在思维链上、正文返回空串。
/// 12 层是 RTX 3050 6G 上实测的最优点（13 层只快 0.2s 却挤爆显存）。
pub const DEFAULT_NUM_GPU: i64 = 12;

impl ConnectionSettings {
    /// 发给 Ollama 的 `options.num_gpu`：本地 Ollama 才发，云端发不了也无意义。
    ///
    /// 本地通道下**永远返回 Some**：留空回落 `DEFAULT_NUM_GPU`，显式填 0（纯 CPU）照办。
    /// 返回 None 只表示「不是本地 Ollama」，此时本来就不该走原生通道。
    pub fn ollama_num_gpu(&self) -> Option<i64> {
        (self.provider == "ollama").then(|| self.num_gpu.unwrap_or(DEFAULT_NUM_GPU))
    }

    /// 发给 Ollama 的 `options.num_ctx`：与本机上下文预算同源。
    ///
    /// 不显式下发时 Ollama 用 4096，预算按 8192 算的部分会被上游静默截断；
    /// 更要紧的是 num_ctx 一变就重载模型，所以聊天和后台提取必须传同一个值。
    pub fn ollama_num_ctx(&self) -> Option<u32> {
        (self.provider == "ollama").then(|| self.context_tokens.unwrap_or(4096))
    }

    /// 后台提取真正用的模型：`summary_model` 留空即跟随主模型。
    ///
    /// 留空不再等于「关闭提取」——关闭只是「主模型也没配」的自然结果。
    /// 让用户把同一个模型名抄第二遍的代价是：一旦哪天填进别的小模型，
    /// Ollama 会在 18GB 主力权重之外再加载一份，聊天立刻卡 20~27 秒。
    pub fn extraction_model(&self) -> &str {
        let own = self.summary_model.trim();
        if own.is_empty() {
            self.model.trim()
        } else {
            own
        }
    }

    /// 提取单独指的服务地址。跟随主模型时（模型留空）地址也跟随，否则会出现
    /// 「地址指向本机 Ollama、模型名却是云端模型」的不通组合。
    pub fn extraction_base_url(&self) -> Option<&str> {
        let url = self.summary_base_url.trim();
        (!url.is_empty() && !self.summary_model.trim().is_empty()).then_some(url)
    }

    /// 提取用的 GPU 层数。跟随主模型时与聊天保持完全一致，才不会触发重载。
    pub fn extraction_num_gpu(&self) -> Option<i64> {
        if self.summary_model.trim().is_empty() {
            return self.ollama_num_gpu();
        }
        Some(self.summary_num_gpu.or(self.num_gpu).unwrap_or(0))
    }

    /// 后台提取是否另起了一份配置（模型名与主模型不同）。
    pub fn extraction_is_separate(&self) -> bool {
        !self.summary_model.trim().is_empty()
    }
}

/// 已被前端屏蔽的 key 占位符，读回来时不能当成用户填的真 key
const MASKED_KEY: &str = "••••••••";

/// 连接配置的唯一来源。优先级：**设置面板 > 环境变量 > 内置默认**。
///
/// 规则只有一条：某字段面板里存过非空值就以面板为准，没存过才回退到环境变量。
/// 三处曾经互相打架的地方现在由这里收口——`main.rs` 的启动日志、
/// 每个请求用的 `ConnectionSettings`、以及前端「配置来源」标记，都读这一个函数。
pub fn connection_settings(st: &ServerState) -> ConnectionSettings {
    let mut cfg = env_defaults_from(|key| std::env::var(key).ok());
    if let Some(saved) = saved_connection(st) {
        apply_saved(&mut cfg, saved);
    }
    if cfg.provider == "ollama" {
        cfg.base_url = ollama_root(&cfg.base_url);
    }
    cfg
}

/// 环境变量层 + 内置默认。抽成闭包入参，单测可以直接喂输入，不必改进程环境。
fn env_defaults_from(get: impl Fn(&str) -> Option<String>) -> ConnectionSettings {
    let mut cfg = ConnectionSettings {
        provider: String::new(),
        base_url: String::new(),
        api_key: String::new(),
        model: String::new(),
        summary_model: String::new(),
        summary_base_url: String::new(),
        summary_num_gpu: None,
        num_gpu: None,
        temperature: 0.0,
        max_tokens: 400,
        top_p: 0.0,
        frequency_penalty: 0.0,
        presence_penalty: 0.0,
        repetition_penalty: default_repetition_penalty(),
        context_tokens: None,
    };
    let text = |key: &str| {
        get(key)
            .map(|raw| raw.trim().to_string())
            .filter(|raw| !raw.is_empty())
    };
    if let Some(v) = text("ZHUO_API_BASE") {
        cfg.base_url = v;
    }
    if let Some(v) = text("ZHUO_API_KEY") {
        cfg.api_key = v;
    }
    // 模型名没设就保持空：前端据此显示「未配置模型」的引导态
    if let Some(v) = text("ZHUO_MODEL") {
        cfg.model = v;
    }
    if let Some(v) = text("ZHUO_SUMMARY_MODEL") {
        cfg.summary_model = v;
    }
    if let Some(n) = get("ZHUO_MAIN_NUM_GPU").and_then(|raw| raw.trim().parse::<i64>().ok()) {
        cfg.num_gpu = Some(n);
    }
    cfg
}

/// 面板里存过的那份设置。取完就释放锁，不跨到任何 `hub.*` 调用。
fn saved_connection(st: &ServerState) -> Option<ConnectionSettings> {
    let raw = {
        let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
        mem.get_setting("connection").ok().flatten()
    };
    raw.and_then(|s| serde_json::from_str::<ConnectionSettings>(&s).ok())
}

/// 面板覆盖环境变量。同样遵循「非空才覆盖」，所以面板里没动过的字段继续吃环境变量。
fn apply_saved(cfg: &mut ConnectionSettings, saved: ConnectionSettings) {
    if !saved.provider.trim().is_empty() {
        cfg.provider = saved.provider;
    }
    if !saved.base_url.trim().is_empty() {
        cfg.base_url = saved.base_url;
    }
    if !saved.model.trim().is_empty() {
        cfg.model = saved.model;
    }
    if !saved.summary_model.trim().is_empty() {
        cfg.summary_model = saved.summary_model;
    }
    if !saved.summary_base_url.trim().is_empty() {
        cfg.summary_base_url = saved.summary_base_url;
    }
    if saved.summary_num_gpu.is_some() {
        cfg.summary_num_gpu = saved.summary_num_gpu;
    }
    if saved.num_gpu.is_some() {
        cfg.num_gpu = saved.num_gpu;
    }
    if !saved.api_key.trim().is_empty() && saved.api_key != MASKED_KEY {
        // 界面上填的 key 优先级高于环境变量：环境变量只是首次启动的默认值，
        // 否则用户改了设置却仍被 .env 里的旧 key 覆盖，接口会一直 401。
        cfg.api_key = saved.api_key;
    }
    cfg.temperature = saved.temperature;
    cfg.max_tokens = saved.max_tokens;
    cfg.top_p = saved.top_p;
    cfg.frequency_penalty = saved.frequency_penalty;
    cfg.presence_penalty = saved.presence_penalty;
    cfg.repetition_penalty = saved.repetition_penalty;
    cfg.context_tokens = saved.context_tokens;
}

/// 当前生效配置主要来自哪一层，只用于启动日志和设置面板的提示文案。
pub fn config_source(st: &ServerState) -> &'static str {
    if saved_connection(st).is_some() {
        "面板"
    } else if std::env::var("ZHUO_MODEL").is_ok() || std::env::var("ZHUO_API_BASE").is_ok() {
        "环境变量"
    } else {
        "内置默认"
    }
}

// ---------- E4 覆盖链：全局 → 书 → 调用点 ----------

/// 书级覆盖（E4）：一本书自己的采样与上下文预算，存在 `book_connection:<书>` 设置里。
///
/// 只允许动采样与预算：model / base_url / api_key / num_gpu 是「一份权重」的
/// 承重墙（冻结线 4），书级换了模型 = 让 Ollama 再加载一份 18GB，聊天卡 20~27 秒。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct BookConnectionOverride {
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub top_p: Option<f32>,
    #[serde(default)]
    pub frequency_penalty: Option<f32>,
    #[serde(default)]
    pub presence_penalty: Option<f32>,
    #[serde(default)]
    pub repetition_penalty: Option<f32>,
    #[serde(default)]
    pub context_tokens: Option<u32>,
}

/// 书级覆盖的设置键：`book_connection:<书目录键>`。
pub fn book_override_key(book: &str) -> String {
    format!("book_connection:{book}")
}

/// 读这本书的覆盖设置，没设过就是 None。
pub fn saved_book_override(st: &ServerState, book: &str) -> Option<BookConnectionOverride> {
    if book.trim().is_empty() {
        return None;
    }
    let raw = {
        let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
        mem.get_setting(&book_override_key(book)).ok().flatten()
    };
    raw.and_then(|s| serde_json::from_str::<BookConnectionOverride>(&s).ok())
}

/// 覆盖链合并（E4）：全局（面板/环境变量）→ 书级 → 调用点（请求里再带 model 等）。
/// 书级只覆盖写过（Some）的字段，别的字段继续吃全局。
pub fn connection_settings_for_book(st: &ServerState, book: &str) -> ConnectionSettings {
    let mut cfg = connection_settings(st);
    let Some(ov) = saved_book_override(st, book) else {
        return cfg;
    };
    if let Some(v) = ov.temperature {
        cfg.temperature = v;
    }
    if let Some(v) = ov.max_tokens {
        cfg.max_tokens = v;
    }
    if let Some(v) = ov.top_p {
        cfg.top_p = v;
    }
    if let Some(v) = ov.frequency_penalty {
        cfg.frequency_penalty = v;
    }
    if let Some(v) = ov.presence_penalty {
        cfg.presence_penalty = v;
    }
    if let Some(v) = ov.repetition_penalty {
        cfg.repetition_penalty = v;
    }
    if let Some(v) = ov.context_tokens {
        cfg.context_tokens = Some(v);
    }
    cfg
}

pub fn api_key_source(st: &ServerState) -> &'static str {
    let in_db = saved_connection(st)
        .map(|c| !c.api_key.trim().is_empty() && c.api_key != MASKED_KEY)
        .unwrap_or(false);
    if in_db {
        "settings"
    } else if st.env_api_key {
        "env"
    } else {
        "default"
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChatLoreEntry {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub keys: String,
    #[serde(default)]
    pub content: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RegexScript {
    #[serde(default, alias = "scriptName")]
    pub script_name: String,
    #[serde(default, alias = "findRegex")]
    pub find_regex: String,
    #[serde(default, alias = "replaceString")]
    pub replace_string: String,
    #[serde(default)]
    pub placement: Vec<i64>,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default, alias = "promptOnly")]
    pub prompt_only: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ServerState;

    fn env_from(pairs: &'static [(&'static str, &'static str)]) -> ConnectionSettings {
        env_defaults_from(move |key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
        })
    }

    #[test]
    fn only_environment_is_used_when_panel_is_empty() {
        let cfg = env_from(&[
            ("ZHUO_API_BASE", "http://127.0.0.1:11434"),
            ("ZHUO_API_KEY", "env-key"),
            ("ZHUO_MODEL", "env-model"),
            ("ZHUO_MAIN_NUM_GPU", "13"),
        ]);
        assert_eq!(cfg.base_url, "http://127.0.0.1:11434", "环境变量地址应生效");
        assert_eq!(cfg.api_key, "env-key", "环境变量 key 应生效");
        assert_eq!(cfg.model, "env-model", "环境变量模型应生效");
        assert_eq!(cfg.num_gpu, Some(13), "环境变量 GPU 层数应生效");

        assert_eq!(
            env_from(&[]).model,
            "",
            "没有任何来源时模型必须留空（前端据此显示未配置引导态）"
        );
    }

    #[test]
    fn only_panel_is_used_when_environment_is_empty() {
        let st = ServerState::for_test();
        {
            let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
            mem.set_setting(
                "connection",
                r#"{"provider":"openai","base_url":"https://panel.example/v1","api_key":"panel-key","model":"panel-model","num_gpu":7}"#,
            )
            .expect("写入面板设置");
        }
        let resolved = connection_settings(&st);
        assert_eq!(resolved.provider, "openai", "面板里的 provider 应生效");
        assert_eq!(
            resolved.base_url, "https://panel.example/v1",
            "面板地址应生效"
        );
        assert_eq!(resolved.api_key, "panel-key", "面板 key 应生效");
        assert_eq!(resolved.model, "panel-model", "面板模型应生效");
        assert_eq!(resolved.num_gpu, Some(7), "面板 GPU 层数应生效");
        assert_eq!(api_key_source(&st), "settings", "来源应标记为面板");
    }

    #[test]
    fn panel_wins_over_environment_on_conflict() {
        let mut cfg = env_from(&[
            ("ZHUO_API_BASE", "http://env.example/v1"),
            ("ZHUO_API_KEY", "env-key"),
            ("ZHUO_MODEL", "env-model"),
            ("ZHUO_MAIN_NUM_GPU", "13"),
        ]);
        let saved: ConnectionSettings = serde_json::from_str(
            r#"{"provider":"custom","base_url":"https://panel.example/v1","api_key":"panel-key","model":"panel-model","num_gpu":9}"#,
        )
        .expect("解析面板设置");
        apply_saved(&mut cfg, saved);

        assert_eq!(cfg.base_url, "https://panel.example/v1", "冲突时面板地址赢");
        assert_eq!(cfg.api_key, "panel-key", "冲突时面板 key 赢");
        assert_eq!(cfg.model, "panel-model", "冲突时面板模型赢");
        assert_eq!(cfg.num_gpu, Some(9), "冲突时面板 GPU 层数赢");
    }

    #[test]
    fn book_override_layers_on_top_of_global_sampling_only() {
        let st = ServerState::for_test();
        {
            let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
            mem.set_setting(
                "connection",
                r#"{"provider":"ollama","model":"glm-4.7-flash","num_gpu":12,"temperature":0.7,"max_tokens":1200,"context_tokens":8192}"#,
            )
            .expect("写入全局设置");
            mem.set_setting(
                &book_override_key("书A_chat-1"),
                r#"{"temperature":1.1,"max_tokens":900}"#,
            )
            .expect("写入书级覆盖");
        }
        // 没设覆盖的书：原样吃全局
        let plain = connection_settings_for_book(&st, "别的书");
        assert!((plain.temperature - 0.7).abs() < 1e-6);
        assert_eq!(plain.max_tokens, 1200);

        // 设过覆盖的书：采样生效，承重墙字段原封不动
        let merged = connection_settings_for_book(&st, "书A_chat-1");
        assert!(
            (merged.temperature - 1.1).abs() < 1e-6,
            "书级温度应覆盖全局"
        );
        assert_eq!(merged.max_tokens, 900, "书级 max_tokens 应覆盖全局");
        assert_eq!(merged.model, "glm-4.7-flash", "模型是承重墙，书级不许动");
        assert_eq!(merged.num_gpu, Some(12), "GPU 层数是承重墙，书级不许动");
        assert_eq!(merged.context_tokens, Some(8192), "没写过的字段继续吃全局");

        // 覆盖链只认 Some：全 None 等于没设过
        let none_all = serde_json::from_str::<BookConnectionOverride>("{}").expect("解析");
        assert!(none_all.temperature.is_none());
    }

    #[test]
    fn panel_leftovers_do_not_blank_environment_defaults() {
        let mut cfg = env_from(&[
            ("ZHUO_API_BASE", "http://env.example/v1"),
            ("ZHUO_MODEL", "env-model"),
        ]);
        // 面板只改过温度，没碰地址与模型
        let saved: ConnectionSettings =
            serde_json::from_str(r#"{"temperature":0.9}"#).expect("解析面板设置");
        apply_saved(&mut cfg, saved);

        assert_eq!(
            cfg.base_url, "http://env.example/v1",
            "面板没填地址时应保留环境变量"
        );
        assert_eq!(cfg.model, "env-model", "面板没填模型时应保留环境变量");
        assert!((cfg.temperature - 0.9).abs() < 1e-6, "面板改过的温度应生效");
    }

    #[test]
    fn masked_key_does_not_override_environment() {
        let mut cfg = env_from(&[("ZHUO_API_KEY", "env-key")]);
        let saved: ConnectionSettings =
            serde_json::from_str(r#"{"api_key":"••••••••"}"#).expect("解析面板设置");
        apply_saved(&mut cfg, saved);
        assert_eq!(cfg.api_key, "env-key", "掩码不是真 key，不能盖掉环境变量");
    }

    #[test]
    fn blank_environment_values_are_ignored() {
        let cfg = env_from(&[
            ("ZHUO_API_BASE", "   "),
            ("ZHUO_MODEL", ""),
            ("ZHUO_MAIN_NUM_GPU", "not-a-number"),
        ]);
        assert_eq!(cfg.base_url, "", "空白环境变量视为未设置");
        assert_eq!(cfg.model, "", "空模型名视为未设置");
        assert_eq!(cfg.num_gpu, None, "非数字的 GPU 层数应被忽略");
    }

    fn cfg_with(json: &str) -> ConnectionSettings {
        serde_json::from_str::<ConnectionSettings>(json).expect("解析配置")
    }

    #[test]
    fn extraction_falls_back_to_main_model() {
        let cfg = cfg_with(
            r#"{"provider":"ollama","model":"glm-4.7-flash","num_gpu":12,"context_tokens":8192}"#,
        );
        assert_eq!(
            cfg.extraction_model(),
            "glm-4.7-flash",
            "留空应回落主模型，而不是关掉提取"
        );
        assert_eq!(
            cfg.extraction_num_gpu(),
            Some(12),
            "跟随主模型时 GPU 层数必须与聊天一致，否则每次提取都要重载权重"
        );
        assert_eq!(
            cfg.extraction_base_url(),
            None,
            "跟随主模型时不该单独指地址"
        );
        assert!(!cfg.extraction_is_separate());
    }

    #[test]
    fn extraction_uses_own_model_when_filled() {
        let cfg = cfg_with(
            r#"{"provider":"ollama","model":"main","summary_model":"tagger","summary_base_url":"http://127.0.0.1:11434/","summary_num_gpu":0,"num_gpu":12}"#,
        );
        assert_eq!(cfg.extraction_model(), "tagger", "填了就用自己的模型");
        assert_eq!(
            cfg.extraction_base_url(),
            Some("http://127.0.0.1:11434/"),
            "单独填模型时可以另指地址"
        );
        assert_eq!(cfg.extraction_num_gpu(), Some(0), "单独模型用自己的层数");
        assert!(cfg.extraction_is_separate());
    }

    #[test]
    fn extraction_is_off_only_without_any_model() {
        let cfg = cfg_with("{}");
        assert_eq!(cfg.extraction_model(), "", "主模型也没配时才是空");
        assert_eq!(
            cfg.extraction_num_gpu(),
            None,
            "非 ollama 供应商不下发 num_gpu"
        );
    }

    /// 留空不是「让 Ollama 自己决定」：不发 num_gpu 会让整条请求退回 /v1，
    /// 那里没有 options 也没有 think，思考模型直接把正文返回成空串。
    #[test]
    fn missing_num_gpu_falls_back_to_twelve_layers() {
        let cfg = cfg_with(r#"{"provider":"ollama","model":"glm-4.7-flash"}"#);
        assert_eq!(
            cfg.num_gpu, None,
            "字段本身仍保持「没填」，前端才能显示引导态"
        );
        assert_eq!(
            cfg.ollama_num_gpu(),
            Some(DEFAULT_NUM_GPU),
            "本地通道必须显式下发层数，否则会静默退回兼容通道"
        );
        assert_eq!(
            cfg.extraction_num_gpu(),
            Some(DEFAULT_NUM_GPU),
            "提取跟随主模型时层数必须一致，否则每次提取都要重载 18GB 权重"
        );
    }

    #[test]
    fn explicit_zero_still_means_cpu_only() {
        let cfg = cfg_with(r#"{"provider":"ollama","model":"m","num_gpu":0}"#);
        assert_eq!(
            cfg.ollama_num_gpu(),
            Some(0),
            "填 0 是明确要纯 CPU，不能改写成 12"
        );
    }

    #[test]
    fn cloud_provider_sends_no_num_gpu() {
        let cfg = cfg_with(r#"{"provider":"openai","model":"m"}"#);
        assert_eq!(cfg.ollama_num_gpu(), None, "云端没有 num_gpu 这个概念");
    }

    /// llama-server 只有 OpenAI 兼容端点：必须补 /v1，且不能发 Ollama 的 options。
    #[test]
    fn llamacpp_speaks_openai_and_gets_v1_suffix() {
        let cfg = cfg_with(
            r#"{"provider":"llamacpp","base_url":"http://127.0.0.1:8080","model":"glm-local","num_gpu":12}"#,
        );
        assert_eq!(
            api_base_url(&cfg, true),
            "http://127.0.0.1:8080/v1",
            "llama-server 的 OpenAI 端点在 /v1 下，原生开关对它无效"
        );
        assert_eq!(
            api_base_url(&cfg, false),
            "http://127.0.0.1:8080/v1",
            "已经带 /v1 的不重复补"
        );
        assert_eq!(
            cfg.ollama_num_gpu(),
            None,
            "llama-server 用启动参数分层，不吃 options"
        );
        assert_eq!(cfg.ollama_num_ctx(), None);
    }

    #[test]
    fn llamacpp_base_with_v1_is_not_doubled() {
        let cfg = cfg_with(
            r#"{"provider":"llamacpp","base_url":"http://127.0.0.1:8080/v1/","model":"m"}"#,
        );
        assert_eq!(api_base_url(&cfg, true), "http://127.0.0.1:8080/v1");
    }

    #[test]
    fn repetition_penalty_default_is_positive() {
        assert!(
            cfg_with("{}").repetition_penalty > 0.0,
            "默认 0 会被 Ollama 当非法参数 400"
        );
        assert!(
            env_from(&[]).repetition_penalty > 0.0,
            "环境变量层也必须是正数"
        );
    }
}
