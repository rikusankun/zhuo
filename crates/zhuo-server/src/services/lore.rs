//! World-book / lore-entry business logic: extracted from routes to keep
//! HTTP handlers thin and domain logic testable without Axum types.

use crate::config::{ChatLoreEntry, RegexScript};
use zhuo_card::{Card, WorldBook};
use zhuo_memory::LoreEntry;

/**
 * Build the flattened list of LoreEntry rows that will be indexed into
 * SQLite for a given card. Combines card fields, embedded world book,
 * imported world book, raw world text, client lore entries, and legacy world
 * info.
 */
pub fn card_lore_entries(
    card: &Card,
    world: &str,
    worldbook: Option<&WorldBook>,
    client_entries: &[ChatLoreEntry],
    legacy_world_info: &[String],
    history: Option<&[String]>,
) -> Vec<LoreEntry> {
    let mut entries = Vec::new();

    for (field, title, content) in [
        ("description", "角色背景", card.description.as_str()),
        ("personality", "角色性格", card.personality.as_str()),
        ("scenario", "故事场景", card.scenario.as_str()),
        ("system_prompt", "角色指令", card.system_prompt.as_str()),
        ("first_mes", "开场白", card.first_mes.as_str()),
        ("mes_example", "示例对话", card.mes_example.as_str()),
        (
            "post_history_instructions",
            "历史后指令",
            card.post_history_instructions.as_str(),
        ),
        ("creator_notes", "创作者注释", card.creator_notes.as_str()),
    ] {
        push_lore_entry(
            &mut entries,
            format!("card:{field}"),
            title.into(),
            card.name.clone(),
            content,
            false,
        );
    }
    for (index, greeting) in card.alternate_greetings.iter().enumerate() {
        push_lore_entry(
            &mut entries,
            format!("card:alternate_greeting:{index}"),
            format!("替代开场白 {}", index + 1),
            card.name.clone(),
            greeting,
            false,
        );
    }
    if !card.tags.is_empty() {
        push_lore_entry(
            &mut entries,
            "card:tags".into(),
            "角色标签".into(),
            card.name.clone(),
            &card.tags.join(" "),
            false,
        );
    }

    if let Some(book) = &card.character_book {
        append_worldbook(&mut entries, "card-book", book, history);
    }
    if let Some(book) = worldbook {
        append_worldbook(&mut entries, "imported-book", book, history);
    }
    for (index, content) in world.split("\n\n").enumerate() {
        push_lore_entry(
            &mut entries,
            format!("world:{index}"),
            format!("世界设定 {}", index + 1),
            card.name.clone(),
            content,
            false,
        );
    }
    for (index, entry) in client_entries.iter().enumerate() {
        if !entry.enabled {
            continue;
        }
        if let Some(history) = history {
            let latest = history.last().map(|s| s.to_lowercase()).unwrap_or_default();
            if !entry
                .keys
                .split([',', '，'])
                .map(str::trim)
                .any(|key| !key.is_empty() && latest.contains(&key.to_lowercase()))
            {
                continue;
            }
        }
        push_lore_entry(
            &mut entries,
            format!("client-lore:{index}:{}", entry.id),
            "自定义世界书".into(),
            entry.keys.clone(),
            &entry.content,
            history.is_some(),
        );
    }
    for (index, content) in legacy_world_info.iter().enumerate() {
        push_lore_entry(
            &mut entries,
            format!("legacy-world-info:{index}"),
            "旧版世界信息".into(),
            card.name.clone(),
            content,
            false,
        );
    }
    entries
}

/// 库里这本书的设定文件 → 检索条目。
/// 直接把 Markdown 当数据库读：在 Obsidian 里改完设定，下一句对话就生效，不用手动导入。
pub fn vault_lore_entries(book: &str, entries: &[zhuo_memory::vault::BookEntry]) -> Vec<LoreEntry> {
    entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.enabled && !e.content.trim().is_empty())
        .map(|(index, e)| LoreEntry {
            source_key: format!("vault:{book}:{index}"),
            title: if e.title.trim().is_empty() {
                format!("{book} 条目 {}", index + 1)
            } else {
                e.title.clone()
            },
            triggers: e.keys.join(","),
            secondary_triggers: e.secondary_keys.join(","),
            content: e.content.clone(),
            constant: e.constant,
            enabled: true,
            selective: e.selective,
            case_sensitive: false,
            match_whole_words: true,
            order: e.order,
            scan_depth: e.depth.map(|d| d as usize),
        })
        .collect()
}

/// 实体档案：从角色/地点/道具/事件笔记里挑出跟这句话最相关的几份，塞进提示词。
/// 关键词检索抓不到「苏菲的师父」这种关系提问，实体笔记里有「维尔 是 苏菲的导师」就能命中。
pub fn entity_block(
    vault: &zhuo_memory::vault::Vault,
    book: &str,
    query: &str,
    limit: usize,
    max_chars: usize,
) -> Option<String> {
    let include_claims = crate::config::env_truthy(crate::config::ENV_INJECT_CLAIMS);
    let disclosure = crate::config::env_truthy(crate::config::ENV_DISCLOSURE);
    entity_block_with(
        vault,
        book,
        query,
        limit,
        max_chars,
        include_claims,
        disclosure,
    )
}

/// 实体档案（显式开关版，测试与回放用这个，不读进程环境）。
///
/// `include_claims=true` 时把笔记 `## 话中` 的行也塞进来，每条前面固定加
/// 「（说过，未证实）」（契约 R9）；`false` 时输出与 B1 之前逐字节一致。
///
/// `disclosure=true`（借鉴 EverOS 渐进式披露）：问句直接点名的实体（score≥6）照旧给全文；
/// 只是擦边命中的（score<6）只给一句话定位 + 「略」标记，模型追问这个名字时下一轮自然展开。
/// `false` 时输出与之前逐字节一致。
pub fn entity_block_with(
    vault: &zhuo_memory::vault::Vault,
    book: &str,
    query: &str,
    limit: usize,
    max_chars: usize,
    include_claims: bool,
    disclosure: bool,
) -> Option<String> {
    const STOP: [&str; 10] = [
        "什么", "怎么", "一下", "这个", "那个", "我们", "他们", "自己", "现在", "还是",
    ];
    let tokens: Vec<String> = zhuo_memory::seg(query)
        .split_whitespace()
        .filter(|t| t.chars().count() >= 2 && !STOP.contains(t))
        .map(|t| t.to_string())
        .collect();
    if tokens.is_empty() || book.trim().is_empty() {
        return None;
    }
    let root = vault.book_dir(book);
    let mut scored: Vec<(i32, String, String)> = Vec::new();
    for category in ["角色", "地点", "道具", "事件"] {
        let dir = root.join(category);
        let Ok(files) = std::fs::read_dir(&dir) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().and_then(|s| s.to_str()) != Some("md") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if !text.contains("type: entity") {
                continue;
            }
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            // 别名：笔记 frontmatter 里的 `aliases: [小苏, 师姐]`。
            // 用户嘴上永远叫小名，笔记却按正名建——只认文件名就会漏。
            let aliases = zhuo_memory::vault::Vault::parse_aliases(&text);
            let mut score = 0;
            if !name.is_empty() && query.contains(&name) {
                score += 6; // 问句里直接点了名
            }
            for alias in &aliases {
                if query.contains(alias.as_str()) {
                    score += 6; // 叫小名跟叫正名同等对待
                } else if tokens.iter().any(|t| alias.contains(t.as_str())) {
                    score += 2;
                }
            }
            for token in &tokens {
                if name.contains(token.as_str()) {
                    score += 3;
                } else if text.contains(token.as_str()) {
                    score += 1;
                }
            }
            if score > 0 {
                scored.push((score, name, category.to_string()));
            }
        }
    }
    if scored.is_empty() {
        return None;
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut out = String::from("【实体档案】\n");
    let mut used = 0usize;
    let mut picked: Vec<String> = Vec::new();
    let mut any_weak = false;
    for (score, name, category) in scored.into_iter().take(limit) {
        let Ok(text) = std::fs::read_to_string(root.join(&category).join(format!("{name}.md")))
        else {
            continue;
        };
        // 渐进式披露：擦边命中（没被问句直接点名）只给一句话定位，省 token。
        let weak = disclosure && score < 6;
        let max_lines = if weak { 1 } else { 8 };
        let mut body = String::new();
        let mut in_memory = false;
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with("## 记忆") {
                in_memory = true;
                continue;
            }
            if line.starts_with("## ") {
                in_memory = false;
            }
            if in_memory && line.starts_with("- ") && body.lines().count() < max_lines {
                // B5：`[瞒]` 是角色藏着的事，永不进提示词（不管开关开没开，安全兜底）。
                if zhuo_memory::vault::perspective_of(line) == Some("瞒") {
                    continue;
                }
                // B6：带 `@废` 的行是被重生成撤销的旧事实，一律跳过。
                if zhuo_memory::freshness::is_voided(line) {
                    continue;
                }
                body.push_str(line);
                body.push('\n');
            }
        }
        // B1：话中只进提示词、永远是「说过，未证实」，且必须排在记忆之后。
        // 弱命中只给定位，不展开话中。
        if include_claims && !weak {
            for line in zhuo_memory::vault::split_claims(&text).iter().take(4) {
                body.push_str("（说过，未证实）");
                body.push_str("- ");
                body.push_str(line);
                body.push('\n');
            }
        }
        if body.trim().is_empty() {
            continue;
        }
        let block = if weak {
            any_weak = true;
            format!("### {name}（{category}·略）\n{body}")
        } else {
            format!("### {name}（{category}）\n{body}")
        };
        let len = block.chars().count();
        if used + len > max_chars {
            break;
        }
        used += len;
        out.push_str(&block);
        picked.push(format!("{name}({category})"));
    }
    if used == 0 {
        return None;
    }
    if any_weak {
        out.push_str("（标「略」的只给一句话定位，追问这个名字可展开详情）\n");
    }
    tracing::debug!("[retrieval] 实体档案注入 {book}: {}", picked.join("、"));
    Some(out)
}

fn push_lore_entry(
    out: &mut Vec<LoreEntry>,
    source_key: String,
    title: String,
    triggers: String,
    content: &str,
    constant: bool,
) {
    if !content.trim().is_empty() {
        out.push(LoreEntry {
            source_key,
            title,
            triggers,
            secondary_triggers: String::new(),
            content: content.trim().to_string(),
            constant,
            enabled: true,
            selective: false,
            case_sensitive: false,
            match_whole_words: true,
            order: 0,
            scan_depth: None,
        });
    }
}

fn append_worldbook(
    out: &mut Vec<LoreEntry>,
    source: &str,
    book: &WorldBook,
    history: Option<&[String]>,
) {
    let active = history.map(|messages| zhuo_card::activated_entries(book, messages));
    for (index, entry) in book
        .entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.enabled)
    {
        if active
            .as_ref()
            .is_some_and(|entries| !entries.contains(entry))
        {
            continue;
        }
        out.push(LoreEntry {
            source_key: format!("{source}:{index}:{}", entry.id),
            title: if entry.id.is_empty() {
                format!("{} 条目 {}", book.name, index + 1)
            } else {
                format!("{} {}", book.name, entry.id)
            },
            triggers: entry.keys.join(","),
            secondary_triggers: entry.secondary_keys.join(","),
            content: entry.content.clone(),
            constant: entry.constant || history.is_some(),
            enabled: entry.enabled,
            selective: entry.selective,
            case_sensitive: entry.case_sensitive,
            match_whole_words: entry.match_whole_words,
            order: entry.order,
            scan_depth: entry.scan_depth,
        });
    }
}

/// Apply output regex scripts to model output. placement == 2 means
/// "output stage"; prompt_only scripts are skipped here.
pub fn apply_output_regex(input: &str, scripts: &[RegexScript]) -> String {
    scripts
        .iter()
        .filter(|s| {
            !s.disabled
                && !s.prompt_only
                && !s.find_regex.trim().is_empty()
                && (s.placement.is_empty() || s.placement.contains(&2))
        })
        .fold(input.to_string(), |text, script| {
            let raw = script.find_regex.trim();
            let (pattern, flags) = match raw.strip_prefix('/') {
                Some(rest) => match rest.rfind('/') {
                    Some(i) => (&rest[..i], &rest[i + 1..]),
                    None => (raw, ""),
                },
                None => (raw, ""),
            };
            let mut builder = regex::RegexBuilder::new(pattern);
            builder
                .case_insensitive(flags.contains('i'))
                .multi_line(flags.contains('m'))
                .dot_matches_new_line(flags.contains('s'));
            let Ok(re) = builder.build() else { return text };
            let replacement = script
                .replace_string
                .replace("{{match}}", "$0")
                .replace("$&", "$0");
            if flags.contains('g') {
                re.replace_all(&text, replacement.as_str()).to_string()
            } else {
                re.replace(&text, replacement.as_str()).to_string()
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zhuo_memory::vault::BookEntry;

    fn entry(title: &str, content: &str, enabled: bool) -> BookEntry {
        BookEntry {
            title: title.into(),
            category: "设定".into(),
            keys: vec![title.into()],
            secondary_keys: vec![],
            content: content.into(),
            constant: true,
            selective: true,
            order: 3,
            depth: Some(2),
            enabled,
        }
    }

    #[test]
    fn entity_block_finds_people_by_relation_words() {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_eblock_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        let vault = zhuo_memory::vault::Vault::new(p.join("vault"));
        vault.ensure().unwrap();
        vault
            .append_entity_fact("测试书", "角色", "维尔", "[关系] 维尔 是 苏菲的导师 #角色")
            .unwrap();
        vault
            .append_entity_fact("测试书", "地点", "冬堡", "[设定] 冬堡 在 北境 #地点")
            .unwrap();

        // 问句没出现「维尔」，但提到苏菲和师父 → 命中维尔的档案
        let block = entity_block(&vault, "测试书", "苏菲的师父是谁？", 2, 800).unwrap();
        assert!(block.contains("维尔"), "{block}");
        assert!(block.contains("苏菲的导师"), "{block}");
        // 空查询、无关查询都不硬塞
        assert!(entity_block(&vault, "测试书", "", 2, 800).is_none());
        assert!(entity_block(&vault, "测试书", "今天天气不错", 2, 800).is_none());

        let _ = std::fs::remove_dir_all(&p);
    }

    /// 一本塞满笔记的书，实体扫描要多久。这条测试的作用是留个刻度：
    /// 以后谁把 entity_block 改回同步调用、或者加了没必要的全量解析，数字会先跳起来。
    #[test]
    fn entity_block_costs_stay_visible_on_a_full_book() {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_eblock_scale_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        let vault = zhuo_memory::vault::Vault::new(p.join("vault"));
        vault.ensure().unwrap();
        for i in 0..200 {
            vault
                .append_entity_fact(
                    "厚书",
                    "角色",
                    &format!("人物{i:03}"),
                    &format!("[关系] 人物{i:03} 与 苏菲 有旧交 #角色"),
                )
                .unwrap();
        }
        vault
            .append_entity_fact("厚书", "角色", "维尔", "[关系] 维尔 是 苏菲的导师 #角色")
            .unwrap();

        let t = std::time::Instant::now();
        let block = entity_block(&vault, "厚书", "苏菲的导师是谁", 2, 800).unwrap();
        eprintln!("200 份笔记 + 1，实体扫描一次 {:?}", t.elapsed());
        assert!(block.contains("维尔"), "{block}");

        let _ = std::fs::remove_dir_all(&p);
    }

    /// 用户叫的是小名，笔记按正名建：别名也要能命中。
    #[test]
    fn entity_block_matches_declared_aliases() {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_eblock_alias_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        let vault = zhuo_memory::vault::Vault::new(p.join("vault"));
        vault.ensure().unwrap();
        vault
            .append_entity_fact(
                "别名单",
                "角色",
                "苏菲",
                "[关系] 苏菲 是 钟表店的学徒 #角色",
            )
            .unwrap();
        // 模拟用户在 Obsidian 里补了别名
        let note = p.join("vault").join("别名单").join("角色").join("苏菲.md");
        let text = std::fs::read_to_string(&note).unwrap();
        let text = text.replace("aliases: []", "aliases: [\"小苏\", \"师姐\"]");
        std::fs::write(&note, text).unwrap();

        let block = entity_block(&vault, "别名单", "小苏今天开门了吗", 2, 800).unwrap();
        assert!(block.contains("苏菲"), "{block}");
        let block = entity_block(&vault, "别名单", "师姐在吗", 2, 800).unwrap();
        assert!(block.contains("苏菲"), "{block}");
        // 没声明过的称呼不该硬凑
        assert!(entity_block(&vault, "别名单", "老王在吗", 2, 800).is_none());

        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn vault_entries_become_retrievable_lore() {
        let entries = vec![
            entry("灵根", "灵根分五行。", true),
            entry("废弃", "不该进索引", false),
        ];
        let lore = vault_lore_entries("苏菲18", &entries);
        assert_eq!(lore.len(), 1, "禁用的条目不该进索引");
        assert_eq!(lore[0].title, "灵根");
        assert_eq!(lore[0].triggers, "灵根");
        assert!(lore[0].source_key.starts_with("vault:苏菲18:"));
        assert_eq!(lore[0].scan_depth, Some(2));
    }

    /// B1 契约 R9：话中只在开关打开时进提示词，且每条必须带「（说过，未证实）」。
    #[test]
    fn claims_are_injected_only_when_enabled_and_always_marked_unverified() {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_lore_claims_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        let vault = zhuo_memory::vault::Vault::new(&p);
        vault.ensure().unwrap();
        let book = "钟表匠";
        vault
            .append_entity_fact(book, "角色", "苏菲", "[身份] 苏菲 是 学徒 #角色")
            .unwrap();
        vault
            .append_entity_claim(book, "角色", "苏菲", "[话] 苏菲 说 会回来 #角色")
            .unwrap();

        let off = entity_block_with(&vault, book, "苏菲会回来吗？", 2, 800, false, false).unwrap();
        assert!(!off.contains("会回来"), "关着时不注入话中：{off}");
        let on = entity_block_with(&vault, book, "苏菲会回来吗？", 2, 800, true, false).unwrap();
        assert!(on.contains("（说过，未证实）"), "{on}");
        assert!(on.contains("[话] 苏菲 说 会回来"), "{on}");
        let _ = std::fs::remove_dir_all(&p);
    }

    /// 借鉴 EverOS 渐进式披露：点名的实体给全文，擦边命中的只给一句话定位 + 「略」。
    #[test]
    fn disclosure_gives_full_for_named_and_locator_for_weak() {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_lore_disclosure_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        let vault = zhuo_memory::vault::Vault::new(&p);
        vault.ensure().unwrap();
        let book = "披露测试";
        let dir = vault.book_dir(book).join("角色");
        std::fs::create_dir_all(&dir).unwrap();
        // 直接写多行记忆笔记，确保强/弱实体都有 5 行可裁。
        let sufei = "---\ntype: entity\n---\n\n## 记忆\n- [身份] 苏菲 是 学徒第0条 #角色\n- [身份] 苏菲 是 学徒第1条 #角色\n- [身份] 苏菲 是 学徒第2条 #角色\n- [身份] 苏菲 是 学徒第3条 #角色\n- [身份] 苏菲 是 学徒第4条 #角色\n";
        let weier = "---\ntype: entity\n---\n\n## 记忆\n- [关系] 维尔 认识 苏菲第0条 #角色\n- [关系] 维尔 认识 苏菲第1条 #角色\n- [关系] 维尔 认识 苏菲第2条 #角色\n- [关系] 维尔 认识 苏菲第3条 #角色\n- [关系] 维尔 认识 苏菲第4条 #角色\n";
        std::fs::write(dir.join("苏菲.md"), sufei).unwrap();
        std::fs::write(dir.join("维尔.md"), weier).unwrap();

        let ask = "苏菲最近怎么样？";
        // 关着：苏菲被点名（score≥6）、维尔擦边（score<6），两者都给全文。
        let off = entity_block_with(&vault, book, ask, 4, 1600, false, false).unwrap();
        assert!(off.contains("苏菲（角色）"), "{off}");
        assert!(
            off.contains("维尔 认识 苏菲第4条"),
            "关着时弱实体也给全文：{off}"
        );
        // 开着：苏菲全文（5 条），维尔只给一句话定位（标「略」）。
        let on = entity_block_with(&vault, book, ask, 4, 1600, false, true).unwrap();
        assert!(on.contains("苏菲（角色）"), "点名实体给全文：{on}");
        assert!(
            on.contains("苏菲 是 学徒第4条"),
            "点名实体保留全部记忆：{on}"
        );
        assert!(on.contains("维尔（角色·略）"), "擦边实体只给定位：{on}");
        assert!(on.contains("追问这个名字可展开详情"), "{on}");
        assert!(
            !on.contains("维尔 认识 苏菲第1条"),
            "弱命中只给一句话：{on}"
        );
        // 披露版整体更短（省 token）。
        assert!(
            on.chars().count() < off.chars().count(),
            "披露应更省字符 on={} off={}",
            on.chars().count(),
            off.chars().count()
        );
        let _ = std::fs::remove_dir_all(&p);
    }
}

/// B3：同一当事人在【未完的事】里最多注入 3 条线索（契约 R10）。
pub const THREADS_MAX_PER_PARTY: usize = 3;

/// B3：线索块注入的标题（`injection_measure` / 台账 / 测试都认这个标记）。
pub const THREADS_BLOCK_HEAD: &str = "【未完的事】";

/// 【未完的事】注入块（B3）：开关读 `ZHUO_THREADS`，默认关 → 永远返回 `None`。
pub fn threads_block(
    vault: &zhuo_memory::Vault,
    book: &str,
    query: &str,
    max_chars: usize,
) -> Option<String> {
    threads_block_with(
        vault,
        book,
        query,
        max_chars,
        crate::config::env_truthy(crate::config::ENV_THREADS),
    )
}

/// 【未完的事】注入块（B3，契约 R10）：
///
/// - 只取 `事件/线索.md` 里最新状态为 `open` 的线索；`## 已了`（或之后被 `@结:` 了结）的一条都不注入；
/// - 句中必须出现当事人名字（主体或客体）才触发；
/// - 同一当事人最多 [`THREADS_MAX_PER_PARTY`] 条；
/// - 只按整行切，超 `max_chars` 的行跳过。
pub fn threads_block_with(
    vault: &zhuo_memory::Vault,
    book: &str,
    query: &str,
    max_chars: usize,
    enabled: bool,
) -> Option<String> {
    if !enabled || query.trim().is_empty() || max_chars <= THREADS_BLOCK_HEAD.chars().count() {
        return None;
    }
    let mut open: Vec<zhuo_memory::ThreadRow> = vault
        .read_threads(book)
        .into_iter()
        .filter(|t| t.status == "open")
        .filter(|t| query.contains(t.subject.trim()) || query.contains(t.object.trim()))
        .collect();
    open.sort_by(|a, b| {
        a.open_round
            .cmp(&b.open_round)
            .then_with(|| a.key.cmp(&b.key))
    });

    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut out = String::from(THREADS_BLOCK_HEAD);
    let mut added = 0usize;
    for t in open {
        let s = t.subject.trim();
        let o = t.object.trim();
        if counts.get(s).copied().unwrap_or(0) >= THREADS_MAX_PER_PARTY
            || counts.get(o).copied().unwrap_or(0) >= THREADS_MAX_PER_PARTY
        {
            continue;
        }
        let line = thread_line(&t);
        if out.chars().count() + 1 + line.chars().count() > max_chars {
            continue;
        }
        out.push('\n');
        out.push_str(&line);
        *counts.entry(s.to_string()).or_insert(0) += 1;
        *counts.entry(o.to_string()).or_insert(0) += 1;
        added += 1;
    }
    if added == 0 {
        None
    } else {
        Some(out)
    }
}

/// B4：关系块注入的标题。
pub const RELATIONS_BLOCK_HEAD: &str = "【关系】";

/// 【关系】注入块（B4）：开关读 `ZHUO_RELATIONS`，默认关 → 永远返回 `None`。
pub fn relations_block(
    vault: &zhuo_memory::Vault,
    book: &str,
    query: &str,
    max_chars: usize,
) -> Option<String> {
    relations_block_with(
        vault,
        book,
        query,
        max_chars,
        crate::config::env_truthy(crate::config::ENV_RELATIONS),
    )
}

/// 【关系】注入块（B4，契约 R11）：
///
/// - 句子里同时出现这一对的两个人名（`a` 和 `b`）才触发；只出现一个不带；
/// - 只注入描述词（`信任(高)、依赖(中)`），不注入来龙去脉；一对最多 6 个词（写盘时已截，读时再兜一次）；
/// - 整块只按整行切，超 `max_chars` 的行跳过；一条都装不下返回 `None`。
pub fn relations_block_with(
    vault: &zhuo_memory::Vault,
    book: &str,
    query: &str,
    max_chars: usize,
    enabled: bool,
) -> Option<String> {
    if !enabled || query.trim().is_empty() || max_chars <= RELATIONS_BLOCK_HEAD.chars().count() {
        return None;
    }
    let mut pairs: Vec<zhuo_memory::RelationRow> = vault
        .read_relations(book)
        .into_iter()
        .filter(|r| query.contains(r.a.trim()) && query.contains(r.b.trim()))
        .collect();
    pairs.sort_by(|x, y| {
        y.updated_at
            .cmp(&x.updated_at)
            .then_with(|| x.pair_key.cmp(&y.pair_key))
    });

    let mut out = String::from(RELATIONS_BLOCK_HEAD);
    let mut added = 0usize;
    for r in pairs {
        // 读时再兜一次底：白名单 + 去重 + 最多 6 个词
        let words = zhuo_memory::sanitize_relation_words(
            r.descriptors
                .iter()
                .map(|w| (w.word.clone(), w.level.clone())),
        );
        if words.is_empty() {
            continue;
        }
        let body = words
            .iter()
            .map(|w| format!("{}({})", w.word, w.level))
            .collect::<Vec<_>>()
            .join("、");
        let line = format!("- {} ↔ {}：{body}", r.a.trim(), r.b.trim());
        if out.chars().count() + 1 + line.chars().count() > max_chars {
            continue;
        }
        out.push('\n');
        out.push_str(&line);
        added += 1;
    }
    (added > 0).then_some(out)
}

/// 注入行：`- [承诺] 苏菲 答应 会回来（第12轮起）`。
fn thread_line(t: &zhuo_memory::ThreadRow) -> String {
    let mut parts = vec![format!("[{}]", t.kind), t.subject.clone()];
    if !t.relation.trim().is_empty() {
        parts.push(t.relation.clone());
    }
    parts.push(t.object.clone());
    let mut line = format!("- {}", parts.join(" "));
    if t.open_round > 0 {
        line.push_str(&format!("（第{}轮起）", t.open_round));
    }
    line
}

/// D5：偏好块注入的标题。
pub const PREFERENCES_BLOCK_HEAD: &str = "【偏好】";

/// 【偏好】块的字数封顶：约 100 token（中文按 1 字 ≈ 0.7 token 估）。
pub const PREFERENCES_MAX_CHARS: usize = 140;

/// 【偏好】常驻块（D5）：开关读 `ZHUO_PREFERENCES`，默认关 → 永远返回 `None`。
pub fn preferences_block(vault: &zhuo_memory::Vault, book: &str) -> Option<String> {
    preferences_block_with(
        vault,
        book,
        PREFERENCES_MAX_CHARS,
        crate::config::env_truthy(crate::config::ENV_PREFERENCES),
    )
}

/// 【偏好】常驻块（D5）：
///
/// - 读 `设定/偏好.md`（文件即真相，Obsidian 里改完下一轮生效）；
/// - 只收 `- ` 开头的行，一行算一条偏好；
/// - 只按整行切，超 [`PREFERENCES_MAX_CHARS`] 的行跳过；一条都没有返回 `None`。
pub fn preferences_block_with(
    vault: &zhuo_memory::Vault,
    book: &str,
    max_chars: usize,
    enabled: bool,
) -> Option<String> {
    if !enabled || book.trim().is_empty() || max_chars <= PREFERENCES_BLOCK_HEAD.chars().count() {
        return None;
    }
    let path = vault.book_dir(book).join("设定").join("偏好.md");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return None;
    };
    let mut out = String::from(PREFERENCES_BLOCK_HEAD);
    let mut added = 0usize;
    for raw in text.lines() {
        let line = raw.trim();
        let Some(body) = line.strip_prefix("- ") else {
            continue;
        };
        let body = body.trim();
        if body.is_empty() {
            continue;
        }
        if out.chars().count() + 1 + line.chars().count() > max_chars {
            continue;
        }
        out.push('\n');
        out.push_str(line);
        added += 1;
    }
    (added > 0).then_some(out)
}

/// D1：规则块注入的标题。
pub const RULES_BLOCK_HEAD: &str = "【规则】";

/// 【规则】块的字数封顶：2 条规则封顶，超了就按顺序截。
pub const RULES_MAX_CHARS: usize = 200;

/// 【规则】块（D1 第五路）：开关读 `ZHUO_RULES`，默认关 → 永远返回 `None`。
pub fn rules_block(vault: &zhuo_memory::Vault, book: &str, message: &str) -> Option<String> {
    rules_block_with(
        vault,
        book,
        message,
        RULES_MAX_CHARS,
        crate::config::env_truthy(crate::config::ENV_RULES),
    )
}

/// 【规则】块（D1）：
///
/// - 读 `设定/规则.md`（文件即真相，Obsidian 里删一行下一轮就不带）；
/// - 只带「条件被这轮消息命中」的规则——规则是触发器，不是背景；
/// - 只按整行切，最多 2 条，超 [`RULES_MAX_CHARS`] 就停；一条都没命中返回 `None`。
pub fn rules_block_with(
    vault: &zhuo_memory::Vault,
    book: &str,
    message: &str,
    max_chars: usize,
    enabled: bool,
) -> Option<String> {
    if !enabled || book.trim().is_empty() || message.trim().is_empty() {
        return None;
    }
    if max_chars <= RULES_BLOCK_HEAD.chars().count() {
        return None;
    }
    let path = vault.book_dir(book).join("设定").join("规则.md");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return None;
    };
    let mut out = String::from(RULES_BLOCK_HEAD);
    let mut added = 0usize;
    for raw in text.lines() {
        let line = raw.trim();
        let Some(body) = line.strip_prefix("- 如果 ") else {
            continue;
        };
        // 条件 = 「→」之前的部分
        let Some((cond, _)) = body.split_once('→') else {
            continue;
        };
        let cond = cond.trim();
        if cond.is_empty() || !condition_hits_message(cond, message) {
            continue;
        }
        if added >= 2 {
            break;
        }
        if out.chars().count() + 1 + line.chars().count() > max_chars {
            break;
        }
        out.push('\n');
        out.push_str(line);
        added += 1;
    }
    (added > 0).then_some(out)
}

/// 条件命中判定（D1，检索侧）：整句出现、切词出现、或 2 字滑动窗口出现
/// 任中其一即命中——中文没有分词，2 字窗口就是最粗的词。
fn condition_hits_message(cond: &str, message: &str) -> bool {
    let trimmed = cond.trim();
    if trimmed.is_empty() {
        return false;
    }
    if message.contains(trimmed) {
        return true;
    }
    let tokens: Vec<&str> = trimmed
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.chars().count() >= 2)
        .collect();
    if tokens.iter().any(|t| message.contains(t)) {
        return true;
    }
    let chars: Vec<char> = trimmed.chars().collect();
    chars.windows(2).any(|w| {
        let s: String = w.iter().collect();
        message.contains(&s)
    })
}

/// D1·图：图谱块注入的标题。
pub const GRAPH_BLOCK_HEAD: &str = "【图谱】";

/// 【图谱】块（C7/C8/D1·图）：开关读 `ZHUO_GRAPH`，默认关 → 永远返回 `None`。
///
/// 只读 `.zhuo-graph.json`（整理和开机时重建），不在这里写盘：
/// 快照还没有就等下一轮整理，聊天的读路径不做写。
pub fn graph_block(vault: &zhuo_memory::Vault, book: &str, message: &str) -> Option<String> {
    graph_block_with(
        vault,
        book,
        message,
        800,
        crate::config::env_truthy(crate::config::ENV_GRAPH),
    )
}

/// 【图谱】块：找消息里提到的实体（长名字优先，最多 3 个），
/// 每个实体列它连着的边（最多 2 条、去重），整行切、超 800 字预算就停。
pub fn graph_block_with(
    vault: &zhuo_memory::Vault,
    book: &str,
    message: &str,
    max_chars: usize,
    enabled: bool,
) -> Option<String> {
    if !enabled || book.trim().is_empty() || max_chars <= GRAPH_BLOCK_HEAD.chars().count() {
        return None;
    }
    let snap = vault.read_graph(book)?;
    // 消息里提到的实体，长名字优先（先命中全名再命中简称）
    let mut mentioned: Vec<String> = snap
        .nodes
        .iter()
        .filter(|n| message.contains(n.as_str()))
        .cloned()
        .collect();
    if mentioned.is_empty() {
        return None;
    }
    mentioned.sort_by_key(|n| std::cmp::Reverse(n.chars().count()));
    mentioned.truncate(3);
    let rels = vault.read_relations(book);
    let mut out = String::from(GRAPH_BLOCK_HEAD);
    let mut added = 0usize;
    let mut seen: Vec<(String, String)> = Vec::new();
    'outer: for name in &mentioned {
        let mut lines = 0usize;
        for e in snap.edges.iter().filter(|e| &e.a == name || &e.b == name) {
            if lines >= 2 {
                continue 'outer;
            }
            let other = if &e.a == name { &e.b } else { &e.a };
            let pair = if name < other {
                (name.clone(), other.clone())
            } else {
                (other.clone(), name.clone())
            };
            if seen.contains(&pair) {
                continue;
            }
            let mut line = format!("- {name} — {other}");
            if e.kind == "关系" {
                if let Some(r) = rels
                    .iter()
                    .find(|r| (r.a == *name && r.b == *other) || (r.a == *other && r.b == *name))
                {
                    let words = r
                        .descriptors
                        .iter()
                        .map(|w| format!("{} {}", w.word, w.level))
                        .collect::<Vec<_>>()
                        .join("、");
                    if !words.is_empty() {
                        line.push_str(&format!("（{words}）"));
                    }
                }
            } else {
                line.push_str(&format!("（{}）", e.src));
            }
            if out.chars().count() + 1 + line.chars().count() > max_chars {
                continue;
            }
            out.push('\n');
            out.push_str(&line);
            seen.push(pair);
            lines += 1;
            added += 1;
        }
    }
    (added > 0).then_some(out)
}

#[cfg(test)]
mod b3_thread_tests {
    use super::*;

    fn temp_vault(tag: &str) -> (zhuo_memory::Vault, std::path::PathBuf) {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_lore_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        let vault = zhuo_memory::Vault::new(&p);
        vault.ensure().unwrap();
        (vault, p)
    }

    #[test]
    fn threads_block_only_open_and_triggered_by_party_name() {
        let (vault, p) = temp_vault("open");
        let book = "书";
        vault
            .append_thread(book, "承诺", "苏菲", "答应", "会回来", "open", 12)
            .unwrap();
        vault
            .append_thread(book, "疑问", "陆山君", "想知道", "师父的死因", "open", 9)
            .unwrap();

        // 开关关：永远不注入
        assert!(threads_block_with(&vault, book, "苏菲答应什么了", 800, false).is_none());
        // 没提当事人名字：不触发
        assert!(threads_block_with(&vault, book, "今天天气真好", 800, true).is_none());
        // 提了苏菲：只出苏菲那条，带轮次，不带陆山君的
        let block = threads_block_with(&vault, book, "苏菲答应什么了", 800, true).unwrap();
        assert!(block.starts_with(THREADS_BLOCK_HEAD), "{block}");
        assert!(
            block.contains("- [承诺] 苏菲 答应 会回来（第12轮起）"),
            "{block}"
        );
        assert!(
            !block.contains("师父的死因"),
            "没提到陆山君，不该带他的线索：{block}"
        );
        // 客体也触发……但要出现完整的客体名字
        let q = threads_block_with(&vault, book, "死因查到了吗", 800, true);
        assert!(q.is_none(), "没出现线索里的名字不触发");
        let q = threads_block_with(&vault, book, "陆山君还在查师父的死因", 800, true).unwrap();
        assert!(q.contains("陆山君 想知道 师父的死因"), "{q}");

        // 兑现后不再出现
        vault
            .append_thread(book, "承诺", "苏菲", "答应", "会回来", "close", 30)
            .unwrap();
        assert!(
            threads_block_with(&vault, book, "苏菲答应什么了", 800, true).is_none(),
            "已了的线索不能再注入"
        );
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn threads_block_caps_three_per_party_and_whole_line() {
        let (vault, p) = temp_vault("cap");
        let book = "书";
        for i in 0..5 {
            vault
                .append_thread(
                    book,
                    "承诺",
                    "苏菲",
                    "答应",
                    &format!("会回来{i}"),
                    "open",
                    i + 1,
                )
                .unwrap();
        }
        vault
            .append_thread(book, "疑问", "陆山君", "想知道", "师父的死因", "open", 2)
            .unwrap();

        let block = threads_block_with(&vault, book, "苏菲，你答应过什么？", 800, true).unwrap();
        let lines: Vec<&str> = block.lines().filter(|l| l.starts_with("- ")).collect();
        assert_eq!(
            lines.len(),
            THREADS_MAX_PER_PARTY,
            "同一当事人最多 3 条：{block}"
        );
        assert!(
            lines[0].contains("会回来0") && lines[2].contains("会回来2"),
            "按许下轮次取最早的 3 条：{block}"
        );
        assert!(!block.contains("陆山君"), "不相关的人不混进来：{block}");

        // 整行切：max_chars 只够塞下标题 + 第一条
        let first_len = block.lines().nth(1).unwrap().chars().count();
        let head_len = THREADS_BLOCK_HEAD.chars().count();
        let cut = threads_block_with(
            &vault,
            book,
            "苏菲，你答应过什么？",
            head_len + 1 + first_len,
            true,
        )
        .unwrap();
        assert_eq!(cut.lines().count(), 2, "整行切：只留标题 + 第一条：{cut}");
        assert!(cut.len() < block.len());
        // 连一条都塞不下：整块不注入
        assert!(
            threads_block_with(&vault, book, "苏菲，你答应过什么？", head_len + 1, true).is_none()
        );
        let _ = std::fs::remove_dir_all(&p);
    }
}

#[cfg(test)]
mod b4_relation_tests {
    use super::*;

    fn temp_vault(tag: &str) -> (zhuo_memory::Vault, std::path::PathBuf) {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_rel_lore_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        let vault = zhuo_memory::Vault::new(&p);
        vault.ensure().unwrap();
        (vault, p)
    }

    #[test]
    fn relations_block_requires_both_names_and_only_words() {
        let (vault, p) = temp_vault("pair");
        let book = "书";
        vault
            .append_relation(
                book,
                "苏菲",
                "陆山君",
                &[
                    ("信任".into(), "高".into()),
                    ("依赖".into(), "中".into()),
                    ("愧疚".into(), "低".into()),
                ],
                "2026-12-17",
            )
            .unwrap();
        vault
            .append_relation(
                book,
                "苏菲",
                "师父",
                &[("敬畏".into(), "高".into())],
                "2026-12-10",
            )
            .unwrap();

        // 开关关：永不注入
        assert!(relations_block_with(&vault, book, "苏菲和陆山君", 800, false).is_none());
        // 只出现一个人：不触发
        assert!(relations_block_with(&vault, book, "苏菲今天去哪了", 800, true).is_none());
        assert!(relations_block_with(&vault, book, "陆山君今天去哪了", 800, true).is_none());
        // 一对都出现：只出这一对的描述词，不出另一对
        let block = relations_block_with(&vault, book, "苏菲，陆山君问你呢", 800, true).unwrap();
        assert!(block.starts_with(RELATIONS_BLOCK_HEAD), "{block}");
        assert!(
            block.contains("- 苏菲 ↔ 陆山君：信任(高)、依赖(中)、愧疚(低)"),
            "{block}"
        );
        assert!(!block.contains("师父"), "没出现这一对不注入：{block}");
        // 不带日期、不带旧行（只注入描述词，不注入来龙去脉）
        assert!(!block.contains("2026"), "不注入日期来龙去脉：{block}");
        assert_eq!(block.matches('(').count(), 3);

        // 另一对两人都出现才触发
        let other = relations_block_with(&vault, book, "苏菲和师父", 800, true).unwrap();
        assert!(other.contains("苏菲 ↔ 师父：敬畏(高)"), "{other}");
        assert!(!other.contains("陆山君"), "{other}");
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn relations_block_caps_words_at_six_and_whole_lines() {
        let (vault, p) = temp_vault("cap");
        let book = "书";
        let words: Vec<(String, String)> = vec![
            ("信任".into(), "高".into()),
            ("依赖".into(), "中".into()),
            ("愧疚".into(), "低".into()),
            ("亲近".into(), "高".into()),
            ("敬畏".into(), "中".into()),
            ("戒备".into(), "中".into()),
            ("怜悯".into(), "低".into()),
            ("恐惧".into(), "低".into()),
        ];
        vault
            .append_relation(book, "苏菲", "陆山君", &words, "2026-12-17")
            .unwrap();
        vault
            .append_relation(
                book,
                "苏菲",
                "林夏",
                &[("敌意".into(), "高".into())],
                "2026-12-10",
            )
            .unwrap();

        let block = relations_block_with(&vault, book, "苏菲和陆山君还有林夏", 800, true).unwrap();
        let first = block.lines().nth(1).unwrap();
        assert_eq!(first.matches('(').count(), 6, "一对最多 6 个词：{first}");
        assert_eq!(block.lines().count(), 3, "标题 + 两对：{block}");

        // 整行切：只够第一行就只留第一行，不留半行
        let head = RELATIONS_BLOCK_HEAD.chars().count();
        let cut = relations_block_with(
            &vault,
            book,
            "苏菲和陆山君还有林夏",
            head + 1 + first.chars().count(),
            true,
        )
        .unwrap();
        assert_eq!(cut.lines().count(), 2, "{cut}");
        assert!(
            cut.lines()
                .all(|l| !l.ends_with('：') && l.chars().count() > 2),
            "{cut}"
        );
        assert!(
            relations_block_with(&vault, book, "苏菲和陆山君还有林夏", head + 1, true).is_none()
        );
        let _ = std::fs::remove_dir_all(&p);
    }
}

#[cfg(test)]
mod d5_preference_tests {
    use super::*;

    fn temp_vault(tag: &str) -> (zhuo_memory::Vault, std::path::PathBuf) {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_pref_lore_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        let vault = zhuo_memory::Vault::new(&p);
        vault.ensure().unwrap();
        (vault, p)
    }

    fn write_pref_note(vault: &zhuo_memory::Vault, book: &str, text: &str) {
        let dir = vault.book_dir(book).join("设定");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("偏好.md"), text).unwrap();
    }

    #[test]
    fn off_by_default_returns_none() {
        let (vault, p) = temp_vault("off");
        write_pref_note(&vault, "书A", "- 回答要短\n");
        assert!(preferences_block_with(&vault, "书A", PREFERENCES_MAX_CHARS, false).is_none());
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn missing_note_returns_none() {
        let (vault, p) = temp_vault("missing");
        assert!(preferences_block_with(&vault, "书A", PREFERENCES_MAX_CHARS, true).is_none());
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn collects_bullet_lines_only() {
        let (vault, p) = temp_vault("bullets");
        write_pref_note(
            &vault,
            "书A",
            "---\ntype: entity\nname: 偏好\n---\n# 偏好\n## 记忆\n- 回答要短\n- 用白话解释\n正文段落不算偏好\n",
        );
        let block = preferences_block_with(&vault, "书A", PREFERENCES_MAX_CHARS, true).unwrap();
        assert!(block.starts_with(PREFERENCES_BLOCK_HEAD));
        assert!(block.contains("- 回答要短"));
        assert!(block.contains("- 用白话解释"));
        assert!(!block.contains("正文段落"), "{block}");
        assert_eq!(block.lines().count(), 3, "{block}");
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn whole_line_cuts_and_empty_is_none() {
        let (vault, p) = temp_vault("cut");
        write_pref_note(&vault, "书A", "- 第一条\n- 第二条\n- 第三条\n");
        // 只放得下标题 + 一条
        let head = PREFERENCES_BLOCK_HEAD.chars().count();
        let one =
            preferences_block_with(&vault, "书A", head + 1 + "- 第一条".chars().count(), true)
                .unwrap();
        assert_eq!(one.lines().count(), 2, "{one}");
        // 一条都放不下
        assert!(preferences_block_with(&vault, "书A", head + 1, true).is_none());
        // 空文件也没有块
        write_pref_note(&vault, "书A", "# 偏好\n");
        assert!(preferences_block_with(&vault, "书A", PREFERENCES_MAX_CHARS, true).is_none());
        let _ = std::fs::remove_dir_all(&p);
    }
}

#[cfg(test)]
mod d1_graph_tests {
    use super::*;

    fn temp_vault(tag: &str) -> (zhuo_memory::Vault, std::path::PathBuf) {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_graph_lore_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        let vault = zhuo_memory::Vault::new(&p);
        vault.ensure().unwrap();
        (vault, p)
    }

    fn build_book(vault: &zhuo_memory::Vault, book: &str) {
        vault
            .append_entity_fact(book, "角色", "苏菲", "[身份] 苏菲 是 学徒 #角色")
            .unwrap();
        vault
            .append_entity_fact(book, "角色", "陆山君", "[身份] 陆山君 是 剑修 #角色")
            .unwrap();
        vault
            .append_relation(
                book,
                "苏菲",
                "陆山君",
                &[("信任".into(), "高".into())],
                "2026-12-29",
            )
            .unwrap();
        let body_dir = vault.book_dir(book).join("正文");
        std::fs::create_dir_all(&body_dir).unwrap();
        let body = format!(
            "---\ntype: chat\nbook: \"{book}\"\ncard: \"苏菲\"\nrelations:\n  relates_to: [\"[[陆山君]]\"]\n---\n\n# 第一卷\n"
        );
        std::fs::write(body_dir.join("卷1.md"), body).unwrap();
        vault.rebuild_graph(book).unwrap();
    }

    #[test]
    fn graph_block_is_opt_in_and_follows_message() {
        let (vault, p) = temp_vault("g1");
        build_book(&vault, "书A");
        assert!(
            graph_block_with(&vault, "书A", "苏菲", 800, false).is_none(),
            "关着必须没有"
        );
        let block = graph_block_with(&vault, "书A", "苏菲今天怎么样", 800, true).unwrap();
        assert!(block.starts_with("【图谱】"), "{block}");
        assert!(block.contains("苏菲"), "{block}");
        assert!(block.contains("陆山君"), "{block}");
        // 关系账本的词带上（信任 高）
        assert!(block.contains("信任"), "{block}");
        // 没提到实体就没有块；没有快照的书也没有块
        assert!(graph_block_with(&vault, "书A", "今天天气不错", 800, true).is_none());
        assert!(graph_block_with(&vault, "没这本书", "苏菲", 800, true).is_none());
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn graph_block_respects_budget_whole_lines() {
        let (vault, p) = temp_vault("g2");
        build_book(&vault, "书A");
        let head = GRAPH_BLOCK_HEAD.chars().count();
        assert!(graph_block_with(&vault, "书A", "苏菲", head + 1, true).is_none());
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn rules_block_only_fires_when_condition_hits_message() {
        let (vault, p) = temp_vault("r1");
        let book = "书A";
        vault
            .append_rules(
                book,
                &[
                    ("苏菲提到妹妹".into(), "她变得沉默".into()),
                    ("雪夜里".into(), "气温骤降".into()),
                ],
            )
            .unwrap();
        // 开关关：永远不注入
        assert!(rules_block_with(&vault, book, "苏菲提到妹妹了", 800, false).is_none());
        // 没踩条件：不注入
        assert!(rules_block_with(&vault, book, "今天天气不错", 800, true).is_none());
        // 踩到「妹妹」：只带命中那条，最多 2 条
        let block = rules_block_with(&vault, book, "你妹妹最近怎么样", 800, true).unwrap();
        assert!(block.starts_with(RULES_BLOCK_HEAD), "{block}");
        assert!(block.contains("苏菲提到妹妹 → 她变得沉默"), "{block}");
        assert!(!block.contains("气温骤降"), "没踩到的规则不该带：{block}");
        // 预算卡在标题内：没有
        let head = RULES_BLOCK_HEAD.chars().count();
        assert!(rules_block_with(&vault, book, "妹妹", head + 1, true).is_none());
        let _ = std::fs::remove_dir_all(&p);
    }
}
