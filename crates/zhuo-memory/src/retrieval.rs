//! 检索层：多通道召回 → RRF 融合 → 通道配额。
//!
//! 三个通道各查各的 FTS 表，**分数尺度互不相同**（bm25 的大小取决于表的
//! 长度分布），直接混在一起排序没有意义。所以每个通道先按自己的 bm25 取
//! top-k，再用 RRF（Reciprocal Rank Fusion）按「名次」融合：
//!
//! ```text
//! score(d) = Σ_通道 1 / (k + rank_通道(d))    k = 60
//! ```
//!
//! RRF 只看名次不看分数，所以不需要归一化，也不会因为某张表的 bm25 尺度
//! 偏大就把另一张表的命中挤掉。
//!
//! # 配额
//!
//! 配额只有一个硬顶：**注入块总 token ≤ 600**（见 `zhuo-server::lore_injector`）。
//! 检索层返回的条数只是候选，注入块再按预算裁。
//!
//! 「默认 3 条记忆 + 2 条设定」是**典型结果**，不是上限：融合后按相关性分配，
//! 世界观问题可能吃满 3 条设定、记忆让位。

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::Connection;

use crate::repositories::lore_repo::LoreRepo;
use crate::repositories::memory_repo::MemoryRepo;
use crate::repositories::vault_repo::VaultRepo;
use crate::types::PromptHit;

/// RRF 的平滑常数：越大越迟钝，越小越「第一名通吃」。
pub const RRF_K: f64 = 60.0;
/// 每个通道先取多少条候选再融合。
pub const LANE_TOP_K: usize = 10;
/// 一次检索最多返回多少条。
pub const MAX_HITS: usize = 6;
/// 单通道最多占多少条（软配额：不让一个通道吃光全部位置）。
pub const MAX_LANE_HITS: usize = 3;
/// 正文通道最多占多少条。
pub const MAX_BODY_HITS: usize = 2;

/// 检索一次：记忆 / 世界书 / 正文三个通道。
pub fn search_prompt_context(
    conn: &Connection,
    card_name: &str,
    query: &str,
) -> Result<Vec<PromptHit>> {
    let lanes = vec![
        MemoryRepo::search_prompt_hits(conn, card_name, query, LANE_TOP_K)?,
        LoreRepo::search_prompt_hits(conn, card_name, query, LANE_TOP_K)?,
        VaultRepo::search_prompt_hits(conn, card_name, query, LANE_TOP_K)?,
    ];
    Ok(fuse_lanes(lanes))
}

/// RRF 融合 + 通道配额。纯函数，方便单测。
pub fn fuse_lanes(lanes: Vec<Vec<PromptHit>>) -> Vec<PromptHit> {
    let mut order: Vec<String> = Vec::new();
    let mut hits: HashMap<String, PromptHit> = HashMap::new();
    let mut scores: HashMap<String, f64> = HashMap::new();

    for lane in lanes {
        for (idx, hit) in lane.into_iter().enumerate() {
            let rank = idx + 1;
            let id = identity(&hit);
            if !hits.contains_key(&id) {
                order.push(id.clone());
                hits.insert(id.clone(), hit.clone());
            }
            *scores.entry(id.clone()).or_insert(0.0) += 1.0 / (RRF_K + rank as f64);
            // 同一段内容被多个通道命中时，保留信息更全的那份（标题不是占位符的）
            let entry = hits.get_mut(&id).expect("刚放进去的条目");
            if hit.title.len() > entry.title.len() {
                entry.title = hit.title.clone();
            }
        }
    }

    let mut fused: Vec<(f64, String, PromptHit)> = Vec::new();
    for id in order {
        let score = scores.get(&id).copied().unwrap_or(0.0);
        let mut hit = hits.remove(&id).expect("键来自 order");
        hit.score = score;
        fused.push((score, id, hit));
    }
    // 分数相同时按身份标识排，保证同样的输入给出同样的顺序
    fused.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let mut counts: HashMap<&str, usize> = HashMap::new();
    let mut out = Vec::new();
    for (_, _, hit) in fused {
        if out.len() >= MAX_HITS {
            break;
        }
        let cap = lane_cap(hit.kind);
        let count = counts.entry(hit.kind).or_insert(0);
        if *count >= cap {
            continue;
        }
        *count += 1;
        out.push(hit);
    }
    out
}

/// 通道软配额。
fn lane_cap(kind: &str) -> usize {
    match kind {
        "正文" => MAX_BODY_HITS,
        _ => MAX_LANE_HITS,
    }
}

/// 命中的身份标识：同一个 key 视为同一条。
fn identity(hit: &PromptHit) -> String {
    match &hit.key {
        Some(key) => format!("{}|{}", hit.kind, key),
        None => format!("{}|{}", hit.kind, hit.content),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(kind: &'static str, content: &str) -> PromptHit {
        PromptHit {
            kind,
            title: kind.to_string(),
            content: content.to_string(),
            score: 0.0,
            key: Some(content.to_string()),
        }
    }

    #[test]
    fn lanes_are_fused_by_rank_not_by_raw_score() {
        let memory = vec![hit("记忆", "m1"), hit("记忆", "m2")];
        // 设定通道的 bm25 分故意大得离谱：融合只看名次，不看分
        let mut lore = vec![hit("设定", "l1")];
        lore[0].score = -999.0;
        let fused = fuse_lanes(vec![memory, lore]);
        assert_eq!(fused[0].content, "m1");
        assert_eq!(fused[0].score, 1.0 / (RRF_K + 1.0));
        // 两个通道的榜首同分：RRF 只看名次，跨通道的「第 1 名」是等价的。
        // 同分时按身份标识定序，保证同样的输入给出同样的顺序。
        assert_eq!(fused[1].content, "l1");
        assert_eq!(fused[1].score, 1.0 / (RRF_K + 1.0));
        // 通道内的第二名比第一名低（名次才是信号）
        assert_eq!(fused[2].content, "m2");
        assert!(fused[2].score < fused[0].score);
    }

    #[test]
    fn a_lane_cannot_take_every_slot() {
        let memory: Vec<_> = (0..5).map(|i| hit("记忆", &format!("m{i}"))).collect();
        let lore: Vec<_> = (0..5).map(|i| hit("设定", &format!("l{i}"))).collect();
        let fused = fuse_lanes(vec![memory, lore]);
        let mem = fused.iter().filter(|h| h.kind == "记忆").count();
        let set = fused.iter().filter(|h| h.kind == "设定").count();
        assert_eq!(mem, MAX_LANE_HITS);
        assert!(set > 0, "设定通道也得有机会");
        assert!(fused.len() <= MAX_HITS);
    }

    #[test]
    fn the_most_relevant_hit_survives_the_budget() {
        let memory = vec![hit("记忆", "m1")];
        let lore = vec![hit("设定", "l1")];
        let fused = fuse_lanes(vec![memory, lore]);
        assert!(fused.len() <= MAX_HITS);
        assert_eq!(fused[0].content, "m1");
    }
}
