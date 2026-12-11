//! 角色卡解析：纯 JSON（V1 / V2）与 PNG 内嵌卡（tEXt/zTXt/iTXt `chara` chunk）。
//!
//! 模块分工：
//! - [`types`]：Card / WorldBook / WorldEntry 数据结构
//! - [`hash`]：内容指纹短 hash
//! - [`worldbook`]：世界书解析、序列化与触发匹配
//! - [`card`]：角色卡 JSON 解析、V2 回写与文件加载
//! - [`pngcodec`]：PNG chunk 扫描与 base64/zlib/JSON 容错解码
//! - [`stchat`]：SillyTavern 聊天记录（`.jsonl`）解析

mod card;
mod hash;
mod pngcodec;
mod stchat;
mod types;
mod worldbook;

#[cfg(test)]
mod tests;

pub use card::{load_card, parse_card_bytes};
pub use pngcodec::write_v2_png;
pub use stchat::{parse_st_chat_jsonl, ImportedChat, ImportedMessage};
pub use types::{Card, WorldBook, WorldEntry};
pub use worldbook::{activated_entries, parse_world_book_bytes};
