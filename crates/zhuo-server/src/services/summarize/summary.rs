//! 纯文本 / 碎 JSON 摘要的容错解析。

/// 从碎 JSON 里收割指定 key 的字符串值。
/// 只要 `"<key>"` 后的第一个完整引号字符串还在，即使外层结构碎了也能拿到。
fn harvest_quoted(raw: &str, keys: &[&str]) -> Option<String> {
    for k in keys {
        let pat = format!("\"{}\"", k);
        let Some(pos) = raw.find(&pat) else { continue };
        let rest = &raw[pos + pat.len()..];
        let Some(colon) = rest.find(':') else {
            continue;
        };
        let after = rest[colon + 1..].trim_start();
        let Some(stripped) = after.strip_prefix('"') else {
            continue;
        };
        if let Some(end) = stripped.find('"') {
            let v = stripped[..end].trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// 容错解析模型输出。优先级：
/// 1. 完整 JSON 的 `summary`/`总结` 字段；
/// 2. 碎 JSON 的引号收割；
/// 3. 剥离 markdown 围栏与 `总结：` 类标签前缀后的正文；
/// 4. 纯文本兜底（截断 200 字）。
///    返回 None = 解析失败（太短或纯 JSON 垃圾），调用方应跳过本轮。
pub fn extract_summary(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }

    // qwen3 等思维链模型：剥掉 <think>…</think>，只取其后的正文；
    // 只有 <think> 没有闭合 = 全是推理没给答案 → 跳过
    let t = if let Some(pos) = t.rfind("</think>") {
        t[pos + "</think>".len()..].trim()
    } else if t.starts_with("<think>") {
        return None;
    } else {
        t
    };
    if t.is_empty() {
        return None;
    }

    // 1) 完整 JSON
    if let (Some(s), Some(e)) = (t.find('{'), t.rfind('}')) {
        if s < e {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&t[s..=e]) {
                if let Some(txt) = v
                    .get("summary")
                    .or_else(|| v.get("总结"))
                    .and_then(|x| x.as_str())
                {
                    let txt = txt.trim();
                    if txt.chars().count() >= 4 {
                        return Some(txt.chars().take(200).collect());
                    }
                }
            }
        }
    }

    // 2) 碎 JSON 引号收割
    if let Some(v) = harvest_quoted(t, &["summary", "总结", "摘要"]) {
        if v.chars().count() >= 4 {
            return Some(v.chars().take(200).collect());
        }
    }

    // 3) 剥围栏行 + 标签前缀
    let mut lines: Vec<&str> = Vec::new();
    for l in t.lines() {
        let l = l.trim();
        if l.is_empty() || l.starts_with("```") {
            continue;
        }
        lines.push(l);
    }
    let mut text = lines.join(" ");
    for pre in [
        "总结：",
        "总结:",
        "摘要：",
        "摘要:",
        "记忆：",
        "记忆:",
        "Summary:",
    ] {
        if let Some(stripped) = text.strip_prefix(pre) {
            text = stripped.trim().to_string();
            break;
        }
    }
    let text = text
        .trim_matches(|c| matches!(c, '"' | '“' | '”' | '「' | '」' | '『' | '』'))
        .trim()
        .to_string();

    // 看起来像 JSON 但没收割成功 → 视为解析失败，跳过
    if text.starts_with('{') || text.starts_with('[') {
        return None;
    }
    let text: String = text.chars().take(200).collect();
    if text.chars().count() < 4 {
        return None;
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: Option<String>) -> String {
        x.unwrap()
    }

    #[test]
    fn valid_json_summary() {
        let raw = r#"{"summary": "苏菲在集市买了一串山楂糖葫芦。"}"#;
        assert_eq!(s(extract_summary(raw)), "苏菲在集市买了一串山楂糖葫芦。");
        // 中文 key
        assert_eq!(
            s(extract_summary("{\"总结\": \"冬堡常年下雪。\"}")),
            "冬堡常年下雪。"
        );
    }

    #[test]
    fn broken_json_still_harvests_string() {
        // 碎 JSON：缺结尾大括号
        let raw = "{\"summary\": \"苏菲喜欢在冬天吃糖葫芦\"";
        assert_eq!(s(extract_summary(raw)), "苏菲喜欢在冬天吃糖葫芦");
        // 碎 JSON：多余文字混入
        let raw = "好的，总结如下：{\"总结\": \"苏菲的猫叫雪球\"} 以上。";
        assert_eq!(s(extract_summary(raw)), "苏菲的猫叫雪球");
    }

    #[test]
    fn fenced_plain_text() {
        let raw = "```text\n苏菲今天在图书馆借了一本禁书。\n```";
        assert_eq!(s(extract_summary(raw)), "苏菲今天在图书馆借了一本禁书。");
    }

    #[test]
    fn label_prefix_stripped() {
        assert_eq!(s(extract_summary("总结：苏菲爱吃甜食。")), "苏菲爱吃甜食。");
        assert_eq!(
            s(extract_summary("Summary: Sophie likes sweets.")),
            "Sophie likes sweets."
        );
        // 引号包裹
        assert_eq!(s(extract_summary("“苏菲养了一只猫。”")), "苏菲养了一只猫。");
    }

    #[test]
    fn plain_text_passthrough_and_clamp() {
        assert_eq!(
            s(extract_summary("苏菲今天心情很好。")),
            "苏菲今天心情很好。"
        );
        let long = "长".repeat(300);
        let out = extract_summary(&long).unwrap();
        assert_eq!(out.chars().count(), 200);
    }

    #[test]
    fn garbage_is_skipped() {
        assert!(extract_summary("").is_none());
        assert!(extract_summary("   \n  ").is_none());
        // 太短
        assert!(extract_summary("嗯").is_none());
        // 像 JSON 但收不到任何字符串 → 跳过
        assert!(extract_summary("{\"summary\":").is_none());
        assert!(extract_summary("{ broken }").is_none());
    }

    #[test]
    fn think_block_stripped_for_reasoning_models() {
        // qwen3 系：正文在 </think> 之后
        let raw =
            "<think>用户在问猫，我需要从对话里找猫的信息……</think>\n苏菲的猫叫雪球，只吃蜂蜜。";
        assert_eq!(s(extract_summary(raw)), "苏菲的猫叫雪球，只吃蜂蜜。");
        // think 里带 JSON 干扰也不影响
        let raw = "<think>{\"fake\": \"x\"}</think>苏菲今天去了集市。";
        assert_eq!(s(extract_summary(raw)), "苏菲今天去了集市。");
        // 只有 <think> 没闭合 → 跳过
        assert!(extract_summary("<think>我想想……").is_none());
    }
}
