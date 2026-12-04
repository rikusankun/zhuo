//! 后台记忆提取：N 轮未处理对话 → 1B 小模型总结 → 写回记忆库 + 标记已处理。
//!
//! 按「模型会碎」设计（蓝图 Phase 3）：
//! - 不强求 JSON 结构化——解析层尽力而为，拿到大概的总结文本就存；
//! - 任何一步失败都只跳过本轮（下轮对话会再触发），**绝不 panic**；
//! - 锁全部用 `unwrap_or_else(|e| e.into_inner())`，锁中毒也恢复而不是崩。

use anyhow::Result;
use zhuo_llm::{Msg, StreamConfig};

use crate::state::ServerState;

const EXTRACT_SYSTEM: &str = "你是对话记忆压缩器。你会收到一段角色扮演对话的记录，把它提炼成 1~2 句第三人称中文事实陈述，只保留持久事实（喜好、身份、关系、发生的事件），忽略寒暄与一次性问答。只输出陈述文本，不要续写对话。";

/// 前情提要专用提示词：只要一段剧情提要，不要两段、不要复述原话。
const RECAP_SYSTEM: &str = "你是剧情提要编辑。把给你的一段剧情记录改写成第三人称中文提要：只写谁、在哪、关系、已经发生了什么事、现在处于什么处境。用叙述语气，不要抄原话，不要出现「用户说」「角色说」「对话记录」这些字样，不要重复句子，300 字以内，只输出提要正文。";

/// 前情提要（长摘要）字符上限。
pub const RECAP_MAX_CHARS: usize = 420;

/// 模型爱加的段落标签，逐句剥掉。
const RECAP_TAGS: [&str; 8] = [
    "前情提要：",
    "前情提要:",
    "前情：",
    "前情:",
    "剧情提要：",
    "记忆：",
    "记忆:",
    "摘要：",
];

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

/// 组装提取 prompt。要点：
/// 1. 不用 `[user]/[assistant]` 这类形似 chat 模板的前缀——0.5B 小模型会把它当对话续写；
/// 2. 指令放在 transcript **之后**——小模型对结尾 token 的注意力更强。
fn extract_prompt(transcript: &str) -> Vec<Msg> {
    let lines = quote_lines(transcript);
    let user =
        format!("对话记录：\n{lines}\n\n请把以上对话提炼成 1~2 句第三人称事实陈述，直接输出：");
    vec![Msg::system(EXTRACT_SYSTEM), Msg::user(user)]
}

/// 组装前情提要 prompt：把已有提要和新对话合写成一段。
fn recap_prompt(transcript: &str, prior: &str) -> Vec<Msg> {
    let lines = quote_lines(transcript);
    let prior = if prior.trim().is_empty() {
        "（还没有）".to_string()
    } else {
        prior.trim().to_string()
    };
    let user = format!(
        "已有提要：\n{prior}\n\n最近对话：\n{lines}\n\n请写一段合并后的剧情提要，300 字以内，只写一段，不要重复："
    );
    vec![Msg::system(RECAP_SYSTEM), Msg::user(user)]
}

/// 把 `[user] / [assistant]` 转成不带说话人标签的叙事行，避免模型照着复述对话。
fn quote_lines(transcript: &str) -> String {
    transcript
        .lines()
        .map(|l| {
            let body = l
                .strip_prefix("[user] ")
                .or_else(|| l.strip_prefix("[assistant] "))
                .unwrap_or(l);
            format!("· {}", body.trim())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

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

/// 调模型（小模型强制 CPU；主模型走当前配置的 GPU 层数）。
/// recap 用主模型：1.5B 的指令遵循太弱，改写提要会变成复述原对话。
async fn call_model(
    st: &ServerState,
    msgs: &[Msg],
    model: &str,
    max_tokens: u32,
    num_gpu: Option<i64>,
    temperature: f32,
    base_url_override: Option<&str>,
) -> Result<String> {
    let mut connection = crate::config::connection_settings(st);
    if let Some(url) = base_url_override {
        // 后台模型可以单独指向本机 Ollama：主模型走云端时，提取仍然留在本地。
        connection.base_url = url.trim().trim_end_matches('/').to_string();
        connection.provider = "ollama".into();
    }
    let native = crate::config::uses_native_ollama(&connection, st.ollama_native);
    let base_url = crate::config::api_base_url(&connection, native);
    anyhow::ensure!(!model.trim().is_empty(), "未配置模型");
    let cfg = StreamConfig {
        base_url: base_url.as_str(),
        api_key: connection.api_key.as_str(),
        model,
        include_usage: false,
        dump_path: None,
        response_format: None,
        temperature: Some(temperature),
        max_tokens: Some(max_tokens),
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu,
        ollama_native: native,
        keep_alive: None,
        stop: None,
    };
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(240),
        zhuo_llm::stream_chat_ex(&cfg, msgs, |_| true),
    )
    .await
    .map_err(|_| anyhow::anyhow!("summary model timed out"))??;
    Ok(outcome.content)
}

/// 调摘要小模型（记忆提取用：默认 CPU，不抢主模型显存；配置了独立地址与层数后可按设置上卡）。
async fn call_summary_model(st: &ServerState, msgs: &[Msg], max_tokens: u32) -> Result<String> {
    let connection = crate::config::connection_settings(st);
    let model = connection.summary_model.clone();
    let url = connection.summary_base_url.trim();
    let endpoint = (!url.is_empty()).then_some(url);
    let num_gpu = Some(connection.summary_num_gpu.unwrap_or(0));
    call_model(st, msgs, &model, max_tokens, num_gpu, 0.0, endpoint).await
}

/// 调主模型做提要（质量优先，temperature 低但不为 0，避免死板复读）。
async fn call_main_model(st: &ServerState, msgs: &[Msg], max_tokens: u32) -> Result<String> {
    let connection = crate::config::connection_settings(st);
    let num_gpu = (connection.provider == "ollama")
        .then_some(connection.num_gpu)
        .flatten();
    call_model(st, msgs, &connection.model, max_tokens, num_gpu, 0.3, None).await
}

/// 模型在复述原对话而不是写提要 —— 这种输出不能进上下文。
fn looks_like_transcript(text: &str) -> bool {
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

/// 一键重建前情提要：把会话里最近 40 条消息（含已处理过的）压缩成一段。
/// 老会话没有前情提要时用它补一次。
pub async fn rebuild_recap(st: &ServerState, card: &str, chat_id: &str) -> Result<String> {
    let _ = card;
    let rows = st.hub.with_chat(chat_id, |c| c.history(40))?;
    anyhow::ensure!(!rows.is_empty(), "这段对话还没有消息");
    let transcript = rows
        .iter()
        .map(|m| format!("[{}] {}", m.role, m.content))
        .collect::<Vec<_>>()
        .join("\n");
    let prior = st
        .hub
        .with_chat(chat_id, |c| c.meta())
        .ok()
        .flatten()
        .map(|m| m.summary)
        .unwrap_or_default();
    let msgs = recap_prompt(&transcript, &prior);
    let raw = call_main_model(st, &msgs, 400).await?;
    let recap = clean_recap(&raw).unwrap_or_default();
    anyhow::ensure!(!recap.is_empty(), "模型没给出可用的前情提要，稍后再试");
    anyhow::ensure!(
        !looks_like_transcript(&recap),
        "模型在复述原文而不是写提要，稍后再试"
    );
    st.hub.with_chat(chat_id, |c| c.set_summary(&recap))?;
    // 提要同时写进 Markdown 的 摘要/，Obsidian 里也能直接看到「前面发生了什么」
    if let Err(e) = st.hub.sync_vault_recap(chat_id) {
        eprintln!("[vault] 提要落盘失败(已跳过): {e:#}");
    }
    // 记下这次压缩到第几条，自动刷新时据此判断要不要再跑
    let last_id = st.hub.with_chat(chat_id, |c| c.last_message_id())?;
    {
        let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
        let _ = mem.set_setting(&format!("recap_upto:{chat_id}"), &last_id.to_string());
    }
    Ok(recap)
}

/// 执行一次提取。返回 Ok(Some(summary)) 表示成功写入；
/// Ok(None) 表示本轮跳过（消息不足 / 模型输出不可解析）；Err 只在最底层 IO 故障时出现。
pub async fn run_extraction(st: &ServerState, card: &str, chat_id: &str) -> Result<Option<String>> {
    let connection = crate::config::connection_settings(st);
    if connection.summary_model.trim().is_empty() {
        return Ok(None);
    }

    // 1) 快照未处理对话（只读本条会话的 chat.db，短临界区，不跨 await 持锁）
    let (transcript, upto_id, snapshot) = {
        let hub = &st.hub;
        let count = hub.with_chat(chat_id, |c| c.count_unprocessed())?;
        if count < st.summary_rounds {
            return Ok(None); // 还不够一轮批量，等下次触发
        }
        let rows = hub.with_chat(chat_id, |c| c.unprocessed(60))?;
        let upto_id = rows.last().map(|(id, _)| *id).unwrap_or(0);
        let transcript = rows
            .iter()
            .map(|(_, m)| format!("[{}] {}", m.role, m.content))
            .collect::<Vec<_>>()
            .join("\n");
        (transcript, upto_id, rows)
    };
    if transcript.trim().is_empty() {
        return Ok(None);
    }

    // 2) 调提取模型（常驻 1B 通道；temperature=0 可复现；不强求 JSON——容错解析兜底）
    let msgs = extract_prompt(&transcript);
    let raw = call_summary_model(st, &msgs, 512).await?;

    // 3) 容错解析；失败直接跳过（不写记忆、不标记——下轮对话会再次触发）
    let Some(summary) = extract_summary(&raw) else {
        let head: String = raw.chars().take(80).collect();
        eprintln!("[summarize] {card}: 输出不可解析，本轮跳过: {head:?}");
        return Ok(None);
    };

    // 4) 写回全局记忆库 + 推进本会话游标 + 刷新会话摘要
    let inserted = {
        let hub = &st.hub;
        if hub.with_chat(chat_id, |c| c.unprocessed(snapshot.len()))? != snapshot {
            return Ok(None); // Deleted, cleared or regenerated while the model was running.
        }
        let inserted = {
            let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
            mem.commit_memory_batch_in(card, chat_id, &summary, upto_id)?
        };
        hub.mark_processed(chat_id, upto_id)?;
        inserted
    };
    if !inserted {
        eprintln!("[summarize] {card}: extraction batch already committed at message {upto_id}");
    }
    Ok(Some(summary))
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
