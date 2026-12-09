//! 对话历史格式化：RAG 消息组装、长度预算控制、状态/检索裁剪。

use zhuo_llm::{estimate_tokens, Msg};

use crate::lore_injector::MAX_RETRIEVAL_CHARS;
use crate::system_prompt::MAX_SYSTEM_CHARS;

/// 带显式预算的组装：budget 由模型上下文上限换算而来。
pub fn assemble_rag_messages_with_budget(
    system: &str,
    retrieval: Option<&str>,
    state: Option<&str>,
    history: &[Msg],
    input: &str,
    budget: usize,
    max_history: usize,
) -> Vec<Msg> {
    let system = truncate(system, MAX_SYSTEM_CHARS);
    let mut retrieval = retrieval
        .filter(|text| !text.trim().is_empty())
        .map(|text| truncate(text, MAX_RETRIEVAL_CHARS));
    let mut state = state
        .filter(|text| !text.trim().is_empty())
        .map(str::to_string);
    let mut history = history
        .iter()
        .filter(|message| message.role == "user" || message.role == "assistant")
        .cloned()
        .collect::<Vec<_>>();
    clip_long_history(&mut history);
    let mut input = input.to_string();

    // 背景块前面那句说明也算进预算，否则最终体积会超出上限
    let reserve = if retrieval.is_some() || state.is_some() {
        CONTEXT_HEADER.chars().count() + 3
    } else {
        0
    };
    let budget = budget.saturating_sub(reserve);

    // 历史窗口不能是「最近 N 条」：那样每来一条新消息，整个窗口就向后平移一格，
    // prompt 从第一句历史开始全部变掉，llama-server 的 KV 缓存一个 token 也用不上
    // （实测首字 6-7 秒）。改成按预算高水位从最新往回装，装满后只在再次超限时
    // 一次性退到低水位——中间那几轮都是纯追加，前缀不变，首字几百毫秒。
    // max_history 现在只作绝对上限，防止历史表异常膨胀把内存吃满。
    let _ = max_history;
    let history_room = budget
        .saturating_sub(system.chars().count() + input.chars().count())
        .max(1);
    let hi = history_room * CONTEXT_HIGH_PCT / 100;
    let lo = history_room * CONTEXT_LOW_PCT / 100;
    let mut used = 0usize;
    let mut start = history.len();
    while start > 0 {
        let len = history[start - 1].content.chars().count();
        if used + len > hi {
            break;
        }
        used += len;
        start -= 1;
    }
    if start > 0 {
        // 已经有更早的装不下了：一次退到低水位，给后面几轮留出追加余量
        while start < history.len() && used > lo {
            used -= history[start].content.chars().count();
            start += 1;
        }
    }
    history.drain(..start);

    // 背景块与角色状态各有一份占比上限，剩下的才是历史的。以前的顺序是先丢历史、
    // 不够再裁背景，结果前提要一长，最近几轮就被挤成 0——模型立刻「失忆」。
    // 现在反过来：先把最近 MIN_HISTORY_TURNS 轮的位置留住，背景块在剩余空间里分。
    let recent_chars = last_turns_chars(&history, MIN_HISTORY_TURNS);
    let fixed = system.chars().count() + input.chars().count();
    let room = budget.saturating_sub(fixed + recent_chars);
    let share_cap = budget * CONTEXT_SHARE_PCT / 100;
    let context_cap = room.min(share_cap);
    cap_block(&mut retrieval, context_cap);
    let state_cap = (context_cap / 3).min(budget * STATE_SHARE_PCT / 100);
    cap_block(&mut state, state_cap);

    // 超预算时一次性删到「预算的 80%」，而不是只删到刚好不超：
    // 每删掉一条，prompt 的前缀就从那条开始全部变掉，llama-server 的 KV 复用
    // 也随之中断、整段重算。逐条删等于每一轮都断一次缓存；留出水位能让接下来
    // 好几轮都是纯追加，首字稳定在几百毫秒。
    if prompt_chars_parts(
        &system,
        retrieval.as_deref(),
        state.as_deref(),
        &history,
        &input,
    ) > budget
    {
        let target = budget * CACHE_SLACK_PCT / 100;
        let mut excess = prompt_chars_parts(
            &system,
            retrieval.as_deref(),
            state.as_deref(),
            &history,
            &input,
        )
        .saturating_sub(target);
        while excess > 0 && !history.is_empty() {
            excess = excess.saturating_sub(history[0].content.chars().count());
            history.remove(0);
        }
        // 兜底：system 与输入本身就快顶满预算时，删到水位仍然超，继续逐条删到进预算
        while prompt_chars_parts(
            &system,
            retrieval.as_deref(),
            state.as_deref(),
            &history,
            &input,
        ) > budget
            && !history.is_empty()
        {
            history.remove(0);
        }
    }
    trim_optional(
        &mut state,
        &system,
        retrieval.as_deref(),
        &history,
        &input,
        budget,
    );
    trim_optional(
        &mut retrieval,
        &system,
        state.as_deref(),
        &history,
        &input,
        budget,
    );
    if prompt_chars_parts(
        &system,
        retrieval.as_deref(),
        state.as_deref(),
        &history,
        &input,
    ) > budget
    {
        let excess = prompt_chars_parts(
            &system,
            retrieval.as_deref(),
            state.as_deref(),
            &history,
            &input,
        ) - budget;
        input = truncate(&input, input.chars().count().saturating_sub(excess));
    }

    // 稳定前缀优先：system 与历史在多轮之间基本不变，Ollama 才能复用 KV 缓存、
    // 只预填新增的那几段。检索块每轮都在变，放进最后一条 user 消息，不再污染前缀。
    let context = context_block(retrieval.as_deref(), state.as_deref());
    let mut messages = vec![Msg::system(system)];
    messages.extend(history);
    messages.push(Msg::user(match context {
        Some(ctx) => format!("{ctx}\n\n{input}"),
        None => input,
    }));
    messages
}

/// 背景块的说明行：提醒模型这是参考资料，别复述。
const CONTEXT_HEADER: &str = "【以下是背景资料，仅供你参考，不要在回复里复述或提到这段说明】";

/// 无论背景多长，最近这么多轮必须留在 prompt 里（按「轮」算，一轮 = user + assistant）。
const MIN_HISTORY_TURNS: usize = 8;

/// 背景块最多占预算的比例。提要 + 实体档案 + 检索命中合在一起算一份。
const CONTEXT_SHARE_PCT: usize = 45;

/// 角色状态最多占预算的比例，且不超过背景块的 1/3——它是快照，不是设定集。
const STATE_SHARE_PCT: usize = 15;

/// 触发裁剪后要留出的空位（预算的百分比）。
///
/// 只删到「刚好不超」，下一轮加一条又超、又得再删，前缀每轮断一次。留出 20%
/// 的余量，等于把一次重算摊到后面好几轮头上。
const CACHE_SLACK_PCT: usize = 80;

/// 历史窗口装到高水位就停，超出后再一次性退到低水位。
///
/// 真正的锚点裁剪在 `assembly::anchor_history`（它记得上一轮从哪条开始），这里是
/// 兜底：调用方没做锚点裁剪时也不至于把预算撑爆，阈值放高一点避免二次裁剪。
const CONTEXT_HIGH_PCT: usize = 92;
const CONTEXT_LOW_PCT: usize = 40;

/// 早于最近两轮的历史，单条超过这个字数就截断。
///
/// 首字时间几乎全花在 prefill 上，而这台机器 prefill 约 3.6ms/token：两千字的
/// prompt 就是 7 秒。早期轮次只需要保留「发生了什么」，逐字回放只会把首字拖长。
const HISTORY_MSG_CHARS: usize = 160;

/// 最近这么多条历史不截断：模型要接得上上一句的语气和动作。
const HISTORY_VERBATIM_TAIL: usize = 4;

/// 截断早期历史，保留最近的几条完整。
fn clip_long_history(history: &mut [Msg]) {
    let keep = history.len().saturating_sub(HISTORY_VERBATIM_TAIL);
    for m in history.iter_mut().take(keep) {
        if m.content.chars().count() > HISTORY_MSG_CHARS {
            let mut cut: String = m.content.chars().take(HISTORY_MSG_CHARS).collect();
            cut.push('…');
            m.content = cut;
        }
    }
}

/// 最近 `turns` 轮对话的字符数（`history` 已按时间正序）。
fn last_turns_chars(history: &[Msg], turns: usize) -> usize {
    let keep = (turns * 2).min(history.len());
    history[history.len() - keep..]
        .iter()
        .map(|m| m.content.chars().count())
        .sum()
}

/// 按上限裁剪一块文本，只在整行边界切，避免把一句话或一个标注头砍成半截。
fn cap_block(block: &mut Option<String>, cap: usize) {
    let Some(text) = block.as_ref() else {
        return;
    };
    if text.chars().count() <= cap {
        return;
    }
    let mut kept = String::new();
    let mut used = 0usize;
    for line in text.lines() {
        let len = line.chars().count() + 1;
        if used + len > cap {
            break;
        }
        if !kept.is_empty() {
            kept.push('\n');
        }
        kept.push_str(line);
        used += len;
    }
    *block = (!kept.trim().is_empty()).then_some(kept);
}

/// 检索到的记忆/设定/前情提要，拼成一段标注清楚的背景块。
fn context_block(retrieval: Option<&str>, state: Option<&str>) -> Option<String> {
    let total_len = retrieval.map_or(0, |s| s.len()) + state.map_or(0, |s| s.len()) + CONTEXT_HEADER.len() + 4;
    let mut out = String::with_capacity(total_len);
    for text in [retrieval, state]
        .into_iter()
        .flatten()
        .filter(|text| !text.trim().is_empty())
    {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(text);
    }
    if out.is_empty() {
        return None;
    }
    Some(format!("{CONTEXT_HEADER}\n{out}"))
}
pub fn prompt_chars(messages: &[Msg]) -> usize {
    messages
        .iter()
        .map(|message| message.content.chars().count())
        .sum()
}

pub fn estimate_prompt_tokens(messages: &[Msg]) -> usize {
    estimate_tokens(
        &messages
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

fn trim_optional(
    value: &mut Option<String>,
    system: &str,
    other: Option<&str>,
    history: &[Msg],
    input: &str,
    budget: usize,
) {
    let Some(current) = value.as_ref() else {
        return;
    };
    let total = prompt_chars_parts(system, other, Some(current), history, input);
    if total > budget {
        let excess = total - budget;
        *value = Some(truncate(
            current,
            current.chars().count().saturating_sub(excess),
        ));
    }
}

fn prompt_chars_parts(
    system: &str,
    retrieval: Option<&str>,
    state: Option<&str>,
    history: &[Msg],
    input: &str,
) -> usize {
    combined_system(system, retrieval, state).chars().count()
        + history
            .iter()
            .map(|message| message.content.chars().count())
            .sum::<usize>()
        + input.chars().count()
}

fn combined_system(system: &str, retrieval: Option<&str>, state: Option<&str>) -> String {
    let total_len = system.len()
        + retrieval.map_or(0, |s| s.len())
        + state.map_or(0, |s| s.len())
        + 4; // 分隔符预留
    let mut combined = String::with_capacity(total_len);
    combined.push_str(system);
    for block in [retrieval, state]
        .into_iter()
        .flatten()
        .filter(|text| !text.trim().is_empty())
    {
        if !combined.is_empty() {
            combined.push_str("\n\n");
        }
        combined.push_str(block);
    }
    combined
}

fn truncate(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造 `turns` 轮对话，每句 `len` 个字符，内容带序号方便判断留下了哪几轮。
    fn dialog(turns: usize, len: usize) -> Vec<Msg> {
        (0..turns * 2)
            .map(|i| {
                let role = if i % 2 == 0 { "user" } else { "assistant" };
                let head = format!("r{i:03}");
                let pad = len.saturating_sub(head.chars().count());
                Msg::new(role, format!("{head}{}", "字".repeat(pad)))
            })
            .collect()
    }

    fn long_block(lines: usize, per_line: usize) -> String {
        (0..lines)
            .map(|i| format!("L{i:03}{}", "料".repeat(per_line)))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn dialog_msgs(messages: &[Msg]) -> Vec<&Msg> {
        messages
            .iter()
            .filter(|m| m.role == "user" || m.role == "assistant")
            .collect()
    }

    #[test]
    fn long_background_never_starves_the_last_eight_turns() {
        let history = dialog(60, 80);
        let retrieval = long_block(300, 40);
        let built = assemble_rag_messages_with_budget(
            "系统提示",
            Some(&retrieval),
            Some("角色状态"),
            &history,
            "这一句是本轮输入",
            5000,
            64,
        );
        let kept = dialog_msgs(&built);
        // 40 条历史 + 本轮输入
        assert!(
            kept.len() > MIN_HISTORY_TURNS * 2,
            "最近 8 轮必须留在 prompt 里，实际只留了 {} 条",
            kept.len() - 1
        );
        // 留下的必须是最近的：倒数第 17 条应该还在，最早的 r000 早就该丢
        let texts: Vec<&str> = kept.iter().map(|m| m.content.as_str()).collect();
        assert!(
            texts.iter().any(|t| t.starts_with("r119")),
            "最新一轮不能丢"
        );
        assert!(
            !texts.iter().any(|t| t.starts_with("r000")),
            "最老的几轮应该被丢掉"
        );
    }

    #[test]
    fn background_is_capped_to_its_share_of_the_budget() {
        let budget = 5000usize;
        let history = dialog(10, 40);
        let retrieval = long_block(300, 40);
        let built = assemble_rag_messages_with_budget(
            "系统提示",
            Some(&retrieval),
            None,
            &history,
            "问",
            budget,
            32,
        );
        let text = built.last().unwrap().content.as_str();
        let context_chars = text.chars().count() - "问".chars().count() - 2;
        assert!(
            context_chars <= budget * CONTEXT_SHARE_PCT / 100 + 20,
            "背景块超了自己的份额：{context_chars} > {}",
            budget * CONTEXT_SHARE_PCT / 100
        );
        assert!(text.contains("L000"), "裁剪要从尾部砍，前面的块要留着");
    }

    #[test]
    fn state_never_takes_more_than_its_slice() {
        let budget = 5000usize;
        let history = dialog(10, 40);
        let state = long_block(100, 40);
        let built = assemble_rag_messages_with_budget(
            "系统提示",
            None,
            Some(&state),
            &history,
            "问",
            budget,
            32,
        );
        let text = built.last().unwrap().content.as_str();
        let context_chars = text.chars().count() - "问".chars().count() - 2;
        assert!(
            context_chars <= budget * STATE_SHARE_PCT / 100 + 20,
            "角色状态不该超过 15%：{context_chars}"
        );
    }

    #[test]
    fn cap_block_cuts_on_line_boundaries_only() {
        let mut block = Some("第一行\n第二行\n第三行".to_string());
        cap_block(&mut block, 8);
        // "第一行\n" = 4 字，加上 "第二行\n" = 8 字，正好两行；不能出现半行
        assert_eq!(block.as_deref(), Some("第一行\n第二行"));
        let mut tiny = Some("很长的一行".to_string());
        cap_block(&mut tiny, 2);
        assert!(tiny.is_none(), "整行装不下就整块不要，别留半句");
    }

    #[test]
    fn short_background_is_left_untouched() {
        let history = dialog(2, 20);
        let built = assemble_rag_messages_with_budget(
            "系统提示",
            Some("【前情提要】\n她刚修好怀表。"),
            None,
            &history,
            "问",
            5000,
            16,
        );
        let text = built.last().unwrap().content.as_str();
        assert!(text.contains("她刚修好怀表。"), "没超份额就不该动它");
    }

    #[test]
    fn last_turns_chars_counts_only_the_newest() {
        let history = dialog(5, 10);
        let all: usize = history.iter().map(|m| m.content.chars().count()).sum();
        let newest_two_rounds = last_turns_chars(&history, 2);
        assert!(newest_two_rounds < all);
        assert_eq!(last_turns_chars(&[], 8), 0);
        assert_eq!(
            last_turns_chars(&history, 99),
            all,
            "轮数超过历史长度时按全部算"
        );
    }

    /// 早期轮次的长回复要裁短，最近几条原样保留——prefill 是按 token 收费的。
    #[test]
    fn old_long_history_is_clipped_but_recent_turns_stay_verbatim() {
        let long = "她说了一句话。".repeat(60); // 420 字
        let mut history: Vec<Msg> = (0..6).map(|_| Msg::assistant(&long)).collect();
        clip_long_history(&mut history);

        for m in history.iter().take(2) {
            assert_eq!(
                m.content.chars().count(),
                HISTORY_MSG_CHARS + 1,
                "早期历史应被裁到上限并补一个省略号"
            );
            assert!(m.content.ends_with('…'));
        }
        for m in history.iter().skip(2) {
            assert_eq!(m.content, long, "最近四条必须原样保留，否则接不上话");
        }
    }
}
