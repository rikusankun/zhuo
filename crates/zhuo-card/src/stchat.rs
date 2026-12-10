//! SillyTavern 聊天记录（`.jsonl`）解析。
//!
//! ST 导出的一个聊天就是一个 JSONL 文件：第一行可能是元信息
//! （`{"user_name":"我","character_name":"苏菲",...}`），之后每行一条消息。
//! 消息字段不固定，常见是 `{"name":"苏菲","is_user":false,"mes":"…","send_date":"…"}`，
//! 也有 `is_system`、`swipes`、`extra` 之类。这里只取真正要用的四样，
//! 其余一律忽略——解析外部格式的原则是不猜、不造。
//!
//! 解析失败的行不抛错，只记下来数：一份几千行的聊天里有一两行脏数据很常见，
//! 为了一行脏数据把整份记录拒掉，比丢那两行更糟。

use anyhow::{anyhow, Result};
use serde_json::Value;

/// 一条导入后的聊天消息。`role` 直接是 zhuo 的两种角色之一。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedMessage {
    /// `user` 或 `assistant`
    pub role: &'static str,
    pub content: String,
    /// 原始 `send_date`（可能是 ISO 串，也可能是数字时间戳），拿不到就是空
    pub sent_at: String,
    /// 原文件里的说话人名，用来在有多个角色时辨认
    pub speaker: String,
}

/// 一份 ST 聊天的解析结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportedChat {
    pub user_name: String,
    pub character_name: String,
    pub messages: Vec<ImportedMessage>,
    /// 解析不了的行数
    pub skipped: usize,
    /// 空正文的消息条数（ST 里有时是纯占位）
    pub empty: usize,
}

/// 解析 ST 导出的聊天 jsonl。
pub fn parse_st_chat_jsonl(bytes: &[u8]) -> Result<ImportedChat> {
    // ST 存的是 UTF-8，但 Windows 上见过带 BOM 的
    let text = String::from_utf8_lossy(bytes);
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
    let mut out = ImportedChat::default();
    let mut total_lines = 0usize;

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        total_lines += 1;
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            out.skipped += 1;
            continue;
        };
        let Some(obj) = v.as_object() else {
            out.skipped += 1;
            continue;
        };

        // 元信息行：有 user_name / character_name 且没有正文
        if !obj.contains_key("mes") {
            if let Some(n) = obj.get("user_name").and_then(Value::as_str) {
                out.user_name = n.to_string();
            }
            if let Some(n) = obj.get("character_name").and_then(Value::as_str) {
                out.character_name = n.to_string();
            }
            continue;
        }

        let content = obj
            .get("mes")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if content.trim().is_empty() {
            out.empty += 1;
            continue;
        }
        // 系统消息（旁白/规则）不是"谁说的话"，混进对话会让模型以为角色说过
        if obj
            .get("is_system")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            out.empty += 1;
            continue;
        }
        let is_user = obj.get("is_user").and_then(Value::as_bool).unwrap_or(false);
        let speaker = obj
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let sent_at = match obj.get("send_date") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => String::new(),
        };
        out.messages.push(ImportedMessage {
            role: if is_user { "user" } else { "assistant" },
            content,
            sent_at,
            speaker,
        });
    }

    if out.messages.is_empty() {
        return Err(anyhow!(
            "这份聊天记录里没有可导入的消息（共 {total_lines} 行，跳过 {} 行）",
            out.skipped
        ));
    }
    Ok(out)
}
