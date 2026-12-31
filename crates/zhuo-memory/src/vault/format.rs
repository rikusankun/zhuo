//! 纯文本/文件小工具：frontmatter 读写、文件名安全化、正文块解析、快照与搬运。
//! 只依赖标准库与 serde，不持有状态——状态都在 Vault 里。

use super::*;

// ---------- 序列化 ----------

/// 正文文件的 frontmatter。字段固定下来后，Obsidian 的 Dataview 就能直接
/// 按 book / volume / start / end / messages / characters 查询和排序。
///
/// `book` 写的是**目录键**（`标题_会话id`），`chat` 保留会话 id：
/// 同名会话各自成书，靠目录键区分；靠 `chat` 认出这条正文属于哪条会话。
///
/// `card` 写角色显示名（给人看），`card_id` 写角色 id（给程序看）：
/// 数据库丢了以后要能从 Markdown 重建索引，只有显示名认不出是哪张卡。
///
/// frontmatter 的字段是外部契约（Obsidian Dataview 按这些键查询），拆成结构体
/// 只会让「少写一个字段」变成编译期看不出来的运行时缺失，所以参数就保持平铺。
#[expect(
    clippy::too_many_arguments,
    reason = "frontmatter 字段是 Obsidian Dataview 的对外契约，拆结构体会让缺字段变成运行时问题"
)]
pub(crate) fn header(
    card: &str,
    card_id: &str,
    chat_id: &str,
    title: &str,
    volume: usize,
    start: &str,
    end: &str,
    messages: usize,
) -> String {
    let book = Vault::book_key(title, chat_id);
    let characters = if card.trim().is_empty() {
        "[]".to_string()
    } else {
        format!("[\"{}\"]", escape(card))
    };
    format!(
        "---\ntype: chat\nbook: \"{}\"\nchat: \"{}\"\ntitle: \"{}\"\ncard: \"{}\"\ncard_id: \"{}\"\nvolume: {}\nstart: \"{}\"\nend: \"{}\"\nmessages: {}\ncharacters: {}\n---\n\n# {}\n",
        escape(&book),
        escape(chat_id),
        escape(title),
        escape(card),
        escape(card_id),
        volume,
        iso_time(start),
        iso_time(end),
        messages,
        characters,
        title
    )
}

/// 时间写成 ISO（`2026-12-03T21:14:00`），Dataview 才认成日期类型。
pub(crate) fn iso_time(t: &str) -> String {
    let t = t.trim();
    if t.len() > 10 && t.as_bytes()[10] == b' ' {
        let mut out = String::with_capacity(t.len());
        out.push_str(&t[..10]);
        out.push('T');
        out.push_str(&t[11..]);
        out
    } else {
        t.to_string()
    }
}

/// 当前时间（UTC），格式 `2026-12-03T21:14:00`。
///
/// 不引 chrono：这个 crate 只在写标记文件时用一次时间戳，
/// 自己换算比拉一个依赖划算。
pub(crate) fn now_iso() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// 天数 → 历法日期（UTC，Howard Hinnant 的 civil_from_days 算法）。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// 切出 frontmatter（含首尾 `---`）与正文；没有 frontmatter 时前半为空。
pub(crate) fn split_front(text: &str) -> (&str, &str) {
    let Some(rest) = text.strip_prefix("---") else {
        return ("", text);
    };
    let Some(idx) = rest.find("\n---") else {
        return ("", text);
    };
    let Some(nl) = rest[idx + 4..].find('\n') else {
        return (text, "");
    };
    let end = 3 + idx + 4 + nl + 1;
    (&text[..end], &text[end..])
}

/// 读 frontmatter 里的单个标量字段（去掉包裹的引号）。
pub(crate) fn front_field<'a>(front: &'a str, key: &str) -> Option<&'a str> {
    for line in front.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        if k.trim() == key {
            return Some(v.trim().trim_matches('"'));
        }
    }
    None
}

/// 把 frontmatter 里的某个字段换成新值，其余内容原样保留。
///
/// 用于目录改名后同步文件里的 `book` 字段：那一行要跟着换成新的目录键，
/// 其他行（用户手写的字段、顺序、缩进）一个字都不动。
pub(crate) fn replace_front_field(front: &str, key: &str, value: &str) -> String {
    let mut out = String::with_capacity(front.len() + value.len());
    let mut replaced = false;
    for line in front.lines() {
        let trimmed = line.trim_start();
        let is_field =
            trimmed.starts_with(key) && trimmed[key.len()..].trim_start().starts_with(':');
        if is_field {
            if replaced {
                continue; // 重复字段只留第一个
            }
            out.push_str(&format!("{key}: \"{}\"", escape(value)));
            replaced = true;
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/// 给一篇旧实体笔记补上 OKM 要的字段，返回 None 表示本来就合规、不用动。
///
/// 只做加法：缺 `date` / `ai-first` 就在 frontmatter 首行后补，
/// 缺 `## For future agent` 就在一级标题后插一段。已有内容一个字不改、
/// 顺序不重排 —— 这是要写进用户 Obsidian 库的操作，多改一行都是事故。
pub(crate) fn with_okm_fields(
    text: &str,
    book: &str,
    category: &str,
    name: &str,
) -> Option<String> {
    let (front, body) = split_front(text);
    if front.is_empty() {
        return None; // 不是我们的实体笔记（没有 frontmatter），不碰
    }
    let need_date = front_field(front, "date").is_none();
    let need_flag = front_field(front, "ai-first").is_none();
    let need_preamble = !body.contains("## For future agent");
    if !need_date && !need_flag && !need_preamble {
        return None;
    }
    // 没有一级标题就没地方放摘要，宁可不改也不往奇怪的位置插
    if need_preamble && !body.lines().any(|l| l.trim_start().starts_with("# ")) {
        return None;
    }

    let mut out = String::with_capacity(text.len() + 200);
    let mut inserted = false;
    for line in front.lines() {
        out.push_str(line);
        out.push('\n');
        if !inserted && line.trim() == "---" && (need_date || need_flag) {
            if need_date {
                out.push_str(&format!("date: {}\n", &now_iso()[..10]));
            }
            if need_flag {
                out.push_str("ai-first: true\n");
            }
            inserted = true;
        }
    }

    let mut done = false;
    for line in body.lines() {
        out.push_str(line);
        out.push('\n');
        if need_preamble && !done && line.trim_start().starts_with("# ") {
            out.push_str(&format!(
                "\n## For future agent\n本页是《{}》里的{}实体「{}」：记它的身份、关系与状态。状态类事实带 `@于日期`，读到较早日期请以后一条为准；带 `@源:…` 的以出处原文为准。\n",
                book, category, name
            ));
            done = true;
        }
    }
    Some(out)
}

/// 把正文里出现过的 wikilink 收进 frontmatter 的 `relations:` 类型化边。
///
/// 只写 `relates_to`（规范把它是"通用、对称，只有没有更精确类型时才用"）——
/// 我们不猜「师父」「敌对」这类中文谓语该映射成哪个规范类型，猜错等于替用户
/// 编关系。目标必须已经在正文里被明确提到过，没提到的一个都不加。
pub(crate) fn with_relations(text: &str, self_name: &str) -> Option<String> {
    let (front, body) = split_front(text);
    if front.is_empty() || body.is_empty() {
        return None;
    }
    let mut targets: Vec<&str> = Vec::new();
    let mut rest = body;
    while let Some(i) = rest.find("[[") {
        let after = &rest[i + 2..];
        let Some(j) = after.find("]]") else { break };
        let t = after[..j].trim();
        if !t.is_empty() && t != self_name && !targets.contains(&t) {
            targets.push(t);
        }
        rest = &after[j + 2..];
    }
    if targets.is_empty() {
        return None;
    }
    let mut block = String::from("relations:\n  relates_to: [");
    for (n, t) in targets.iter().enumerate() {
        if n > 0 {
            block.push_str(", ");
        }
        block.push_str(&format!("\"[[{t}]]\""));
    }
    block.push_str("]\n");
    if front.contains(&block) {
        return None;
    }

    let mut out = String::with_capacity(text.len() + block.len());
    let mut skipping = false;
    let mut placed = false;
    let mut closing_seen = 0usize;
    for line in front.lines() {
        if skipping {
            // `relations:` 块的续行是缩进行，遇到非缩进即结束
            if line.starts_with(' ') || line.starts_with('\t') {
                continue;
            }
            skipping = false;
        }
        if line.trim_start().starts_with("relations:") {
            out.push_str(&block);
            skipping = true;
            placed = true;
            continue;
        }
        if line.trim() == "---" {
            closing_seen += 1;
            if closing_seen == 2 {
                if !placed {
                    out.push_str(&block);
                }
                out.push_str(line);
                out.push('\n');
                break;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out.push_str(body);
    Some(out)
}

pub(crate) fn block(row: &MessageRow, card: &str) -> String {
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

pub(crate) fn escape(s: &str) -> String {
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

pub(crate) fn finish((id, role, time, body): (i64, String, String, String)) -> MessageRow {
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

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("md.tmp");
    // 先落盘再改名：sync_all 把内容真正写进盘。
    // 断电/崩溃时最坏是「新内容完整躺在 tmp」，而不是 rename 已完成、
    // 数据还在系统缓存里，重启后打开一份半截账本。
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)
            .with_context(|| format!("create tmp: {}", tmp.display()))?;
        f.write_all(bytes)
            .with_context(|| format!("write tmp: {}", tmp.display()))?;
        f.sync_all()
            .with_context(|| format!("sync tmp: {}", tmp.display()))?;
    }
    fs::rename(&tmp, path).with_context(|| format!("rename to: {}", path.display()))?;
    Ok(())
}

/// 同名文件已存在时加序号，绝不覆盖别人的笔记。
pub(crate) fn unique_path(dir: &Path, stem: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.md"));
    if !first.exists() {
        return first;
    }
    for n in 2..1000 {
        let candidate = dir.join(format!("{stem} {n}.md"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem}-{}.md", short_hash(stem)))
}

/// 一条世界书条目的 Markdown 形态：frontmatter 保留 ST 的全部触发字段。
pub(crate) fn lore_block(book: &str, category: &str, entry: &BookEntry) -> String {
    let keys = serde_json::to_string(&entry.keys).unwrap_or_else(|_| "[]".into());
    let secondary = serde_json::to_string(&entry.secondary_keys).unwrap_or_else(|_| "[]".into());
    let depth = entry
        .depth
        .map(|d| d.to_string())
        .unwrap_or_else(|| "null".to_string());
    format!(
        "---\ntype: lore\nbook: \"{}\"\ncategory: \"{}\"\ntags: {}\nkeys: {}\nsecondary_keys: {}\nconstant: {}\nselective: {}\norder: {}\ndepth: {}\nenabled: {}\n---\n\n{}\n",
        escape(book),
        escape(category),
        lore_tags(category, entry),
        keys,
        secondary,
        entry.constant,
        entry.selective,
        entry.order,
        depth,
        entry.enabled,
        entry.content.trim()
    )
}

/// 世界书条目的标签：`[lore, 类目, 标题]`，Obsidian 里能直接按类目筛。
/// YAML 数组元素加引号，避免标题里的冒号/括号把 frontmatter 弄坏。
pub(crate) fn lore_tags(category: &str, entry: &BookEntry) -> String {
    let title = entry
        .keys
        .first()
        .map(|k| k.as_str())
        .filter(|k| !k.trim().is_empty())
        .unwrap_or(entry.title.as_str());
    let mut out = String::from("[\"lore\"");
    for tag in [category, title] {
        let tag = tag.trim();
        if tag.is_empty() || tag.contains(['"', '\n', '\r', '[', ']']) {
            continue;
        }
        out.push_str(", \"");
        out.push_str(tag);
        out.push('"');
    }
    out.push(']');
    out
}

/// 编辑距离（按字符算，中文友好）。用于实体别名归一的「差一个字」判断。
pub(crate) fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

pub(crate) fn remove_empty_dirs(mut dir: Option<&std::path::Path>) {
    while let Some(d) = dir {
        if fs::read_dir(d)
            .map(|mut i| i.next().is_none())
            .unwrap_or(false)
        {
            if fs::remove_dir(d).is_err() {
                return;
            }
        } else {
            return;
        }
        dir = d.parent();
    }
}

/// 去掉正文里的 Obsidian 双链，只留显示文字：`[[灵根]]` → `灵根`，`[[a|b]]` → `b`。
/// 设定文件用双链做关系图，但进提示词时要还原成纯文本。
pub fn strip_wikilinks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("[[") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("]]") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let inner = &after[..end];
        out.push_str(inner.rsplit('|').next().unwrap_or(inner));
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

/// 引证标记（B2）：`@证:<位置>「<原文>」`，写在新鲜度标记之后、`#类目` 之前。
///
/// 位置与原文都空时不写；只有原文写成 `@证:「原文」`，只有位置写成 `@证:卷1#12`。
/// 解析侧（[`split_proof`]）与写入侧共用这一处格式，不各写一份。
pub(crate) const PROOF_MARK: &str = "@证:";

/// 把位置和原文拼成 `@证:` 标记本身；两样都空返回空串（调用方据此不写标记）。
pub(crate) fn proof_marker(reference: &str, quote: &str) -> String {
    let reference = reference.trim();
    let quote = quote.trim().replace(['\n', '\r'], " ");
    let quote = quote.trim();
    match (reference.is_empty(), quote.is_empty()) {
        (true, true) => String::new(),
        (false, true) => format!("{PROOF_MARK}{reference}"),
        (true, false) => format!("{PROOF_MARK}「{quote}」"),
        (false, false) => format!("{PROOF_MARK}{reference}「{quote}」"),
    }
}

/// 把 `@证:...` 插到行尾 ` #类目` 之前；位置和原文都空时原样返回。
pub fn attach_proof(line: &str, reference: &str, quote: &str) -> String {
    let marker = proof_marker(reference, quote);
    if marker.is_empty() {
        return line.trim().to_string();
    }
    let s = line.trim();
    match s.rfind(" #") {
        Some(i) => format!("{} {} {}", s[..i].trim_end(), marker, &s[i..]),
        None => format!("{s} {marker}"),
    }
}

/// 从一行（已剥掉 `#类目` 与〔待确认〕）尾部拆出 `@证:`：
/// 返回 (去掉标记的正文, 位置, 原文)。没有标记时正文原样返回、后两项为空。
///
/// 认最后一个 `@证:`，免得正文里碰巧出现这几个字被误拆。
pub(crate) fn split_proof(line: &str) -> (String, String, String) {
    let Some(i) = line.rfind(PROOF_MARK) else {
        return (line.trim().to_string(), String::new(), String::new());
    };
    let (head, tail) = line.split_at(i);
    let value = tail[PROOF_MARK.len()..].trim();
    let (reference, quote) = if let Some(open) = value.find('「') {
        let r = value[..open].trim();
        let q = value[open + '「'.len_utf8()..]
            .trim()
            .trim_end_matches('」')
            .trim();
        (r, q)
    } else {
        // 没有「」：只有位置（或空标记，当没写）
        (value, "")
    };
    (
        head.trim().to_string(),
        reference.to_string(),
        quote.to_string(),
    )
}

/// 快照目录名，放在库的上级目录，Obsidian 不会把它当笔记扫进来。
pub(crate) const SNAPSHOT_DIR: &str = "_vault_snapshots";

/// 递归复制库；跳过隐藏目录和回收站，免得快照一份备份又套一份。
pub(crate) fn copy_dir_skipping(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || name == "_回收站" || name == SNAPSHOT_DIR {
            continue;
        }
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if src.is_dir() {
            copy_dir_skipping(&src, &dst)?;
        } else {
            fs::copy(&src, &dst).with_context(|| format!("copy {}", src.display()))?;
        }
    }
    Ok(())
}

/// 只留最近 `keep` 份快照（目录名是 unix 秒，按名排序即按时间）。
pub(crate) fn prune_snapshots(dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    // 目录名是 unix 秒；按数值排，避免 "100" 排在 "1764..." 后面
    names.sort_by_key(|n| {
        n.split('-')
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0)
    });
    let keep = keep.max(1);
    while names.len() > keep {
        let oldest = names.remove(0);
        // 删不掉会一直占盘：旧快照按天累积，静默失败等于悄悄涨几个 G
        if let Err(e) = fs::remove_dir_all(dir.join(oldest)) {
            tracing::warn!("[vault] 旧快照删除失败（会继续占盘）: {e:#}");
        }
    }
}

/// 手写关系段的标题；这一段只给人看，不进提示词。
pub(crate) const LINKS_HEADING: &str = "## 相关";

/// 摘掉文件末尾的「## 相关」段（读进库时用，避免双链说明混进提示词）。
pub(crate) fn strip_link_section(text: &str) -> &str {
    match text.find(LINKS_HEADING) {
        Some(i) if i == 0 || text[..i].ends_with('\n') => text[..i].trim_end(),
        _ => text,
    }
}

/// 只差双链、只差「相关」段时视为同一份内容 —— 这种情况不重写文件，
/// 免得把 Obsidian 里手写的链接和关系说明冲掉。
pub(crate) fn same_ignoring_links(new_block: &str, old_text: &str) -> bool {
    let normalize = |s: &str| -> String {
        let body = s.split_once("\n---").map(|(_, b)| b).unwrap_or(s);
        strip_wikilinks(strip_link_section(body))
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    normalize(new_block) == normalize(old_text)
}

/// 导出重写正文时，把原文件里手写的「## 相关」段接回去，避免一次导出就丢双链。
pub(crate) fn with_kept_links(new_block: &str, old_text: &str) -> String {
    if new_block.contains(LINKS_HEADING) {
        return new_block.to_string();
    }
    let Some(i) = old_text.find(LINKS_HEADING) else {
        return new_block.to_string();
    };
    if i != 0 && !old_text[..i].ends_with('\n') {
        return new_block.to_string();
    }
    format!("{}\n\n{}\n", new_block.trim_end(), old_text[i..].trim_end())
}

/// 解析一条世界书条目；不是 lore 文件返回 None。
pub(crate) fn parse_lore(text: &str) -> Option<BookEntry> {
    let rest = text.strip_prefix("---")?;
    let (front, body) = rest.split_once("\n---")?;
    let mut category = String::from("条目");
    let mut keys: Vec<String> = Vec::new();
    let mut secondary: Vec<String> = Vec::new();
    let mut constant = false;
    let mut selective = false;
    let mut order = 0i64;
    let mut depth: Option<i64> = None;
    let mut enabled = true;
    let mut is_lore = false;

    for line in front.lines() {
        let line = line.trim();
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let v = v.trim();
        let unquoted = v.trim_matches('"').replace("\\\"", "\"");
        match k.trim() {
            "type" => is_lore = unquoted == "lore",
            "category" => {
                category = if unquoted.is_empty() {
                    "条目".into()
                } else {
                    unquoted
                }
            }
            "keys" => keys = serde_json::from_str(v).unwrap_or_default(),
            "secondary_keys" => secondary = serde_json::from_str(v).unwrap_or_default(),
            "constant" => constant = v == "true",
            "selective" => selective = v == "true",
            "order" => order = v.parse().unwrap_or(0),
            "depth" => depth = v.parse().ok(),
            "enabled" => enabled = v != "false",
            _ => {}
        }
    }
    if !is_lore {
        return None;
    }

    let title = keys
        .first()
        .cloned()
        .filter(|k| !k.trim().is_empty())
        .unwrap_or_else(|| {
            body.trim()
                .chars()
                .take(12)
                .collect::<String>()
                .replace('\n', " ")
        });

    Some(BookEntry {
        title,
        category,
        keys,
        secondary_keys: secondary,
        // 双链留在库内容里，导出才能原样写回；进提示词前再剥（见 retrieval_block）
        content: strip_link_section(body.trim_start_matches('\n').trim_end()).to_string(),
        constant,
        selective,
        order,
        depth,
        enabled,
    })
}

/// 文件名安全化：保留中英文、数字、空格、下划线、短横线，其余换成 '-'。
pub(crate) fn safe_name(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars().take(max_chars) {
        let ok = ch.is_alphanumeric() || ch == ' ' || ch == '_' || ch == '-';
        out.push(if ok && ch != '/' && ch != '\\' {
            ch
        } else {
            '-'
        });
    }
    let trimmed = out.trim().trim_matches('-').to_string();
    if trimmed.is_empty() {
        "未命名".to_string()
    } else {
        trimmed
    }
}

/// 目录改名被占用时的退路：逐个把文件和子目录搬到目标，搬不动的留下并计数。
pub(crate) fn move_children(from: &Path, to: &Path, failed: &mut usize) -> Result<()> {
    let Ok(entries) = fs::read_dir(from) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if src.is_dir() {
            fs::create_dir_all(&dst)?;
            move_children(&src, &dst, failed)?;
            let _ = fs::remove_dir(&src);
        } else if fs::rename(&src, &dst).is_err() {
            // 跨盘或被占用：复制后删源，删不掉也算失败（源还在，不会丢）
            match fs::copy(&src, &dst) {
                Ok(_) => {
                    if fs::remove_file(&src).is_err() {
                        *failed += 1;
                    }
                }
                Err(_) => *failed += 1,
            }
        }
    }
    Ok(())
}

/// 自底向上删掉空目录（非空就留着）。
pub(crate) fn prune_empty_dirs(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            prune_empty_dirs(&path);
        }
    }
    let _ = fs::remove_dir(dir);
}

pub(crate) fn short_hash(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut hasher);
    hasher.finish() & 0xffff
}

/// 从「卷3.md」里取出卷号。
pub(crate) fn volume_of(path: &Path) -> Option<usize> {
    let stem = path.file_stem()?.to_str()?;
    let digits = stem.strip_prefix('卷')?;
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_atomic_overwrites_and_leaves_no_tmp() {
        let dir =
            std::env::temp_dir().join(format!("zhuo-write-atomic-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("note.md");

        write_atomic(&path, b"old\n").unwrap();
        write_atomic(&path, "第一行\n第二行\n".as_bytes()).unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "第一行\n第二行\n");
        assert!(
            !path.with_extension("md.tmp").exists(),
            "写完后 tmp 文件不能残留"
        );

        std::fs::remove_dir_all(&dir).ok();
    }
}
