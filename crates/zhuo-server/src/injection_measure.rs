//! 注入块 token 估算的**实测**偏差（nightly）。
//!
//! 为什么单独量：校准用的是整库语料（148 条长文本），但真正要卡预算的是
//! 「注入块」这一种文本——短、中文为主、每条 ≤120 字、整块 ≤700 字。
//! 长文本上的偏差分布不能直接套到注入块上，所以把真实注入块导出来，
//! 交给 llama.cpp 的 `/tokenize` 逐块量，和 Rust 侧估算对比。
//!
//! 产物：`target/injected_blocks.json`，由 `tools/token-calibration/check_blocks.py`
//! 拿去打 `/tokenize` 出偏差表。
//!
//! 只读测量：真实库拷到临时目录再跑，不动用户自己的库。

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::lore_injector::retrieval_block_with_stats;

/// 回放语料（与 zhuo-memory 侧的回放测试同一份）。
const FIXTURE_JSON: &str = include_str!("../../zhuo-memory/tests/fixtures/replay_corpus.json");

#[derive(Deserialize)]
struct Fixture {
    card_name: String,
    memories: Vec<MemEntry>,
    lore: Vec<LoreEntryFx>,
    body: BodyFx,
    positives: Vec<Positive>,
}

#[derive(Deserialize)]
struct MemEntry {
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
    question: String,
}

/// 一块注入块的测量结果。
#[derive(serde::Serialize)]
struct BlockMeasurement {
    id: String,
    question: String,
    /// Rust 侧估的 token 数
    estimate: usize,
    /// 块字符数
    chars: usize,
    /// 参与装配的命中条数
    hits: usize,
    /// 因超预算被丢掉的条数
    dropped: usize,
    /// 块正文（拿去打 /tokenize）
    text: String,
}

#[test]
#[ignore = "nightly：量注入块 token 估算偏差，要 llama.cpp /tokenize 在跑"]
fn injected_block_token_estimate_is_measured() {
    let fx: Fixture = serde_json::from_str(FIXTURE_JSON).expect("回放语料 JSON 应能解析");

    let mut blocks: Vec<BlockMeasurement> = Vec::new();

    // ---------- A：固定语料（与回放门禁同一套）----------
    {
        let store = zhuo_memory::MemoryStore::open_in_memory().expect("打开内存库");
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
        let chunks = zhuo_memory::vault::chunk_chat_markdown(
            &fx.body.markdown,
            &fx.card_name,
            &fx.body.book,
            &fx.body.path,
        );
        zhuo_memory::VaultRepo::replace_chunks(conn, &fx.card_name, &chunks).expect("写入正文分块");

        for p in &fx.positives {
            let hits = zhuo_memory::search_prompt_context(conn, &fx.card_name, &p.question)
                .expect("检索不应出错");
            if let Some(b) = retrieval_block_with_stats(&hits) {
                blocks.push(measure(p, &b));
            }
        }
    }

    // ---------- B：真实库（拷到临时目录）----------
    {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .expect("仓库根目录");
        let data = root.join("data");
        if !data.join("global").join("zhuo-global.db").exists() {
            println!("真实库不存在，跳过真实语料那一半");
        } else {
            let tmp =
                std::env::temp_dir().join(format!("zhuo_block_measure_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&tmp);
            copy_dir(&data, &tmp).expect("拷贝数据目录");
            let layout = zhuo_memory::Layout::new(&tmp);
            let hub =
                zhuo_memory::StoreHub::open(layout, &tmp.join("zhuo.db")).expect("打开数据目录");
            // 正文分块索引可能还没建，先建一遍
            let _ = hub.rebuild_vault_index();
            for p in &fx.positives {
                let hits = hub
                    .global()
                    .search_prompt_context(&fx.card_name, &p.question)
                    .expect("检索不应出错");
                if let Some(b) = retrieval_block_with_stats(&hits) {
                    blocks.push(measure(p, &b));
                }
            }
            let _ = std::fs::remove_dir_all(&tmp);
        }
    }

    assert!(
        !blocks.is_empty(),
        "一块都没测到：检索没出结果，或注入块渲染成了空"
    );

    // 预算硬顶：实测每一块都必须守得住（不是估的，是数出来的）
    for b in &blocks {
        assert!(
            b.chars <= crate::lore_injector::MAX_RETRIEVAL_CHARS,
            "[{}] 注入块 {} 字，超了字符硬顶",
            b.id,
            b.chars
        );
        assert!(
            b.estimate <= crate::lore_injector::MAX_RETRIEVAL_TOKENS,
            "[{}] 注入块估 {} token，超了 token 硬顶",
            b.id,
            b.estimate
        );
    }

    let max_chars = blocks.iter().map(|b| b.chars).max().unwrap_or(0);
    let max_est = blocks.iter().map(|b| b.estimate).max().unwrap_or(0);
    let dropped_total: usize = blocks.iter().map(|b| b.dropped).sum();
    println!("\n=== 注入块测量 ===");
    println!("  块数：{}", blocks.len());
    println!(
        "  最大字符数：{max_chars}（硬顶 {}）",
        crate::lore_injector::MAX_RETRIEVAL_CHARS
    );
    println!(
        "  最大估算 token：{max_est}（硬顶 {}）",
        crate::lore_injector::MAX_RETRIEVAL_TOKENS
    );
    println!("  因预算被丢掉的条目：{dropped_total} 条");

    // 写到仓库根的 target/：本 crate 在 crates/zhuo-server，根在上面两层
    let out: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("仓库根目录")
        .join("target")
        .join("injected_blocks.json");
    std::fs::create_dir_all(out.parent().expect("target 目录")).expect("建 target 目录");
    std::fs::write(
        &out,
        serde_json::to_string_pretty(&blocks).expect("序列化测量结果"),
    )
    .expect("写测量结果");
    println!("  已导出：{}", out.display());
    println!("  下一步：python tools/token-calibration/check_blocks.py");
}

fn measure(p: &Positive, b: &crate::lore_injector::RetrievalBlock) -> BlockMeasurement {
    BlockMeasurement {
        id: p.id.clone(),
        question: p.question.clone(),
        estimate: zhuo_memory::tokens::estimate_tokens(&b.text),
        chars: b.text.chars().count(),
        hits: b.hits,
        dropped: b.dropped,
        text: b.text.clone(),
    }
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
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
