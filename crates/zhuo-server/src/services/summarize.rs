//! 后台记忆提取：N 轮未处理对话 → 1B 小模型总结 → 写回记忆库 + 标记已处理。
//!
//! 按「模型会碎」设计（蓝图 Phase 3）：
//! - 不强求 JSON 结构化——解析层尽力而为，拿到大概的总结文本就存；
//! - 任何一步失败都只跳过本轮（下轮对话会再触发），**绝不 panic**；
//! - 锁全部用 `unwrap_or_else(|e| e.into_inner())`，锁中毒也恢复而不是崩。

use anyhow::Result;
use zhuo_llm::{Msg, StreamConfig};

use crate::state::ServerState;

/// 记忆搬运 SOP（见 `docs/memory-sop.md`）：输出结构化卡片，规则写死，模型只负责生成。
/// 契约一旦变更必须升版本号并重跑验收指标，不允许为迁就某个模型改字段定义。
const EXTRACT_SYSTEM: &str = "你是这本书的记忆管理员。输入是一段角色扮演对话，输出一张记忆卡片，JSON，不要任何解释文字。\n\n输出格式：\n{\"facts\":[{\"s\":\"主体\",\"r\":\"关系词\",\"o\":\"客体\",\"t\":\"类型\",\"c\":\"高|中\",\"cat\":\"类目\"}],\"recap\":\"一句话\"}\n\n规则：\n1. t 只能是：身份、关系、喜好、事件、设定、立场。\n2. cat 是归档类目，只能填：角色、地点、道具、事件、设定。s 是人就填角色，s 是地方就填地点，s 是物品就填道具，发生了一件事就填事件，讲规则体系就填设定。\n3. 只记录会长期成立的事实。一次性的动作、衣服、姿势、当下的情绪，都不算事实，不要写。\n4. 每条事实不超过 30 字，用第三人称陈述，不要比喻、不要形容气氛。\n5. 一次最多 8 条，只挑最重要的。\n6. s 和 o 用原文里的名字；原文没给名字就用「主角」「对方」。\n7. 没有可记的事就输出 {\"facts\":[],\"recap\":\"\"}。\n8. recap 只写本段的剧情推进，40 字以内。\n9. 涉及身体描写的段落，只记关系与立场的变化，不记身体细节。\n10. 约定、承诺、下次要做什么、时间安排（例如「下月初一来测灵根」）都不算事实，别记。";

/// 卡片解析失败时的退路：旧版纯文本提示词，重试一次。
const EXTRACT_SYSTEM_LEGACY: &str = "你是对话记忆压缩器。你会收到一段角色扮演对话的记录，把它提炼成 1~2 句第三人称中文事实陈述，只保留持久事实（喜好、身份、关系、发生的事件），忽略寒暄与一次性问答。只输出陈述文本，不要续写对话。";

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

/// 一条通过校验的事实（SOP 第 3 节字段字典）。
#[derive(Debug, Clone, PartialEq)]
pub struct Fact {
    pub s: String,
    pub r: String,
    pub o: String,
    pub t: String,
    pub c: String,
    /// 归档类目：角色 / 地点 / 道具 / 事件 / 设定
    pub cat: String,
}

/// 一张记忆卡片：若干事实 + 本段剧情推进。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Card {
    pub facts: Vec<Fact>,
    pub recap: String,
}

/// 归档类目（五类，与 vault::CATEGORIES 一致）。
/// 模型没写或写了别的，就按类型兜底：身份/关系/喜好/立场 → 角色，事件 → 事件，其余 → 设定。
fn normalize_cat(raw: &str, t: &str) -> &'static str {
    match raw.trim() {
        "角色" | "人物" | "人" => "角色",
        "地点" | "地方" | "场所" | "位置" => "地点",
        "道具" | "物品" | "装备" | "法宝" => "道具",
        "事件" | "剧情" | "经历" => "事件",
        "设定" | "规则" | "世界观" | "体系" => "设定",
        _ => match t {
            "身份" | "关系" | "喜好" | "立场" => "角色",
            "事件" => "事件",
            _ => "设定",
        },
    }
}

/// 类型枚举（SOP 3.4），不在表内的丢弃。
/// 类型枚举（SOP 3.4）。模型常写「事」「事例」这类简写，先归一再判。
fn normalize_type(raw: &str) -> Option<&'static str> {
    let t = raw.trim();
    let hit = match t {
        "身份" | "身份信息" | "资料" | "个人信息" => "身份",
        "关系" | "关系变化" | "情感" | "羁绊" => "关系",
        "喜好" | "偏好" | "兴趣" | "习惯" => "喜好",
        "事件" | "事" | "事例" | "剧情" | "发生的事" | "经历" => "事件",
        "设定" | "规则" | "世界观" | "体系" => "设定",
        "立场" | "态度" | "主张" | "观念" => "立场",
        _ => return None,
    };
    Some(hit)
}
/// 置信枚举（SOP 3.5）：高直接入库，中带〔待确认〕标记。
const FACT_CONF: [&str; 2] = ["高", "中"];
const MAX_SUBJECT: usize = 12;
const MAX_OBJECT: usize = 20;
const MAX_RECAP_CHARS: usize = 40;
/// 原文没给名字时的占位，跳过名字校验。
const PLACEHOLDERS: [&str; 2] = ["主角", "对方"];

fn clamp_chars(s: &str, n: usize) -> String {
    s.trim()
        .chars()
        .take(n)
        .collect::<String>()
        .trim()
        .to_string()
}

/// 名字校验（SOP 5.3）：主体与客体必须在该窗口原文里出现过，否则判为编造。
fn name_seen(name: &str, transcript: &str) -> bool {
    PLACEHOLDERS.contains(&name) || transcript.contains(name)
}

/// 解析并校验记忆卡片。全部事实被丢弃但 recap 仍可用时返回空事实卡片；
/// 完全解析不出来返回 None（调用方走回退）。
pub fn parse_card(raw: &str, transcript: &str) -> Option<Card> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    // qwen3 等思维链模型：只取 </think> 之后的正文
    let t = if let Some(pos) = t.rfind("</think>") {
        t[pos + "</think>".len()..].trim()
    } else if t.starts_with("<think>") {
        return None;
    } else {
        t
    };
    let (Some(start), Some(end)) = (t.find('{'), t.rfind('}')) else {
        return None;
    };
    if start >= end {
        return None;
    }
    let body = &t[start..=end];
    // 被截断的 JSON 很常见（模型撞到 max_tokens）：逐个回退到上一个完整的对象再补括号
    let v: serde_json::Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(_) => {
            let mut parsed = None;
            // 截断位置恰好落在某个完整对象之后：直接补上数组与对象闭合
            if body.ends_with('}') {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&format!("{body}]}}")) {
                    parsed = Some(v);
                }
            }
            // 否则按「最后一个完整对象 + 逗号」切，截断在字符串中间时也能救回前面的条目
            if parsed.is_none() {
                if let Some(pos) = body.rfind("},") {
                    if let Ok(v) =
                        serde_json::from_str::<serde_json::Value>(&format!("{}]}}", &body[..=pos]))
                    {
                        parsed = Some(v);
                    }
                }
            }
            for (idx, ch) in body.char_indices().rev() {
                if parsed.is_some() {
                    break;
                }
                if ch != '}' {
                    continue;
                }
                let head = &body[..=idx];
                for tail in ["]}", "}]}", "]"] {
                    if let Ok(v) =
                        serde_json::from_str::<serde_json::Value>(&format!("{head}{tail}"))
                    {
                        parsed = Some(v);
                        break;
                    }
                }
                if parsed.is_some() {
                    break;
                }
            }
            parsed?
        }
    };

    let mut facts: Vec<Fact> = Vec::new();
    if let Some(arr) = v.get("facts").and_then(|x| x.as_array()) {
        for item in arr.iter().take(8) {
            let s = item.get("s").and_then(|x| x.as_str()).unwrap_or("").trim();
            let r = item.get("r").and_then(|x| x.as_str()).unwrap_or("").trim();
            let o = item.get("o").and_then(|x| x.as_str()).unwrap_or("").trim();
            let ty = item.get("t").and_then(|x| x.as_str()).unwrap_or("").trim();
            let c = item.get("c").and_then(|x| x.as_str()).unwrap_or("").trim();
            // 枚举校验：类型先归一（「事」「事例」→ 事件），置信必须在枚举内
            let Some(ty) = normalize_type(ty) else {
                continue;
            };
            if !FACT_CONF.contains(&c) {
                continue;
            }
            if s.is_empty() || o.is_empty() {
                continue;
            }
            // 归属校验（SOP 5.3）：
            // 主体与客体都没在原文出现 → 整条是编的，丢；
            // 只缺一个 → 保留但降为待确认（宁可留证据，不一次判死）。
            let s_seen = name_seen(s, transcript);
            let o_seen = name_seen(o, transcript);
            if !s_seen && !o_seen {
                continue;
            }
            let conf = if c == "高" && (!s_seen || !o_seen) {
                "中"
            } else {
                c
            };
            let fact = Fact {
                s: clamp_chars(s, MAX_SUBJECT),
                r: clamp_chars(r, 8),
                o: clamp_chars(o, MAX_OBJECT),
                t: ty.to_string(),
                c: conf.to_string(),
                cat: normalize_cat(item.get("cat").and_then(|x| x.as_str()).unwrap_or(""), ty)
                    .to_string(),
            };
            // 批内去重：同主体同客体同类型只留一条（保留置信更高的）
            match facts
                .iter_mut()
                .find(|f| f.s == fact.s && f.o == fact.o && f.t == fact.t)
            {
                Some(old) => {
                    if old.c == "中" && fact.c == "高" {
                        *old = fact;
                    }
                }
                None => facts.push(fact),
            }
        }
    }
    let recap = clamp_chars(
        v.get("recap").and_then(|x| x.as_str()).unwrap_or(""),
        MAX_RECAP_CHARS,
    );
    if facts.is_empty() && recap.is_empty() && v.get("facts").is_none() {
        return None;
    }
    Some(Card { facts, recap })
}

/// 把卡片渲染成可入库、可注入上下文的文本（SOP 2 的落库形态）。
pub fn render_card(card: &Card) -> String {
    let mut lines: Vec<String> = Vec::new();
    for f in &card.facts {
        let mark = if f.c == "中" { "〔待确认〕" } else { "" };
        if f.r.is_empty() {
            lines.push(format!("{}：{}（{}）{}", f.s, f.o, f.t, mark));
        } else {
            lines.push(format!("{} {} {}（{}）{}", f.s, f.r, f.o, f.t, mark));
        }
    }
    if !card.recap.is_empty() {
        lines.push(format!("提要：{}", card.recap));
    }
    lines.join("\n")
}

/// 组装提取 prompt。要点：
/// 1. 不用 `[user]/[assistant]` 这类形似 chat 模板的前缀——小模型会把它当对话续写；
/// 2. 指令放在 transcript **之后**——小模型对结尾 token 的注意力更强；
/// 3. 带上库内已有实体名，减少模型自己起名字（SOP 1.3）。
fn extract_prompt(transcript: &str, entities: &[String]) -> Vec<Msg> {
    let lines = quote_lines(transcript);
    let known = if entities.is_empty() {
        String::new()
    } else {
        let list: String = entities
            .iter()
            .take(60)
            .cloned()
            .collect::<Vec<_>>()
            .join("、");
        format!("书中已有实体：{list}\n\n")
    };
    let user = format!("{known}对话记录：\n{lines}\n\n输出记忆卡片（JSON）：");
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
    // 聊天和搬运共用同一个模型时，玩家优先：等场上没有聊天、且用户安静够 6 秒再发。
    // 最多等 120 秒，避免用户一直说话把搬运饿死（超时就直接跟上排队）。
    let wait_started = std::time::Instant::now();
    loop {
        let busy = st.inflight_chat() > 0;
        let quiet = st
            .chat_quiet_for()
            .map(|d| d >= std::time::Duration::from_secs(6))
            .unwrap_or(true);
        if (!busy && quiet) || wait_started.elapsed() >= std::time::Duration::from_secs(120) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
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

/// 提要优先用后台模型（本机 30B，不依赖云端代理）；没配后台模型才回退主模型。
async fn call_recap_model(st: &ServerState, msgs: &[Msg], max_tokens: u32) -> Result<String> {
    if crate::config::connection_settings(st)
        .summary_model
        .trim()
        .is_empty()
    {
        return call_main_model(st, msgs, max_tokens).await;
    }
    call_summary_model(st, msgs, max_tokens).await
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
    let raw = call_recap_model(st, &msgs, 400).await?;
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

    // 2) 调提取模型：先按 SOP 要 JSON 卡片（temperature=0 可复现）
    let msgs = extract_prompt(&transcript, &[]);
    let raw = call_summary_model(st, &msgs, 512).await?;

    // 3) 解析 + 校验；失败走旧版纯文本提示词重试一次（SOP 5.1 回退）
    let (summary, fallback, facts) = match parse_card(&raw, &transcript) {
        Some(card) => {
            let rendered = render_card(&card);
            if rendered.trim().is_empty() {
                // 空卡片是合法结果：没有值得记的事，只推进游标、不写记忆
                st.hub.mark_processed(chat_id, upto_id)?;
                return Ok(None);
            }
            (rendered, false, card.facts)
        }
        None => {
            let head: String = raw.chars().take(80).collect();
            eprintln!("[summarize] {card}: 卡片不可解析，回退纯文本: {head:?}");
            let legacy = format!(
                "对话记录：\n{}\n\n请把以上对话提炼成 1~2 句第三人称事实陈述，直接输出：",
                quote_lines(&transcript)
            );
            let msgs = vec![Msg::system(EXTRACT_SYSTEM_LEGACY), Msg::user(legacy)];
            let raw2 = call_summary_model(st, &msgs, 512).await?;
            match extract_summary(&raw2) {
                Some(s) => (s, true, Vec::new()),
                None => {
                    let head: String = raw2.chars().take(80).collect();
                    eprintln!("[summarize] {card}: 回退仍不可解析，本轮跳过: {head:?}");
                    return Ok(None);
                }
            }
        }
    };
    if fallback {
        eprintln!("[summarize] {card}: 本次走纯文本回退");
    }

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

    // 5) 角色类事实顺手落进 `角色/<主体>.md`：文件即数据库，Obsidian 里能直接看到
    if inserted {
        write_entity_notes(st, chat_id, &facts);
    }
    Ok(Some(summary))
}

/// 把高置信的「身份 / 关系 / 设定」事实按主体归档到对应类目。
/// 只写文件，不改内存库；失败了不影响本次提取结果。
fn write_entity_notes(st: &ServerState, chat_id: &str, facts: &[Fact]) {
    if facts.is_empty() {
        return;
    }
    let Ok(Some(meta)) = st.hub.with_chat(chat_id, |c| c.meta()) else {
        return;
    };
    let book = meta.chat_title;
    if book.trim().is_empty() {
        return;
    }
    let vault = st.hub.vault();
    let known = vault.note_titles(&book);
    for fact in facts {
        if fact.c != "高" {
            continue; // 待确认的先不落盘，避免把猜测写成设定
        }
        let category = fact.cat.as_str();
        let subject = fact.s.trim();
        if subject.is_empty() {
            continue;
        }
        // 事件不按主体开文件，统一进一本「大事记」，按时间顺着读
        let note = if category == "事件" {
            "大事记"
        } else {
            subject
        };
        // 观察行走 basic-memory 那套 `- [类型] 事实 #标签`，Dataview 能直接查
        let line = format!(
            "[{}] {} {} {} #{}",
            fact.t,
            subject,
            fact.r.trim(),
            fact.o.trim(),
            category
        );
        if let Err(e) = vault.append_entity_fact(&book, category, note, line.trim_end_matches('。'))
        {
            eprintln!("[vault] 实体笔记落盘失败(已跳过): {e:#}");
            continue;
        }
        // 客体已经是书里真实存在的节点，就把这层关系写成带关系词的双链
        let target = fact.o.trim().trim_end_matches('。');
        if !target.is_empty() && target != subject && known.contains(target) {
            let rel = format!("{} [[{}]]", fact.r.trim().trim_end_matches('。'), target);
            if let Err(e) = vault.append_entity_fact(&book, category, note, &rel) {
                eprintln!("[vault] 关系行落盘失败(已跳过): {e:#}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: Option<String>) -> String {
        x.unwrap()
    }

    #[test]
    fn cat_falls_back_and_normalizes() {
        assert_eq!(normalize_cat("人物", "身份"), "角色");
        assert_eq!(normalize_cat("法宝", "设定"), "道具");
        assert_eq!(normalize_cat("", "关系"), "角色");
        assert_eq!(normalize_cat("", "事件"), "事件");
        assert_eq!(normalize_cat("乱写", "设定"), "设定");

        // 模型给了 cat 就用它；没给就按类型兜底
        let raw = r#"{"facts":[
            {"s":"冬堡","r":"是","o":"苏菲求学的城市","t":"设定","c":"高","cat":"地点"},
            {"s":"苏菲","r":"持有","o":"青玉戒指","t":"设定","c":"高","cat":"道具"},
            {"s":"苏菲","r":"是","o":"冬堡学院的学生","t":"身份","c":"高"}
        ],"recap":""}"#;
        let card = parse_card(raw, "苏菲在冬堡求学，手里戴着青玉戒指。").unwrap();
        let cats: Vec<&str> = card.facts.iter().map(|f| f.cat.as_str()).collect();
        assert_eq!(cats, vec!["地点", "道具", "角色"]);
    }

    #[test]
    fn card_parses_and_renders() {
        let raw = r#"{"facts":[{"s":"苏菲","r":"是","o":"冬堡学院的学生","t":"身份","c":"高"},{"s":"苏菲","r":"拒绝","o":"屈服","t":"立场","c":"中"}],"recap":"苏菲表明立场。"}"#;
        let card = parse_card(raw, "苏菲是冬堡学院的学生，她拒绝屈服。").unwrap();
        assert_eq!(card.facts.len(), 2);
        let text = render_card(&card);
        assert!(text.contains("苏菲 是 冬堡学院的学生（身份）"));
        assert!(text.contains("〔待确认〕"), "中置信要带标记");
        assert!(text.contains("提要：苏菲表明立场。"));
    }

    #[test]
    fn card_downgrades_unseen_object() {
        // 客体是概括性表述、原文没有原字 → 不丢，降为待确认（SOP 5.3）
        let raw =
            r#"{"facts":[{"s":"主人","r":"是","o":"苏菲的养父","t":"身份","c":"高"}],"recap":""}"#;
        let card = parse_card(raw, "主人资助苏菲成长。").unwrap();
        assert_eq!(card.facts.len(), 1);
        assert_eq!(card.facts[0].c, "中");
        assert!(render_card(&card).contains("〔待确认〕"));
    }

    #[test]
    fn card_drops_fully_invented() {
        // 主体、客体都不在原文 → 整条是编的，丢（SOP 5.3）
        let raw =
            r#"{"facts":[{"s":"张三","r":"是","o":"李四的师兄","t":"身份","c":"高"}],"recap":""}"#;
        let card = parse_card(raw, "苏菲是学生。").unwrap();
        assert!(card.facts.is_empty());
    }

    #[test]
    fn card_keeps_half_matched_as_pending() {
        // 主体是编的、客体在原文 → 保留但降为待确认，不丢
        let raw = r#"{"facts":[{"s":"张三","r":"是","o":"学生","t":"身份","c":"高"}],"recap":""}"#;
        let card = parse_card(raw, "苏菲是学生。").unwrap();
        assert_eq!(card.facts.len(), 1);
        assert_eq!(card.facts[0].c, "中");
    }

    #[test]
    fn card_normalizes_type_aliases() {
        // 模型爱写「事」「事例」，归一成「事件」
        for alias in ["事", "事例", "剧情", "经历"] {
            let raw = format!(
                r#"{{"facts":[{{"s":"苏菲","r":"经历","o":"试炼","t":"{alias}","c":"高"}}],"recap":""}}"#
            );
            let card = parse_card(&raw, "苏菲经历了试炼。").unwrap();
            assert_eq!(card.facts.len(), 1, "别名 {alias} 应被归一");
            assert_eq!(card.facts[0].t, "事件");
        }
    }

    #[test]
    fn card_requires_enum_values() {
        let raw = r#"{"facts":[{"s":"苏菲","r":"是","o":"学生","t":"心情","c":"高"},{"s":"苏菲","r":"是","o":"学生","t":"身份","c":"可能"}],"recap":""}"#;
        let card = parse_card(raw, "苏菲是学生。").unwrap();
        assert!(card.facts.is_empty(), "类型与置信必须落在枚举内");
    }

    #[test]
    fn card_dedupes_within_batch() {
        let raw = r#"{"facts":[{"s":"苏菲","r":"是","o":"学生","t":"身份","c":"中"},{"s":"苏菲","r":"为","o":"学生","t":"身份","c":"高"}],"recap":""}"#;
        let card = parse_card(raw, "苏菲是学生。").unwrap();
        assert_eq!(card.facts.len(), 1);
        assert_eq!(card.facts[0].c, "高", "同一条保留置信更高的");
    }

    #[test]
    fn card_clamps_lengths() {
        let long_o = "学生".repeat(20);
        let raw = format!(
            r#"{{"facts":[{{"s":"苏菲","r":"是","o":"{long_o}","t":"身份","c":"高"}}],"recap":"{}"}}"#,
            "剧".repeat(80)
        );
        let card = parse_card(&raw, &format!("苏菲是{long_o}。")).unwrap();
        assert!(card.facts[0].o.chars().count() <= MAX_OBJECT);
        assert!(card.recap.chars().count() <= MAX_RECAP_CHARS);
    }

    #[test]
    fn card_empty_is_legal() {
        let card = parse_card(r#"{"facts":[],"recap":""}"#, "随便聊聊。").unwrap();
        assert!(card.facts.is_empty());
        assert_eq!(render_card(&card), "");
    }

    #[test]
    fn card_think_block_and_fence_tolerated() {
        let raw = "```json\n<think>先看身份</think>\n{\"facts\":[{\"s\":\"苏菲\",\"r\":\"是\",\"o\":\"学生\",\"t\":\"身份\",\"c\":\"高\"}],\"recap\":\"\"}\n```";
        let card = parse_card(raw, "苏菲是学生。").unwrap();
        assert_eq!(card.facts.len(), 1);
    }

    #[test]
    fn card_repairs_truncated_json() {
        // 撞到 max_tokens 被截断：保留已完整的对象，补上括号
        let raw = r#"{"facts":[{"s":"苏菲","r":"是","o":"学生","t":"身份","c":"高"},{"s":"苏菲","r":"喜欢","o":"甜食","t":"喜好","c":"高"},{"s":"苏菲","r":"害"#;
        let card = parse_card(raw, "苏菲是学生，她喜欢甜食。").unwrap();
        assert_eq!(card.facts.len(), 2);
    }

    #[test]
    fn card_caps_at_eight_facts() {
        let one = |i: usize| format!(r#"{{"s":"苏菲","r":"记","o":"事{i}","t":"事件","c":"高"}}"#);
        let facts: Vec<String> = (0..12).map(one).collect();
        let raw = format!(r#"{{"facts":[{}],"recap":""}}"#, facts.join(","));
        let trans: String = (0..12).map(|i| format!("苏菲记了事{i}。")).collect();
        let card = parse_card(&raw, &trans).unwrap();
        assert_eq!(card.facts.len(), 8);
    }

    #[test]
    fn card_garbage_falls_through() {
        assert!(parse_card("", "x").is_none());
        assert!(parse_card("我记下了。", "x").is_none());
        assert!(parse_card("{ broken }", "x").is_none());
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
