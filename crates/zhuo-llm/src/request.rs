//! OpenAI / Ollama 原生请求体构造、事件向结果归并。

use crate::types::{Msg, SseEvent, StreamConfig, StreamOutcome};
use serde::Serialize;
use serde_json::{json, Value};

pub(crate) fn is_stop_none(stop: &Option<&[String]>) -> bool {
    stop.as_ref().is_none_or(|s| s.is_empty())
}

#[derive(Serialize)]
pub(crate) struct ChatReq<'a> {
    pub(crate) model: &'a str,
    pub(crate) messages: &'a [Msg],
    pub(crate) stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) stream_options: Option<StreamOptionsReq>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) response_format: Option<ResponseFormatReq<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) frequency_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) presence_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) repetition_penalty: Option<f32>,
    /// Ollama 扩展：GPU 层数（99 = 尽量全上 GPU，0 = 纯 CPU）。
    /// OpenAI 官方端点不认识该字段，仅在本地 Ollama 目标上发送。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) options: Option<ChatOptions>,
    /// 停止串：OpenAI 兼容层最多 4 个，内部自动截断；Ollama 原生无此限制。
    #[serde(skip_serializing_if = "is_stop_none")]
    pub(crate) stop: Option<&'a [String]>,
}

#[derive(Serialize)]
pub(crate) struct ChatOptions {
    pub(crate) num_gpu: i64,
}

#[derive(Serialize)]
pub(crate) struct ResponseFormatReq<'a> {
    #[serde(rename = "type")]
    pub(crate) kind: &'a str,
}

#[derive(Serialize)]
pub(crate) struct StreamOptionsReq {
    pub(crate) include_usage: bool,
}
/// 应用一个事件到 outcome。返回 false = 调用方要求中断（不再拉取后续字节）。
pub(crate) fn apply(
    ev: SseEvent,
    outcome: &mut StreamOutcome,
    on_token: &mut impl FnMut(&str) -> bool,
) -> bool {
    match ev {
        SseEvent::Token(t) => {
            outcome.content.push_str(&t);
            on_token(&t)
        }
        SseEvent::Reasoning(t) => {
            outcome.reasoning.push_str(&t);
            true
        }
        SseEvent::FinishReason(r) => {
            outcome.finish_reason = Some(r);
            true
        }
        SseEvent::Usage(u) => {
            outcome.usage = Some(u);
            true
        }
        SseEvent::Done => true,
    }
}
/// 流式对话（扩展版）：逐 token 回调 + 用量采集 + 可选原始字节 dump。
/// `on_token` 返回 `false` 表示**主动中断**：立刻停止拉取上游字节（等价断开对
/// 推理服务的连接），已收到的部分内容保留在 `StreamOutcome::content`，
/// `aborted = true`。典型用途：用户点「停止生成」/ 客户端断开时释放显存。
/// 本地 Ollama 的 OpenAI 兼容层（`middleware/openai.go`）会把请求体重写成
/// `api.ChatRequest`，`ChatCompletionRequest` 并没有 `options` 字段，客户端塞的
/// `options.num_gpu` 会被静默丢弃。要让 GPU/CPU 分流真正生效，必须走原生 `/api/chat`。
pub(crate) fn ollama_native_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    let root = base
        .strip_suffix("/v1")
        .unwrap_or(base)
        .trim_end_matches('/');
    format!("{root}/api/chat")
}

/// 原生 `/api/chat` 请求体：options.num_gpu 在这里才是 Ollama 认的参数。
pub(crate) fn ollama_native_body(cfg: &StreamConfig<'_>, messages: &[Msg], num_gpu: i64) -> Value {
    let mut options = serde_json::Map::new();
    options.insert("num_gpu".into(), json!(num_gpu));
    if let Some(v) = cfg.temperature {
        options.insert("temperature".into(), json!(v));
    }
    if let Some(v) = cfg.max_tokens {
        options.insert("num_predict".into(), json!(v));
    }
    if let Some(v) = cfg.top_p {
        options.insert("top_p".into(), json!(v));
    }
    if let Some(v) = cfg.frequency_penalty {
        options.insert("frequency_penalty".into(), json!(v));
    }
    if let Some(v) = cfg.presence_penalty {
        options.insert("presence_penalty".into(), json!(v));
    }
    if let Some(v) = cfg.repetition_penalty {
        options.insert("repeat_penalty".into(), json!(v));
    }
    if let Some(v) = cfg.stop.filter(|s| !s.is_empty()) {
        options.insert("stop".into(), json!(v));
    }
    let mut body = json!({
        "model": cfg.model,
        "messages": messages,
        "stream": true,
        "options": options,
    });
    if cfg.response_format == Some("json_object") {
        body["format"] = json!("json");
    }
    // 闲置后不要立刻卸载模型：重读 18GB 权重比生成本身还慢。
    if let Some(keep) = cfg.keep_alive {
        body["keep_alive"] = json!(keep);
    }
    // 思考模型必须显式关掉思维链：否则 num_predict 被思考吃光，正文为空串。
    if let Some(think) = cfg.think {
        body["think"] = json!(think);
    }
    body
}
