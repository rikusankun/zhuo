//! Markdown 库（vault）：原文的可读落盘层。
//!
//! 设计原则：**Markdown 是唯一真相，SQLite 只做可重建的索引缓存。**
//!
//! ```text
//! vault/
//! ├─ 会话/<角色>/<标题>--<chat 短哈希>.md   # 每轮追加，只增不改
//! ├─ 角色/<角色>/                           # 预留：人设、关系
//! └─ 摘要/<角色>/                           # 预留：折叠层写入
//! ```
//!
//! 消息块用 HTML 注释标记 id，Obsidian 阅读视图里不显示，解析时逐块读取。

use anyhow::{Context, Result};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::chat_store::MessageRow;
use crate::layout::Layout;

/// 数据根目录下的默认库名。
pub const VAULT_DIR: &str = "vault";

const CHAT_DIR: &str = "会话";
const CARD_DIR: &str = "角色";
const SUMMARY_DIR: &str = "摘要";

pub struct Vault {
    root: PathBuf,
}

impl Vault {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// 默认位置：<数据根>/vault
    pub fn under(layout: &Layout) -> Self {
        Self::new(layout.root().join(VAULT_DIR))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 建好固定目录（幂等）。
    pub fn ensure(&self) -> Result<()> {
        for dir in [
            self.root.join(CHAT_DIR),
            self.root.join(CARD_DIR),
            self.root.join(SUMMARY_DIR),
        ] {
            fs::create_dir_all(&dir)
                .with_context(|| format!("create vault dir: {}", dir.display()))?;
        }
        Ok(())
    }

    /// 会话文件：vault/会话/<角色>/<标题>--<短哈希>.md
    pub fn chat_file(&self, card: &str, chat_id: &str, title: &str) -> PathBuf {
        let title = if title.trim().is_empty() { chat_id } else { title };
        let file = format!(
            "{}--{:04x}",
            safe_name(title, 40),
            short_hash(chat_id)
        );
        self.root
            .join(CHAT_DIR)
            .join(safe_name(card, 24))
            .join(format!("{file}.md"))
    }

    /// 全量写入（首次导出、或重新生成某轮时用）。
    pub fn write_chat(
        &self,
        card: &str,
        chat_id: &str,
        title: &str,
        rows: &[MessageRow],
    ) -> Result<PathBuf> {
        let path = self.chat_file(card, chat_id, title);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = String::new();
        out.push_str(&header(card, chat_id, title, rows));
        for row in rows {
            out.push('\n');
            out.push_str(&block(row, card));
        }
        write_atomic(&path, out.as_bytes())?;
        Ok(path)
    }

    /// 追加若干条（正常对话用）。文件不存在则退化为全量写入。
    pub fn append_rows(
        &self,
        card: &str,
        chat_id: &str,
        title: &str,
        rows: &[MessageRow],
    ) -> Result<PathBuf> {
        let path = self.chat_file(card, chat_id, title);
        if rows.is_empty() {
            return Ok(path);
        }
        if !path.exists() {
            return self.write_chat(card, chat_id, title, rows);
        }
        let mut file = OpenOptions::new()
            .append(true)
            .open(&path)
            .with_context(|| format!("open vault file: {}", path.display()))?;
        for row in rows {
            writeln!(file, "\n{}", block(row, card))?;
        }
        Ok(path)
    }

    /// 解析单个 Markdown 文件为消息块。
    pub fn parse_file(path: &Path) -> Result<Vec<MessageRow>> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("read vault file: {}", path.display()))?;
        Ok(parse_markdown(&text))
    }

    /// 扫全库（给后续索引层用）：返回 (文件, 消息块)。
    pub fn scan(&self) -> Result<Vec<(PathBuf, Vec<MessageRow>)>> {
        let mut out = Vec::new();
        let chat_root = self.root.join(CHAT_DIR);
        if !chat_root.is_dir() {
            return Ok(out);
        }
        let mut stack = vec![chat_root];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().and_then(|s| s.to_str()) == Some("md") {
                    if let Ok(rows) = Self::parse_file(&path) {
                        if !rows.is_empty() {
                            out.push((path, rows));
                        }
                    }
                }
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }
}

// ---------- 序列化 ----------

fn header(card: &str, chat_id: &str, title: &str, rows: &[MessageRow]) -> String {
    let updated = rows.last().map(|r| r.created_at.as_str()).unwrap_or("");
    format!(
        "---\ntype: chat\ncard: \"{}\"\nchat: \"{}\"\ntitle: \"{}\"\nupdated: \"{}\"\nmessages: {}\n---\n\n# {}\n",
        escape(card),
        chat_id,
        escape(title),
        updated,
        rows.len(),
        title
    )
}

fn block(row: &MessageRow, card: &str) -> String {
    let speaker = if row.role == "assistant" { card } else { "我" };
    format!(
        "<!-- id:{} role:{} time:{} -->\n**{}**\n\n{}\n",
        row.id,
        row.role,
        row.created_at,
        speaker,
        row.content.trim_end()
    )
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// 解析：以 `<!-- id:... -->` 为块边界，跳过首行的说话人。
pub fn parse_markdown(text: &str) -> Vec<MessageRow> {
    let mut out = Vec::new();
    let mut cur: Option<(i64, String, String, String)> = None;

    for line in text.lines() {
        if let Some(rest) = line.trim_start().strip_prefix("<!-- id:") {
            if let Some(done) = cur.take() {
                out.push(finish(done));
            }
            let attrs = rest.trim_end_matches("-->").trim();
            let mut id = 0i64;
            let mut role = String::new();
            let mut time = String::new();
            for (i, part) in attrs.split_whitespace().enumerate() {
                if i == 0 {
                    id = part.parse().unwrap_or(0);
                    continue;
                }
                if let Some((k, v)) = part.split_once(':') {
                    match k {
                        "role" => role = v.to_string(),
                        "time" => time = v.to_string(),
                        _ => {}
                    }
                }
            }
            cur = Some((id, role, time, String::new()));
            continue;
        }
        if let Some(slot) = cur.as_mut() {
            slot.3.push_str(line);
            slot.3.push('\n');
        }
    }
    if let Some(done) = cur.take() {
        out.push(finish(done));
    }
    out
}

fn finish((id, role, time, body): (i64, String, String, String)) -> MessageRow {
    let mut content = body.trim().to_string();
    // 去掉开头一行 **说话人**
    if content.starts_with("**") {
        if let Some((first, rest)) = content.split_once('\n') {
            if first.trim().ends_with("**") && first.matches("**").count() == 2 {
                content = rest.trim().to_string();
            }
        }
    }
    MessageRow {
        id,
        role,
        content,
        created_at: time,
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("md.tmp");
    fs::write(&tmp, bytes).with_context(|| format!("write tmp: {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("rename to: {}", path.display()))?;
    Ok(())
}

/// 文件名安全化：保留中英文、数字、空格、下划线、短横线，其余换成 '-'。
fn safe_name(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars().take(max_chars) {
        let ok = ch.is_alphanumeric() || ch == ' ' || ch == '_' || ch == '-';
        out.push(if ok && ch != '/' && ch != '\\' { ch } else { '-' });
    }
    let trimmed = out.trim().trim_matches('-').to_string();
    if trimmed.is_empty() {
        "未命名".to_string()
    } else {
        trimmed
    }
}

fn short_hash(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut hasher);
    hasher.finish() & 0xffff
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: i64, role: &str, content: &str) -> MessageRow {
        MessageRow {
            id,
            role: role.into(),
            content: content.into(),
            created_at: "2026-12-03 21:14:00".into(),
        }
    }

    #[test]
    fn round_trip_preserves_messages() {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_vault_{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        let vault = Vault::new(&p);
        vault.ensure().unwrap();

        let rows = vec![
            row(1, "user", "你还记得那件事吗？"),
            row(2, "assistant", "记得。\n\n那本你不该碰的书。"),
        ];
        let path = vault
            .write_chat("苏菲", "chat-1794867732162-1", "苏菲18", &rows)
            .unwrap();
        assert!(path.exists());
        assert!(path.to_string_lossy().contains("苏菲18"));

        let parsed = Vault::parse_file(&path).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].id, 1);
        assert_eq!(parsed[0].content, "你还记得那件事吗？");
        assert_eq!(parsed[1].role, "assistant");
        assert!(parsed[1].content.contains("那本你不该碰的书"));

        // 追加只增不改
        vault
            .append_rows("苏菲", "chat-1794867732162-1", "苏菲18", &[row(3, "user", "晚安")])
            .unwrap();
        let parsed = Vault::parse_file(&path).unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[2].content, "晚安");

        let _ = fs::remove_dir_all(&p);
    }

    #[test]
    fn unsafe_names_stay_on_disk_safely() {
        assert!(!safe_name("../etc/passwd", 40).contains('/'));
        assert_ne!(safe_name("", 10), "");
        assert_eq!(safe_name("苏菲18", 10), "苏菲18");
    }
}
