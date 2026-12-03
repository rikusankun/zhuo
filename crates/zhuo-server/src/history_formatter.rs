//! 对话历史格式化：RAG 消息组装、长度预算控制、状态/检索裁剪。

use zhuo_llm::{estimate_tokens, Msg};

use crate::lore_injector::MAX_RETRIEVAL_CHARS;
use crate::system_prompt::MAX_SYSTEM_CHARS;

/// 默认提示词预算（字符）。≈ 4000 token 的中文上下文，给输出留出空间。
pub const MAX_PROMPT_CHARS: usize = 2600;
pub const MAX_HISTORY_MESSAGES: usize = 6;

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
        .rev()
        .take(max_history)
        .cloned()
        .collect::<Vec<_>>();
    history.reverse();
    let mut input = input.to_string();

    // 背景块前面那句说明也算进预算，否则最终体积会超出上限
    let reserve = if retrieval.is_some() || state.is_some() {
        CONTEXT_HEADER.chars().count() + 3
    } else {
        0
    };
    let budget = budget.saturating_sub(reserve);

    while prompt_chars_parts(&system, retrieval.as_deref(), state.as_deref(), &history, &input)
        > budget
        && !history.is_empty()
    {
        history.remove(0);
    }
    trim_optional(&mut state, &system, retrieval.as_deref(), &history, &input, budget);
    trim_optional(&mut retrieval, &system, state.as_deref(), &history, &input, budget);
    if prompt_chars_parts(&system, retrieval.as_deref(), state.as_deref(), &history, &input) > budget
    {
        let excess =
            prompt_chars_parts(&system, retrieval.as_deref(), state.as_deref(), &history, &input)
                - budget;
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
const CONTEXT_HEADER: &str =
    "【以下是背景资料，仅供你参考，不要在回复里复述或提到这段说明】";

/// 检索到的记忆/设定/前情提要，拼成一段标注清楚的背景块。
fn context_block(retrieval: Option<&str>, state: Option<&str>) -> Option<String> {
    let mut out = String::new();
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
pub fn assemble_rag_messages(
    system: &str,
    retrieval: Option<&str>,
    state: Option<&str>,
    history: &[Msg],
    input: &str,
) -> Vec<Msg> {
    assemble_rag_messages_with_budget(
        system,
        retrieval,
        state,
        history,
        input,
        MAX_PROMPT_CHARS,
        MAX_HISTORY_MESSAGES,
    )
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
    let mut combined = system.to_string();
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
