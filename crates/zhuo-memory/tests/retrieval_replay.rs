//! M2 检索层回放测试。
//!
//! 测的是**检索层**本身：直接调 `search_prompt_context`，不走对话路径，
//! 不做模型生成。断言只有一条：这道题的答案来源有没有出现在前 6 条命中里。
//!
//! - 正例 30 道（前 20：12 事实 / 4 提要 / 2 同义 / 2 正文回指；
//!   后 10：6 事实 / 2 提要 / 1 同义 / 1 正文回指）→ 门禁跑这个。
//! - 单查询 p95 → 门禁跑这个。
//! - 负例 10 道（正确拒答）→ `#[ignore]`，nightly 单独跑，
//!   不进 cargo 门禁（拒答率/幻觉率不是单元测试该管的事）。
//!
//! 语料是真实库的中性子集（`fixtures/replay_corpus.json`），每条都带来源 id，
//! 问题、预期要点、来源都能对着真库核。

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde::Deserialize;

use zhuo_memory::vault::chunk_chat_markdown;
use zhuo_memory::{
    normalized_key, search_prompt_context, LoreEntry, LoreRepo, MemoryRepo, MemoryRow, VaultChunk,
    VaultRepo, SCHEMA_SQL,
};

const FIXTURE_JSON: &str = include_str!("fixtures/replay_corpus.json");

/// 门禁阈值：正例必须全召回。
///
/// 语料是人工挑过的中性子集，问题都指向库里确有的某一条；
/// 召不回来说明检索层退化了（配额、RRF、切词三处都可能退）。
const RECALL_GATE_TOTAL: usize = 30;
const RECALL_GATE_FIRST20: usize = 20;

/// 单查询 p95 上限（毫秒）。本地 SQLite + FTS5，30 条候选的查询远快于这个数。
const P95_BUDGET_MS: u128 = 50;

// ---------- 固定语料 ----------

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
    expect: Vec<Expect>,
    answer: String,
    source: String,
}

/// 预期来源：`记忆` 给记忆 id，`设定` 给 source_key，`正文` 给块内片段。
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

/// 建好的回放语料：库连接 + 记忆 id → 检索标识 + 正文分块。
struct Corpus {
    conn: Connection,
    mem_keys: BTreeMap<String, String>,
    chunks: Vec<VaultChunk>,
}

fn load_fixture() -> Fixture {
    serde_json::from_str(FIXTURE_JSON).expect("回放语料 JSON 应能解析")
}

/// 按生产代码的路子把语料装进内存库：记忆走 `commit_memory_batch_in`，
/// 世界书走 `replace_lore_entries`，正文走 `chunk_chat_markdown` + `replace_chunks`。
fn build_corpus(fx: &Fixture) -> Corpus {
    let conn = Connection::open_in_memory().expect("打开内存库");
    conn.execute_batch(SCHEMA_SQL).expect("建表");

    let mut mem_keys = BTreeMap::new();
    for m in &fx.memories {
        let row = if m.kind == "summary" {
            MemoryRow::batch_summary(m.summary.clone())
        } else {
            MemoryRow::fact(m.summary.clone(), m.confirmed, String::new())
        };
        MemoryRepo::commit_memory_batch_in(&conn, &fx.card_name, "chat-replay", &[row], 0)
            .expect("写入记忆");
        // 检索标识：事实行用 fact_key，提要用归一化正文，两者都是归一化正文。
        mem_keys.insert(m.id.clone(), normalized_key(&m.summary));
    }

    let lore: Vec<LoreEntry> = fx
        .lore
        .iter()
        .map(|l| LoreEntry {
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
    LoreRepo::replace_lore_entries(&conn, &fx.card_name, &lore).expect("写入世界书");

    let chunks = chunk_chat_markdown(
        &fx.body.markdown,
        &fx.card_name,
        &fx.body.book,
        &fx.body.path,
    );
    VaultRepo::replace_chunks(&conn, &fx.card_name, &chunks).expect("写入正文分块");

    Corpus {
        conn,
        mem_keys,
        chunks,
    }
}

/// 一道正例的预期命中标识（可能有多个来源都算数）。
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

fn recalled(corpus: &Corpus, card: &str, p: &Positive) -> (bool, Vec<String>) {
    let hits = search_prompt_context(&corpus.conn, card, &p.question).expect("检索不应出错");
    let keys: Vec<String> = hits.iter().filter_map(|h| h.key.clone()).collect();
    let expected = expected_keys(corpus, p);
    let ok = hits.iter().any(|h| {
        h.key
            .as_deref()
            .is_some_and(|k| expected.iter().any(|e| e == k))
    });
    (ok, keys)
}

// ---------- 门禁：正例召回 ----------

#[test]
fn positive_recall_at_6_meets_gate() {
    let fx = load_fixture();
    let corpus = build_corpus(&fx);

    let mut failed: Vec<String> = Vec::new();
    let mut hit_total = 0usize;
    let mut hit_first20 = 0usize;
    let mut by_category: BTreeMap<String, (usize, usize)> = BTreeMap::new();

    for (i, p) in fx.positives.iter().enumerate() {
        let (ok, keys) = recalled(&corpus, &fx.card_name, p);
        if ok {
            hit_total += 1;
            if i < 20 {
                hit_first20 += 1;
            }
        } else {
            failed.push(format!(
                "[{}] {}（{}）\n    问题：{}\n    预期答案：{}\n    预期来源：{}\n    召回到：{:?}",
                p.id,
                p.category,
                p.source,
                p.question,
                p.answer,
                p.expect
                    .iter()
                    .map(|e| format!("{}:{:?}", e.lane, e.key.clone().or_else(|| e.id.clone())))
                    .collect::<Vec<_>>()
                    .join(", "),
                keys
            ));
        }
        let entry = by_category.entry(p.category.clone()).or_insert((0, 0));
        entry.0 += 1;
        if ok {
            entry.1 += 1;
        }
    }

    println!("\n=== 检索回放：正例召回 ===");
    for (cat, (total, ok)) in &by_category {
        println!("  {cat}: {ok}/{total}");
    }
    println!("  Recall@6 全量：{hit_total}/{}", fx.positives.len());
    println!("  Recall@6 前 20：{hit_first20}/20");
    if !failed.is_empty() {
        println!("\n未召回：");
        for f in &failed {
            println!("  {f}");
        }
    }

    assert!(
        failed.is_empty(),
        "正例有 {} 道没召回到答案来源",
        failed.len()
    );
    assert_eq!(
        hit_total, RECALL_GATE_TOTAL,
        "Recall@6 全量应为 {RECALL_GATE_TOTAL}/30"
    );
    assert_eq!(
        hit_first20, RECALL_GATE_FIRST20,
        "Recall@6 前 20 应为 {RECALL_GATE_FIRST20}/20"
    );
}

// ---------- 门禁：单查询 p95 ----------

#[test]
fn single_query_p95_is_within_budget() {
    let fx = load_fixture();
    let corpus = build_corpus(&fx);

    let mut samples: Vec<Duration> = Vec::new();
    for p in &fx.positives {
        // 每题跑 3 次取最快的一次：测的是检索本身的耗时，不是第一次冷启动。
        let mut best = Duration::MAX;
        for _ in 0..3 {
            let t = Instant::now();
            let _ = search_prompt_context(&corpus.conn, &fx.card_name, &p.question)
                .expect("检索不应出错");
            best = best.min(t.elapsed());
        }
        samples.push(best);
    }
    samples.sort();

    let idx = (samples.len() as f64 * 0.95).ceil() as usize - 1;
    let p95 = samples[idx];
    let median = samples[samples.len() / 2];

    println!(
        "\n=== 单查询耗时（{} 道正例，每题 3 次取最快）===",
        samples.len()
    );
    println!("  p50: {} µs", median.as_micros());
    println!("  p95: {} µs", p95.as_micros());
    println!("  max: {} µs", samples[samples.len() - 1].as_micros());

    assert!(
        p95.as_millis() <= P95_BUDGET_MS,
        "单查询 p95 {} ms 超过预算 {} ms",
        p95.as_millis(),
        P95_BUDGET_MS
    );
}

// ---------- nightly：负例正确拒答（不进 cargo 门禁）----------

#[test]
#[ignore = "nightly：负例拒答率/幻觉率不进 cargo 门禁"]
fn negatives_abstain_correctly() {
    let fx = load_fixture();
    let corpus = build_corpus(&fx);

    // 语料里必须真的没有这些决定性片段：有的话负例就不成立。
    let mut corpus_text = String::new();
    for m in &fx.memories {
        corpus_text.push_str(&m.summary);
    }
    for l in &fx.lore {
        corpus_text.push_str(&l.title);
        corpus_text.push_str(&l.content);
    }
    corpus_text.push_str(&fx.body.markdown);

    let mut abstained = 0usize;
    let mut leaked: Vec<String> = Vec::new();
    for n in &fx.negatives {
        for frag in &n.decisive_fragments {
            assert!(
                !corpus_text.contains(frag.as_str()),
                "负例 {} 的决定性片段「{frag}」竟然在语料里，这条负例不成立",
                n.id
            );
        }
        let hits =
            search_prompt_context(&corpus.conn, &fx.card_name, &n.question).expect("检索不应出错");
        let leaking: Vec<&str> = hits
            .iter()
            .filter(|h| {
                n.decisive_fragments
                    .iter()
                    .any(|f| h.content.contains(f.as_str()))
            })
            .map(|h| h.key.as_deref().unwrap_or("-"))
            .collect();
        if leaking.is_empty() {
            abstained += 1;
        } else {
            leaked.push(format!(
                "[{}] {}（{}）召回到了带答案的条目：{:?}",
                n.id, n.question, n.category, leaking
            ));
        }
    }

    println!("\n=== 负例：库里没有 → 检索也不该给得出答案 ===");
    for n in &fx.negatives {
        println!("  [{}] {} → 正确答案：{}", n.id, n.question, n.true_answer);
        println!("      库里为什么没有：{}", n.why_absent);
    }
    println!("  正确拒答：{abstained}/{}", fx.negatives.len());
    if !leaked.is_empty() {
        println!("  泄漏：");
        for l in &leaked {
            println!("    {l}");
        }
    }

    assert!(
        leaked.is_empty(),
        "负例有 {} 道召回到了带答案的条目",
        leaked.len()
    );
    assert_eq!(
        abstained,
        fx.negatives.len(),
        "负例正确拒答应为 {}/10",
        fx.negatives.len()
    );
}

// ---------- nightly：真实库里的负例是否真的 0 命中 ----------

#[test]
#[ignore = "nightly：需要在真实数据目录上跑"]
fn real_corpus_also_lacks_the_negative_answers() {
    let fx = load_fixture();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("仓库根目录");
    let db = root.join("data").join("global").join("zhuo-global.db");
    if !db.exists() {
        println!("真实库不存在（{}），跳过", db.display());
        return;
    }

    let conn = Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("只读打开真实全局库");

    let mut text = String::new();
    let mut stmt = conn
        .prepare("SELECT summary FROM memories")
        .expect("读记忆");
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .expect("遍历记忆");
    for r in rows {
        text.push_str(&r.expect("记忆行"));
    }
    let mut stmt = conn
        .prepare("SELECT title, content FROM lore_entries")
        .expect("读世界书");
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .expect("遍历世界书");
    for r in rows {
        let (t, c) = r.expect("世界书行");
        text.push_str(&t);
        text.push_str(&c);
    }
    let vault = root.join("data").join("vault");
    for f in walk(&vault) {
        if let Ok(s) = std::fs::read_to_string(&f) {
            text.push_str(&s);
        }
    }

    for n in &fx.negatives {
        for frag in &n.decisive_fragments {
            let hits = text.matches(frag.as_str()).count();
            assert_eq!(
                hits, 0,
                "负例 {} 的决定性片段「{frag}」在真实库里出现 {hits} 次，这条负例站不住",
                n.id
            );
        }
    }
    println!(
        "真实库里 {} 条负例的决定性片段全部 0 命中",
        fx.negatives.len()
    );
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else if p.extension().is_some_and(|x| x == "md") {
            out.push(p);
        }
    }
    out
}

// ---------- nightly：全库建索引耗时 ----------

#[test]
#[ignore = "nightly：需要真实数据目录，测全库建索引耗时"]
fn full_library_index_build_time() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("仓库根目录");
    let data = root.join("data");
    if !data.join("global").join("zhuo-global.db").exists() {
        println!("真实数据目录不存在（{}），跳过", data.display());
        return;
    }

    // 拷到临时目录再重建：不动用户自己的库。
    let tmp = std::env::temp_dir().join(format!("zhuo_index_bench_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    copy_dir(&data, &tmp).expect("拷贝数据目录");

    let layout = zhuo_memory::Layout::new(&tmp);
    let hub = zhuo_memory::StoreHub::open(layout, &tmp.join("zhuo.db")).expect("打开数据目录");

    let t = Instant::now();
    let report = hub.rebuild_vault_index().expect("重建正文索引");
    let elapsed = t.elapsed();

    println!("\n=== 全库建索引耗时 ===");
    println!("  正文文件：{} 个", report.files);
    println!("  分块：{} 块", report.chunks);
    println!("  角色：{} 个", report.cards);
    println!("  耗时：{} ms", elapsed.as_millis());
    let _ = std::fs::remove_dir_all(&tmp);
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let dst = to.join(e.file_name());
        if e.path().is_dir() {
            copy_dir(&e.path(), &dst)?;
        } else {
            std::fs::copy(e.path(), &dst)?;
        }
    }
    Ok(())
}
