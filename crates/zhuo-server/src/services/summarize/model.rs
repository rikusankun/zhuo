//! 后台 / 主模型调用：聊天优先调度、超时、通道选择。

use anyhow::Result;
use zhuo_llm::{Msg, StreamConfig};

use crate::state::ServerState;

/// 调模型（小模型强制 CPU；主模型走当前配置的 GPU 层数）。
/// recap 用主模型：1.5B 的指令遵循太弱，改写提要会变成复述原对话。
pub(crate) async fn call_model(
    st: &ServerState,
    msgs: &[Msg],
    model: &str,
    max_tokens: u32,
    num_gpu: Option<i64>,
    temperature: f32,
    base_url_override: Option<&str>,
) -> Result<String> {
    let mut connection = crate::config::connection_settings(st);
    if let Some(url) = base_url_override {
        // 后台模型可以单独指向本机 Ollama：主模型走云端时，提取仍然留在本地。
        connection.base_url = url.trim().trim_end_matches('/').to_string();
        connection.provider = "ollama".into();
    }
    // 聊天和搬运共用同一个模型时，玩家优先：等场上没有聊天、且用户安静够 6 秒再发。
    // 最多等 120 秒，避免用户一直说话把搬运饿死（超时就直接跟上排队）。
    let wait_started = std::time::Instant::now();
    loop {
        let busy = st.inflight_chat() > 0;
        let quiet = st
            .chat_quiet_for()
            .map(|d| d >= std::time::Duration::from_secs(6))
            .unwrap_or(true);
        if (!busy && quiet) || wait_started.elapsed() >= std::time::Duration::from_secs(120) {
            // 走到这条分支说明等待已经放弃让路：要么玩家一直在聊，要么一直在生成。
            // 这时候发车会和正在生成的回复抢同一份权重，事后只说「这次回复有点慢」是查不出来的，
            // 所以留一条记录，带着等了多久和当时场上几个请求。
            if busy || !quiet {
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
) -> Result<String> {
    let connection = crate::config::connection_settings(st);
    let model = connection.extraction_model().to_string();
    let endpoint = connection.extraction_base_url();
    let num_gpu = connection.extraction_num_gpu();
    call_model(st, msgs, &model, max_tokens, num_gpu, 0.0, endpoint).await
}

/// 调主模型做提要（质量优先，temperature 低但不为 0，避免死板复读）。
pub(crate) async fn call_main_model(
    st: &ServerState,
    msgs: &[Msg],
    max_tokens: u32,
) -> Result<String> {
    let connection = crate::config::connection_settings(st);
    let num_gpu = connection.ollama_num_gpu();
    call_model(st, msgs, &connection.model, max_tokens, num_gpu, 0.3, None).await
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
    call_summary_model(st, msgs, max_tokens).await
}
