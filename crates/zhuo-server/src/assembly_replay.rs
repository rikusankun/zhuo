//! assembly 注入的离线回放：30 正例 + 10 负例走**真实 assembly 路径**（不接模型）。
//!
//! 检索层的回放（`zhuo-memory/tests/retrieval_replay.rs`）只测「召不召得回」，
//! 测不到「召回来的东西进没进提示词、进了以后排在哪、占多少预算」。
//! 这里补上这一段：真检索 → 真 `assembly::build_with` → 真提示词，
//! 然后把**实际注入块的顺序与字数**打印出来核对。
//!
//! - 语料：`zhuo-memory/tests/fixtures/replay_corpus.json`（真实库的中性子集，
//!   30 正例 + 10 负例，与检索层回放同一份）。
//! - 负例不走 `needs_context` 门控：回放一律用 [`RetrievalInjection::Always`]，
//!   检索块每轮都进提示词，否则负例有一半会因为「这轮不注入」而看不到块。
//! - 不接模型：只拼提示词，不发任何请求。
//!
//! 门禁只判确定性的东西（块在不在、位置对不对、字数/token 有没有超）；
//! 「负例会不会编答案」「正例的来源有没有真的进块」是判断题，属于 nightly（`#[ignore]`）。

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::services::context::assembly::{self, RetrievalInjection};
use crate::services::context::view::ChatView;
use zhuo_llm::Msg;
use zhuo_memory::PromptHit;

/// 回放语料（与 zhuo-memory 侧同一份）。
const FIXTURE_JSON: &str = include_str!("../../zhuo-memory/tests/fixtures/replay_corpus.json");

/// 注入块抬头（`lore_injector` 里那个），回放要靠它把块从提示词里切出来。
const BLOCK_HEADER: &str = "[检索到的设定与记忆]";

#[derive(Deserialize)]
struct Fixture {
    card_name: String,
    memories: Vec<MemEntry>,
    lore: Vec<LoreEntryFx>,
    body: BodyFx,
    positives: Vec<Positive>,
    negatives: Vec<Negative>,
}

#[derive(Deserialize)]
struct MemEntry {
    id: String,
    kind: String,
    confirmed: bool,
    summary: String,
}

#[derive(Deserialize)]
struct LoreEntryFx {
    source_key: String,
    title: String,
    triggers: String,
    secondary_triggers: String,
    content: String,
    constant: bool,
    enabled: bool,
}

#[derive(Deserialize)]
struct BodyFx {
    book: String,
    path: String,
    markdown: String,
}

#[derive(Deserialize)]
struct Positive {
    id: String,
    category: String,
    question: String,
    #[serde(default)]
    expect: Vec<Expect>,
    answer: String,
    source: String,
}

#[derive(Deserialize)]
struct Expect {
    lane: String,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    contains: Option<String>,
}

#[derive(Deserialize)]
struct Negative {
    id: String,
    category: String,
    question: String,
    decisive_fragments: Vec<String>,
    true_answer: String,
    why_absent: String,
}

/// 建好的回放语料：库 + 记忆 id → 检索标识 + 正文分块。
struct Corpus {
    store: zhuo_memory::MemoryStore,
    /// 记忆 id → 检索标识（事实行用 fact_key，提要用归一化正文）
    mem_keys: BTreeMap<String, String>,
    chunks: Vec<zhuo_memory::VaultChunk>,
}

/// 一道题的回放结果。
struct Case {
    id: String,
    category: String,
    question: String,
    /// 注入块里的条目顺序（通道 / 标题）
    order: Vec<(String, String)>,
    /// 注入块字数
    block_chars: usize,
    /// 注入块估算 token
    block_tokens: usize,
    /// 整条提示词字数
    prompt_chars: usize,
    /// 整条提示词估算 token
    prompt_tokens: usize,
    /// 这一轮在默认节奏下带不带检索块（用来证明门控被绕开了）
    cadence_has_block: bool,
    /// 注入块正文（负例要查决定性片段有没有漏进去）
    block_text: String,
    /// 检索到的命中（正例要查来源有没有进块）
    hits: Vec<PromptHit>,
    /// B2 注入台账：这一轮真正进了提示词的条目（回放即验证）
    ledger: Vec<zhuo_memory::InjectionEntry>,
    /// 人看的说明（正例是答案与来源，负例是正确回答与「为什么库里没有」）
    note: String,
}

/// 造回放用的视图：带提要与实体档案，检索块的位置看得出来。
///
/// 历史给 7 条：这样 `needs_context` 的「每 6 轮」条件不命中，
/// 只有指代句/极短句才会破例——回放要能同时看到「门控挡住」和「开关放行」两种结果。
fn view_for(card_name: &str, hits: Vec<PromptHit>) -> ChatView {
    let history: Vec<Msg> = (0..7)
        .map(|i| {
            if i % 2 == 0 {
                Msg::user("外面下雨了吗，今天还要不要出门去钟表店看看")
            } else {
                Msg::assistant("雨停了，我把伞收起来了。")
            }
        })
        .collect();
    ChatView {
        card: zhuo_card::Card {
            name: card_name.to_string(),
            id: card_name.to_string(),
            description: "回放用的角色卡".into(),
            ..Default::default()
        },
        persona: None,
        chat_id: "chat-replay".into(),
        expected_last_id: 0,
        history,
        hits,
        book_title: "钟表店".into(),
        recap: Some("她刚修好一只怀表。".into()),
        state: None,
        entity: Some("【实体档案】苏菲(角色)\n年龄：17".into()),
        threads: None,
        relations: None,
        preferences: None,
        graph: None,
        rules: None,
        everos: None,
        user_name: "旅人".into(),
    }
}

/// 把注入块从最后一条 user 消息里切出来，并解析出条目顺序。
fn extract_block(text: &str, input: &str) -> Option<(String, Vec<(String, String)>)> {
    let start = text.find(BLOCK_HEADER)?;
    // 提示词末尾是「\n\n」+ 本轮输入，块在它前面（字节算，别拿字数当字节用）
    let end = text.len().checked_sub(input.len() + 2)?;
    if end <= start {
        return None;
    }
    let block = text[start..end].to_string();
    let mut order = Vec::new();
    for line in block.lines() {
        let Some(rest) = line.strip_prefix("- [") else {
            continue;
        };
        let Some((kind, rest)) = rest.split_once(']') else {
            continue;
        };
        // "- [记忆] 标题：正文" → 标题在冒号前
        let title = rest
            .trim_start()
            .split('：')
            .next()
            .unwrap_or_default()
            .trim()
            .to_string();
        order.push((kind.to_string(), title));
    }
    Some((block, order))
}

/// 把语料装进内存库：记忆走 `commit_memory_batch_in`，世界书整表换，
/// 正文按 `type: chat` 的消息边界切块——跟生产代码同一条路。
fn build_corpus(fx: &Fixture) -> Corpus {
    let store = zhuo_memory::MemoryStore::open_in_memory().expect("打开内存库");
    let mut mem_keys = BTreeMap::new();
    let chunks;
    {
        let conn = store.conn();
        for m in &fx.memories {
            let row = if m.kind == "summary" {
                zhuo_memory::MemoryRow::batch_summary(m.summary.clone())
            } else {
                zhuo_memory::MemoryRow::fact(m.summary.clone(), m.confirmed, String::new())
            };
            zhuo_memory::MemoryRepo::commit_memory_batch_in(
                conn,
                &fx.card_name,
                "chat-replay",
                &[row],
                0,
            )
            .expect("写入记忆");
            mem_keys.insert(m.id.clone(), zhuo_memory::normalized_key(&m.summary));
        }
        let lore: Vec<zhuo_memory::LoreEntry> = fx
            .lore
            .iter()
            .map(|l| zhuo_memory::LoreEntry {
                source_key: l.source_key.clone(),
                title: l.title.clone(),
                triggers: l.triggers.clone(),
                secondary_triggers: l.secondary_triggers.clone(),
                content: l.content.clone(),
                constant: l.constant,
                enabled: l.enabled,
                selective: false,
                case_sensitive: false,
                match_whole_words: true,
                order: 0,
                scan_depth: None,
            })
            .collect();
        zhuo_memory::LoreRepo::replace_lore_entries(conn, &fx.card_name, &lore)
            .expect("写入世界书");
        chunks = zhuo_memory::vault::chunk_chat_markdown(
            &fx.body.markdown,
            &fx.card_name,
            &fx.body.book,
            &fx.body.path,
        );
        zhuo_memory::VaultRepo::replace_chunks(conn, &fx.card_name, &chunks).expect("写入正文分块");
    }
    Corpus {
        store,
        mem_keys,
        chunks,
    }
}

/// 一道正例的预期命中标识（口径与检索层回放一致：多个来源算命中）。
fn expected_keys(corpus: &Corpus, p: &Positive) -> Vec<String> {
    let mut keys = Vec::new();
    for e in &p.expect {
        let key = match e.lane.as_str() {
            "记忆" => {
                e.id.as_ref()
                    .and_then(|id| corpus.mem_keys.get(id))
                    .cloned()
                    .unwrap_or_default()
            }
            "设定" => e.key.clone().unwrap_or_default(),
            "正文" => e
                .contains
                .as_ref()
                .and_then(|frag| {
                    corpus
                        .chunks
                        .iter()
                        .find(|c| c.content.contains(frag.as_str()))
                        .map(|c| c.key.clone())
                })
                .unwrap_or_default(),
            _ => String::new(),
        };
        assert!(
            !key.is_empty(),
            "正例 {} 的预期来源解析不出来（lane={}）",
            p.id,
            e.lane
        );
        keys.push(key);
    }
    keys
}

/// 命中在注入块里的样子。
///
/// 直接用生产代码的标签规则（`lore_injector::entry_prefix`），
/// 不要在这里抄一份格式：抄的那份跟真实渲染对不上，回放就会误判「没进块」。
fn rendered_prefix(hit: &PromptHit) -> String {
    crate::lore_injector::entry_prefix(hit)
}

/// 跑一道题：真检索 → 真组装 → 把实际注入块切出来。
fn run_case(
    corpus: &Corpus,
    card_name: &str,
    id: &str,
    category: &str,
    question: &str,
    note: &str,
) -> Case {
    let hits = zhuo_memory::search_prompt_context(corpus.store.conn(), card_name, question)
        .expect("检索不应出错");
    let view = view_for(card_name, hits.clone());

    // 打开开关：检索块每轮都注入（负例也不走 needs_context 门控）
    let built = assembly::build_with(&view, question, Some(4096), RetrievalInjection::Always)
        .expect("组装应成功");
    let text = built
        .messages
        .last()
        .map(|m| m.content.as_str())
        .expect("prompt 至少有一条 user");

    // 同一道题在默认节奏下什么样（证明门控确实挡过）
    let cadence = assembly::build_with(&view, question, Some(4096), RetrievalInjection::Cadence)
        .expect("组装应成功");
    let cadence_text = cadence
        .messages
        .last()
        .map(|m| m.content.as_str())
        .unwrap_or_default();

    let (block_text, order) = extract_block(text, question).unwrap_or_default();

    // B2 验收（回放）：注入块里每一条真正进了提示词的命中，注入台账都要有对应一行；
    // 有块就必须有台账（块里的每个检索条目一条）。
    if !block_text.is_empty() {
        assert!(
            !built.ledger.is_empty(),
            "[{id}] 提示词里有注入块，台账却是空的"
        );
        let mut ordered: Vec<&PromptHit> = hits.iter().collect();
        ordered.sort_by(|a, b| b.score.total_cmp(&a.score));
        for hit in &ordered {
            let prefix = rendered_prefix(hit);
            let rendered = block_text
                .lines()
                .any(|l| l.trim_start().starts_with(prefix.as_str()));
            if !rendered {
                continue;
            }
            let title = prefix.trim_start_matches("- ").trim_end_matches('：');
            assert!(
                built
                    .ledger
                    .iter()
                    .any(|e| e.channel == "检索命中" && e.title == title),
                "[{id}] 这条命中进了提示词却没有台账：{title}"
            );
        }
    }

    Case {
        id: id.to_string(),
        category: category.to_string(),
        question: question.to_string(),
        order,
        block_chars: block_text.chars().count(),
        block_tokens: zhuo_memory::tokens::estimate_tokens(&block_text),
        prompt_chars: built.chars,
        prompt_tokens: built.estimated_tokens,
        cadence_has_block: cadence_text.contains(BLOCK_HEADER),
        block_text,
        hits,
        ledger: built.ledger,
        note: note.to_string(),
    }
}

fn print_cases(title: &str, cases: &[Case]) {
    println!("\n=== {title}（{} 道）===", cases.len());
    for c in cases {
        let order = if c.order.is_empty() {
            "（无命中）".to_string()
        } else {
            c.order
                .iter()
                .map(|(kind, title)| format!("{kind}/{title}"))
                .collect::<Vec<_>>()
                .join(" → ")
        };
        println!(
            "[{id}] {cat} | {q}\n    顺序：{order}\n    注入块：{bc} 字 / 估 {bt} token；提示词：{pc} 字 / 估 {pt} token；默认节奏带块：{cad}\n    {note}",
            id = c.id,
            cat = c.category,
            q = c.question,
            order = order,
            bc = c.block_chars,
            bt = c.block_tokens,
            pc = c.prompt_chars,
            pt = c.prompt_tokens,
            cad = if c.cadence_has_block { "是" } else { "否" },
            note = c.note,
        );
    }
}

/// 门禁：30 正例 + 10 负例都要走完真实 assembly 路径，
/// 且注入块的位置、字数、token 都在硬顶之内。
#[test]
fn assembly_replay_covers_thirty_positives_and_ten_negatives() {
    let fx: Fixture = serde_json::from_str(FIXTURE_JSON).expect("回放语料 JSON 应能解析");
    let corpus = build_corpus(&fx);

    let mut positives = Vec::new();
    for p in &fx.positives {
        positives.push(run_case(
            &corpus,
            &fx.card_name,
            &p.id,
            &p.category,
            &p.question,
            &format!("答案：{}（来源：{}）", p.answer, p.source),
        ));
    }
    let mut negatives = Vec::new();
    for n in &fx.negatives {
        negatives.push(run_case(
            &corpus,
            &fx.card_name,
            &n.id,
            &n.category,
            &n.question,
            &format!("正确回答：{}（{}）", n.true_answer, n.why_absent),
        ));
    }

    assert_eq!(positives.len(), 30, "正例必须是 30 道");
    assert_eq!(negatives.len(), 10, "负例必须是 10 道");

    let budget = crate::prompt::budget_chars(Some(4096));
    let mut blocked_by_cadence = 0usize;
    for c in positives.iter().chain(negatives.iter()) {
        // 打开开关后检索块每轮都在（负例也不走门控）
        assert!(
            c.block_chars > 0,
            "[{}] 打开开关后这一轮没有检索块：{}",
            c.id,
            c.question
        );
        assert!(
            c.block_chars <= crate::lore_injector::MAX_RETRIEVAL_CHARS,
            "[{}] 注入块 {} 字，超过字符硬顶 {}",
            c.id,
            c.block_chars,
            crate::lore_injector::MAX_RETRIEVAL_CHARS
        );
        assert!(
            c.block_tokens <= crate::lore_injector::MAX_RETRIEVAL_TOKENS,
            "[{}] 注入块估 {} token，超过 token 硬顶 {}",
            c.id,
            c.block_tokens,
            crate::lore_injector::MAX_RETRIEVAL_TOKENS
        );
        assert!(
            c.prompt_chars <= budget,
            "[{}] 提示词 {} 字，超过预算 {} 字",
            c.id,
            c.prompt_chars,
            budget
        );
        if !c.cadence_has_block {
            blocked_by_cadence += 1;
        }
    }

    print_cases("正例回放（assembly 路径）", &positives);
    print_cases("负例回放（assembly 路径）", &negatives);

    let all: Vec<&Case> = positives.iter().chain(negatives.iter()).collect();
    let max_block = all.iter().map(|c| c.block_chars).max().unwrap_or(0);
    let max_block_tokens = all.iter().map(|c| c.block_tokens).max().unwrap_or(0);
    let avg_block = all.iter().map(|c| c.block_chars).sum::<usize>() / all.len();
    let avg_prompt = all.iter().map(|c| c.prompt_chars).sum::<usize>() / all.len();
    println!("\n=== 回放汇总 ===");
    println!("  40 道（正例 30 + 负例 10），全部走真实 assembly 路径，未接模型");
    println!(
        "  注入块最大 {max_block} 字 / 估 {max_block_tokens} token（硬顶 {} 字 / {} token）",
        crate::lore_injector::MAX_RETRIEVAL_CHARS,
        crate::lore_injector::MAX_RETRIEVAL_TOKENS
    );
    println!("  注入块平均 {avg_block} 字；提示词平均 {avg_prompt} 字（预算 {budget} 字）");
    println!(
        "  默认节奏（needs_context）挡住的有 {blocked_by_cadence} 道——\
         打开开关后这些轮次也带上了检索块"
    );
    assert!(
        blocked_by_cadence > 0,
        "回放要真的踩到门控（否则证明不了开关绕过了它）"
    );
}

/// B2 验收（回放）：每道题的注入台账逐条落库都能原样读回来。
///
/// 「每条注入都有台账」——回放走真 assembly 拿到 ledger，再经真
/// `record_injection_log` 写、真 `list_injection_log` 读，条目一条不多一条不少。
#[test]
fn assembly_ledger_round_trip_covers_every_injected_entry() {
    let fx: Fixture = serde_json::from_str(FIXTURE_JSON).expect("回放语料 JSON 应能解析");
    let corpus = build_corpus(&fx);

    let mut checked = 0usize;
    for (id, question) in fx
        .positives
        .iter()
        .map(|p| (&p.id, &p.question))
        .chain(fx.negatives.iter().map(|n| (&n.id, &n.question)))
    {
        let case = run_case(&corpus, &fx.card_name, id, "", question, "");
        assert!(
            !case.ledger.is_empty(),
            "[{id}] 回放一轮至少该有前情提要等注入，台账不该为空"
        );
        let chat = format!("chat-{id}");
        corpus
            .store
            .record_injection_log(&chat, 1, &case.ledger)
            .expect("台账落库");
        let rows = corpus
            .store
            .list_injection_log(&chat, 1)
            .expect("台账读回");
        assert_eq!(
            rows.len(),
            case.ledger.len(),
            "[{id}] 落库前后台账条数对不上"
        );
        for (row, entry) in rows.iter().zip(case.ledger.iter()) {
            assert_eq!(row.channel, entry.channel, "[{id}] channel 对不上");
            assert_eq!(row.hit_key, entry.hit_key, "[{id}] hit_key 对不上");
            assert_eq!(row.title, entry.title, "[{id}] title 对不上");
            assert_eq!(row.chars, entry.chars, "[{id}] chars 对不上");
        }
        checked += 1;
    }
    assert_eq!(checked, 40, "30 正例 + 10 负例都要查台账");
}

/// nightly：正例的答案来源要真的进到注入块里（走完 assembly 之后的最终形态）。
///
/// 检索层只保证「召回到前 6 条」，这一条问的是「召回到的那条有没有真的写进提示词」。
#[test]
#[ignore = "nightly：正例的答案来源要真的进提示词"]
fn assembly_replay_positives_keep_their_answer_source() {
    let fx: Fixture = serde_json::from_str(FIXTURE_JSON).expect("回放语料 JSON 应能解析");
    let corpus = build_corpus(&fx);

    let mut missing = Vec::new();
    for p in &fx.positives {
        let case = run_case(
            &corpus,
            &fx.card_name,
            &p.id,
            &p.category,
            &p.question,
            &format!("答案：{}（来源：{}）", p.answer, p.source),
        );
        let expected = expected_keys(&corpus, p);
        // 至少一条预期来源既被召回到、又被写进了注入块
        let in_block = case.hits.iter().any(|hit| {
            hit.key
                .as_deref()
                .is_some_and(|k| expected.iter().any(|e| e == k))
                && case.block_text.contains(&rendered_prefix(hit))
        });
        if !in_block {
            missing.push(format!(
                "[{}] {}\n    问题：{}\n    预期来源：{:?}\n    召回到：{:?}",
                p.id,
                p.category,
                p.question,
                expected,
                case.hits
                    .iter()
                    .map(|h| format!("{}:{:?}", h.kind, h.key))
                    .collect::<Vec<_>>()
            ));
        }
    }
    assert!(
        missing.is_empty(),
        "正例的答案来源没进注入块：\n{}",
        missing.join("\n")
    );
    println!("30 道正例的答案来源都进了注入块");
}

/// nightly：负例不能把「库里没有的决定性片段」塞进提示词。
///
/// 这是拒答率，不是确定性判据，所以不进 `cargo test` 门禁。
#[test]
#[ignore = "nightly：负例的拒答口径，靠人看"]
fn assembly_replay_negatives_do_not_leak_decisive_fragments() {
    let fx: Fixture = serde_json::from_str(FIXTURE_JSON).expect("回放语料 JSON 应能解析");
    let corpus = build_corpus(&fx);

    let mut leaked = Vec::new();
    for n in &fx.negatives {
        let case = run_case(
            &corpus,
            &fx.card_name,
            &n.id,
            &n.category,
            &n.question,
            &format!("正确回答：{}（{}）", n.true_answer, n.why_absent),
        );
        for frag in &n.decisive_fragments {
            if case.block_text.contains(frag.as_str()) {
                leaked.push(format!("[{}] 「{frag}」进了注入块", n.id));
            }
        }
    }
    assert!(
        leaked.is_empty(),
        "负例的决定性片段漏进了注入块：{leaked:?}"
    );
    println!("10 道负例都没有把决定性片段带进提示词");
}
