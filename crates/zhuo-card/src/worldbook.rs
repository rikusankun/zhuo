//! 世界书（World Info / Lorebook）解析、序列化与触发匹配。

use anyhow::{anyhow, Context, Result};
use serde_json::Value;

use crate::types::{WorldBook, WorldEntry};

fn bool_field(v: &Value, names: &[&str], default: bool) -> bool {
    names
        .iter()
        .find_map(|n| v.get(*n))
        .and_then(|v| v.as_bool().or_else(|| v.as_i64().map(|n| n != 0)))
        .unwrap_or(default)
}

fn strings_field(v: &Value, names: &[&str]) -> Vec<String> {
    names
        .iter()
        .find_map(|n| v.get(*n))
        .map(|v| match v {
            Value::Array(a) => a
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            Value::String(s) => s
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect(),
            _ => vec![],
        })
        .unwrap_or_default()
}

pub(crate) fn parse_world_book_value(v: &Value) -> Option<WorldBook> {
    let entries_v = v.get("entries")?;
    let mut entries = Vec::new();
    let vals: Vec<(String, &Value)> = match entries_v {
        Value::Array(a) => a
            .iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v))
            .collect(),
        Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), v)).collect(),
        _ => return None,
    };
    for (fallback, e) in vals {
        let Some(content) = e.get("content").and_then(Value::as_str) else {
            continue;
        };
        entries.push(WorldEntry {
            id: e
                .get("id")
                .or_else(|| e.get("uid"))
                .map(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| v.to_string())
                })
                .unwrap_or(fallback),
            keys: strings_field(e, &["keys", "key"]),
            secondary_keys: strings_field(e, &["secondary_keys", "keysecondary", "secondaryKeys"]),
            content: content.into(),
            constant: bool_field(e, &["constant"], false),
            selective: bool_field(e, &["selective"], false),
            case_sensitive: bool_field(e, &["case_sensitive", "caseSensitive"], false),
            match_whole_words: bool_field(e, &["match_whole_words", "matchWholeWords"], true),
            enabled: !bool_field(e, &["disable", "disabled"], false)
                && bool_field(e, &["enabled"], true),
            order: e
                .get("insertion_order")
                .or_else(|| e.get("order"))
                .and_then(Value::as_i64)
                .unwrap_or(0),
            scan_depth: e
                .get("scan_depth")
                .or_else(|| e.get("scanDepth"))
                .and_then(Value::as_u64)
                .map(|n| n as usize),
        });
    }
    Some(WorldBook {
        name: v
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into(),
        description: v
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into(),
        scan_depth: v
            .get("scan_depth")
            .or_else(|| v.get("scanDepth"))
            .and_then(Value::as_u64)
            .map(|n| n as usize),
        entries,
    })
}

pub fn parse_world_book_bytes(bytes: &[u8]) -> Result<WorldBook> {
    let v: Value = serde_json::from_slice(bytes).context("parse ST World Info JSON")?;
    parse_world_book_value(&v)
        .ok_or_else(|| anyhow!("World Info must contain an entries object or array"))
}

pub(crate) fn world_book_to_v2(book: &WorldBook) -> Value {
    serde_json::json!({"name":book.name,"description":book.description,"scan_depth":book.scan_depth,"entries":book.entries.iter().map(|e|serde_json::json!({"id":e.id,"keys":e.keys,"secondary_keys":e.secondary_keys,"content":e.content,"constant":e.constant,"selective":e.selective,"case_sensitive":e.case_sensitive,"match_whole_words":e.match_whole_words,"enabled":e.enabled,"insertion_order":e.order,"scan_depth":e.scan_depth})).collect::<Vec<_>>()})
}

pub fn activated_entries(book: &WorldBook, history: &[String]) -> Vec<WorldEntry> {
    let mut out: Vec<_> = book
        .entries
        .iter()
        .filter(|e| e.enabled)
        .filter(|e| {
            if e.constant {
                return true;
            }
            let depth = e.scan_depth.or(book.scan_depth).unwrap_or(history.len());
            let text = history
                .iter()
                .rev()
                .take(depth)
                .rev()
                .cloned()
                .collect::<Vec<_>>()
                .join("\n");
            let primary = e
                .keys
                .iter()
                .any(|k| keyword_matches(&text, k, e.case_sensitive, e.match_whole_words));
            let secondary = !e.selective
                || e.secondary_keys.is_empty()
                || e.secondary_keys
                    .iter()
                    .any(|k| keyword_matches(&text, k, e.case_sensitive, e.match_whole_words));
            primary && secondary
        })
        .cloned()
        .collect();
    out.sort_by_key(|e| e.order);
    out
}

fn keyword_matches(text: &str, key: &str, case_sensitive: bool, whole: bool) -> bool {
    if key.is_empty() {
        return false;
    }
    let (hay, needle) = if case_sensitive {
        (text.to_string(), key.to_string())
    } else {
        (text.to_lowercase(), key.to_lowercase())
    };
    if !whole {
        return hay.contains(&needle);
    }
    hay.match_indices(&needle).any(|(i, _)| {
        let before = hay[..i].chars().next_back();
        let after = hay[i + needle.len()..].chars().next();
        before
            .map(|c| !c.is_alphanumeric() && c != '_')
            .unwrap_or(true)
            && after
                .map(|c| !c.is_alphanumeric() && c != '_')
                .unwrap_or(true)
    })
}
