//! 前情提要清洗：剥思考块、剥标签、按句去重、截断。

use super::prompts::RECAP_TAGS;

/// 前情提要（长摘要）字符上限。
pub const RECAP_MAX_CHARS: usize = 420;

fn strip_think(raw: &str) -> &str {
    let t = raw.trim();
    if let Some(pos) = t.rfind("</think>") {
        t[pos + "</think>".len()..].trim()
    } else if t.starts_with("<think>") {
        ""
    } else {
        t
    }
}

/// 把模型输出洗成一段提要：剥标签与围栏、按句去重、截断到上限。
/// 小模型（1.5B）很容易进入复读循环，所以按句去重这一步是必需的。
pub fn clean_recap(raw: &str) -> Option<String> {
    let t = strip_think(raw);
    let mut t = t.trim().to_string();
    for pre in [
        "前情提要：",
        "前情提要:",
        "前情：",
        "前情:",
        "剧情提要：",
        "摘要：",
        "摘要:",
    ] {
        if let Some(rest) = t.strip_prefix(pre) {
            t = rest.trim().to_string();
            break;
        }
    }
    let t = t
        .trim_matches(|c| matches!(c, '"' | '“' | '”' | '「' | '」' | '『' | '』'))
        .trim();
    if t.starts_with('{') || t.starts_with('[') {
        return None;
    }
    // 复读时模型爱用「——记忆：/前情：」这种串联，先统一成句号再按句去重
    let t = t.replace("——", "。").replace("--", "。");
    let t = RECAP_TAGS.iter().fold(t, |acc, tag| acc.replace(tag, "。"));
    let t = t.replace("。。", "。");
    let mut out = String::new();
    let mut seen: Vec<String> = Vec::new();
    for chunk in t.split_inclusive(['。', '！', '？', '\n']) {
        let mut line = chunk.replace('\n', "");
        line = line
            .trim()
            .trim_matches(|c| matches!(c, '—' | '-' | ' '))
            .to_string();
        // 句内又冒出「记忆：/前情：」标签（复读时很常见）→ 剥掉再判重
        for tag in RECAP_TAGS {
            if let Some(rest) = line.strip_prefix(tag) {
                line = rest.trim().to_string();
                break;
            }
        }
        let norm = line.trim().to_string();
        if norm.is_empty() {
            continue;
        }
        let duplicated = seen.iter().any(|s| {
            s == &norm
                || (s.chars().count() >= 8 && norm.starts_with(s.as_str()))
                || (norm.chars().count() >= 8 && s.starts_with(norm.as_str()))
        });
        if duplicated {
            continue;
        }
        seen.push(norm);
        out.push_str(&line);
        if !line.ends_with(['。', '！', '？']) {
            out.push('。');
        }
    }
    let out: String = out.chars().take(RECAP_MAX_CHARS).collect();
    let out = out.trim().to_string();
    (out.chars().count() >= 12).then_some(out)
}

/// 模型在复述原对话而不是写提要 —— 这种输出不能进上下文。
pub(crate) fn looks_like_transcript(text: &str) -> bool {
    let markers = [
        "用户说：",
        "角色说：",
        "对话记录：",
        "最近对话：",
        "已有提要",
    ];
    let hits: usize = markers.iter().map(|m| text.matches(m).count()).sum();
    hits >= 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_recap_dedupes_repeats() {
        // 1.5B 模型常见的复读：同一句用不同标签反复出现，只保留第一遍
        let raw = "前情：苏菲在旧魔法塔被囚，她仍想反抗。——记忆：苏菲在旧魔法塔被囚，她仍想反抗。——前情：苏菲在旧魔法塔被囚，她仍想反抗。";
        let out = clean_recap(raw).unwrap();
        assert!(!out.contains("记忆："));
        assert!(!out.contains("前情："));
        assert_eq!(out.matches("旧魔法塔").count(), 1);
    }

    #[test]
    fn clean_recap_rejects_garbage() {
        assert!(clean_recap("").is_none());
        assert!(clean_recap("{\"summary\":").is_none());
        assert!(clean_recap("太短").is_none());
        let ok =
            clean_recap("<think>想一下</think>苏菲被带进塔里，她不肯低头，气氛僵住了。").unwrap();
        assert!(ok.starts_with("苏菲"));
        assert!(!ok.contains("think"));
    }
}
