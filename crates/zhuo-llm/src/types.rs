//! 消息、事件、配置与结果结构（不持有传输逻辑）。

use serde::{Deserialize, Serialize};
use std::path::Path;

pub const FIRST_TOKEN_TIMEOUT_ERROR: &str = "first token timeout";

/// 默认推理端点：本地 Ollama 的 OpenAI 兼容层。
/// 与 Ollama 的已知差异均已兼容：首帧 delta 带 role、独立 finish_reason 帧、
/// `choices:[]` + usage + timings 的用量帧（include_usage 会被 Ollama 接受）。
/// 可用 `ZHUO_API_BASE` 环境变量覆盖（如换成 llama-server 的 `http://127.0.0.1:8080/v1`）。
pub const DEFAULT_BASE: &str = "http://localhost:11434/v1";

/// 默认 API key：Ollama 不校验 key，占位即可。
pub const DEFAULT_API_KEY: &str = "ollama";
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Msg {
    pub role: String,
    pub content: String,
}

impl Msg {
    pub fn new(role: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: role.into(),
            content: content.into(),
        }
    }
    pub fn system(content: impl Into<String>) -> Self {
        Self::new("system", content)
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self::new("user", content)
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self::new("assistant", content)
    }
}
/// Token 用量。不同厂商可能返回数字或字符串，统一收成 u64。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
    /// 上游明确报告的缓存命中（OpenAI 风格的 `prompt_tokens_details.cached_tokens`）。
    /// 不报就是 None，不猜。
    pub cached_tokens: Option<u64>,
    /// 上游报告的思考 token 数（`completion_tokens_details.reasoning_tokens`）。
    /// 有些网关只报数、不下发思考正文——空正文时要靠它认出「思考吃光预算」。
    pub reasoning_tokens: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseEvent {
    Token(String),
    /// 推理模型的思考过程（OpenAI 的 delta.reasoning_content / Ollama 的 message.thinking）。
    /// 不进正文，只用于判断「正文为空是不是被思考吃满了预算」。
    Reasoning(String),
    /// 上游给的结束原因：stop / length / ……（缺省为空）
    FinishReason(String),
    Usage(Usage),
    Done,
}
#[derive(Debug, Clone)]
pub struct StreamConfig<'a> {
    pub base_url: &'a str,
    pub api_key: &'a str,
    pub model: &'a str,
    /// 请求带 stream_options.include_usage，用于取真 API 的 prompt_tokens 基线
    pub include_usage: bool,
    /// 原始 SSE 字节流落盘路径（None 不 dump）
    pub dump_path: Option<&'a Path>,
    /// 强制 JSON 输出模式（如 "json_object"），用于让模型稳定吐合法 JSON（抽取类任务）
    pub response_format: Option<&'a str>,
    /// B8 约束解码：JSON Schema（OpenAI `response_format.json_schema` / Ollama `format`）。
    /// 设了它优先于 `response_format`；不支持的服务端由调用方捕获错误后回退。
    pub response_schema: Option<&'a serde_json::Value>,
    /// 采样温度（None 用服务端默认）；抽取类任务建议设 0 以获得稳定可复现结果
    pub temperature: Option<f32>,
    /// Maximum generated tokens. None uses the provider default.
    pub max_tokens: Option<u32>,
    pub top_p: Option<f32>,
    pub frequency_penalty: Option<f32>,
    pub presence_penalty: Option<f32>,
    pub repetition_penalty: Option<f32>,
    /// Ollama GPU/CPU 分流：None = 不发 options；Some(99) 全 GPU，Some(0) 强制 CPU。
    pub num_gpu: Option<i64>,
    /// KV cache 的上下文长度（Ollama 的 `options.num_ctx`）。
    ///
    /// 必须和本机的上下文预算用同一个数：一是 Ollama 默认只有 4096，
    /// 预算算到 8192 就会被上游静默截断；二是 **num_ctx 变了 Ollama 会重载整个模型**
    /// （18GB 权重重读 20~27 秒），所以聊天和后台提取必须传同一个值。
    pub num_ctx: Option<u32>,
    /// true = 走 Ollama 原生 `/api/chat`，让 options.num_gpu 真正生效。
    /// Ollama 的 OpenAI 兼容层会丢弃请求体里的 options 字段，不可用。
    pub ollama_native: bool,
    /// 停止串：模型生成到任一序列即截断（含序列自身）。
    /// 建议：["\n{user_name}:", "\n{user_name}：", "\n{char_name}:", "\n{char_name}："]。
    /// 带 \n 前缀和冒号后缀，只匹配发言标记，不会把角色名字出现在对话正文中时误切。
    /// OpenAI 兼容层最多 4 个，内部自动截断；Ollama 原生无此限制。
    pub keep_alive: Option<&'a str>,
    pub stop: Option<&'a [String]>,
    /// Ollama 原生 `think` 参数。`Some(false)` 会写进请求体顶层 `think: false`，
    /// 关掉思考模型的思维链。
    ///
    /// GLM-4.7-Flash、qwen3 这类思考模型若不关，会把 num_predict 全烧在思考上，
    /// `message.content` 返回空串 —— 表现就是「卡片不可解析」，且日志里什么都没有。
    pub think: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct StreamOutcome {
    pub content: String,
    pub usage: Option<Usage>,
    /// 是否收到 [DONE]；false 表示服务端直接断流，内容仍可能完整
    pub done: bool,
    /// 是否被调用方主动中断（on_token 返回 false）；部分内容保留在 content
    pub aborted: bool,
    /// 推理模型的思考正文（不进上下文，仅诊断用）
    pub reasoning: String,
    /// 上游结束原因；None = 上游没给
    pub finish_reason: Option<String>,
}

impl StreamOutcome {
    /// 上游报的思考 token 数；没报就是 0，不猜。
    fn reported_reasoning_tokens(&self) -> u64 {
        self.usage
            .as_ref()
            .and_then(|u| u.reasoning_tokens)
            .unwrap_or(0)
    }

    /// 正文为空、且上游是被长度截断的 —— 基本等于「思考把预算吃光了」。
    /// 思考证据认两种：流里真有思考正文；或网关只报数（reasoning_tokens > 0）。
    pub fn truncated_by_reasoning(&self) -> bool {
        self.content.trim().is_empty()
            && self.finish_reason.as_deref() == Some("length")
            && (!self.reasoning.trim().is_empty() || self.reported_reasoning_tokens() > 0)
    }

    /// 给用户看的错误说明；不该报错时返回 None。
    pub fn empty_content_error(&self) -> Option<String> {
        if !self.content.trim().is_empty() {
            return None;
        }
        if self.truncated_by_reasoning() {
            let thought = if self.reasoning.trim().is_empty() {
                format!("{} token", self.reported_reasoning_tokens())
            } else {
                format!("{} 字", self.reasoning.chars().count())
            };
            return Some(format!(
                "模型的思考过程占满了 max_tokens（思考 {thought}，正文 0 字），请把最大生成长度调大（建议 1200 以上）或换非推理模型"
            ));
        }
        // 没截断但光想不说：推理模型偶尔整轮只输出思考。给出可行动的提示，
        // 而不是让用户对着「空回复」三个字猜。
        if self.reported_reasoning_tokens() > 0 {
            return Some(format!(
                "模型只思考没说话（思考 {} token，正文 0 字），请重新生成；反复出现就调大最大生成长度",
                self.reported_reasoning_tokens()
            ));
        }
        None
    }
}
