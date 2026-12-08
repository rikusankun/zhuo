//! 世界书注入：JSON 扁平化、检索块渲染、角色状态渲染。

use serde_json::Value;
use zhuo_memory::tokens::estimate_tokens;
use zhuo_memory::PromptHit;

/// 注入块的字符硬顶。
///
/// 以前是 500 字。世界书条目一旦命中就是几万字的老设定，500 字只够塞下半条规则，
/// 提到 700 字才够塞下一条完整规则。
pub const MAX_RETRIEVAL_CHARS: usize = 700;

/// 注入块的 token 硬顶（估算）。
///
/// 字符上限和 token 上限**先到者为准**：中文为主的块 700 字 ≈ 595 token，
/// 差一点点就顶穿，所以两个都得卡。
pub const MAX_RETRIEVAL_TOKENS: usize = 600;

/// 单条上限（字符，不是 token）。
///
/// 一条命中就是一段设定或一句记忆，120 字够说清一件事；再长就该让位给别的条目。
pub const MAX_ENTRY_CHARS: usize = 120;

/// 检索块抬头。
const BLOCK_HEADER: &str = "[检索到的设定与记忆]\n";

pub fn world_text(v: &Value) -> String {
    let mut parts = Vec::new();
    collect(v, &mut parts);
    parts.join("\n\n")
}

fn collect(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => {
            if !s.trim().is_empty() {
                out.push(s.trim().to_string());
            }
        }
        Value::Array(items) => {
            for item in items {
                collect(item, out);
            }
        }
        Value::Object(map) => {
            for (key, val) in map {
                match val {
                    Value::String(s) if !s.trim().is_empty() => {
                        out.push(format!("[{}]\n{}", key, s.trim()));
                    }
                    Value::String(_) => {}
                    _ => collect(val, out),
                }
            }
        }
        _ => {}
    }
}

/// 渲染检索块：按相关性从高到低放，放不下就跳过（从最不相关的开始丢）。
///
/// 配额只有一个硬顶：整块 ≤ 700 字 **且** ≤ 600 token（估算），先到者为准。
/// 单条 ≤ 120 字。典型结果是 3 条记忆 + 2 条设定，但那是预算裁出来的结果，
/// 不是配额：世界观问题可能挤掉记忆，记忆让位。
pub fn retrieval_block(hits: &[PromptHit]) -> Option<String> {
    if hits.is_empty() {
        return None;
    }
    let mut block = String::from(BLOCK_HEADER);
    // 分数越大越相关（RRF 融合分）
    let mut ordered: Vec<&PromptHit> = hits.iter().collect();
    ordered.sort_by(|a, b| b.score.total_cmp(&a.score));

    for hit in ordered {
        let title: String = hit.title.chars().take(40).collect();
        let prefix = format!("- [{}] {}：", hit.kind, title);
        // 双链只服务于 Obsidian 关系图，进提示词时还原成纯文字
        let body = zhuo_memory::strip_wikilinks(&hit.content);
        let body = truncate_at_sentence(&body, MAX_ENTRY_CHARS);
        let body = body.replace('\n', " ");
        let line = format!("{prefix}{body}\n");
        if !fits(&block, &line) {
            // 这条放不下：后面更短的也许放得下，所以跳过而不是直接收工
            continue;
        }
        block.push_str(&line);
    }
    (block.chars().count() > BLOCK_HEADER.chars().count()).then_some(block)
}

/// 这一行加进来还守得住预算吗。
fn fits(block: &str, line: &str) -> bool {
    let mut candidate = String::with_capacity(block.len() + line.len());
    candidate.push_str(block);
    candidate.push_str(line);
    candidate.chars().count() <= MAX_RETRIEVAL_CHARS
        && estimate_tokens(&candidate) <= MAX_RETRIEVAL_TOKENS
}

/// 截到上限，尽量断在句末。
///
/// 断在半句上，模型读到的是残句，比多给十个字更糟。
fn truncate_at_sentence(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let cut: String = text.chars().take(max_chars).collect();
    // 只在最后三成里找句末：太靠前的句末会让这一条几乎没内容。
    // 注意按**字符**位置比：中文一个字 3 字节，拿字节下标比 70% 的字符预算
    // 会把门槛缩到三分之一，等于没设门槛。
    let floor = max_chars * 7 / 10;
    let mut last: Option<usize> = None;
    for (ci, (byte_i, c)) in cut.char_indices().enumerate() {
        let _ = byte_i;
        if ci >= floor && matches!(c, '。' | '！' | '？' | '；' | '\n' | '.' | '!' | '?' | ';')
        {
            last = Some(ci + 1);
        }
    }
    match last {
        Some(chars) => cut.chars().take(chars).collect(),
        None => cut,
    }
}

/// 渲染 [当前状态] 块：顶层键值各占一行，数组用「、」连接；
pub fn render_state(v: &Value) -> Option<String> {
    let obj = v.as_object()?;
    let mut lines: Vec<String> = Vec::new();
    for (k, val) in obj {
        match val {
            Value::String(s) if !s.trim().is_empty() => {
                lines.push(format!("{k}：{}", s.trim()));
            }
            Value::Array(a) if !a.is_empty() => {
                let items = a
                    .iter()
                    .map(|x| match x {
                        Value::String(s) => s.trim().to_string(),
                        other => other.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join("、");
                lines.push(format!("{k}：{items}"));
            }
            Value::Number(n) => lines.push(format!("{k}：{n}")),
            Value::Bool(b) => lines.push(format!("{k}：{b}")),
            _ => {}
        }
    }
    if lines.is_empty() {
        return None;
    }
    Some(format!("[当前状态]\n{}", lines.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(kind: &'static str, title: &str, content: &str, score: f64) -> PromptHit {
        PromptHit {
            kind,
            title: title.to_string(),
            content: content.to_string(),
            score,
            key: None,
        }
    }

    #[test]
    fn world_text_flattens_nested_json() {
        let v = serde_json::json!({
            "冬堡": "常年下雪",
            "entries": [{"content": "学院在山巅"}, {"content": "糖葫芦很甜"}],
            "count": 3
        });
        let t = world_text(&v);
        assert!(t.contains("常年下雪"));
        assert!(t.contains("学院在山巅"));
        assert!(t.contains("糖葫芦很甜"));
    }

    #[test]
    fn retrieval_block_is_capped_at_seven_hundred_characters() {
        let hits = (0..6)
            .map(|i| hit("设定", &format!("条目{i}"), &"长设定".repeat(300), i as f64))
            .collect::<Vec<_>>();
        let block = retrieval_block(&hits).unwrap();
        assert!(block.chars().count() <= MAX_RETRIEVAL_CHARS);
        assert!(
            estimate_tokens(&block) <= MAX_RETRIEVAL_TOKENS,
            "token 也要守住硬顶：{}",
            estimate_tokens(&block)
        );
    }

    #[test]
    fn retrieval_block_truncates_single_entry_to_one_hundred_and_twenty_chars() {
        let hits = vec![hit("记忆", "长期记忆", &"内容".repeat(500), 1.0)];
        let block = retrieval_block(&hits).unwrap();
        let body = block
            .lines()
            .nth(1)
            .expect("至少一行")
            .split("：")
            .nth(1)
            .expect("有正文");
        assert!(body.chars().count() <= MAX_ENTRY_CHARS);
    }

    #[test]
    fn the_most_relevant_hit_is_kept_first() {
        let hits = vec![
            hit("记忆", "弱", "弱相关内容", 0.001),
            hit("设定", "强", "强相关内容", 0.05),
        ];
        let block = retrieval_block(&hits).unwrap();
        let first = block.lines().nth(1).unwrap();
        assert!(first.contains("强"), "最相关的应排在前面：{block}");
    }

    #[test]
    fn truncation_prefers_a_sentence_boundary() {
        // 句号落在预算窗口的后三成里（第 100 字），应该断在这里。
        let text = format!("{}。{}", "填充".repeat(50), "填充".repeat(50));
        let cut = truncate_at_sentence(&text, 120);
        assert!(cut.chars().count() <= 120);
        assert!(cut.ends_with('。'), "应断在句末：{cut}");
        assert_eq!(cut.chars().count(), 101);
    }

    #[test]
    fn truncation_hard_cuts_when_no_boundary_is_near_the_end() {
        // 通篇没有句末：只能硬切，但长度仍要守住。
        let text = "填充".repeat(200);
        let cut = truncate_at_sentence(&text, 120);
        assert_eq!(cut.chars().count(), 120);
    }

    #[test]
    fn truncation_ignores_boundaries_that_are_too_early() {
        // 唯一的句末在第 5 字（远早于 70% 门槛）：接它等于几乎没内容，硬切更划算。
        let text = format!("句子。{}", "填充".repeat(200));
        let cut = truncate_at_sentence(&text, 120);
        assert_eq!(cut.chars().count(), 120);
    }

    #[test]
    fn render_state_formats_arrays_strings_numbers() {
        let v = serde_json::json!({"背包": ["木剑", "药水"], "位置": "冬堡学院", "好感度": 5});
        let s = render_state(&v).unwrap();
        assert!(s.starts_with("[当前状态]"));
        assert!(s.contains("背包：木剑、药水"));
        assert!(s.contains("位置：冬堡学院"));
        assert!(s.contains("好感度：5"));
        assert!(render_state(&serde_json::json!({})).is_none());
        assert!(render_state(&serde_json::json!({"x": "", "y": []})).is_none());
    }
}
