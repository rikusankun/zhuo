//! 紧凑 Prompt 组装：角色核心信息、检索片段、角色状态和最近历史均有硬长度限制。
pub use crate::history_formatter::{
    assemble_rag_messages_with_budget, estimate_prompt_tokens, prompt_chars,
};
pub use crate::lore_injector::{render_state, retrieval_block, world_text};
pub use crate::system_prompt::{minimal_system_prompt, system_prompt};

/// 单次请求输入 token 的硬上限。
///
/// 不跟上下文窗口走：用户把窗口调到 8192、16384，输入也不许超过 3400。
/// 理由有三条——本机 12 层在 GPU、prefill 约 20ms/token，多 1000 token 就多 20 秒首字；
/// llama-server 对超长 prompt 直接报错，不像 Ollama 会自己滑窗，踩线就是整轮失败；
/// 上下文一长，模型注意力也会散。3400 是「能记住足够多」和「不炸、不慢」的交点。
pub const MAX_PROMPT_TOKENS: usize = 3400;

/// 1 个汉字约 1.45 个 token（GLM tokenizer 实测），拉丁文约 4 字符 1 token。
/// 预算按最坏情况折算字符数，宁可少喂。
pub const CHARS_PER_TOKEN: usize = 145; // 100 字 = 145 token 的整数写法

/// 上下文 token 上限换算成提示词字符预算。
///
/// 同时受两个约束：上下文的一半多一点（留输出余量），以及 [`MAX_PROMPT_TOKENS`] 的硬顶。
/// 4096 上下文 → 2253 字；8192 上下文 → 仍封在 2344 字（3400 token / 1.45）。
pub fn budget_chars(context_tokens: Option<u32>) -> usize {
    let ctx_tokens = context_tokens.unwrap_or(4096) as usize;
    let by_context = ctx_tokens.saturating_mul(55) / 100;
    let by_hard_cap = MAX_PROMPT_TOKENS.saturating_mul(100) / CHARS_PER_TOKEN;
    by_context.min(by_hard_cap).max(1200)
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
