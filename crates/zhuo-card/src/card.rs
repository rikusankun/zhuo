//! 角色卡的 JSON 解析、V2 回写与文件加载入口。

use anyhow::{anyhow, Context, Result};
use serde_json::Value;
use std::path::Path;

use crate::hash::short_hash;
use crate::pngcodec::parse_png_card;
use crate::types::Card;
use crate::worldbook::{parse_world_book_value, world_book_to_v2};

fn get_array(data: Option<&Value>, root: &Value, key: &str) -> Vec<String> {
    data.and_then(|d| d.get(key))
        .or_else(|| root.get(key))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

impl Card {
    /// V2 优先读 `data.*`，缺字段时回落到顶层（V1）。
    /// id 由 **canonical JSON**（serde_json 排序键序列化）内容哈希生成：
    /// 格式化差异不影响 id，语义内容变化才换 id。
    pub fn from_json(value: Value) -> Result<Self> {
        let data = value.get("data").filter(|v| v.is_object());
        let get = |key: &str| -> String {
            data.and_then(|d| d.get(key))
                .or_else(|| value.get(key))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let name = get("name");
        if name.trim().is_empty() {
            return Err(anyhow!("card has no `name` field"));
        }
        let canonical = serde_json::to_string(&value).context("canonicalize card json")?;
        Ok(Self {
            id: short_hash(canonical.as_bytes()),
            name,
            description: get("description"),
            first_mes: get("first_mes"),
            mes_example: get("mes_example"),
            personality: get("personality"),
            scenario: get("scenario"),
            system_prompt: get("system_prompt"),
            post_history_instructions: get("post_history_instructions"),
            alternate_greetings: get_array(data, &value, "alternate_greetings"),
            tags: get_array(data, &value, "tags"),
            creator: get("creator"),
            creator_notes: get("creator_notes"),
            character_book: data
                .and_then(|d| d.get("character_book"))
                .or_else(|| value.get("character_book"))
                .and_then(parse_world_book_value),
            raw: value,
        })
    }

    pub fn to_v2_json(&self) -> Value {
        // 非对象的原始卡兜底成空表；直接拿 Map，省掉一次 as_object_mut 的 unwrap。
        let mut obj = if self.raw.is_object() {
            self.raw.as_object().cloned().unwrap_or_default()
        } else {
            serde_json::Map::new()
        };
        obj.insert("spec".into(), Value::String("chara_card_v2".into()));
        obj.insert("spec_version".into(), Value::String("2.0".into()));
        let mut data = obj
            .get("data")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (key, val) in [
            ("name", self.name.clone()),
            ("description", self.description.clone()),
            ("personality", self.personality.clone()),
            ("scenario", self.scenario.clone()),
            ("first_mes", self.first_mes.clone()),
            ("mes_example", self.mes_example.clone()),
            ("system_prompt", self.system_prompt.clone()),
            (
                "post_history_instructions",
                self.post_history_instructions.clone(),
            ),
            ("creator", self.creator.clone()),
            ("creator_notes", self.creator_notes.clone()),
        ] {
            data.insert(key.into(), Value::String(val));
        }
        data.insert(
            "alternate_greetings".into(),
            serde_json::json!(self.alternate_greetings),
        );
        data.insert("tags".into(), serde_json::json!(self.tags));
        if let Some(book) = &self.character_book {
            if !data.contains_key("character_book") {
                data.insert("character_book".into(), world_book_to_v2(book));
            }
        }
        obj.insert("data".into(), Value::Object(data));
        Value::Object(obj)
    }
}

/// 加载文件并解析为 Card。按 PNG magic 判断格式，其余按 JSON 处理。
pub fn load_card(path: impl AsRef<Path>) -> Result<Card> {
    let path = path.as_ref();
    let bytes =
        std::fs::read(path).with_context(|| format!("read card file: {}", path.display()))?;
    Card::from_json(parse_card_bytes(&bytes)?)
}

/// 从字节解析出原始卡 JSON
pub fn parse_card_bytes(bytes: &[u8]) -> Result<Value> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        parse_png_card(bytes)
    } else {
        serde_json::from_slice(bytes).context("parse card JSON")
    }
}
