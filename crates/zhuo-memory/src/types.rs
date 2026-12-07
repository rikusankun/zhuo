//! 记忆系统类型定义：MemoryHit、PromptHit、LoreEntry、ChatRecord。

use serde::Serialize;

/// 中置信记忆的标记：归属校验只缺一侧时由抽取流程追加。
pub const UNCERTAIN_TAG: &str = "〔待确认〕";

/// 一条待写入的长期记忆。
///
/// 以前一次提取只写一行：把整张卡片（多行事实 + 提要）拼成一段塞进 `summary`，
/// 检索命中就把整批注入提示词。现在一条事实一行、提要单独一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryRow {
    /// 正文：事实行是 `[类型] 主语 谓语 客体`，提要是 `提要：…`
    pub summary: String,
    /// `fact` / `summary`
    pub kind: &'static str,
    /// false = 模型没抄到原文证据，只留笔记，不进提示词
    pub confirmed: bool,
    /// 检索用的补充关键词（实体名），可以为空
    pub keywords: String,
}

impl MemoryRow {
    pub fn fact(summary: impl Into<String>, confirmed: bool, keywords: impl Into<String>) -> Self {
        Self {
            summary: summary.into(),
            kind: "fact",
            confirmed,
            keywords: keywords.into(),
        }
    }

    pub fn batch_summary(summary: impl Into<String>) -> Self {
        Self {
            summary: summary.into(),
            kind: "summary",
            confirmed: true,
            keywords: String::new(),
        }
    }

    /// 去空格与标点、统一小写，用来判「同一条事实」。
    ///
    /// 只做精确比对（不含近义）：写入时同批重放要幂等，近义合并交给
    /// 实体笔记那一层（`vault::near_same_fact`），两处职责不要混。
    pub fn key(&self) -> String {
        self.summary
            .replace(UNCERTAIN_TAG, "")
            .chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(|c| c.to_lowercase())
            .collect()
    }
}

/// 长期记忆检索命中结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryHit {
    pub id: i64,
    pub summary: String,
    pub keywords: String,
    pub source_round: i64,
    pub created_at: String,
}

impl MemoryHit {
    /// 置信度：带〔待确认〕标记的是中置信（主体/客体有一侧没在原文出现）。
    pub fn confidence(&self) -> &'static str {
        if self.summary.contains(UNCERTAIN_TAG) {
            "mid"
        } else {
            "high"
        }
    }

    /// 去掉展示用的标记，正文本身保持原样（提示词里仍能带出不确定信号）。
    pub fn display_summary(&self) -> String {
        self.summary.replace(UNCERTAIN_TAG, "").trim().to_string()
    }
}

/// Prompt 注入命中：记忆或设定条目。
#[derive(Debug, Clone, PartialEq)]
pub struct PromptHit {
    pub kind: &'static str,
    pub title: String,
    pub content: String,
    pub score: f64,
}

/// 世界书 / lore 条目：SillyTavern 兼容的触发规则字段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoreEntry {
    pub source_key: String,
    pub title: String,
    pub triggers: String,
    pub secondary_triggers: String,
    pub content: String,
    pub constant: bool,
    pub enabled: bool,
    pub selective: bool,
    pub case_sensitive: bool,
    pub match_whole_words: bool,
    pub order: i64,
    pub scan_depth: Option<usize>,
}

/// 聊天会话记录。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ChatRecord {
    pub id: String,
    pub card: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
}
