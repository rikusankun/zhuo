//! 紧凑 Prompt 组装：角色核心信息、检索片段、角色状态和最近历史均有硬长度限制。

pub use crate::history_formatter::{
    assemble_rag_messages_with_budget, estimate_prompt_tokens, prompt_chars,
};
pub use crate::history_formatter::MAX_PROMPT_CHARS;
pub use crate::lore_injector::{retrieval_block, render_state, world_text};
pub use crate::system_prompt::{minimal_system_prompt, system_prompt};

/// 上下文 token 上限换算成提示词字符预算（中文约 1 token ≈ 1.6 字，留 40% 给输出）。
pub fn budget_chars(context_tokens: Option<u32>) -> usize {
    let tokens = context_tokens.unwrap_or(4096) as usize;
    (tokens.saturating_mul(62) / 100).max(1200)
}

/// 上下文越长，能保留的历史轮数越多。
pub fn budget_history(context_tokens: Option<u32>) -> usize {
    match context_tokens.unwrap_or(4096) {
        0..=3072 => 10,
        3073..=6144 => 16,
        6145..=12288 => 24,
        _ => 32,
    }
}
