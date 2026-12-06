//! 流式对话入口：建连、首字超时、中断、原始字节 dump、事件归并。

use crate::request::{
    apply, ollama_native_body, ollama_native_url, ChatOptions, ChatReq, ResponseFormatReq,
    StreamOptionsReq,
};
use crate::sse::{NdjsonBridge, SseParser};
use crate::types::{Msg, SseEvent, StreamConfig, StreamOutcome};
use crate::FIRST_TOKEN_TIMEOUT_ERROR;
use anyhow::{anyhow, Context, Result};
use futures_util::StreamExt;
use std::io::Write;
use std::time::Duration;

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
    mut on_token: impl FnMut(&str) -> bool,
) -> Result<StreamOutcome> {
    let first_token_deadline =
        first_token_timeout.map(|duration| tokio::time::Instant::now() + duration);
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
            response_format: cfg.response_format.map(|k| ResponseFormatReq { kind: k }),
            temperature: cfg.temperature,
            max_tokens: cfg.max_tokens,
            top_p: cfg.top_p,
            frequency_penalty: cfg.frequency_penalty,
            presence_penalty: cfg.presence_penalty,
            repetition_penalty: cfg.repetition_penalty,
            options: cfg.num_gpu.map(|n| ChatOptions { num_gpu: n }),
            stop,
        })?
    };
    let mut client = reqwest::Client::builder().connect_timeout(Duration::from_secs(10));
    if reqwest::Url::parse(cfg.base_url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .is_some_and(|host| {
            host == "localhost"
                || host == "[::1]"
                || host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        })
    {
        client = client.no_proxy();
    }
    let client = client.build()?;
    let request = client.post(url).bearer_auth(cfg.api_key).json(&body);
    let resp = if let Some(deadline) = first_token_deadline {
        tokio::time::timeout_at(deadline, request.send())
            .await
            .map_err(|_| anyhow!(FIRST_TOKEN_TIMEOUT_ERROR))??
    } else {
        request.send().await?
    };
    if !resp.status().is_success() {
        let status = resp.status();
        let body = if let Some(deadline) = first_token_deadline {
            tokio::time::timeout_at(deadline, resp.text())
                .await
                .map_err(|_| anyhow!(FIRST_TOKEN_TIMEOUT_ERROR))?
                .context("read upstream error response")?
        } else {
            resp.text().await.context("read upstream error response")?
        };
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

    let mut dump: Option<std::fs::File> = match cfg.dump_path {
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

    let mut parser = SseParser::new();
    let mut bridge = NdjsonBridge::default();
    let mut outcome = StreamOutcome::default();
    let mut aborted = false;
    let mut first_token_received = false;
    let mut stream = resp.bytes_stream();
    loop {
        let next = if !first_token_received {
            if let Some(deadline) = first_token_deadline {
                tokio::time::timeout_at(deadline, stream.next())
                    .await
                    .map_err(|_| anyhow!(FIRST_TOKEN_TIMEOUT_ERROR))?
            } else {
                stream.next().await
            }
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
        let framed = if native {
            bridge.push(&chunk)?
        } else {
            chunk.to_vec()
        };
        for ev in parser.push(&framed)? {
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
        if aborted || parser.done {
            break;
        }
    }
    if !aborted {
        if native {
            for ev in parser.push(&bridge.finish()?)? {
                if !apply(ev, &mut outcome, &mut on_token) {
                    aborted = true;
                    break;
                }
            }
        }
        if !aborted {
            for ev in parser.finish()? {
                if !apply(ev, &mut outcome, &mut on_token) {
                    aborted = true;
                    break;
                }
            }
        }
    }
    if let Some(f) = dump.as_mut() {
        f.flush()?;
    }
    outcome.done = parser.done && !aborted;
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
        temperature: None,
        max_tokens: None,
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu: None,
        ollama_native: false,
        keep_alive: None,
        stop: None,
        think: None,
    };
    stream_chat_ex(&cfg, messages, on_token).await.map(|_| ())
}
