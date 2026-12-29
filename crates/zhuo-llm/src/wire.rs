//! 厂商线格式（Anthropic Messages / Gemini generateContent）→ `SseEvent`。
//!
//! 传输只有一份：建连、超时、中断、dump 全在 [`crate::stream`] 里。
//! 这里只做「把某家的字节流翻译成同一套事件」，因此新增厂商＝加一个分支，
//! 不需要再写一套 reqwest + 流状态机（P4 之前的做法，两套解析各修各的）。

use anyhow::{anyhow, Result};
use serde_json::Value;

use crate::sse::num;
use crate::types::{SseEvent, Usage};

/// 线格式。OpenAI 兼容与 Ollama 原生走 [`crate::sse`]，这里只管另外两家。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wire {
    /// OpenAI 兼容 SSE（`data: {...}`，`choices[0].delta.content`）
    OpenAi,
    /// Ollama 原生 NDJSON（`/api/chat`）
    Ollama,
    /// Anthropic Messages（`/v1/messages`）
    Anthropic,
    /// Gemini generateContent（SSE 或裸 JSON 数组流都认）
    Gemini,
}

/// 厂商流解析器：行缓冲 + `data:` 聚合 + 裸 JSON 对象切分。
pub(crate) struct VendorParser {
    wire: Wire,
    buf: Vec<u8>,
    data: Vec<String>,
    /// 裸 JSON 对象累积（Gemini 不开 `alt=sse` 时是一串对象，不带 `data:` 前缀）
    json: String,
    depth: i32,
    in_string: bool,
    escaped: bool,
    /// Anthropic 的 prompt token 在 `message_start` 里，正文在后面的帧，
    /// 攒起来最后一并吐出，避免 `apply` 的「后一帧覆盖前一帧」吃掉它
    prompt_tokens: Option<u64>,
    done: bool,
}

impl VendorParser {
    pub(crate) fn new(wire: Wire) -> Self {
        Self {
            wire,
            buf: Vec::new(),
            data: Vec::new(),
            json: String::new(),
            depth: 0,
            in_string: false,
            escaped: false,
            prompt_tokens: None,
            done: false,
        }
    }

    pub(crate) fn done(&self) -> bool {
        self.done
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) -> Result<Vec<SseEvent>> {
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

    pub(crate) fn finish(&mut self) -> Result<Vec<SseEvent>> {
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
        if self.depth > 0 && !self.json.trim().is_empty() {
            // 流在对象中间断了：尽力解析，失败就当坏帧丢掉
            let pending = std::mem::take(&mut self.json);
            self.depth = 0;
            if let Ok(evs) = parse_payload(self.wire, &pending, &mut self.prompt_tokens) {
                events.extend(evs);
            }
        }
        Ok(events)
    }

    fn handle_line(&mut self, line: &str, events: &mut Vec<SseEvent>) -> Result<()> {
        if line.is_empty() {
            return self.dispatch(events);
        }
        if line.starts_with(':') {
            return Ok(()); // 心跳注释
        }
        if let Some(payload) = line.strip_prefix("data:") {
            self.data.push(payload.trim_start().to_string());
            return Ok(());
        }
        // event: / id: / retry: 按 SSE 规范忽略
        if line.starts_with("event:") || line.starts_with("id:") || line.starts_with("retry:") {
            return Ok(());
        }
        // 裸 JSON 片段（Gemini 默认输出）
        self.scan_json(line, events);
        Ok(())
    }

    fn dispatch(&mut self, events: &mut Vec<SseEvent>) -> Result<()> {
        if self.data.is_empty() {
            return Ok(());
        }
        let payload = std::mem::take(&mut self.data).join("\n");
        let payload = payload.trim();
        if payload.is_empty() {
            return Ok(());
        }
        let parsed = parse_payload(self.wire, payload, &mut self.prompt_tokens)?;
        if matches!(parsed.last(), Some(SseEvent::Done)) {
            self.done = true;
        }
        events.extend(parsed);
        Ok(())
    }

    /// 按大括号深度切分裸 JSON 对象；字符串里的括号不算，`[` `]` `,` 直接跳过。
    fn scan_json(&mut self, text: &str, events: &mut Vec<SseEvent>) {
        for ch in text.chars() {
            if self.in_string {
                self.json.push(ch);
                if self.escaped {
                    self.escaped = false;
                } else if ch == '\\' {
                    self.escaped = true;
                } else if ch == '"' {
                    self.in_string = false;
                }
                continue;
            }
            match ch {
                '"' => {
                    self.in_string = true;
                    self.json.push(ch);
                }
                '{' => {
                    if self.depth == 0 {
                        self.json.clear();
                    }
                    self.depth += 1;
                    self.json.push(ch);
                }
                '}' => {
                    self.depth -= 1;
                    self.json.push(ch);
                    if self.depth <= 0 {
                        self.depth = 0;
                        let payload = std::mem::take(&mut self.json);
                        if let Ok(evs) = parse_payload(self.wire, &payload, &mut self.prompt_tokens)
                        {
                            if matches!(evs.last(), Some(SseEvent::Done)) {
                                self.done = true;
                            }
                            events.extend(evs);
                        }
                    }
                }
                _ => {
                    if self.depth > 0 {
                        self.json.push(ch);
                    }
                }
            }
        }
    }
}

fn parse_payload(
    wire: Wire,
    payload: &str,
    prompt_tokens: &mut Option<u64>,
) -> Result<Vec<SseEvent>> {
    let payload = payload.trim();
    if payload.is_empty() {
        return Ok(Vec::new());
    }
    if payload == "[DONE]" {
        return Ok(vec![SseEvent::Done]);
    }
    let v: Value = match serde_json::from_str(payload) {
        Ok(v) => v,
        Err(_) => return Ok(Vec::new()), // 坏帧忽略，与 SSE 解析器一致
    };
    if let Some(err) = v.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or(payload);
        return Err(anyhow!("{msg}"));
    }
    match wire {
        Wire::Anthropic => Ok(anthropic_events(&v, prompt_tokens)),
        Wire::Gemini => Ok(gemini_events(&v)),
        // 这两家不走 VendorParser
        Wire::OpenAi | Wire::Ollama => Ok(Vec::new()),
    }
}

fn anthropic_events(v: &Value, prompt_tokens: &mut Option<u64>) -> Vec<SseEvent> {
    let mut out = Vec::new();
    let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "message_start" => {
            if let Some(input) = v
                .pointer("/message/usage/input_tokens")
                .and_then(Value::as_u64)
            {
                *prompt_tokens = Some(input);
            }
        }
        "content_block_delta" => {
            if let Some(text) = v.pointer("/delta/text").and_then(Value::as_str) {
                if !text.is_empty() {
                    out.push(SseEvent::Token(text.to_string()));
                }
            }
            if let Some(thought) = v.pointer("/delta/thinking").and_then(Value::as_str) {
                if !thought.is_empty() {
                    out.push(SseEvent::Reasoning(thought.to_string()));
                }
            }
        }
        "message_delta" => {
            let completion = v.pointer("/usage/output_tokens").and_then(Value::as_u64);
            let total = match (*prompt_tokens, completion) {
                (Some(p), Some(c)) => Some(p + c),
                _ => completion,
            };
            out.push(SseEvent::Usage(Usage {
                prompt_tokens: *prompt_tokens,
                completion_tokens: completion,
                total_tokens: total,
                ..Default::default()
            }));
            if let Some(reason) = v.pointer("/delta/stop_reason").and_then(Value::as_str) {
                if !reason.is_empty() {
                    out.push(SseEvent::FinishReason(normalize_reason(reason)));
                }
            }
        }
        "message_stop" => out.push(SseEvent::Done),
        _ => {}
    }
    out
}

fn gemini_events(v: &Value) -> Vec<SseEvent> {
    let mut out = Vec::new();
    if let Some(candidates) = v.get("candidates").and_then(Value::as_array) {
        for candidate in candidates {
            if let Some(parts) = candidate
                .pointer("/content/parts")
                .and_then(Value::as_array)
            {
                for part in parts {
                    let Some(text) = part.get("text").and_then(Value::as_str) else {
                        continue;
                    };
                    if text.is_empty() {
                        continue;
                    }
                    // 思考部分（thought: true）不进正文
                    if part.get("thought").and_then(Value::as_bool) == Some(true) {
                        out.push(SseEvent::Reasoning(text.to_string()));
                    } else {
                        out.push(SseEvent::Token(text.to_string()));
                    }
                }
            }
            if let Some(reason) = candidate.get("finishReason").and_then(Value::as_str) {
                if !reason.is_empty() {
                    out.push(SseEvent::FinishReason(normalize_reason(reason)));
                }
            }
        }
    }
    if let Some(u) = v.get("usageMetadata").filter(|u| u.is_object()) {
        let prompt = u.get("promptTokenCount").and_then(num);
        let completion = u.get("candidatesTokenCount").and_then(num);
        let total = u.get("totalTokenCount").and_then(num);
        out.push(SseEvent::Usage(Usage {
            prompt_tokens: prompt,
            completion_tokens: completion,
            total_tokens: total,
            ..Default::default()
        }));
    }
    out
}

/// 结束原因统一成 OpenAI 口径，`empty_content_error` 只认 `length`。
fn normalize_reason(raw: &str) -> String {
    match raw {
        "max_tokens" | "MAX_TOKENS" | "length" => "length".to_string(),
        "end_turn" | "stop_sequence" | "STOP" | "stop" => "stop".to_string(),
        other => other.to_ascii_lowercase(),
    }
}
