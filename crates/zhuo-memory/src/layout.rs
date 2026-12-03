//! 数据目录布局：全局数据与每会话独立库的落盘规则。
//!
//! ```text
//! data/
//! ├─ global/
//! │  ├─ zhuo-global.db   # 设置、会话索引、长期记忆、世界书、角色状态
//! │  ├─ characters/      # 角色卡（ST V3 兼容）
//! │  └─ lorebooks/       # 全局世界书
//! └─ chats/
//!    ├─ chat_xxx/
//!    │  └─ chat.db
//!    └─ chat_yyy/
//!       └─ chat.db
//! ```

use anyhow::Result;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use crate::config::{CHAT_DB, DEFAULT_DATA_DIR, GLOBAL_DB};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    root: PathBuf,
}

impl Layout {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// 环境变量 ZHUO_DATA_DIR，默认 ./data
    pub fn from_env_or_default() -> Self {
        match std::env::var("ZHUO_DATA_DIR") {
            Ok(dir) if !dir.trim().is_empty() => Self::new(dir),
            _ => Self::new(DEFAULT_DATA_DIR),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn global_dir(&self) -> PathBuf {
        self.root.join("global")
    }

    pub fn global_db(&self) -> PathBuf {
        self.global_dir().join(GLOBAL_DB)
    }

    pub fn characters_dir(&self) -> PathBuf {
        self.global_dir().join("characters")
    }

    pub fn lorebooks_dir(&self) -> PathBuf {
        self.global_dir().join("lorebooks")
    }

    pub fn chats_dir(&self) -> PathBuf {
        self.root.join("chats")
    }

    pub fn chat_dir(&self, chat_id: &str) -> PathBuf {
        self.chats_dir().join(chat_dir_name(chat_id))
    }

    pub fn chat_db(&self, chat_id: &str) -> PathBuf {
        self.chat_dir(chat_id).join(CHAT_DB)
    }

    /// 建好所有固定目录（幂等）。
    pub fn ensure_dirs(&self) -> Result<()> {
        for dir in [
            self.global_dir(),
            self.characters_dir(),
            self.lorebooks_dir(),
            self.chats_dir(),
        ] {
            std::fs::create_dir_all(&dir)?;
        }
        Ok(())
    }

    /// 已存在于磁盘的会话库 id（目录名 ↔ 原 id 的映射由 chat_id 写回 chat_meta）。
    pub fn list_chat_ids(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.chats_dir()) else {
            return Vec::new();
        };
        let mut ids: Vec<String> = entries
            .flatten()
            .filter(|e| e.path().join(CHAT_DB).is_file())
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .collect();
        ids.sort();
        ids
    }
}

/// 会话 id → 目录名：只留 [A-Za-z0-9_-]，被改写的追加短哈希防冲突。
pub fn chat_dir_name(chat_id: &str) -> String {
    let safe: String = chat_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if safe == chat_id && !safe.is_empty() && safe != "." && safe != ".." {
        return safe;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    chat_id.hash(&mut hasher);
    format!("{}-{:08x}", safe.trim_matches('_'), hasher.finish() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_ids_map_to_readable_dirs() {
        let l = Layout::new("data");
        assert_eq!(
            chat_dir_name("chat-1730000000000-1"),
            "chat-1730000000000-1"
        );
        assert_eq!(
            l.chat_db("chat-1"),
            PathBuf::from("data")
                .join("chats")
                .join("chat-1")
                .join("chat.db")
        );
        assert_eq!(l.global_db(), PathBuf::from("data/global/zhuo-global.db"));
    }

    #[test]
    fn unsafe_ids_are_sanitised_and_stay_unique() {
        let a = chat_dir_name("legacy-苏菲");
        let b = chat_dir_name("legacy-冬堡");
        assert!(a
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        assert_ne!(a, b, "不同 id 不能撞进同一个目录");
        assert_ne!(chat_dir_name(".."), "..");
        assert_ne!(chat_dir_name(""), "");
    }

    #[test]
    fn ensure_dirs_creates_expected_tree() {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_layout_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        let l = Layout::new(&p);
        l.ensure_dirs().unwrap();
        assert!(l.global_dir().is_dir());
        assert!(l.characters_dir().is_dir());
        assert!(l.lorebooks_dir().is_dir());
        assert!(l.chats_dir().is_dir());
        let _ = std::fs::remove_dir_all(&p);
    }
}
