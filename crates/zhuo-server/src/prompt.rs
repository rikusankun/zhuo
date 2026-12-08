//! 紧凑 Prompt 组装：角色核心信息、检索片段、角色状态和最近历史均有硬长度限制。
pub use crate::history_formatter::{
    assemble_rag_messages_with_budget, estimate_prompt_tokens, prompt_chars,
};
pub use crate::lore_injector::{render_state, retrieval_block, world_text};
pub use crate::system_prompt::{minimal_system_prompt, system_prompt};

/// 推理端的 `-c`：**prompt 与生成共用的总窗口**，不是 prompt 的上限。
///
/// 对应 `scripts/start-llama-server.ps1` 的 `-Context`。两边必须一致：
/// 以前这里是隐式的 3400，比 3072 的池子还大，靠 1.45 字/token 的保守折算才没炸，
/// 那是未爆的雷，不是约束。
pub const SERVER_CONTEXT_TOKENS: usize = 3072;

/// 预留给生成侧的 token：一轮回复 + 聊天模板头。3072 窗口下取 512，
/// 意味着回复超过 512 token 会被窗口截断，而不是整轮失败。
pub const GENERATION_RESERVE_TOKENS: usize = 512;

/// 单次请求输入 token 的硬上限 = 总窗口 − 生成预留。
///
/// 不跟用户设的上下文走：把窗口调到 8192、16384 也只是让服务端池子变大，
/// 输入仍然封在这里。理由三条——本机 12 层在 GPU，多 1000 token 就多 3.4 秒首字；
/// llama-server 撞上窗口边界会截断或报错，不像 Ollama 会自己滑窗；
/// 上下文一长，模型注意力也会散。
pub const MAX_PROMPT_TOKENS: usize = SERVER_CONTEXT_TOKENS - GENERATION_RESERVE_TOKENS;

/// 1 个汉字约 1.45 个 token（GLM tokenizer 实测），拉丁文约 4 字符 1 token。
/// 预算按最坏情况折算字符数，宁可少喂。
pub const CHARS_PER_TOKEN: usize = 145; // 100 字 = 145 token 的整数写法

/// 上下文 token 上限换算成提示词字符预算。
///
/// 两个约束相乘：先从窗口里扣掉生成预留，再封进 [`MAX_PROMPT_TOKENS`]。
/// 3072 上下文 → 2560 token → 1765 字；8192 上下文 → 仍封在 1765 字。
/// 窗口小于 1024 时抬到 1200 字下限（那种窗口本就装不下完整人设，属已知边界）。
pub fn budget_chars(context_tokens: Option<u32>) -> usize {
    let ctx_tokens = context_tokens.unwrap_or(SERVER_CONTEXT_TOKENS as u32) as usize;
    let usable = ctx_tokens
        .saturating_sub(GENERATION_RESERVE_TOKENS)
        .min(MAX_PROMPT_TOKENS);
    (usable.saturating_mul(100) / CHARS_PER_TOKEN).max(1200)
}

/// 上下文越长，能保留的历史轮数越多。默认按 [`SERVER_CONTEXT_TOKENS`]，
/// 会跟 [`budget_chars`] 的字符预算一起收口（条数上限只是粗筛，真实截断看预算）。
pub fn budget_history(context_tokens: Option<u32>) -> usize {
    match context_tokens.unwrap_or(SERVER_CONTEXT_TOKENS as u32) {
        0..=3072 => 10,
        3073..=6144 => 16,
        6145..=12288 => 24,
        _ => 32,
    }
}
