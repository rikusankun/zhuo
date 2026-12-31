//! 实体关系图（C7/C8）：把书里的边收成一张图，Leiden 分层出「卷」，
//! 落成 `.zhuo-graph.json`（仅索引，可重建）+ `摘要/卷报告.md`（给人看）。
//!
//! 边的两个来源：
//! 1. 正文 `卷N.md` 的 frontmatter `relations: relates_to: ["[[X]]"]` —— 边从正文抽，不靠双链；
//! 2. `事件/关系.md` 的一对人（B4 情感账本，只收最后一行生效的那对）。
//!
//! 只依赖标准库与 serde，不碰模型，也不碰 SQLite：图是文件里长出来的。

use crate::vault::format::{front_field, split_front};
use crate::vault::Vault;
use serde::{Deserialize, Serialize};

/// 图快照的文件名（藏在书目录根，Obsidian 默认不显示点开头文件）。
pub const GRAPH_FILE: &str = ".zhuo-graph.json";

/// 卷报告的文件名（在 `摘要/` 下，Obsidian 里直接看）。
pub const VOLUME_REPORT_FILE: &str = "卷报告.md";

/// 一条边。`kind` 取值：`relates_to`（正文引用）/ `关系`（情感账本）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphEdge {
    pub a: String,
    pub b: String,
    pub kind: String,
    /// 同一对出现次数（权重）
    pub w: u32,
    /// 出处：`卷3` 或 `关系账本`
    pub src: String,
}

/// 可重建的图快照：节点 + 边 + 每层的社区归属 + 建图时的正文篇数。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphSnapshot {
    pub book: String,
    pub nodes: Vec<String>,
    pub edges: Vec<GraphEdge>,
    /// `levels[k][i]` = 第 k 层里节点 i 的社区编号；k=0 是每个节点各成一组。
    pub levels: Vec<Vec<usize>>,
    /// 建图时这本书的正文篇数：章数变了下次就重建（卷账）。
    pub body_count: usize,
}

/// 一层里的一个卷：成员节点、层级、同层排名、上一层归属。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Volume {
    /// 层级（0 = 章，1 = 第一层卷，往上更粗）
    pub level: usize,
    /// 同层内按大小排名（1 起）
    pub rank: usize,
    pub name: String,
    pub nodes: Vec<String>,
    /// 上一层里自己所属卷的排名（level 0 或最顶层没有 parent）
    pub parent: Option<usize>,
}

/// 重建图的结果（日志与前端盘点用）。
#[derive(Debug, Clone, Default, Serialize)]
pub struct GraphBuildReport {
    pub nodes: usize,
    pub edges: usize,
    pub levels: usize,
    pub volumes: usize,
}

/// 从书库收边建图。书不存在 / 没有正文和关系时返回 None。
pub fn build_snapshot(vault: &Vault, book: &str) -> Option<GraphSnapshot> {
    let dir = vault.book_dir(book);
    if !dir.exists() {
        return None;
    }
    let mut nodes: Vec<String> = vault
        .entity_index(book)
        .into_iter()
        // 事件/关系.md 是账本不是实体，不能当节点
        .filter(|(name, cat)| {
            !(cat == "事件" && name == crate::vault::RELATION_FILE.trim_end_matches(".md"))
        })
        .map(|(name, _)| name)
        .collect();
    let mut edges: Vec<GraphEdge> = Vec::new();

    // 来源一：正文 frontmatter 的 relations 块。每篇正文一个 src（卷号）。
    let body_dir = dir.join(crate::vault::BODY_DIR);
    let mut body_count = 0usize;
    if let Ok(entries) = std::fs::read_dir(&body_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            body_count += 1;
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let (front, _) = split_front(&text);
            if front.is_empty() {
                continue;
            }
            let source = front_field(front, "card").unwrap_or("").trim().to_string();
            let Some(targets) = parse_relates_to(front) else {
                continue;
            };
            let vol = crate::vault::format::volume_of(&path).map(|v| format!("卷{v}"));
            let src = vol.unwrap_or_else(|| "正文".into());
            for t in targets {
                if source.is_empty() || t == source {
                    continue;
                }
                push_edge(
                    &mut nodes,
                    &mut edges,
                    source.clone(),
                    t,
                    "relates_to",
                    &src,
                );
            }
        }
    }

    // 来源二：关系账本（B4）。只认最后一行生效的那一对。
    for rel in vault.read_relations(book) {
        push_edge(&mut nodes, &mut edges, rel.a, rel.b, "关系", "关系账本");
    }

    if edges.is_empty() {
        return None;
    }
    nodes.sort();
    nodes.dedup();
    let index = |name: &str| nodes.iter().position(|n| n == name);

    // 归一成节点编号 + 无向权重，再跑 Leiden
    let mut pairs: Vec<(usize, usize, u32)> = Vec::new();
    for e in &edges {
        let (Some(a), Some(b)) = (index(&e.a), index(&e.b)) else {
            continue;
        };
        pairs.push((a.min(b), a.max(b), e.w));
    }
    let levels = leiden_levels(nodes.len(), &pairs);

    Some(GraphSnapshot {
        book: book.to_string(),
        nodes,
        edges,
        levels,
        body_count,
    })
}

fn push_edge(
    nodes: &mut Vec<String>,
    edges: &mut Vec<GraphEdge>,
    a: String,
    b: String,
    kind: &str,
    src: &str,
) {
    if a.trim().is_empty() || b.trim().is_empty() || a == b {
        return;
    }
    if !nodes.contains(&a) {
        nodes.push(a.clone());
    }
    if !nodes.contains(&b) {
        nodes.push(b.clone());
    }
    let (a, b) = if a < b { (a, b) } else { (b, a) };
    if let Some(existing) = edges.iter_mut().find(|e| e.a == a && e.b == b) {
        existing.w += 1;
        if existing.kind == "relates_to" && kind == "关系" {
            existing.kind = kind.to_string();
        }
        existing.src = src.to_string();
        return;
    }
    edges.push(GraphEdge {
        a,
        b,
        kind: kind.to_string(),
        w: 1,
        src: src.to_string(),
    });
}

/// 从 frontmatter 里读出 `relations: relates_to: ["[[X]]", ...]` 的目标列表。
/// 只认 relations 块（`relations:` 起、缩进行续），不扫正文里的双链。
fn parse_relates_to(front: &str) -> Option<Vec<String>> {
    let mut in_block = false;
    let mut out: Vec<String> = Vec::new();
    for line in front.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("relations:") {
            in_block = true;
            if line.contains("[[") {
                collect_wikilinks(line, &mut out);
            }
            continue;
        }
        if in_block {
            if line.starts_with(' ') || line.starts_with('\t') {
                if line.contains("[[") {
                    collect_wikilinks(line, &mut out);
                }
            } else {
                in_block = false;
            }
        }
    }
    if out.is_empty() {
        None
    } else {
        out.dedup();
        Some(out)
    }
}

fn collect_wikilinks(line: &str, out: &mut Vec<String>) {
    let mut rest = line;
    while let Some(i) = rest.find("[[") {
        let after = &rest[i + 2..];
        let Some(j) = after.find("]]") else { break };
        let t = after[..j].trim();
        if !t.is_empty() {
            out.push(t.to_string());
        }
        rest = &after[j + 2..];
    }
}

/// 标准 Leiden：局部移动 → 细化 → 聚合，逐层向上，直到只剩一组或不再变化。
///
/// 按原论文的做法：**细化不改变公布的分区**——每层的归属取局部移动的结果，
/// 细化只用来构造聚合图（保证聚合出来的社区内部连通）。确定性：节点按编号
/// 顺序遍历、同分取最小社区号，不依赖随机数——同一本书重建出来的卷永远一样。
pub fn leiden_levels(n: usize, pairs: &[(usize, usize, u32)]) -> Vec<Vec<usize>> {
    if n == 0 {
        return Vec::new();
    }
    // 无向加权邻接表
    let mut adj: Vec<Vec<(usize, u32)>> = vec![Vec::new(); n];
    let mut m2: f64 = 0.0; // 2m（权重和 ×2）
    for &(a, b, w) in pairs {
        if a >= n || b >= n || a == b {
            continue;
        }
        adj[a].push((b, w));
        adj[b].push((a, w));
        m2 += 2.0 * w as f64;
    }
    if m2 <= 0.0 {
        return vec![(0..n).collect()];
    }

    let mut levels: Vec<Vec<usize>> = vec![(0..n).collect()];
    // 当前聚合图的规模、邻接、以及「原节点 → 当前节点」映射
    let mut size = n;
    let mut adjc = adj;
    let mut idx: Vec<usize> = (0..n).collect();
    let mut m2c = m2;
    loop {
        let mut part: Vec<usize> = (0..size).collect();
        let moved = local_moving(size, &adjc, &mut part, m2c, 1.0);
        if !moved {
            break;
        }
        // 这一层的归属：映射回原节点粒度
        let assignment: Vec<usize> = (0..n).map(|i| part[idx[i]]).collect();
        levels.push(assignment);
        // 细化只用来做聚合
        let refined = refinement(size, &adjc, &part, m2c, 1.0);
        let (mapping, k) = relabel(&refined);
        if k == size || k == 1 {
            break;
        }
        adjc = aggregate(&adjc, &refined, &mapping, k);
        size = k;
        idx = (0..n).map(|i| mapping[refined[idx[i]]]).collect();
        // 聚合不丢边（自环保留），总权重不变
        m2c = m2;
    }
    levels
}

/// 聚合：细化分区里的每个组成为新图的一个节点；自环保留，总权重不变。
/// `k` 是细化分区里非空组的个数（来自 `relabel` 的返回值）。
fn aggregate(
    adj: &[Vec<(usize, u32)>],
    refined: &[usize],
    mapping: &[usize],
    k: usize,
) -> Vec<Vec<(usize, u32)>> {
    let mut out: Vec<Vec<(usize, u32)>> = vec![Vec::new(); k];
    for i in 0..adj.len() {
        for &(j, w) in &adj[i] {
            let ci = mapping[refined[i]];
            let cj = mapping[refined[j]];
            if let Some(e) = out[ci].iter_mut().find(|(t, _)| *t == cj) {
                e.1 += w;
            } else {
                out[ci].push((cj, w));
            }
        }
    }
    out
}

/// 社区编号重排成 0..k 连续编号；返回 (映射, 社区数)。
fn relabel(part: &[usize]) -> (Vec<usize>, usize) {
    let mut mapping: Vec<usize> = vec![usize::MAX; part.len()];
    let mut next = 0usize;
    for &c in part {
        if mapping[c] == usize::MAX {
            mapping[c] = next;
            next += 1;
        }
    }
    (mapping, next)
}

/// 局部移动：每个节点按顺序挪到模块度增益最大的邻居社区（γ=resolution）。
/// 返回是否有节点移动过。
fn local_moving(
    n: usize,
    adj: &[Vec<(usize, u32)>],
    part: &mut [usize],
    m2: f64,
    gamma: f64,
) -> bool {
    let degree = |i: usize| -> f64 { adj[i].iter().map(|(_, w)| *w as f64).sum() };
    let mut changed = true;
    let mut moved_any = false;
    let mut round = 0;
    while changed && round < 100 {
        changed = false;
        round += 1;
        for i in 0..n {
            let old = part[i];
            let k_i = degree(i);
            // 统计 i 与各社区之间的边权（自环不算，自环跟着 i 自己走）
            let mut to_comm: Vec<(usize, f64)> = Vec::new();
            for &(j, w) in &adj[i] {
                if j == i {
                    continue;
                }
                let c = part[j];
                if let Some(slot) = to_comm.iter_mut().find(|(x, _)| *x == c) {
                    slot.1 += w as f64;
                } else {
                    to_comm.push((c, w as f64));
                }
            }
            let tot_of = |c: usize| -> f64 {
                let mut s = 0.0;
                for (x, &p) in part.iter().enumerate().take(n) {
                    if p == c {
                        s += degree(x);
                    }
                }
                s
            };
            // 完整 ΔQ：把「离开旧社区会丢掉什么」也算进去，否则对称结构会来回振荡
            let in_old = to_comm
                .iter()
                .find(|(x, _)| *x == old)
                .map(|(_, w)| *w)
                .unwrap_or(0.0);
            let gain = |c: usize| -> f64 {
                if c == old {
                    return 0.0;
                }
                let w_ic = to_comm
                    .iter()
                    .find(|(x, _)| *x == c)
                    .map(|(_, w)| *w)
                    .unwrap_or(0.0);
                let (tot_c, tot_a) = (tot_of(c), tot_of(old));
                2.0 * gamma * (w_ic - in_old) / m2
                    - 2.0 * gamma * gamma * k_i * (tot_c - tot_a + k_i) / (m2 * m2)
            };
            let (mut best, mut best_gain) = (old, 0.0f64);
            for &(c, _) in &to_comm {
                if c == old {
                    continue;
                }
                let g = gain(c);
                // 只接受严格正增益：零增益来回跳会让同一组在两个社区间振荡
                if g > best_gain + 1e-12 || (g > 1e-12 && (g - best_gain).abs() < 1e-9 && c < best)
                {
                    best = c;
                    best_gain = g;
                }
            }
            if best != old {
                part[i] = best;
                changed = true;
                moved_any = true;
            }
        }
    }
    moved_any
}

/// Leiden 细化：在局部移动给出的每个社区内部，从单点重新合并，
/// 只允许并入「连接够好」的邻居组（w(i,R) ≥ γ·Σtot(R)·k_i/2m），
/// 保证聚合出来的社区内部连通、外部连接稀疏。
///
/// 单遍、只合不拆：每个节点按编号顺序只决策一次，天然终止，
/// 也不会在对称结构上来回振荡；细化不改变公布的分区，只服务聚合。
fn refinement(
    n: usize,
    adj: &[Vec<(usize, u32)>],
    part: &[usize],
    m2: f64,
    gamma: f64,
) -> Vec<usize> {
    let degree = |i: usize| -> f64 { adj[i].iter().map(|(_, w)| *w as f64).sum() };
    // 细化组：全局唯一编号，从 0..n 起步（每个节点先自成一格）
    let mut refined: Vec<usize> = (0..n).collect();
    let members_of = |r: &[usize], target: usize| -> Vec<usize> {
        r.iter()
            .enumerate()
            .filter(|(_, &x)| x == target)
            .map(|(i, _)| i)
            .collect()
    };
    let tot_of =
        |r: &[usize], g: usize| -> f64 { members_of(r, g).iter().map(|&x| degree(x)).sum() };
    for i in 0..n {
        let ci = part[i];
        let k_i = degree(i);
        // i 与各细化组的边权（只统计同社区的组）
        let mut to_group: Vec<(usize, f64)> = Vec::new();
        for &(j, w) in &adj[i] {
            if part[j] != ci {
                continue;
            }
            let g = refined[j];
            if let Some(slot) = to_group.iter_mut().find(|(x, _)| *x == g) {
                slot.1 += w as f64;
            } else {
                to_group.push((g, w as f64));
            }
        }
        // 只并入连接够好的组：w(i,G) ≥ γ · Σtot(G) · k_i / 2m；
        // 增益同样算「离开自己的组」的损失，防止对称结构来回振荡。
        let mut best: Option<(usize, f64)> = None;
        for &(g, w) in &to_group {
            if g == refined[i] {
                continue;
            }
            let well_connected = w >= gamma * tot_of(&refined, g) * k_i / m2;
            if !well_connected {
                continue;
            }
            let w_i_own = to_group
                .iter()
                .find(|(x, _)| *x == refined[i])
                .map(|(_, w)| *w)
                .unwrap_or(0.0);
            let (tot_g, tot_own) = (tot_of(&refined, g), tot_of(&refined, refined[i]));
            let gain = 2.0 * gamma * (w - w_i_own) / m2
                - 2.0 * gamma * gamma * k_i * (tot_g - tot_own + k_i) / (m2 * m2);
            match best {
                Some((bg, bval)) if gain > bval || (gain == bval && g < bg) => {
                    best = Some((g, gain));
                }
                None if gain > 0.0 => best = Some((g, gain)),
                _ => {}
            }
        }
        if let Some((g, _)) = best {
            refined[i] = g;
        }
    }
    refined
}

/// 卷名：卷一…卷十，往后直接用数字。
fn volume_label(rank: usize) -> String {
    const CN: [&str; 10] = ["一", "二", "三", "四", "五", "六", "七", "八", "九", "十"];
    if (1..=10).contains(&rank) {
        format!("卷{}", CN[rank - 1])
    } else {
        format!("卷{rank}")
    }
}

/// 从分层结果推导卷：每层按大小排，rank 1 起。
pub fn volumes_from_levels(nodes: &[String], levels: &[Vec<usize>]) -> Vec<Volume> {
    let mut out = Vec::new();
    if levels.is_empty() {
        return out;
    }
    // 上一层（更粗）的社区排名表：community id → rank（1 起）；只有一组时视为「整本书」，不给 parent。
    let upper_ranks = |level: usize,
                       upper: &[Vec<usize>]|
     -> Option<std::collections::HashMap<usize, usize>> {
        if level + 1 >= upper.len() {
            return None;
        }
        let assign = &upper[level + 1];
        let mut ids: Vec<usize> = assign.to_vec();
        ids.sort_unstable();
        ids.dedup();
        if ids.len() <= 1 {
            return None;
        }
        let mut counts: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
        for &c in assign {
            *counts.entry(c).or_insert(0) += 1;
        }
        ids.sort_by(|x, y| counts[y].cmp(&counts[x]).then_with(|| x.cmp(y)));
        let mut map = std::collections::HashMap::new();
        for (rank, c) in ids.into_iter().enumerate() {
            map.insert(c, rank + 1);
        }
        Some(map)
    };
    for (level, assign) in levels.iter().enumerate().skip(1) {
        // 该层社区 → 成员
        let mut comms: Vec<(usize, Vec<usize>)> = Vec::new();
        for (i, &c) in assign.iter().enumerate() {
            if let Some(slot) = comms.iter_mut().find(|(x, _)| *x == c) {
                slot.1.push(i);
            } else {
                comms.push((c, vec![i]));
            }
        }
        comms.sort_by(|x, y| y.1.len().cmp(&x.1.len()).then_with(|| x.0.cmp(&y.0)));
        let parent_ranks = upper_ranks(level, levels);
        for (rank, (_, members)) in comms.iter().enumerate() {
            let member_names: Vec<String> = members.iter().map(|&i| nodes[i].clone()).collect();
            let parent = parent_ranks
                .as_ref()
                .and_then(|map| map.get(&assign[members[0]]).copied());
            out.push(Volume {
                level,
                rank: rank + 1,
                name: volume_label(rank + 1),
                nodes: member_names,
                parent,
            });
        }
    }
    out
}

/// 卷报告（Markdown，给人看）。findings 三行：最热 / 桥边 / 最新。
pub fn render_report(book: &str, snap: &GraphSnapshot, volumes: &[Volume], date: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# 卷报告（{}）\n\n> 自动生成于 {} · 节点 {} · 边 {} · 分 {} 层。改了正文或关系，下次整理后自动重建。\n",
        book,
        date,
        snap.nodes.len(),
        snap.edges.len(),
        snap.levels.len().saturating_sub(1).max(1),
    ));
    if volumes.is_empty() {
        out.push_str("\n还没有卷：边太少，图不成卷。\n");
        return out;
    }
    // 热度：每个节点的边数
    let mut hot: Vec<(String, usize)> = snap.nodes.iter().map(|n| (n.clone(), 0usize)).collect();
    for e in &snap.edges {
        for h in hot.iter_mut() {
            if h.0 == e.a || h.0 == e.b {
                h.1 += e.w as usize;
            }
        }
    }
    hot.sort_by(|x, y| y.1.cmp(&x.1).then_with(|| x.0.cmp(&y.0)));
    let hottest = hot
        .first()
        .map(|(n, d)| format!("{n}（{d} 条边）"))
        .unwrap_or_default();

    // 桥边：连接不同卷的边里权重最大的一条
    let vol_of = |name: &str| {
        volumes
            .iter()
            .find(|v| v.level == 1 && v.nodes.iter().any(|n| n == name))
            .map(|v| v.name.clone())
    };
    let bridge = snap
        .edges
        .iter()
        .filter(|e| {
            let (va, vb) = (vol_of(&e.a), vol_of(&e.b));
            va.is_some() && vb.is_some() && va != vb
        })
        .max_by(|x, y| x.w.cmp(&y.w).then_with(|| x.a.cmp(&y.a)));

    // 最新：src 卷号最大的一条
    let newest = snap.edges.iter().max_by(|x, y| x.src.cmp(&y.src));

    out.push_str("\n## 要点（findings）\n\n");
    out.push_str(&format!("1. 最热：{hottest}\n"));
    out.push_str(&format!(
        "2. 桥：{}\n",
        bridge
            .map(|e| format!("{} — {}（跨卷，w={}）", e.a, e.b, e.w))
            .unwrap_or_else(|| "无（没有跨卷的边）".into())
    ));
    out.push_str(&format!(
        "3. 最新：{}\n",
        newest
            .map(|e| format!("{} — {}（{}）", e.a, e.b, e.src))
            .unwrap_or_else(|| "无".into())
    ));

    for v in volumes {
        if v.level != 1 {
            continue;
        }
        let parent = v.parent.map(volume_label).unwrap_or_else(|| "—".into());
        out.push_str(&format!(
            "\n## {}（level {} · {} 个节点 · 父：{}）\n\n",
            v.name,
            v.level,
            v.nodes.len(),
            parent
        ));
        out.push_str(&format!("- children：{}\n", v.nodes.join("、")));
        let in_edges = snap
            .edges
            .iter()
            .filter(|e| v.nodes.contains(&e.a) && v.nodes.contains(&e.b))
            .count();
        let core: Vec<&String> = v.nodes.iter().take(3).collect();
        out.push_str(&format!(
            "- 摘要：核心成员 {}；内部关系 {in_edges} 条\n",
            core.iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join("、")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_cliques_connected_by_one_edge_form_two_volumes() {
        // 两个各含 3 个节点的团，中间只靠一条边相连 → 第 1 层应分成两组
        let mut pairs = Vec::new();
        for a in 0..3 {
            for b in (a + 1)..3 {
                pairs.push((a, b, 2));
                pairs.push((a + 3, b + 3, 2));
            }
        }
        pairs.push((2, 3, 1));
        let levels = leiden_levels(6, &pairs);
        assert!(levels.len() >= 2, "至少两层：{:?}", levels);
        let first = &levels[1];
        let group_of_0 = first[0];
        assert!(first[..3].iter().all(|&c| c == group_of_0), "{:?}", first);
        assert!(first[3..].iter().all(|&c| c != group_of_0), "{:?}", first);
    }

    #[test]
    fn leiden_is_deterministic() {
        let mut pairs = Vec::new();
        for a in 0..5 {
            for b in (a + 1)..5 {
                pairs.push((a, b, 1));
            }
        }
        pairs.push((4, 5, 1));
        pairs.push((5, 6, 1));
        let x = leiden_levels(7, &pairs);
        let y = leiden_levels(7, &pairs);
        assert_eq!(x, y, "同一输入必须给出同一分层");
    }

    #[test]
    fn single_node_or_no_edges_stay_flat() {
        assert_eq!(leiden_levels(0, &[]), Vec::<Vec<usize>>::new());
        let levels = leiden_levels(3, &[]);
        assert_eq!(levels.len(), 1, "没有边就没有层：{:?}", levels);
    }

    #[test]
    fn volumes_rank_by_size_and_name_parents() {
        let nodes = vec!["a", "b", "c", "d", "e", "f"]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>();
        // level1: 两组（4+2）；level2: 一组
        let levels = vec![
            vec![0, 1, 2, 3, 4, 5],
            vec![0, 0, 0, 0, 1, 1],
            vec![0, 0, 0, 0, 0, 0],
        ];
        let vols = volumes_from_levels(&nodes, &levels);
        let l1: Vec<&Volume> = vols.iter().filter(|v| v.level == 1).collect();
        assert_eq!(l1.len(), 2);
        assert_eq!(l1[0].name, "卷一");
        assert_eq!(l1[0].nodes.len(), 4);
        assert_eq!(l1[1].name, "卷二");
        assert_eq!(l1[0].parent, None, "更粗层只有一组时没有 parent");
        assert_eq!(l1[1].parent, None);
    }

    #[test]
    fn parse_relates_to_reads_only_the_relations_block() {
        let front = "---\ntype: chat\ncard: \"苏菲\"\nrelations:\n  relates_to: [\"[[陆山君]]\", \"[[冬堡]]\"]\ncharacters: [\"苏菲\",\"陆山君\"]\n---\n";
        let targets = parse_relates_to(front).unwrap();
        assert_eq!(targets, vec!["陆山君", "冬堡"]);
        // 没有 relations 块
        assert!(parse_relates_to("---\ntype: chat\ncard: \"苏菲\"\n---\n").is_none());
    }

    #[test]
    fn report_mentions_hottest_bridge_and_newest() {
        let snap = GraphSnapshot {
            book: "测试书".into(),
            nodes: vec!["苏菲".into(), "陆山君".into(), "冬堡".into()],
            edges: vec![
                GraphEdge {
                    a: "苏菲".into(),
                    b: "陆山君".into(),
                    kind: "关系".into(),
                    w: 3,
                    src: "关系账本".into(),
                },
                GraphEdge {
                    a: "苏菲".into(),
                    b: "冬堡".into(),
                    kind: "relates_to".into(),
                    w: 1,
                    src: "卷2".into(),
                },
            ],
            levels: vec![vec![0, 1, 2], vec![0, 0, 1]],
            body_count: 2,
        };
        let vols = volumes_from_levels(&snap.nodes, &snap.levels);
        let report = render_report("测试书", &snap, &vols, "2026-12-29");
        assert!(report.contains("最热：苏菲（4 条边）"), "{report}");
        assert!(report.contains("桥："), "{report}");
        assert!(report.contains("最新：苏菲 — 冬堡（卷2）"), "{report}");
    }
}
