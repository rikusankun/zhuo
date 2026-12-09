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

/// 序号标题兜底标签的长度上限（字符）。
///
/// 兜底名是「正文首句」或 JSON 世界书自己的 title，都可能很长；
/// 标签是给人（和模型）认条目的，不是正文，20 字够认出来。
const FALLBACK_LABEL_CHARS: usize = 20;

/// 检索块抬头。
const BLOCK_HEADER: &str = "[检索到的设定与记忆]\n";

pub fn world_text(v: &Value) -> String {
    let mut parts = Vec::new();
    collect(v, &mut parts);
    // 预估总长度
    let total_len: usize =
        parts.iter().map(|s| s.len()).sum::<usize>() + parts.len().saturating_sub(1) * 2;
    let mut out = String::with_capacity(total_len);
    for (i, part) in parts.into_iter().enumerate() {
        if i > 0 {
            out.push_str("\n\n");
        }
        out.push_str(&part);
    }
    out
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
    render_block(hits).map(|(text, _, _)| text)
}

/// 渲染结果：块正文 + 用掉的条数 + 被预算丢掉的条数。
fn render_block(hits: &[PromptHit]) -> Option<(String, usize, usize)> {
    if hits.is_empty() {
        return None;
    }
    // 预估容量：header + 约 60 字符/条 * 条数
    let mut block = String::with_capacity(BLOCK_HEADER.len() + hits.len() * 64);
    block.push_str(BLOCK_HEADER);
    // 分数越大越相关（RRF 融合分）
    let mut ordered: Vec<&PromptHit> = hits.iter().collect();
    ordered.sort_by(|a, b| b.score.total_cmp(&a.score));

    let mut dropped = 0usize;
    let mut used = 0usize;
    for hit in &ordered {
        let prefix = entry_prefix(hit);
        // 双链只服务于 Obsidian 关系图，进提示词时还原成纯文字
        let body = zhuo_memory::strip_wikilinks(&hit.content);
        let body = truncate_at_sentence(&body, MAX_ENTRY_CHARS);
        let body = body.replace('\n', " ");
        let line = format!("{prefix}{body}\n");
        if !fits(&block, &line) {
            // 这条放不下：后面更短的也许放得下，所以跳过而不是直接收工
            dropped += 1;
            continue;
        }
        block.push_str(&line);
        used += 1;
    }
    if block.chars().count() > BLOCK_HEADER.chars().count() {
        Some((block, used, dropped))
    } else {
        None
    }
}

/// 命中条目在注入块里的行首：`- [设定] 储物袋：`。
///
/// 回放脚本要按**同一份**规则判断「这条到底进没进块」，所以标签格式只有这一处。
/// （回放里自己抄一份格式的写法，标题规则一改就跟着对不上了。）
pub(crate) fn entry_prefix(hit: &PromptHit) -> String {
    // 使用 with_capacity 避免多次扩容
    let mut out = String::with_capacity(3 + hit.kind.len() + hit.title.len().min(40) + 4);
    out.push_str("- ");
    out.push_str(&hit_label(hit));
    out.push('：');
    out
}

/// 命中条目的标签：`[设定] 储物袋` 这种。
///
/// **只管展示，不动库里的 title。** 导入 JSON 世界书时把数组下标写进了 `title`
/// （" 0"、" 22"），这种标题进了提示词就是「设定/6」这种没法用的标签：
/// 模型分不清说的是哪条设定。所以序号/空白标题在这里退化成
/// 「设定 · 正文首句」或「设定 · 无题」，正常标题一个字不动。
fn hit_label(hit: &PromptHit) -> String {
    if !is_ordinal_title(&hit.title) {
        let title: String = hit.title.chars().take(40).collect();
        let mut out = String::with_capacity(2 + hit.kind.len() + 1 + title.len());
        out.push('[');
        out.push_str(hit.kind);
        out.push_str("] ");
        out.push_str(&title);
        return out;
    }
    match fallback_name(&hit.content) {
        Some(name) => {
            let mut out = String::with_capacity(2 + hit.kind.len() + 3 + name.len());
            out.push('[');
            out.push_str(hit.kind);
            out.push_str(" · ");
            out.push_str(&name);
            out.push(']');
            out
        }
        None => format!("[{} · 无题]", hit.kind),
    }
}

/// 标题是不是「纯序号」（只有数字，或只有空白）。
fn is_ordinal_title(title: &str) -> bool {
    let t = title.trim();
    t.is_empty() || t.chars().all(|c| c.is_ascii_digit())
}

/// 序号标题的兜底名：正文自己的标题，否则正文首句。
///
/// 取名顺序（先准后粗）：
/// 1. JSON 世界书的 `title` 字段（导入时真正的名字就在这儿）；
/// 2. Markdown 标题行（`# 万界大陆总结指令`）；
/// 3. 正文第一行（独立成行的短标题行）；
/// 4. 正文首句。
///
/// 全都取不到就返回 None —— 渲染成「设定 · 无题」。
fn fallback_name(content: &str) -> Option<String> {
    let text = zhuo_memory::strip_wikilinks(content);
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    // JSON 世界书：真正的名字就在 title 字段里，首句是 JSON 语法没意义
    if text.starts_with('{') || text.starts_with('[') {
        let name = json_title(text).or_else(|| lenient_json_title(text))?;
        return Some(cap_label(name));
    }
    if let Some(name) = markdown_heading(text) {
        return Some(cap_label(name));
    }
    if let Some(name) = first_line_label(text) {
        return Some(cap_label(name));
    }
    let sentence = first_sentence(text);
    if sentence.is_empty() {
        None
    } else {
        Some(cap_label(sentence))
    }
}

/// JSON 世界书正文里的 `title` 字段（导入时真正的名字就在这儿）。
fn json_title(text: &str) -> Option<String> {
    let value: Value = serde_json::from_str(text).ok()?;
    let map = match value {
        Value::Object(map) => map,
        Value::Array(items) => match items.first() {
            Some(Value::Object(map)) => map.clone(),
            _ => return None,
        },
        _ => return None,
    };
    let title = map.get("title")?.as_str()?.trim();
    if title.is_empty() {
        None
    } else {
        Some(title.to_string())
    }
}

/// 抠 JSON 文本里的 `"title": "…"` —— 不做完整解析。
///
/// 导入的 JSON 里有真实换行（JSON 字符串里不允许裸换行），`serde_json`
/// 直接解析会失败。这时只要标题字段本身是合法的，就还能取到名字。
fn lenient_json_title(text: &str) -> Option<String> {
    let mut from = 0usize;
    while let Some(pos) = text[from..].find("\"title\"") {
        let key_end = from + pos + "\"title\"".len();
        let after = text[key_end..].trim_start();
        let after = match after.strip_prefix(':') {
            Some(v) => v.trim_start(),
            None => {
                from = key_end;
                continue;
            }
        };
        let raw = quoted_string(after)?;
        let name = serde_json::from_str::<String>(&raw)
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| raw.trim_matches('"').trim().to_string());
        if !name.is_empty() {
            return Some(name);
        }
        from = key_end;
    }
    None
}

/// 从字符串开头取一个完整的 JSON 字符串字面量（含首尾引号）。
fn quoted_string(text: &str) -> Option<String> {
    let mut chars = text.chars();
    if chars.next()? != '"' {
        return None;
    }
    let mut out = String::from("\"");
    let mut escaped = false;
    for ch in chars {
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' => {
                out.push(ch);
                escaped = true;
            }
            '"' => {
                out.push(ch);
                return Some(out);
            }
            '\n' => return None,
            _ => out.push(ch),
        }
    }
    None
}

/// 正文第一行的 Markdown 标题（`# 万界大陆总结指令`）。
fn markdown_heading(text: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let heading = line.strip_prefix('#')?;
        let heading = heading.trim_start_matches('#').trim();
        if heading.is_empty() {
            return None;
        }
        return Some(heading.to_string());
    }
    None
}

/// 正文第一行：独立成行的短标题行。
///
/// 只在「像标题」时才用：短、没有句末标点、含实义字符。
/// 这样 `万界大陆势力体系\n\n## 势力基本分类…` 能拿到名字，
/// 而 JSON 片段的第一行 `{` 不会。
fn first_line_label(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    if line.chars().count() > FALLBACK_LABEL_CHARS {
        return None;
    }
    if line.contains(['。', '！', '？', '；', '!', '?', ';', '\n']) {
        return None;
    }
    if !line.chars().any(|c| c.is_alphanumeric()) {
        return None;
    }
    Some(line.to_string())
}

/// 正文首句：按句末标点断，断不出就截前若干字。
fn first_sentence(text: &str) -> String {
    let flat: Vec<&str> = text.split_whitespace().collect();
    let flat = flat.join(" ");
    let mut end = flat.len();
    for (i, ch) in flat.char_indices() {
        if matches!(ch, '。' | '！' | '？' | '；' | '!' | '?' | ';') {
            end = i;
            break;
        }
    }
    flat[..end].trim().to_string()
}

/// 兜底名截到上限（超了加省略号）。
fn cap_label(name: String) -> String {
    let count = name.chars().count();
    if count <= FALLBACK_LABEL_CHARS {
        return name;
    }
    let mut out: String = name.chars().take(FALLBACK_LABEL_CHARS).collect();
    out.push('…');
    out
}

/// 注入块，外加这次**被预算挤掉了几条**。
///
/// 光看块长不知道是「本来就这么短」还是「预算把剩下的挤掉了」：
/// token 估算偏高一点就可能少塞一条，用户看到的差别是「模型少知道一件事」。
/// 自检和实测（`injection_measure`）都要这个数。
#[cfg(test)]
#[derive(Debug, Clone)]
pub struct RetrievalBlock {
    /// 块正文
    pub text: String,
    /// 参与装配的命中条数
    pub hits: usize,
    /// 因超预算被丢掉的条数
    pub dropped: usize,
}

#[cfg(test)]
pub fn retrieval_block_with_stats(hits: &[PromptHit]) -> Option<RetrievalBlock> {
    render_block(hits).map(|(text, hits, dropped)| RetrievalBlock {
        text,
        hits,
        dropped,
    })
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
    let mut lines = Vec::new();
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
    // 预估容量
    let total_len: usize =
        lines.iter().map(|s| s.len()).sum::<usize>() + lines.len() + "[当前状态]\n".len();
    let mut out = String::with_capacity(total_len);
    out.push_str("[当前状态]\n");
    for (i, line) in lines.into_iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&line);
    }
    Some(out)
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
    fn budget_drops_the_least_relevant_entries_and_says_how_many() {
        // 六条各 120 字：装不下 6 条，得丢。丢的必须是最不相关的。
        let hits = (0..6)
            .map(|i| hit("设定", &format!("条目{i}"), &"长设定".repeat(100), i as f64))
            .collect::<Vec<_>>();
        let b = retrieval_block_with_stats(&hits).expect("应有注入块");
        assert!(b.dropped > 0, "装不下就得丢：{b:?}");
        assert_eq!(b.hits + b.dropped, 6, "用掉的和丢掉的加起来是命中总数");
        assert!(b.text.contains("条目5"), "最相关的那条必须留着：{}", b.text);
    }

    #[test]
    fn a_block_that_fits_drops_nothing() {
        let hits = vec![hit("记忆", "一条", "很短的正文", 1.0)];
        let b = retrieval_block_with_stats(&hits).expect("应有注入块");
        assert_eq!(b.dropped, 0, "装得下就不该丢");
        assert_eq!(b.hits, 1);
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
    fn ordinal_titles_fall_back_to_the_first_sentence() {
        // 导入世界书时把数组下标写进了 title（" 6"），这种标签进了 prompt
        // 模型分不清说的是哪条设定。
        let hits = vec![hit(
            "设定",
            " 6",
            "储物袋里放着苏菲的私人物品，别乱翻。",
            1.0,
        )];
        let block = retrieval_block(&hits).expect("应有注入块");
        assert!(
            block.contains("[设定 · 储物袋里放着苏菲的私人物品，别乱翻]"),
            "序号标题要退化成正文首句：{block}"
        );
        assert!(
            !block.contains("[设定] 6"),
            "序号标题不能原样进 prompt：{block}"
        );
    }

    #[test]
    fn json_world_book_entries_fall_back_to_their_own_title_field() {
        let hits = vec![hit(
            "设定",
            " 1",
            "{\"title\": \"万界大陆交易体系\", \"entries\": [{\"key\": [\"坊市\"]}]}",
            1.0,
        )];
        let block = retrieval_block(&hits).expect("应有注入块");
        assert!(
            block.contains("[设定 · 万界大陆交易体系]"),
            "JSON 世界书真正的名字在 title 字段里：{block}"
        );
    }

    #[test]
    fn json_world_book_with_raw_newlines_still_yields_its_title() {
        // 导入的 JSON 里字符串含真实换行（JSON 语法不允许裸换行），
        // 严格解析会失败 —— 这时不能把 `{ "title": "…` 这种片段当标签。
        let hits = vec![hit(
            "设定",
            " 20",
            "{\n  \"title\": \"万界大陆女性服饰体系\",\n  \"entries\": [\n    {\n      \"content\": \"正文\n换行\"\n    }\n  ]\n}",
            1.0,
        )];
        let block = retrieval_block(&hits).expect("应有注入块");
        assert!(
            block.contains("[设定 · 万界大陆女性服饰体系]"),
            "带裸换行的 JSON 也要抠出 title：{block}"
        );
        assert!(
            !block.contains("{ \"title\""),
            "JSON 片段不能进 prompt 当标签：{block}"
        );
    }

    #[test]
    fn markdown_headings_are_used_as_fallback_names() {
        let hits = vec![hit(
            "设定",
            " 0",
            "# 万界大陆核心物品体系\n\n## 丹药系统\n- 品级：九品至一品",
            1.0,
        )];
        let block = retrieval_block(&hits).expect("应有注入块");
        assert!(
            block.contains("[设定 · 万界大陆核心物品体系]"),
            "Markdown 标题就是这条设定的名字：{block}"
        );
    }

    #[test]
    fn a_short_leading_line_is_used_as_the_name() {
        // 正文首行独立成行、且很短 —— 那是这条设定的标题行。
        let hits = vec![hit(
            "设定",
            " 31",
            " 万界大陆势力体系\n\n## 势力基本分类\n### 修真势力",
            1.0,
        )];
        let block = retrieval_block(&hits).expect("应有注入块");
        assert!(
            block.contains("[设定 · 万界大陆势力体系]"),
            "短标题行应作兜底名：{block}"
        );
    }

    #[test]
    fn normal_titles_are_left_untouched() {
        let hits = vec![hit("设定", "储物袋", "正文在这里。", 1.0)];
        let block = retrieval_block(&hits).expect("应有注入块");
        assert!(
            block.contains("[设定] 储物袋："),
            "正常标题保持原样：{block}"
        );
    }

    #[test]
    fn an_empty_body_falls_back_to_untitled() {
        let hits = vec![hit("设定", " 22", "   ", 1.0)];
        let block = retrieval_block(&hits).expect("应有注入块");
        assert!(
            block.contains("[设定 · 无题]"),
            "正文空了只能写无题：{block}"
        );
    }

    #[test]
    fn a_long_fallback_label_is_capped() {
        let body = "很长的一句设定".repeat(10);
        let name = fallback_name(&body).expect("应有兜底名");
        assert!(
            name.chars().count() <= FALLBACK_LABEL_CHARS + 1,
            "兜底名不能太长：{name}"
        );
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
