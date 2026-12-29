//! 生成：把 prompt 送进模型、把 token 推给前端、把结果落库。
//!
//! 这里只有一个 `spawn`，因为整段必须在后台跑：SSE 的先返回流、后填内容，
//! 玩家随时可能关页面（`client_aborted`），生成到一半就可能被丢弃。
//! 纯搬运自原来的 `routes/chat.rs`，逻辑未改。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc::UnboundedSender;
use zhuo_llm::{StreamConfig, StreamOutcome};
use zhuo_memory::{InjectionEntry, PromptHit};

use crate::config::{api_base_url, uses_native_ollama, ConnectionSettings, RegexScript};
use crate::providers::vendor_request;
use crate::services::context::{persist, view::ChatView};
use crate::services::everos;
use crate::services::lore;

/// 批量发送 token 的缓冲区：累积到一定大小或间隔时间到达时一次性 flush，
/// 减少 SSE 逐帧发送的系统调用开销。
const TOKEN_BATCH_SIZE: usize = 8; // 累积 8 个 token 刷一次
const TOKEN_BATCH_INTERVAL_MS: u64 = 50; // 或 50ms 强制刷一次

/// 批量发送器：内部累积 token，定期一次性写入通道。
struct TokenBatcher {
    tx: UnboundedSender<String>,
    buffer: Vec<String>,
    last_flush: std::time::Instant,
}

impl TokenBatcher {
    fn new(tx: UnboundedSender<String>) -> Self {
        Self {
            tx,
            buffer: Vec::with_capacity(TOKEN_BATCH_SIZE),
            last_flush: std::time::Instant::now(),
        }
    }

    /// 推入一个 token；若缓冲区满或超时则自动 flush。
    fn push(&mut self, tok: &str, abort: &AtomicBool) -> bool {
        if abort.load(Ordering::Relaxed) {
            return false;
        }
        // 直接追加到缓冲区，不每次都序列化 JSON
        self.buffer.push(tok.to_string());

        let should_flush = self.buffer.len() >= TOKEN_BATCH_SIZE
            || self.last_flush.elapsed() >= Duration::from_millis(TOKEN_BATCH_INTERVAL_MS);
        if should_flush {
            self.flush()
        } else {
            true
        }
    }

    /// 将缓冲区内的 token 合并为一条 JSON 数组消息发送。
    fn flush(&mut self) -> bool {
        if self.buffer.is_empty() {
            return true;
        }
        // 合并为一个批量消息：{"tokens": ["t1", "t2", ...]}
        let payload = serde_json::json!({ "tokens": self.buffer }).to_string();
        self.buffer.clear();
        self.last_flush = std::time::Instant::now();
        self.tx.send(payload).is_ok()
    }

    /// 强制刷新剩余 token。
    fn flush_all(&mut self) -> bool {
        if self.buffer.is_empty() {
            return true;
        }
        let payload = serde_json::json!({ "tokens": self.buffer }).to_string();
        self.buffer.clear();
        self.tx.send(payload).is_ok()
    }
}

/// 一轮生成需要的全部输入，避免 spawn 时传十个参数。
pub struct Turn {
    pub st: crate::state::ServerState,
    pub connection: ConnectionSettings,
    pub view: ChatView,
    /// 已组装好的 prompt（尚未附图片）
    pub messages: Vec<zhuo_llm::Msg>,
    pub prompt_hits: Vec<PromptHit>,
    pub prompt_chars: usize,
    pub estimated_tokens: usize,
    pub history_count: usize,
    /// 本轮提示词的分块占用（系统提示 / 前情提要 / 历史对话 …）。
    /// 只往前端报，不影响请求体。
    pub blocks: Vec<crate::services::context::assembly::BlockUsage>,
    /// 本轮注入台账（B2）：真正进了提示词的条目，落库成功后写进 `injection_log`
    pub ledger: Vec<InjectionEntry>,
    /// 落库时保存的「玩家原话」（display_message 优先）
    pub input: String,
    pub regenerate: bool,
    /// 前端临时指定的模型，None 表示用设置面板里的
    pub model: Option<String>,
    /// (url, mime)
    pub images: Vec<(String, String)>,
}

/// 起一个后台任务跑完这一轮。`tx` 是 SSE 的发送端，`[DONE]` 由本函数负责发。
pub fn spawn(job: Turn, tx: UnboundedSender<String>, client_aborted: Arc<AtomicBool>) {
    let Turn {
        st,
        connection,
        view,
        mut messages,
        prompt_hits,
        prompt_chars,
        estimated_tokens,
        history_count,
        blocks,
        ledger,
        input,
        regenerate,
        model,
        images,
    } = job;

    // 将图像附加到最后一条用户消息（多模态内容）
    if !images.is_empty() {
        if let Some(last) = messages.last_mut() {
            if last.role == "user" {
                for (url, mime) in &images {
                    // 只把真正的图片塞进 prompt，别让别的附件混进来
                    if !mime.is_empty() && !mime.starts_with("image/") {
                        continue;
                    }
                    last.content.push_str(&format!("\n![Image]({url})"));
                }
            }
        }
    }

    // 上下文总窗口：跟 ollama 的 num_ctx / 设置里的 context_tokens 同一个数，
    // 面板上「填了多少 / 总共多少」才和模型实际看到的一致。
    // 上下文总窗口：本地 Ollama 不填时按 num_ctx 默认 4096，其它通道按本机预算 3072。
    // 提示词可用上限 = 窗口 − 生成预留，再封进 MAX_PROMPT_TOKENS（与 budget_chars 同一套）。
    let window_tokens = connection
        .context_tokens
        .unwrap_or_else(|| {
            if connection.provider == "ollama" {
                4096
            } else {
                crate::prompt::SERVER_CONTEXT_TOKENS as u32
            }
        }) as usize;
    let budget_tokens = window_tokens
        .saturating_sub(crate::prompt::GENERATION_RESERVE_TOKENS)
        .min(crate::prompt::MAX_PROMPT_TOKENS);

    let _ = tx.send(
        prompt_payload(
            &prompt_hits,
            prompt_chars,
            estimated_tokens,
            history_count,
            &blocks,
            window_tokens,
            budget_tokens,
        )
        .to_string(),
    );

    let native = uses_native_ollama(&connection, st.ollama_native);
    let base = api_base_url(&connection, native);
    let model = model.unwrap_or_else(|| connection.model.clone());
    let char_name = view.char_name().to_string();
    let user_name = view.user_name.clone();
    let chat_id = view.chat_id.clone();
    let card_key = view.card_key().to_string();
    let expected_last_id = view.expected_last_id;

    let st2 = st.clone();
    let regex_scripts: Vec<RegexScript> = st
        .memory
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_setting("regex_scripts")
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();

    // 场上出现玩家请求：后台搬运要等这条聊天彻底跑完才许动（拉条先攻）
    let chat_guard = st.chat_priority();
    tokio::spawn(async move {
        let _chat_guard = chat_guard;
        let stop_strings: Vec<String> = [
            format!("\n{user_name}:"),
            format!("\n{user_name}："),
            format!("\n{char_name}:"),
            format!("\n{char_name}："),
        ]
        .into_iter()
        .collect();
        // 只有线格式与 OpenAI 不同的厂商才走适配器；ollama / openai / custom 等
        // 一律走 zhuo-llm 这一个传输层（原生 NDJSON 与 SSE 都在里面收口），
        // 避免两套解析各修各的、修了一边漏一边。
        let vendor = vendor_request(
            &connection.provider,
            &connection,
            &model,
            &messages,
            Some(stop_strings.clone()),
        );

        let mut partial = String::new();
        let mut batcher = TokenBatcher::new(tx.clone());
        let result = if let Some(vendor) = vendor {
            // 厂商线格式（Anthropic / Gemini）：请求映射在 providers，传输与解析在 zhuo-llm
            let abort = client_aborted.clone();
            let mut on_token = |tok: &str| {
                partial.push_str(tok);
                batcher.push(tok, &abort)
            };
            let generation = zhuo_llm::stream_wire(vendor.into_wire(), &mut on_token);
            let generation = tokio::time::timeout(std::time::Duration::from_secs(300), generation);
            tokio::select! {
                result = generation => match result {
                    Ok(result) => Some(result),
                    Err(_) => Some(Err(anyhow::anyhow!("provider request timed out"))),
                },
                _ = tx.closed() => None,
            }
        } else {
            // 统一传输层：ollama 走原生 NDJSON（num_gpu 才生效），其余走 OpenAI SSE
            // 有些云端网关（转发到 Responses API 的那类）不收 stop 参数，
            // 且以 SSE 错误帧而非 HTTP 4xx 拒绝。首帧就报「不支持 stop」时，
            // 去掉 stop 原地重试一次——宁可少一道截断护栏，不能让整轮说不出去。
            let mut send_stop = true;
            loop {
                let cfg = StreamConfig {
                    base_url: base.as_str(),
                    api_key: connection.api_key.as_str(),
                    model: model.as_str(),
                    include_usage: st2.include_usage,
                    dump_path: None,
                    response_format: None,
                    response_schema: None,
                    temperature: Some(connection.temperature),
                    max_tokens: Some(connection.max_tokens),
                    top_p: Some(connection.top_p),
                    frequency_penalty: Some(connection.frequency_penalty),
                    presence_penalty: Some(connection.presence_penalty),
                    // 非正数不发：Ollama 把 repeat_penalty: 0 当非法参数直接 400
                    repetition_penalty: (connection.repetition_penalty > 0.0)
                        .then_some(connection.repetition_penalty),
                    num_gpu: connection.ollama_num_gpu(),
                    // 和后台提取传同一个 num_ctx，否则每次「聊天↔提取」切换都会重载 18GB 模型。
                    num_ctx: connection.ollama_num_ctx(),
                    ollama_native: native,
                    keep_alive: Some(crate::config::OLLAMA_KEEP_ALIVE),
                    stop: send_stop.then_some(stop_strings.as_slice()),
                    // 本地思考模型（GLM-4.7-Flash / qwen3）不关思考会返回空正文。
                    // 云端走 SSE，这个字段根本不会进请求体，设了无害。
                    think: (connection.provider == "ollama").then_some(false),
                };
                // 首字超时按通道区分：本地大模型冷加载要读十几 GB 权重（实测 19GB 模型
                // 首次进显存远超 30 秒）；云端只是网络往返，但推理网关可能
                // 整段思考都不下发增量（首字=思考完才来），30 秒太紧，给 60。
                let first_token_timeout = if connection.provider == "ollama" {
                    std::time::Duration::from_secs(240)
                } else {
                    std::time::Duration::from_secs(60)
                };
                let generation = zhuo_llm::stream_chat_ex_with_first_token_timeout(
                    &cfg,
                    &messages,
                    Some(first_token_timeout),
                    |tok| {
                        partial.push_str(tok);
                        batcher.push(tok, &client_aborted)
                    },
                );
                let outcome = tokio::select! {
                    result = generation => Some(result),
                    _ = tx.closed() => None,
                };
                match &outcome {
                    // 只有「一个字都还没说出去」才允许重试，避免半截回复接两遍。
                    Some(Err(e))
                        if send_stop
                            && partial.is_empty()
                            && stop_unsupported_error(&e.to_string()) =>
                    {
                        send_stop = false;
                        continue;
                    }
                    _ => break outcome,
                }
            }
        };
        // 生成结束，强制刷新剩余 token
        let _ = batcher.flush_all();
        let result = match result {
            None => Ok(StreamOutcome {
                content: partial.clone(),
                aborted: true,
                ..Default::default()
            }),
            Some(Err(e)) if !partial.is_empty() => {
                let _ = tx.send(
                    serde_json::json!({ "error": crate::routes::upstream_error_message(&e) })
                        .to_string(),
                );
                Ok(StreamOutcome {
                    content: partial.clone(),
                    aborted: true,
                    ..Default::default()
                })
            }
            Some(result) => result,
        };

        match result {
            Ok(StreamOutcome { content, usage, .. }) if !content.is_empty() => {
                let mut processed = lore::apply_output_regex(&content, &regex_scripts);
                for token in ["{{user}}", "{{User}}", "{{USER}}"] {
                    processed = processed.replace(token, &user_name);
                }
                for token in ["{{char}}", "{{Char}}", "{{CHAR}}"] {
                    processed = processed.replace(token, &char_name);
                }
                // 落库是阻塞 IO（SQLite + 文件），不能占着 worker：
                // busy_timeout 5 秒时，一次抢锁失败就能让整个 runtime 排队。
                if let Err(e) = persist::commit_turn_blocking(
                    st2.clone(),
                    chat_id.clone(),
                    card_key.clone(),
                    input.clone(),
                    processed.clone(),
                    expected_last_id,
                    regenerate,
                    ledger,
                )
                .await
                {
                    let _ = tx.send(
                        serde_json::json!({ "error": format!("保存对话失败：{e:#}") }).to_string(),
                    );
                    let _ = tx.send("[DONE]".into());
                    return;
                }
                let _ = tx.send(
                    serde_json::json!({ "processed": processed, "raw_content": content })
                        .to_string(),
                );
                if let Some(u) = usage {
                    // G2：进程级计数，/metrics 拿去报总量
                    crate::metrics::add_usage(&u);
                    let _ = tx.send(serde_json::json!({ "usage": u }).to_string());
                }

                // EverOS 旁挂：把这轮塞进它的缓冲区（只写缓冲，不调模型）。
                // regenerate 不推：同一句话重新生成一遍，推进去就是两条一样的记忆。
                if !regenerate {
                    if let Some(cfg) = everos::EverosConfig::from_env() {
                        everos::spawn_push(
                            cfg,
                            chat_id.clone(),
                            user_name.clone(),
                            card_key.clone(),
                            input.clone(),
                            processed.clone(),
                        );
                    }
                }
                persist::spawn_after_turn(st2.clone(), card_key, chat_id);
            }
            Ok(outcome) => {
                // 空正文也要给出可判断的线索：结束原因 + 生成量，
                // 让用户分得清「模型没说话」和「链路断了」。
                let finish = outcome.finish_reason.as_deref().unwrap_or("未报");
                let generated = outcome
                    .usage
                    .as_ref()
                    .and_then(|u| u.completion_tokens)
                    .map(|n| format!("，生成 {n} token"))
                    .unwrap_or_default();
                let _ = tx.send(
                    serde_json::json!({ "error": format!(
                        "空回复（结束原因 {finish}{generated}）：请重新生成；反复出现请调大最大生成长度或换模型"
                    ) })
                    .to_string(),
                );
            }
            Err(e) => {
                let _ = tx.send(
                    serde_json::json!({ "error": crate::routes::upstream_error_message(&e) })
                        .to_string(),
                );
            }
        }
        let _ = tx.send("[DONE]".into());
    });
}

/// 上游是否明确说「不收 stop 参数」。只认点名 stop 的拒绝，
/// 别的错误（鉴权/限流/模型名）不能误吞——那类重试一万次也不会好。
fn stop_unsupported_error(msg: &str) -> bool {
    let lower = msg.to_lowercase();
    lower.contains("stop")
        && (lower.contains("not support")
            || lower.contains("unsupported")
            || msg.contains("不支持"))
}

#[cfg(test)]
mod tests {
    use super::stop_unsupported_error;

    #[test]
    fn detects_stop_rejection_but_not_other_errors() {
        assert!(stop_unsupported_error(
            "SSE error frame: stop: Responses does not support stop sequences"
        ));
        assert!(stop_unsupported_error(
            "upstream returned HTTP 400: Unsupported parameter: 'stop'"
        ));
        assert!(stop_unsupported_error("该模型不支持 stop 参数"));
        // 点名别的参数、或压根没提 stop 的错，不许触发去 stop 重试
        assert!(!stop_unsupported_error(
            "Unsupported parameter: 'temperature'"
        ));
        assert!(!stop_unsupported_error("upstream returned HTTP 401: bad key"));
        assert!(!stop_unsupported_error("first token timeout"));
    }
}

fn prompt_payload(
    hits: &[PromptHit],
    prompt_chars: usize,
    estimated_tokens: usize,
    history_messages: usize,
    blocks: &[crate::services::context::assembly::BlockUsage],
    window_tokens: usize,
    budget_tokens: usize,
) -> serde_json::Value {
    serde_json::json!({
        "memory_hits": hits.iter().map(|hit| serde_json::json!({
            "type": hit.kind,
            "title": hit.title,
            "summary": hit.content,
        })).collect::<Vec<_>>(),
        "prompt_chars": prompt_chars,
        "estimated_tokens": estimated_tokens,
        "history_messages": history_messages,
        // 上下文填充明细：窗口多大、提示词预算多大、各块占多少、给生成留了多少。
        // 数字来自本机估算（汉字约 1 字 1 token，拉丁约 4 字符 1 token）；
        // 真正的服务端用量随后由 `usage` 事件补上。
        "context": {
            "window_tokens": window_tokens,
            "budget_tokens": budget_tokens,
            "reserve_tokens": crate::prompt::GENERATION_RESERVE_TOKENS,
            "input_tokens": estimated_tokens,
            "prompt_chars": prompt_chars,
            "blocks": blocks.iter().map(|b| serde_json::json!({
                "label": b.label,
                "chars": b.chars,
                "tokens": b.tokens,
            })).collect::<Vec<_>>(),
        },
    })
}
