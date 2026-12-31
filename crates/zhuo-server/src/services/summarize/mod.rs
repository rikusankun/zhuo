//! 后台记忆提取：N 轮未处理对话 → 模型总结 → 写回记忆库 + 标记已处理。
//!
//! 按「模型会碎」设计（蓝图 Phase 3）：
//! - 不强求 JSON 结构化——解析层尽力而为，拿到大概的总结文本就存；
//! - 任何一步失败都只跳过本轮（下轮对话会再触发），**绝不 panic**；
//! - 锁全部用 `unwrap_or_else(|e| e.into_inner())`，锁中毒也恢复而不是崩。
//!
//! 模块分工：
//! - [`card`]：记忆卡片结构、枚举归一、解析与渲染
//! - [`summary`]：纯文本 / 碎 JSON 摘要容错解析
//! - [`recap`]：前情提要清洗与复读判定
//! - [`prompts`]：提取 / 提要提示词与消息组装
//! - [`model`]：模型调用、聊天优先调度与超时
//! - [`segment`]：C2 语义切段 / C3 先猜再比
//! - [`runner`]：提取与提要领业务编排

mod card;
mod model;
mod prompts;
pub(crate) mod recap;
mod runner;
mod segment;
mod summary;

#[cfg(test)]
pub(crate) use card::parse_card_with;
pub use card::{parse_card, render_card, Card, Fact};
pub use recap::{clean_recap, RECAP_MAX_CHARS};
#[cfg(test)]
pub(crate) use runner::memory_rows;
pub use runner::{rebuild_recap, run_extraction};
pub use summary::extract_summary;
