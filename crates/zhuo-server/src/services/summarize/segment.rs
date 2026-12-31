//! C2 语义切段 + C3 先猜再比。
//!
//! - 切段：整理前先让模型按话题边界给切点，把一批对话切成 2~4 段再逐段提取，
//!   不再整批一锅炖（固定 40 条是硬切，话题换挡时两件事会被挤进同一张卡片）。
//! - 预测：提取前先让模型猜「接下来还会成立哪些长期事实」，提取后逐条比对，
//!   没猜中的就是意外（新信息）；意外条数记进 `标记/<日期>.md`。
//!
//! 两个开关都默认关（`ZHUO_SEGMENTER` / `ZHUO_PREDICTOR`），关着时与引入前逐字节一致。

use serde::Deserialize;
use zhuo_llm::Msg;

use crate::services::summarize::card::Fact;
use crate::services::summarize::model::{call_summary_model, BusyWait};
use crate::services::summarize::prompts::{predict_prompt, segment_prompt};
use crate::state::ServerState;

/// 切段模型的输出：`cuts` 是新话题第一句的序号（1 起，第一段不写）。
#[derive(Debug, Default, Deserialize)]
pub struct Cuts {
    #[serde(default)]
    pub cuts: Vec<usize>,
}

/// 把一批消息按切点切成几段。切点非法/不够切出两段时返回原样一整段。
pub fn split_rows(rows: &[(i64, Msg)], cuts: &[usize]) -> Vec<Vec<(i64, Msg)>> {
    let n = rows.len();
    let mut valid: Vec<usize> = cuts.iter().copied().filter(|c| *c > 1 && *c <= n).collect();
    valid.sort_unstable();
    valid.dedup();
    if valid.is_empty() {
        return vec![rows.to_vec()];
    }
    let mut out: Vec<Vec<(i64, Msg)>> = Vec::new();
    let mut start = 0usize;
    for c in valid {
        let idx = c - 1;
        if idx > start {
            out.push(rows[start..idx].to_vec());
            start = idx;
        }
    }
    if start < n {
        out.push(rows[start..].to_vec());
    }
    if out.len() <= 1 {
        vec![rows.to_vec()]
    } else {
        out
    }
}

/// 调模型切段；任何一步失败都退回「一整段」，绝不因为切段失败而少搬一批。
pub(crate) async fn segment_rows(st: &ServerState, rows: &[(i64, Msg)]) -> Vec<Vec<(i64, Msg)>> {
    let transcript = rows
        .iter()
        .map(|(_, m)| format!("[{}] {}", m.role, m.content))
        .collect::<Vec<_>>()
        .join("\n");
    let msgs = segment_prompt(&transcript);
    match call_summary_model(st, &msgs, 160, BusyWait::Idle, false).await {
        Ok(raw) => {
            let cuts: Cuts = serde_json::from_str(raw.trim()).unwrap_or_default();
            if cuts.cuts.is_empty() {
                vec![rows.to_vec()]
            } else {
                split_rows(rows, &cuts.cuts)
            }
        }
        Err(e) => {
            tracing::warn!("[summarize] 切段失败(已按整段处理): {e:#}");
            vec![rows.to_vec()]
        }
    }
}

/// 预测模型的输出：最多 8 条「接下来还会成立」的长期事实。
#[derive(Debug, Default, Deserialize)]
pub struct Predictions {
    #[serde(default)]
    pub facts: Vec<PredictedFact>,
}

/// 一条预测：只要 s/r/o，不需要证据。
#[derive(Debug, Clone, Deserialize)]
pub struct PredictedFact {
    #[serde(default)]
    pub s: String,
    #[serde(default)]
    pub r: String,
    #[serde(default)]
    pub o: String,
}

/// 比对提取结果与预测：没猜中的条数（意外）。
pub fn surprise_count(facts: &[Fact], predicted: &[PredictedFact]) -> usize {
    if predicted.is_empty() {
        return facts.len();
    }
    let mut hits = 0usize;
    for f in facts {
        let matched = predicted.iter().any(|p| {
            if p.s.trim().is_empty() || p.o.trim().is_empty() {
                return false;
            }
            // 主语/客体/关系词任意两项相同都算猜中（宽口径：预测的措辞不必和提取一致）
            let keys = |x: &str, y: &str| zhuo_memory::normalized_key(&format!("{x}{y}"));
            keys(&p.s, &p.o) == keys(&f.s, &f.o)
                || (p.r == f.r && (p.s == f.s || p.o == f.o || p.s == f.o || p.o == f.s))
        });
        if matched {
            hits += 1;
        }
    }
    facts.len().saturating_sub(hits)
}

/// 调模型预测；失败返回空（意外度退化为「全部意外」，不影响提取本身）。
pub(crate) async fn predict_facts(
    st: &ServerState,
    recap: &str,
    entities: &[String],
    relations: &str,
) -> Vec<PredictedFact> {
    let msgs = predict_prompt(recap, entities, relations);
    match call_summary_model(st, &msgs, 400, BusyWait::Idle, false).await {
        Ok(raw) => {
            let p: Predictions = serde_json::from_str(raw.trim()).unwrap_or_default();
            p.facts
        }
        Err(e) => {
            tracing::warn!("[summarize] 预测失败(已按全意外处理): {e:#}");
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(n: usize) -> Vec<(i64, Msg)> {
        (0..n)
            .map(|i| (i as i64 + 1, Msg::new("user", format!("第{i}句"))))
            .collect()
    }

    #[test]
    fn split_rows_honours_valid_cuts_only() {
        let r = rows(10);
        let seg = split_rows(&r, &[4, 7, 99, 1, 4]);
        assert_eq!(
            seg.len(),
            3,
            "{:?}",
            seg.iter().map(|s| s.len()).collect::<Vec<_>>()
        );
        assert_eq!(seg[0].len(), 3);
        assert_eq!(seg[1].len(), 3);
        assert_eq!(seg[2].len(), 4);
        // 非法切点 → 一整段
        assert_eq!(split_rows(&r, &[99]).len(), 1);
        assert_eq!(split_rows(&r, &[]).len(), 1);
        // 切不出两段 → 一整段
        assert_eq!(split_rows(&r, &[1]).len(), 1);
    }

    #[test]
    fn surprise_count_matches_loosely() {
        let f = |s: &str, r: &str, o: &str| Fact {
            s: s.into(),
            r: r.into(),
            o: o.into(),
            t: "身份".into(),
            c: "身份".into(),
            cat: "角色".into(),
            q: "".into(),
            q_ref: "".into(),
            p: "".into(),
        };
        let facts = vec![f("苏菲", "是", "学生"), f("苏菲", "信任", "陆山君")];
        // 猜中两条 → 意外 0
        let predicted = vec![
            PredictedFact {
                s: "苏菲".into(),
                r: "是".into(),
                o: "学生".into(),
            },
            PredictedFact {
                s: "苏菲".into(),
                r: "信任".into(),
                o: "陆山君".into(),
            },
        ];
        assert_eq!(surprise_count(&facts, &predicted), 0);
        // 全没猜中 → 全意外
        let miss = vec![PredictedFact {
            s: "苏菲".into(),
            r: "有".into(),
            o: "一只猫".into(),
        }];
        assert_eq!(surprise_count(&facts, &miss), 2);
        // 没预测 → 全部算意外
        assert_eq!(surprise_count(&facts, &[]), 2);
    }
}
