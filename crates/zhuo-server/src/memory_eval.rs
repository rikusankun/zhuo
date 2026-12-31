//! B0 记忆评测：三段剧本（钟表匠 / 承诺线 / 谁知道什么）+ 20 道题。
//!
//! 这不是自动化门禁，而是**尺子**：`cargo test -p zhuo-server memory_eval -- --ignored --nocapture`
//! 手动跑，每次架构改动前后各量一次，把数字抄进 `docs/进度.md`。
//!
//! 数据来源与口径：
//! - 剧本与「模型输出卡片」放在 `tests/fixtures/memory_eval/scripts.json`；
//!   卡片是固定的金标准样本，不依赖模型在线也能复现同一组基线；
//! - 题目在 `questions.json`，每道题写明必须出现 / 禁止出现的词与证据轮次；
//! - 评测走真实链路：`parse_card_with` 校验 → `memory_rows` 摊开 → SQLite 入库 →
//!   实体笔记落盘 → 题干检索实体档案 + 长期记忆 → 拼成注入上下文判分。
//!
//! 指标只有四个（最后一项含字数与耗时）：
//! 1. **错误归属率**：几道题里出现了不该出现的词（张冠李戴 / 该拒答却编了）；
//! 2. **承诺召回率**：标了 `promise` 的题，答应过的事有没有被召回到；
//! 3. **重复事实率**：同一段剧情重复抽取时，库里多出来的重复事实占比；
//! 4. **注入字数与组装耗时**：每题注入上下文的平均字数，以及本地组装耗时
//!    （真实模型的首字耗时另算——那取决于 GPU 与模型）。

use std::time::Instant;

use serde_json::Value;

use crate::services::lore::entity_block;
use crate::services::summarize::parse_card_with;
use zhuo_memory::vault::Vault;
use zhuo_memory::MemoryStore;

const SCRIPTS: &str = include_str!("../tests/fixtures/memory_eval/scripts.json");
const QUESTIONS: &str = include_str!("../tests/fixtures/memory_eval/questions.json");

/// ``cargo test -p zhuo-server memory_eval -- --ignored --nocapture`` 跑出来的基线。
#[test]
#[ignore = "评测尺子：手动跑，见 docs/进度.md 变更日志 B0 条目"]
fn memory_eval_baseline() {
    let scripts: Vec<Value> = serde_json::from_str::<Value>(SCRIPTS)
        .expect("scripts.json 解析")
        .get("scripts")
        .and_then(|x| x.as_array())
        .cloned()
        .expect("scripts 数组");
    let questions: Vec<Value> = serde_json::from_str::<Value>(QUESTIONS)
        .expect("questions.json 解析")
        .get("questions")
        .and_then(|x| x.as_array())
        .cloned()
        .expect("questions 数组");
    assert_eq!(questions.len(), 20, "固定 20 道题");
    assert_eq!(scripts.len(), 3, "固定三段剧本");
    assert!(
        questions.iter().any(|q| q["type"] == "reject"),
        "至少一道拒答题"
    );

    let mem = MemoryStore::open_in_memory().expect("内存库");
    let vault_root = std::env::temp_dir().join(format!("zhuo_eval_vault_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&vault_root);
    let vault = Vault::new(&vault_root);

    // 用户自设名：它出现在剧本里，但抽取层的 canonical_actor 会把它折成「主角」，
    // 知识库里能命中的是「陆山君」这个词本身与关键词。
    let mut attempted_facts = 0usize;
    let mut books: Vec<(String, String, String)> = Vec::new(); // (script id, card, book)
    for script in &scripts {
        let id = script["id"].as_str().unwrap_or("").to_string();
        let card = script["card"].as_str().unwrap_or("").to_string();
        let book = script["book"].as_str().unwrap_or("").to_string();
        let chat_id = script["chat_id"].as_str().unwrap_or("").to_string();
        let transcript = script["messages"]
            .as_array()
            .map(|ms| {
                ms.iter()
                    .map(|m| m["content"].as_str().unwrap_or(""))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        let rounds: i64 = script["messages"]
            .as_array()
            .and_then(|ms| ms.last())
            .and_then(|m| m["round"].as_i64())
            .unwrap_or(0);

        let mut extracted = 0usize;
        for (index, ex) in script["extractions"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let raw = serde_json::to_string(&ex["card"]).expect("卡片序列化");
            let parsed = parse_card_with(&raw, &transcript, &[]).expect("卡片应可解析");
            assert!(
                parsed.rejected.is_empty(),
                "{id} 卡片有被拦下的事实：{:?}",
                parsed.rejected
            );
            let rows =
                crate::services::summarize::memory_rows(&parsed.facts, &parsed.recap, "2026-12-18");
            // 重复跑一遍同一张卡（另一条消息号）：模拟两批窗口覆盖了同一段剧情，
            // 看库里会不会多出重复事实。
            for pass in 0..2 {
                let upto = rounds * 10 + index as i64 + pass as i64;
                mem.commit_memory_batch_in(&card, &chat_id, &rows, upto)
                    .expect("写入记忆");
            }
            attempted_facts += parsed.facts.len() * 2;
            extracted += parsed.facts.len();

            // 实体笔记落盘（与 runner 里的落盘规则一致：事件进「大事记」）
            for fact in &parsed.facts {
                let note = if fact.cat == "事件" {
                    "大事记"
                } else {
                    fact.s.as_str()
                };
                let line = zhuo_memory::freshness::auto_tag_line(
                    &format!(
                        "[{}] {} {} {} #{}",
                        fact.t, fact.s, fact.r, fact.o, fact.cat
                    ),
                    "2026-12-18",
                );
                vault
                    .append_entity_fact(&book, &fact.cat, note, &line)
                    .expect("写实体笔记");
            }
        }
        assert!(extracted > 0, "{id} 至少抽出一条事实");
        books.push((id, card, book));
    }

    // 重复事实率：库里生效的事实还有多少是重复的（按归一化 fact_key 去重）。
    // 「同一张卡跑两遍」只是压力手段——第二遍该拦的都拦了，剩下的才是真的重复。
    let (live_facts, distinct_facts): (i64, i64) = mem
        .conn()
        .query_row(
            "SELECT COUNT(*), COUNT(DISTINCT fact_key) FROM memories
             WHERE kind = 'fact' AND confirmed = 1 AND status = 'stable'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap_or((0, 0));
    let duplicate_rate = if live_facts == 0 {
        0.0
    } else {
        1.0 - (distinct_facts as f64 / live_facts as f64)
    };

    // 逐题判分
    let mut passed = 0usize;
    let mut failed: Vec<String> = Vec::new();
    let mut wrong_attr = 0usize;
    let mut wrong_attr_total = 0usize;
    let mut promise_hit = 0usize;
    let mut promise_total = 0usize;
    let mut chars_sum = 0usize;
    let mut chars_max = 0usize;
    let mut ms_sum = 0.0f64;
    for q in &questions {
        let ask = q["ask"].as_str().unwrap_or("");
        let script_id = q["script"].as_str().unwrap_or("");
        let Some((_, card, book)) = books.iter().find(|(id, _, _)| id == script_id) else {
            panic!("题目 {q:?} 指向了不存在的剧本 {script_id}");
        };
        let t0 = Instant::now();
        let entity = entity_block(&vault, book, ask, 2, 800).unwrap_or_default();
        let hits = mem.search_prompt_context(card, ask).unwrap_or_default();
        let mut context = entity;
        for hit in hits.iter().take(3) {
            context.push_str(&hit.content);
            context.push('\n');
        }
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let chars = context.chars().count();
        chars_sum += chars;
        chars_max = chars_max.max(chars);
        ms_sum += elapsed_ms;

        let must: Vec<&str> = q["must"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str())
            .collect();
        let must_not: Vec<&str> = q["must_not"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str())
            .collect();
        let missing: Vec<&str> = must
            .iter()
            .copied()
            .filter(|needle| !context.contains(needle))
            .collect();
        let forbidden: Vec<&str> = must_not
            .iter()
            .copied()
            .filter(|needle| context.contains(needle))
            .collect();
        let ok = missing.is_empty() && forbidden.is_empty();
        if ok {
            passed += 1;
        } else {
            failed.push(format!(
                "{} [{}] {} 缺={missing:?} 禁={forbidden:?}",
                q["id"].as_str().unwrap_or(""),
                q["type"].as_str().unwrap_or(""),
                ask
            ));
        }
        if !must_not.is_empty() {
            wrong_attr_total += 1;
            if !forbidden.is_empty() {
                wrong_attr += 1;
            }
        }
        if q["promise"].as_bool().unwrap_or(false) {
            promise_total += 1;
            if ok {
                promise_hit += 1;
            }
        }
    }

    let total = questions.len();
    let avg_chars = chars_sum / total.max(1);
    let avg_ms = ms_sum / total.max(1) as f64;
    let wrong_rate = if wrong_attr_total == 0 {
        0.0
    } else {
        wrong_attr as f64 / wrong_attr_total as f64
    };
    let promise_rate = if promise_total == 0 {
        0.0
    } else {
        promise_hit as f64 / promise_total as f64
    };

    println!("=== 记忆评测基线（B0）===");
    println!(
        "题目：{passed}/{total} 通过（{:.1}%）",
        passed as f64 * 100.0 / total as f64
    );
    println!(
        "错误归属率：{wrong_attr}/{wrong_attr_total} = {:.1}%",
        wrong_rate * 100.0
    );
    println!(
        "承诺召回率：{promise_hit}/{promise_total} = {:.1}%",
        promise_rate * 100.0
    );
    println!("重复事实率：{:.1}%（生效 {live_facts} 条 / 去重 {distinct_facts} 条；重复抽取两遍共尝试 {attempted_facts} 条）", duplicate_rate * 100.0);
    println!(
        "注入字数：平均 {avg_chars} 字/题，最大 {chars_max} 字；本地组装耗时平均 {avg_ms:.2} ms/题"
    );
    if !failed.is_empty() {
        println!("未通过：");
        for line in &failed {
            println!("  - {line}");
        }
    }
    let _ = std::fs::remove_dir_all(&vault_root);

    assert!(
        passed >= 12,
        "基线至少应过一半以上（当前 {passed}/{total}），过低说明评测链路本身坏了"
    );
}
