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
    pub(crate) response_format: Option<Value>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) num_gpu: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) num_ctx: Option<u32>,
}

impl ChatOptions {
    /// 两个字段都没设就不发 options（避免给不认识的端点塞空对象）。
    pub(crate) fn from_cfg(num_gpu: Option<i64>, num_ctx: Option<u32>) -> Option<Self> {
        (num_gpu.is_some() || num_ctx.is_some()).then_some(Self { num_gpu, num_ctx })
    }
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
    if let Some(v) = cfg.num_ctx {
        options.insert("num_ctx".into(), json!(v));
    }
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
    // 0 不是「关闭惩罚」，而是 Ollama 眼里的非法值（直接 400）。
    // 配置层已经把默认值改成 1.1，这里再兜一道：非正数一律不发。
    if let Some(v) = cfg.repetition_penalty.filter(|v| *v > 0.0) {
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
    if let Some(schema) = cfg.response_schema {
        // Ollama 原生 `format` 直接接受 JSON Schema 对象（llama.cpp 系同样认）。
        body["format"] = schema.clone();
    } else if cfg.response_format == Some("json_object") {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn native_body(repetition: Option<f32>) -> Value {
        let cfg = StreamConfig {
            base_url: "http://127.0.0.1:11434",
            api_key: "ollama",
            model: "glm-4.7-flash",
            include_usage: false,
            dump_path: None,
            response_format: None,
            response_schema: None,
            temperature: Some(0.8),
            max_tokens: Some(400),
            top_p: Some(0.9),
            frequency_penalty: None,
            presence_penalty: None,
            repetition_penalty: repetition,
            num_gpu: Some(12),
            num_ctx: Some(4096),
            ollama_native: true,
            keep_alive: Some("30m"),
            stop: None,
            think: Some(false),
        };
        ollama_native_body(&cfg, &[Msg::user("你好")], 12)
    }

    #[test]
    fn native_body_passes_json_schema_as_format() {
        let schema = json!({"type": "object", "required": ["recap", "facts"]});
        let mut cfg = StreamConfig {
            base_url: "http://127.0.0.1:11434",
            api_key: "ollama",
            model: "glm-4.7-flash",
            include_usage: false,
            dump_path: None,
            response_format: None,
            response_schema: Some(&schema),
            temperature: Some(0.0),
            max_tokens: Some(400),
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            repetition_penalty: Some(1.1),
            num_gpu: Some(12),
            num_ctx: Some(4096),
            ollama_native: true,
            keep_alive: Some("30m"),
            stop: None,
            think: Some(false),
        };
        let body = ollama_native_body(&cfg, &[Msg::user("你好")], 12);
        assert_eq!(body["format"], schema);
        cfg.response_schema = None;
        let body = ollama_native_body(&cfg, &[Msg::user("你好")], 12);
        assert!(body.get("format").is_none(), "关着时请求体没有 format");
    }

    #[test]
    fn zero_repetition_penalty_is_never_sent() {
        let body = native_body(Some(0.0));
        assert!(
            body["options"].get("repeat_penalty").is_none(),
            "repeat_penalty: 0 会被 Ollama 当非法参数直接 400，非正数一律不下发"
        );
    }

    #[test]
    fn positive_repetition_penalty_is_sent_verbatim() {
        let body = native_body(Some(1.1));
        let sent = body["options"]["repeat_penalty"]
            .as_f64()
            .expect("正数惩罚必须下发");
        assert!(
            (sent - f64::from(1.1f32)).abs() < 1e-9,
            "下发值应与配置一致（f32 → f64 会有精度尾巴）"
        );
    }

    #[test]
    fn think_flag_and_keep_alive_reach_the_native_body() {
        let body = native_body(Some(1.1));
        assert_eq!(
            body["think"],
            json!(false),
            "思考模型必须显式关思考，否则 num_predict 被思维链吃光、正文为空"
        );
        assert_eq!(body["keep_alive"], json!("30m"));
        assert_eq!(body["options"]["num_gpu"], json!(12));
    }
}
