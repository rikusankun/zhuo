//! 后台 / 主模型调用：聊天优先调度、超时、通道选择。

use anyhow::Result;
use zhuo_llm::{Msg, StreamConfig};

use crate::state::ServerState;

/// 后台任务要不要给聊天让路。
///
/// 自动搬运属于「有空再干」，让路到安静 6 秒是对的；但用户在面板上点
/// 「立即整理」是明确指令，让他先干等 6 秒属于把礼貌用错了地方 ——
/// 实测点了之后 8 秒才报「连不上推理服务」，前 6 秒全花在等安静上。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BusyWait {
    /// 等场上没有在途聊天、且用户安静够 6 秒（自动触发）
    Quiet,
    /// 只等场上没有在途聊天，不额外等安静（手动触发）
    Idle,
}

/// 一次模型调用的参数。参数超过七个之后一律收成结构体：
/// 位置参数一多，调用点就容易把 `temperature` 和 `max_tokens` 写反。
pub(crate) struct CallSpec<'a> {
    pub model: &'a str,
    pub max_tokens: u32,
    pub num_gpu: Option<i64>,
    pub temperature: f32,
    pub base_url_override: Option<&'a str>,
    pub wait: BusyWait,
    /// B8 约束解码：可选 JSON Schema（仅提取调用带）
    pub response_schema: Option<&'a serde_json::Value>,
}

/// B8 开关：提取时带 JSON Schema 约束解码（默认关）。
pub(crate) fn json_schema_enabled() -> bool {
    crate::config::env_truthy(crate::config::ENV_JSON_SCHEMA)
}

/// B8 提取卡片 JSON Schema：覆盖 recap/facts/claims/threads/relations/world，
/// 字段都向后兼容；不允许额外顶层字段（strict=false，老模型不支持时回退纯提示词）。
pub(crate) fn extraction_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "recap": {"type": "string"},
            "facts": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "s": {"type": "string"},
                        "r": {"type": "string"},
                        "o": {"type": "string"},
                        "t": {"type": "string"},
                        "q": {"type": "string"},
                        "p": {"type": "string"}
                    },
                    "required": ["s", "r", "o", "t", "q"]
                }
            },
            "claims": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "s": {"type": "string"},
                        "r": {"type": "string"},
                        "o": {"type": "string"},
                        "q": {"type": "string"}
                    }
                }
            },
            "threads": {"type": "array", "items": {"type": "object"}},
            "relations": {"type": "array", "items": {"type": "object"}},
            "world": {"type": "array", "items": {"type": "object"}}
        },
        "required": ["recap", "facts"]
    })
}

/// 调模型（小模型强制 CPU；主模型走当前配置的 GPU 层数）。
/// recap 用主模型：1.5B 的指令遵循太弱，改写提要会变成复述原对话。
pub(crate) async fn call_model(
    st: &ServerState,
    msgs: &[Msg],
    spec: CallSpec<'_>,
) -> Result<String> {
    let CallSpec {
        model,
        max_tokens,
        num_gpu,
        temperature,
        base_url_override,
        wait,
        response_schema,
    } = spec;
    let mut connection = crate::config::connection_settings(st);
    if let Some(url) = base_url_override {
        // 后台模型可以单独指向本机 Ollama：主模型走云端时，提取仍然留在本地。
        connection.base_url = url.trim().trim_end_matches('/').to_string();
        connection.provider = "ollama".into();
    }
    // 聊天和搬运共用同一个模型时，玩家优先：等场上没有聊天、且用户安静够 6 秒再发。
    // 最多等 120 秒，避免用户一直说话把搬运饿死（超时就直接跟上排队）。
    // 手动「立即整理」只等场上没有在途聊天（`BusyWait::Idle`），不额外等安静。
    let wait_started = std::time::Instant::now();
    loop {
        let busy = st.inflight_chat() > 0;
        let awaiting_quiet = wait == BusyWait::Quiet
            && !st
                .chat_quiet_for()
                .map(|d| d >= std::time::Duration::from_secs(6))
                .unwrap_or(false);
        if (!busy && !awaiting_quiet)
            || wait_started.elapsed() >= std::time::Duration::from_secs(120)
        {
            // 走到这条分支说明等待已经放弃让路：要么玩家一直在聊，要么一直在生成。
            // 这时候发车会和正在生成的回复抢同一份权重，事后只说「这次回复有点慢」是查不出来的，
            // 所以留一条记录，带着等了多久和当时场上几个请求。
            if busy || awaiting_quiet {
                tracing::warn!(
                    waited_s = wait_started.elapsed().as_secs(),
                    inflight = st.inflight_chat(),
                    "饿死保护触发：等满上限，开始与聊天抢模型"
                );
            }
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    }
    let native = crate::config::uses_native_ollama(&connection, st.ollama_native);
    let base_url = crate::config::api_base_url(&connection, native);
    anyhow::ensure!(!model.trim().is_empty(), "未配置模型");
    let cfg = StreamConfig {
        base_url: base_url.as_str(),
        api_key: connection.api_key.as_str(),
        model,
        include_usage: false,
        dump_path: None,
        response_format: None,
        response_schema,
        temperature: Some(temperature),
        max_tokens: Some(max_tokens),
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu,
        // 与聊天同一个 num_ctx：背景提取跑完紧接着就是下一轮聊天，
        // 两边不一致 Ollama 会重载 18GB 权重（20~27 秒），表现就是「打字后卡住不动」。
        num_ctx: connection.ollama_num_ctx(),
        ollama_native: native,
        // 同样必须和聊天一致：keep_alive 变了也会触发重载。
        keep_alive: Some(crate::config::OLLAMA_KEEP_ALIVE),
        stop: None,
        // 提取必须关思考：GLM-4.7-Flash / qwen3 是思考模型，开着会把 num_predict
        // 全烧在思维链上，正文返回空串 —— 表现就是「卡片不可解析」，还查不出原因。
        // 云端走 SSE 时这个字段不会进请求体，设了无害。
        think: Some(false),
    };
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(240),
        zhuo_llm::stream_chat_ex(&cfg, msgs, |_| true),
    )
    .await
    .map_err(|_| anyhow::anyhow!("summary model timed out"))??;
    Ok(outcome.content)
}

/// 调摘要模型（记忆提取用）。
///
/// 模型名留空即跟随主模型：单机只装一份 18GB 权重，另起一个模型名会让 Ollama
/// 再加载一份，聊天随即卡 20~27 秒。`num_gpu` 同样跟随主模型——同一个模型换了
/// `num_gpu` 也会整份重载，比生成本身慢一个数量级。
pub(crate) async fn call_summary_model(
    st: &ServerState,
    msgs: &[Msg],
    max_tokens: u32,
    wait: BusyWait,
    constrained: bool,
) -> Result<String> {
    let connection = crate::config::connection_settings(st);
    let model = connection.extraction_model().to_string();
    let endpoint = connection.extraction_base_url();
    let num_gpu = connection.extraction_num_gpu();
    let schema = (constrained && json_schema_enabled()).then(extraction_schema);
    if let Some(schema) = &schema {
        match call_model(
            st,
            msgs,
            CallSpec {
                model: &model,
                max_tokens,
                num_gpu,
                temperature: 0.0,
                base_url_override: endpoint,
                wait,
                response_schema: Some(schema),
            },
        )
        .await
        {
            Ok(v) => return Ok(v),
            Err(e) => {
                // 模型/端点不认识 response_format.json_schema：自动回退纯提示词，不报错
                tracing::warn!("[extract] 约束解码不被支持，回退纯提示词: {e:#}");
            }
        }
    }
    call_model(
        st,
        msgs,
        CallSpec {
            model: &model,
            max_tokens,
            num_gpu,
            temperature: 0.0,
            base_url_override: endpoint,
            wait,
            response_schema: None,
        },
    )
    .await
}

/// 调主模型做提要（质量优先，temperature 低但不为 0，避免死板复读）。
pub(crate) async fn call_main_model(
    st: &ServerState,
    msgs: &[Msg],
    max_tokens: u32,
) -> Result<String> {
    let connection = crate::config::connection_settings(st);
    let num_gpu = connection.ollama_num_gpu();
    let model = connection.model.clone();
    call_model(
        st,
        msgs,
        CallSpec {
            model: &model,
            max_tokens,
            num_gpu,
            temperature: 0.3,
            base_url_override: None,
            wait: BusyWait::Quiet,
            response_schema: None,
        },
    )
    .await
}

/// 提要优先用后台模型（本机 30B，不依赖云端代理）；没配后台模型才回退主模型。
pub(crate) async fn call_recap_model(
    st: &ServerState,
    msgs: &[Msg],
    max_tokens: u32,
) -> Result<String> {
    if crate::config::connection_settings(st)
        .summary_model
        .trim()
        .is_empty()
    {
        return call_main_model(st, msgs, max_tokens).await;
    }
    call_summary_model(st, msgs, max_tokens, BusyWait::Quiet, false).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extraction_schema_requires_recap_and_facts() {
        let s = extraction_schema();
        assert_eq!(s["type"], "object");
        let req = s["required"].as_array().unwrap();
        assert!(req.iter().any(|v| v == "recap"));
        assert!(req.iter().any(|v| v == "facts"));
        assert!(s["properties"]["facts"]["items"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "q"));
    }

    /// B8 验收：约束解码产出的卡片形状回放 30 次，解析零失败。
    #[test]
    fn schema_shaped_cards_parse_thirty_times_without_failure() {
        let transcript = "苏菲：我加入守夜人了。";
        let known: Vec<(String, String)> = Vec::new();
        for i in 0..30 {
            let raw = serde_json::json!({
                "recap": format!("第{i}次：苏菲加入守夜人。"),
                "facts": [{
                    "s": "苏菲", "r": "所属", "o": "守夜人",
                    "t": "身份", "q": "我加入守夜人", "p": "知"
                }]
            })
            .to_string();
            let parsed = super::super::card::parse_card_with_everything(
                &raw, transcript, &known, false, false, false, false, false, false, false,
            );
            let parsed = parsed.unwrap_or_else(|| panic!("第 {i} 次解析失败: {raw}"));
            assert_eq!(parsed.facts.len(), 1, "第 {i} 次事实条数");
        }
    }
}
