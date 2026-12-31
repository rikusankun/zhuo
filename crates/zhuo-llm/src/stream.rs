//! 流式对话的地方**只有这一处**：建连、首字超时、中断、原始字节 dump、事件归并。
//!
//! 两个入口共用同一段传输循环 [`run`]：
//!
//! - [`stream_chat_ex_with_first_token_timeout`]：OpenAI 兼容 SSE / Ollama 原生 NDJSON
//! - [`stream_wire`]：Anthropic / Gemini 这类线格式不同的厂商，请求映射由 server 侧
//!   `providers/*` 提供，字节流解析在 [`crate::wire`]
//!
//! 新增厂商只需要给 [`crate::wire::Wire`] 加分支，不需要再写一套 reqwest + 流状态机。

use crate::request::{
    apply, ollama_native_body, ollama_native_url, ChatOptions, ChatReq, StreamOptionsReq,
};
use crate::sse::{NdjsonBridge, SseParser};
use crate::types::{Msg, SseEvent, StreamConfig, StreamOutcome};
use crate::wire::{VendorParser, Wire};
use crate::FIRST_TOKEN_TIMEOUT_ERROR;
use anyhow::{anyhow, Context, Result};
use futures_util::StreamExt;
use std::future::Future;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

/// 一次「已决定线格式」的流式请求。厂商差异已经折叠进 `url` / `headers` / `body` / `wire`。
pub struct WireRequest<'a> {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: serde_json::Value,
    pub wire: Wire,
    /// 原始字节流落盘路径（None 不 dump）
    pub dump_path: Option<&'a Path>,
    /// 首字超时（从发请求起算），None 不限
    pub first_token_timeout: Option<Duration>,
    /// 跳过系统代理。指向本机的端点必须为 true，否则 127.0.0.1 会被代理接管。
    pub no_proxy: bool,
}

/// 帧解析器的共同接口：喂字节、收尾、是否结束。
/// `Send` 是必须的：整段流在 axum handler 的 future 里跑，而该 future 要求 `Send`。
trait Frame: Send {
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<SseEvent>>;
    fn finish(&mut self) -> Result<Vec<SseEvent>>;
    fn done(&self) -> bool;
}

/// 首字截止时刻到了。
struct DeadlinePassed;

/// 等到「首字截止」或者 future 先出结果。
///
/// 生产路径：`tokio::time::timeout_at`，真计时器。
/// 测试路径（`#[cfg(test)]` 且当前线程装了假时钟）：由测试手动喊「到了」
/// ——见 [`crate::test_support`]。真实计时器碰上真实调度就是赌运气：
/// 首字预算几十毫秒，并行跑的时候客户端自己就能把预算耗光。
///
/// 两种路径的判定语义一致：先出结果算数，点名截止时刻还没出结果就是超时。
async fn wait_until_deadline<T>(
    deadline: Option<tokio::time::Instant>,
    fut: impl Future<Output = T>,
) -> Result<T, DeadlinePassed> {
    let Some(deadline) = deadline else {
        return Ok(fut.await);
    };
    #[cfg(test)]
    {
        if let Some(signal) = crate::test_support::current_deadline_signal() {
            use futures_util::future::{select, Either};
            return match select(Box::pin(fut), Box::pin(signal.wait())).await {
                Either::Left((value, _)) => Ok(value),
                Either::Right(((), _)) => Err(DeadlinePassed),
            };
        }
    }
    tokio::time::timeout_at(deadline, fut)
        .await
        .map_err(|_| DeadlinePassed)
}

/// OpenAI SSE（原生通道时先经 NDJSON → SSE 桥）
struct ChatFrame {
    parser: SseParser,
    bridge: Option<NdjsonBridge>,
}

impl Frame for ChatFrame {
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<SseEvent>> {
        match self.bridge.as_mut() {
            Some(bridge) => {
                let framed = bridge.push(bytes)?;
                self.parser.push(&framed)
            }
            None => self.parser.push(bytes),
        }
    }

    fn finish(&mut self) -> Result<Vec<SseEvent>> {
        match self.bridge.as_mut() {
            Some(bridge) => {
                let framed = bridge.finish()?;
                let mut events = self.parser.push(&framed)?;
                events.extend(self.parser.finish()?);
                Ok(events)
            }
            None => self.parser.finish(),
        }
    }

    fn done(&self) -> bool {
        self.parser.done
    }
}

/// 厂商线格式（Anthropic / Gemini）
struct VendorFrame(VendorParser);

impl Frame for VendorFrame {
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<SseEvent>> {
        self.0.push(bytes)
    }
    fn finish(&mut self) -> Result<Vec<SseEvent>> {
        self.0.finish()
    }
    fn done(&self) -> bool {
        self.0.done()
    }
}

pub async fn stream_chat_ex(
    cfg: &StreamConfig<'_>,
    messages: &[Msg],
    on_token: impl FnMut(&str) -> bool,
) -> Result<StreamOutcome> {
    stream_chat_ex_with_first_token_timeout(cfg, messages, None, on_token).await
}

pub async fn stream_chat_ex_with_first_token_timeout(
    cfg: &StreamConfig<'_>,
    messages: &[Msg],
    first_token_timeout: Option<Duration>,
    on_token: impl FnMut(&str) -> bool,
) -> Result<StreamOutcome> {
    // 带 num_gpu 且开启原生通道 → Ollama 原生端点，options 才会真正生效；
    // 否则退化为标准 OpenAI-compatible 请求（options 仍会带上，供兼容端点读取）。
    let native = cfg.ollama_native && cfg.num_gpu.is_some();
    let url = if native {
        ollama_native_url(cfg.base_url)
    } else {
        format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'))
    };
    let body = if let (true, Some(num_gpu)) = (native, cfg.num_gpu) {
        ollama_native_body(cfg, messages, num_gpu)
    } else {
        let stop = cfg.stop.map(|s| &s[..s.len().min(4)]);
        serde_json::to_value(ChatReq {
            model: cfg.model,
            messages,
            stream: true,
            stream_options: cfg.include_usage.then_some(StreamOptionsReq {
                include_usage: true,
            }),
            response_format: if let Some(schema) = cfg.response_schema {
                Some(serde_json::json!({
                    "type": "json_schema",
                    "json_schema": { "name": "zhuo_extract", "schema": schema, "strict": false }
                }))
            } else {
                cfg.response_format
                    .map(|k| serde_json::json!({ "type": k }))
            },
            temperature: cfg.temperature,
            max_tokens: cfg.max_tokens,
            top_p: cfg.top_p,
            frequency_penalty: cfg.frequency_penalty,
            presence_penalty: cfg.presence_penalty,
            repetition_penalty: cfg.repetition_penalty,
            options: ChatOptions::from_cfg(cfg.num_gpu, cfg.num_ctx),
            stop,
        })?
    };
    let request = WireRequest {
        url,
        headers: vec![(
            "Authorization".to_string(),
            format!("Bearer {}", cfg.api_key),
        )],
        body,
        wire: if native { Wire::Ollama } else { Wire::OpenAi },
        dump_path: cfg.dump_path,
        first_token_timeout,
        // 本地端点必须绕开系统代理，否则 127.0.0.1 会被代理接管
        no_proxy: is_loopback(cfg.base_url),
    };
    let mut frame = ChatFrame {
        parser: SseParser::new(),
        bridge: native.then(NdjsonBridge::default),
    };
    run(request, &mut frame, on_token).await
}

/// 厂商线格式的流式入口：请求已经映射好（url / headers / body），这里只管传输与解析。
pub async fn stream_wire(
    req: WireRequest<'_>,
    on_token: impl FnMut(&str) -> bool,
) -> Result<StreamOutcome> {
    let mut frame = VendorFrame(VendorParser::new(req.wire));
    run(req, &mut frame, on_token).await
}

fn is_loopback(base_url: &str) -> bool {
    reqwest::Url::parse(base_url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .is_some_and(|host| {
            host == "localhost"
                || host == "[::1]"
                || host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        })
}

/// 唯一的一段传输循环：建连 → 状态码 → 逐块解析 → 归并 → 收尾判定。
async fn run(
    req: WireRequest<'_>,
    frame: &mut dyn Frame,
    mut on_token: impl FnMut(&str) -> bool,
) -> Result<StreamOutcome> {
    let first_token_deadline = req
        .first_token_timeout
        .map(|duration| tokio::time::Instant::now() + duration);
    let mut client = reqwest::Client::builder().connect_timeout(Duration::from_secs(10));
    if req.no_proxy {
        client = client.no_proxy();
    }
    let client = client.build()?;
    let mut builder = client.post(&req.url).json(&req.body);
    for (k, v) in &req.headers {
        builder = builder.header(k, v);
    }
    let resp = wait_until_deadline(first_token_deadline, builder.send())
        .await
        .map_err(|_| anyhow!(FIRST_TOKEN_TIMEOUT_ERROR))??;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = wait_until_deadline(first_token_deadline, resp.text())
            .await
            .map_err(|_| anyhow!(FIRST_TOKEN_TIMEOUT_ERROR))?
            .context("read upstream error response")?;
        let detail: String = body.trim().chars().take(2048).collect();
        let truncated = body.trim().chars().count() > 2048;
        let detail = if truncated {
            format!("{detail}... (response truncated)")
        } else {
            detail
        };
        if detail.is_empty() {
            return Err(anyhow!("upstream returned HTTP {status}"));
        }
        return Err(anyhow!("upstream returned HTTP {status}: {detail}"));
    }

    let mut dump: Option<std::fs::File> = match req.dump_path {
        Some(p) => {
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent)?;
            }
            Some(
                std::fs::File::create(p)
                    .with_context(|| format!("create SSE dump: {}", p.display()))?,
            )
        }
        None => None,
    };

    let mut outcome = StreamOutcome::default();
    let mut aborted = false;
    let mut first_token_received = false;
    let mut stream = resp.bytes_stream();
    loop {
        let next = if !first_token_received {
            wait_until_deadline(first_token_deadline, stream.next())
                .await
                .map_err(|_| anyhow!(FIRST_TOKEN_TIMEOUT_ERROR))?
        } else {
            stream.next().await
        };
        let Some(chunk) = next else {
            break;
        };
        let chunk = chunk?;
        if let Some(f) = dump.as_mut() {
            f.write_all(&chunk)?;
        }
        for ev in frame.push(&chunk)? {
            // 思考 token 也算「上游活着」：推理模型可能先想 60 秒才吐正文，
            // 不该被首字超时判死。
            if matches!(&ev, SseEvent::Token(t) if !t.is_empty())
                || matches!(&ev, SseEvent::Reasoning(t) if !t.is_empty())
            {
                first_token_received = true;
            }
            if !apply(ev, &mut outcome, &mut on_token) {
                aborted = true;
                break;
            }
        }
        if aborted || frame.done() {
            break;
        }
    }
    if !aborted {
        for ev in frame.finish()? {
            if !apply(ev, &mut outcome, &mut on_token) {
                aborted = true;
                break;
            }
        }
    }
    if let Some(f) = dump.as_mut() {
        f.flush()?;
    }
    outcome.done = frame.done() && !aborted;
    outcome.aborted = aborted;
    // 统一判定：正文空 + 被长度截断 + 思考有内容 = 思考吃满预算。
    // 放在传输层出口，云端 SSE 和本地原生通道共用同一个错误口径。
    if !aborted {
        if let Some(err) = outcome.empty_content_error() {
            return Err(anyhow!(err));
        }
    }
    Ok(outcome)
}

/// 兼容旧签名的最小封装
pub async fn stream_chat(
    base_url: &str,
    api_key: &str,
    model: &str,
    messages: &[Msg],
    on_token: impl FnMut(&str) -> bool,
) -> Result<()> {
    let cfg = StreamConfig {
        base_url,
        api_key,
        model,
        include_usage: false,
        dump_path: None,
        response_format: None,
        response_schema: None,
        temperature: None,
        max_tokens: None,
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu: None,
        num_ctx: None,
        ollama_native: false,
        keep_alive: None,
        stop: None,
        think: None,
    };
    stream_chat_ex(&cfg, messages, on_token).await.map(|_| ())
}
