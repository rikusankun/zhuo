//! SSE 与 Ollama 原生 NDJSON 帧解析：按字节缓冲到完整行再解码。

use crate::types::{SseEvent, Usage};
use anyhow::{anyhow, Result};
use serde_json::{json, Value};

/// SSE 事件帧解析器。按**字节**缓冲，只在完整行处解码，避免中文被 TCP 分包切成半个字符。
#[derive(Debug, Default)]
pub struct SseParser {
    buf: Vec<u8>,
    data_lines: Vec<String>,
    /// 是否收到 `data: [DONE]`（没收到不代表失败，EOF 正常收尾即可）
    pub done: bool,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// 喂入一段原始字节，返回本次完整事件解析出的 SseEvent 列表
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<SseEvent>> {
        if self.done {
            return Ok(Vec::new());
        }
        self.buf.extend_from_slice(bytes);
        let mut events = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let raw: Vec<u8> = self.buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&raw);
            let line = line.trim_end_matches(['\r', '\n']);
            self.handle_line(line, &mut events)?;
            if self.done {
                break;
            }
        }
        Ok(events)
    }

    /// 流结束：冲刷末行与未以空行结尾的最后一个事件（兼容「无 [DONE]」的服务端）
    pub fn finish(&mut self) -> Result<Vec<SseEvent>> {
        let mut events = Vec::new();
        if self.done {
            return Ok(events);
        }
        if !self.buf.is_empty() {
            let raw = std::mem::take(&mut self.buf);
            let line = String::from_utf8_lossy(&raw).to_string();
            let line = line.trim_end_matches(['\r', '\n']).to_string();
            self.handle_line(&line, &mut events)?;
        }
        self.dispatch(&mut events)?;
        Ok(events)
    }

    fn handle_line(&mut self, line: &str, events: &mut Vec<SseEvent>) -> Result<()> {
        if line.is_empty() {
            return self.dispatch(events);
        }
        if line.starts_with(':') {
            return Ok(()); // `: ping` 等注释/心跳
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        if field == "data" {
            self.data_lines.push(value.to_string());
        }
        // event / id / retry 及未知字段按 SSE 规范忽略
        Ok(())
    }

    fn dispatch(&mut self, events: &mut Vec<SseEvent>) -> Result<()> {
        if self.data_lines.is_empty() {
            return Ok(());
        }
        let data = std::mem::take(&mut self.data_lines).join("\n");
        parse_event(&data, events, &mut self.done)
    }
}

pub(crate) fn parse_event(data: &str, events: &mut Vec<SseEvent>, done: &mut bool) -> Result<()> {
    let data = data.trim();
    if data.is_empty() || *done {
        return Ok(());
    }
    if data == "[DONE]" {
        *done = true;
        events.push(SseEvent::Done);
        return Ok(());
    }
    let v: Value = match serde_json::from_str(data) {
        Ok(v) => v,
        Err(_) => return Ok(()), // 坏帧 / 非 JSON 心跳，忽略
    };
    if let Some(err) = v.get("error") {
        let msg = err.get("message").and_then(Value::as_str).unwrap_or(data);
        return Err(anyhow!("SSE error frame: {msg}"));
    }
    if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
        events.push(SseEvent::Usage(Usage {
            prompt_tokens: u.get("prompt_tokens").and_then(num),
            completion_tokens: u.get("completion_tokens").and_then(num),
            total_tokens: u.get("total_tokens").and_then(num),
            cached_tokens: u
                .pointer("/prompt_tokens_details/cached_tokens")
                .and_then(num),
            // 有的网关报在 details 里，有的直接平铺在 usage 顶层，两处都认。
            reasoning_tokens: u
                .pointer("/completion_tokens_details/reasoning_tokens")
                .and_then(num)
                .or_else(|| u.get("reasoning_tokens").and_then(num)),
        }));
    }
    if let Some(content) = v
        .pointer("/choices/0/delta/content")
        .and_then(Value::as_str)
    {
        if !content.is_empty() {
            events.push(SseEvent::Token(content.to_string()));
        }
    }
    if let Some(thought) = v
        .pointer("/choices/0/delta/reasoning_content")
        .and_then(Value::as_str)
    {
        if !thought.is_empty() {
            events.push(SseEvent::Reasoning(thought.to_string()));
        }
    }
    if let Some(reason) = v
        .pointer("/choices/0/finish_reason")
        .and_then(Value::as_str)
    {
        if !reason.is_empty() {
            events.push(SseEvent::FinishReason(reason.to_string()));
        }
    }
    Ok(())
}

pub(crate) fn num(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
}
/// 把 Ollama 原生 NDJSON 帧转换成 OpenAI SSE 字节，复用 SseParser/usage/abort 逻辑。
/// 按字节缓冲到 `\n` 再解码，中文被 TCP 分包也不会切出半个 UTF-8 字符。
#[derive(Default)]
pub(crate) struct NdjsonBridge {
    pending: Vec<u8>,
}

impl NdjsonBridge {
    pub(crate) fn push(&mut self, chunk: &[u8]) -> Result<Vec<u8>> {
        self.pending.extend_from_slice(chunk);
        self.drain_lines()
    }

    pub(crate) fn finish(&mut self) -> Result<Vec<u8>> {
        if !self.pending.is_empty() {
            self.pending.push(b'\n');
        }
        self.drain_lines()
    }

    fn drain_lines(&mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        while let Some(pos) = self.pending.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.pending.drain(..=pos).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.is_empty() {
                continue;
            }
            let Ok(v) = serde_json::from_slice::<Value>(&line) else {
                continue; // 坏帧忽略，与 SSE 解析器一致
            };
            if let Some(err) = v.get("error").and_then(Value::as_str) {
                return Err(anyhow!("Ollama error frame: {err}"));
            }
            if let Some(content) = v.pointer("/message/content").and_then(Value::as_str) {
                if !content.is_empty() {
                    out.extend_from_slice(
                        format!(
                            "data: {}\r\n\r\n",
                            json!({ "choices": [{ "delta": { "content": content } }] })
                        )
                        .as_bytes(),
                    );
                }
            }
            // 原生通道的思考过程（qwen3 / deepseek-r1 这类），同样只做诊断不计正文
            if let Some(thought) = v.pointer("/message/thinking").and_then(Value::as_str) {
                if !thought.is_empty() {
                    out.extend_from_slice(
                        format!(
                            "data: {}\r\n\r\n",
                            json!({ "choices": [{ "delta": { "reasoning_content": thought } }] })
                        )
                        .as_bytes(),
                    );
                }
            }
            if v.get("done").and_then(Value::as_bool) == Some(true) {
                let prompt = v.get("prompt_eval_count").and_then(Value::as_u64);
                let completion = v.get("eval_count").and_then(Value::as_u64);
                let total = match (prompt, completion) {
                    (Some(p), Some(c)) => Some(p + c),
                    _ => None,
                };
                out.extend_from_slice(
                    format!(
                        "data: {}\r\n\r\n",
                        json!({ "choices": [], "usage": {
                            "prompt_tokens": prompt,
                            "completion_tokens": completion,
                            "total_tokens": total,
                        }})
                    )
                    .as_bytes(),
                );
                out.extend_from_slice(b"data: [DONE]\r\n\r\n");
            }
        }
        Ok(out)
    }
}
