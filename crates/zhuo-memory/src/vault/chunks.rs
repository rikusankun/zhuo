//! 正文分块：把 `type: chat` 的 Markdown 正文切成可检索的小段。
//!
//! 为什么只切正文：设定条目已经在 `lore_entries` 表里，实体事实已经是长期记忆，
//! 再切一遍进索引就是同一个东西在两个通道里各算一次分，RRF 会把这个偏差
//! 当成「相关性更高」。正文是唯一还没进任何 FTS 表的一层。

use crate::vault::format::{front_field, split_front};

/// 一块正文的上限（字符）。
///
/// 一块要能回答一个问题（够长），又要塞得进注入块（够短）。
/// 注入块单条上限 120 字，这里留出余量：块太大，命中后截断得只剩半句。
pub const CHUNK_MAX_CHARS: usize = 480;

/// 一块正文的检索标识：`vault:<相对路径>#<首消息号>-<末消息号>`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultChunk {
    /// 角色 id（= `card_name`）：检索按角色过滤。
    pub card_name: String,
    /// 书名（目录名）。
    pub book: String,
    /// 相对 vault 根的路径，例如 `苏菲18/正文/卷1.md`。
    pub path: String,
    /// 展示用标题，例如 `苏菲18 正文卷1 · 消息 90-95`。
    pub heading: String,
    /// 可追溯标识。
    pub key: String,
    /// 块正文：`说话人：内容` 的多行拼接。
    pub content: String,
}

/// 一条消息（分块的基本单位）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Block {
    id: String,
    speaker: String,
    content: String,
}

/// 把一份正文 Markdown 切成块。认不出的文件返回空切片（不猜）。
pub fn chunk_chat_markdown(text: &str, card_name: &str, book: &str, path: &str) -> Vec<VaultChunk> {
    let (front, body) = split_front(text);
    if front_field(front, "type") != Some("chat") {
        return Vec::new();
    }
    let blocks = parse_blocks(body);
    if blocks.is_empty() {
        return Vec::new();
    }

    let title = front_field(front, "title").unwrap_or("").trim().to_string();
    let volume = front_field(front, "volume")
        .unwrap_or("")
        .trim()
        .to_string();
    let label = if title.is_empty() {
        book.to_string()
    } else {
        title
    };
    let volume_label = if volume.is_empty() {
        String::new()
    } else {
        format!("卷{volume}")
    };

    let mut chunks = Vec::new();
    let mut group: Vec<&Block> = Vec::new();
    let mut size = 0usize;
    for block in &blocks {
        let len = block.content.chars().count() + block.speaker.chars().count() + 2;
        if !group.is_empty() && size + len > CHUNK_MAX_CHARS {
            chunks.push(make_chunk(
                card_name,
                book,
                path,
                &label,
                &volume_label,
                &group,
            ));
            group.clear();
            size = 0;
        }
        size += len;
        group.push(block);
    }
    if !group.is_empty() {
        chunks.push(make_chunk(
            card_name,
            book,
            path,
            &label,
            &volume_label,
            &group,
        ));
    }
    chunks
}

/// 把一组消息合成一块。
fn make_chunk(
    card_name: &str,
    book: &str,
    path: &str,
    label: &str,
    volume_label: &str,
    group: &[&Block],
) -> VaultChunk {
    let first = group.first().map(|b| b.id.clone()).unwrap_or_default();
    let last = group.last().map(|b| b.id.clone()).unwrap_or_default();
    let content = group
        .iter()
        .map(|b| format!("{}：{}", b.speaker, b.content))
        .collect::<Vec<_>>()
        .join("\n");
    let heading = if volume_label.is_empty() {
        format!("{label} · 消息 {first}-{last}")
    } else {
        format!("{label} {volume_label} · 消息 {first}-{last}")
    };
    VaultChunk {
        card_name: card_name.to_string(),
        book: book.to_string(),
        path: path.to_string(),
        heading,
        key: format!("vault:{path}#{first}-{last}"),
        content,
    }
}

/// 拆消息块：`<!-- id:N role:... -->` 标记后是 `**说话人**` 加正文。
fn parse_blocks(body: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut rest = body;
    while let Some(pos) = rest.find("<!-- id:") {
        let (head, tail) = rest.split_at(pos);
        // 标记前面的内容通常是上一块的正文尾巴，忽略
        let _ = head;
        // 标记形如 `<!-- id:90 role:assistant time:... -->`：只剥掉 `<!-- `，
        // 剩下的 `id:90 ...` 才是要解析的标记体（剥多了就找不到 id: 前缀了）。
        let after = &tail["<!-- ".len()..];
        let Some(end) = after.find("-->") else {
            break;
        };
        let marker = &after[..end];
        let id = marker
            .split_whitespace()
            .find_map(|part| part.strip_prefix("id:"))
            .unwrap_or("")
            .to_string();
        let content_part = &after[end + 3..];
        let (next, body_part) = match content_part.find("<!-- id:") {
            Some(next_pos) => (&content_part[next_pos..], &content_part[..next_pos]),
            None => ("", content_part),
        };
        let (speaker, text) = split_speaker(body_part);
        let text = text.trim().to_string();
        if !text.is_empty() {
            blocks.push(Block {
                id,
                speaker,
                content: text,
            });
        }
        rest = next;
    }
    blocks
}

/// 拆出 `**说话人**` 行，正文是剩下的部分。
fn split_speaker(body: &str) -> (String, String) {
    // 标记后面通常先跟一个换行：不先去掉，第一行是空的，说话人就丢了。
    let body = body.trim_start();
    let mut lines = body.lines();
    let Some(first) = lines.next() else {
        return (String::new(), String::new());
    };
    let trimmed = first.trim();
    if trimmed.starts_with("**") && trimmed.ends_with("**") && trimmed.len() > 4 {
        let speaker = trimmed.trim_start_matches('*').trim_end_matches('*').trim();
        return (speaker.to_string(), lines.collect::<Vec<_>>().join("\n"));
    }
    (String::new(), body.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"---
type: chat
book: "苏菲18"
chat: "chat-1"
title: "苏菲18"
volume: 1
---

# 苏菲18

<!-- id:90 role:assistant time:2026-11-17 06:22:12 -->
**苏菲**

……要来串冰糖葫芦吗？

<!-- id:91 role:user time:2026-11-17 06:22:34 -->
**我**

你是？
"#;

    #[test]
    fn chat_markdown_is_split_into_blocks() {
        let chunks = chunk_chat_markdown(SAMPLE, "card-1", "苏菲18", "苏菲18/正文/卷1.md");
        assert_eq!(chunks.len(), 1);
        let chunk = &chunks[0];
        assert_eq!(chunk.card_name, "card-1");
        assert_eq!(chunk.book, "苏菲18");
        assert_eq!(chunk.path, "苏菲18/正文/卷1.md");
        assert_eq!(chunk.key, "vault:苏菲18/正文/卷1.md#90-91");
        assert!(chunk.content.contains("苏菲：……要来串冰糖葫芦吗？"));
        assert!(chunk.content.contains("我：你是？"));
        assert!(chunk.heading.contains("消息 90-91"));
    }

    #[test]
    fn non_chat_files_are_ignored() {
        let lore = "---\ntype: lore\nbook: \"x\"\n---\n\n内容";
        assert!(chunk_chat_markdown(lore, "card-1", "x", "x/设定/a.md").is_empty());
    }

    #[test]
    fn long_bodies_are_split_on_message_boundaries() {
        let mut text = String::from("---\ntype: chat\ntitle: \"长\"\n---\n\n");
        for i in 0..40 {
            text.push_str(&format!(
                "<!-- id:{i} role:user -->\n**我**\n\n{}\n\n",
                "很长的一句话".repeat(20)
            ));
        }
        let chunks = chunk_chat_markdown(&text, "card-1", "长", "长/正文/卷1.md");
        assert!(chunks.len() > 1, "长正文应该被切成多块");
        for chunk in &chunks {
            assert!(
                chunk.content.chars().count() <= CHUNK_MAX_CHARS + 200,
                "块太长：{}",
                chunk.content.chars().count()
            );
        }
        // 消息号连续，不能丢段：把所有块的 id 拼起来应该是 0..40
        let mut ids: Vec<u32> = Vec::new();
        for chunk in &chunks {
            let range = chunk
                .key
                .rsplit('#')
                .next()
                .and_then(|r| r.split_once('-'))
                .expect("块标识形如 #首-末");
            let first: u32 = range.0.parse().expect("首消息号是数字");
            let last: u32 = range.1.parse().expect("末消息号是数字");
            for id in first..=last {
                ids.push(id);
            }
        }
        assert_eq!(
            ids,
            (0..40).collect::<Vec<u32>>(),
            "切块后消息号必须首尾相连，不能丢段"
        );
        assert_eq!(
            chunks[0].key, "vault:长/正文/卷1.md#0-2",
            "第一块按 480 字上限装到装不下为止"
        );
    }
}
