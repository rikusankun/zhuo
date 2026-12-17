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
    /// 正文：事实行是 `[类型] 主语 谓语 客体`，提要是不带前缀的整段提要
    pub summary: String,
    /// `fact` / `summary`
    pub kind: &'static str,
    /// false = 模型没抄到原文证据，只留笔记，不进提示词
    pub confirmed: bool,
    /// 检索用的补充关键词（实体名），可以为空
    pub keywords: String,
    /// OKM 新鲜度：永恒 / 带时间戳 / 指针
    pub freshness: crate::freshness::Freshness,
    /// 带时间戳事实的「截至何时」（`2026-12-09` / `第12轮`）
    pub valid_from: String,
    /// 指针事实指向的真相源
    pub pointer: String,
    /// B2 引证：抽取时模型引用的原文一句（q）
    pub evidence: String,
    /// B2 引证位置（`卷1#12`）
    pub evidence_ref: String,
}

impl MemoryRow {
    pub fn fact(summary: impl Into<String>, confirmed: bool, keywords: impl Into<String>) -> Self {
        Self {
            summary: summary.into(),
            kind: "fact",
            confirmed,
            keywords: keywords.into(),
            freshness: crate::freshness::Freshness::Timeless,
            valid_from: String::new(),
            pointer: String::new(),
            evidence: String::new(),
            evidence_ref: String::new(),
        }
    }

    /// 从一行事实（笔记里那种带 `@恒/@于/@源:` 标记的行）构造。
    ///
    /// 标记在正文里保留：注入提示词时模型能看到「截至 2026-12-09」，
    /// 就不会把三天前的状态当成此刻的事实继续往下编。
    pub fn from_line(line: &str, confirmed: bool, keywords: impl Into<String>) -> Self {
        let parsed = crate::freshness::parse(line);
        Self {
            summary: parsed.text,
            kind: "fact",
            confirmed,
            keywords: keywords.into(),
            freshness: parsed.freshness,
            valid_from: parsed.valid_from,
            pointer: parsed.pointer,
            evidence: parsed.evidence,
            evidence_ref: parsed.evidence_ref,
        }
    }

    /// 带时间戳的事实。
    pub fn dated(
        summary: impl Into<String>,
        when: impl Into<String>,
        confirmed: bool,
        keywords: impl Into<String>,
    ) -> Self {
        Self {
            summary: summary.into(),
            kind: "fact",
            confirmed,
            keywords: keywords.into(),
            freshness: crate::freshness::Freshness::Dated,
            valid_from: when.into(),
            pointer: String::new(),
            evidence: String::new(),
            evidence_ref: String::new(),
        }
    }

    /// 一条「话中」：角色说出口的话（承诺、声称、疑问），不是发生的事实。
    ///
    /// `kind = 'claim'`，`fact_key` 带 `claim:` 前缀，不进 FTS、永不参与槽位顶替。
    pub fn claim(summary: impl Into<String>, confirmed: bool, keywords: impl Into<String>) -> Self {
        Self {
            summary: summary.into(),
            kind: "claim",
            confirmed,
            keywords: keywords.into(),
            freshness: crate::freshness::Freshness::Timeless,
            valid_from: String::new(),
            pointer: String::new(),
            evidence: String::new(),
            evidence_ref: String::new(),
        }
    }

    pub fn batch_summary(summary: impl Into<String>) -> Self {
        Self {
            summary: summary.into(),
            kind: "summary",
            confirmed: true,
            keywords: String::new(),
            freshness: crate::freshness::Freshness::Timeless,
            valid_from: String::new(),
            pointer: String::new(),
            evidence: String::new(),
            evidence_ref: String::new(),
        }
    }

    /// 挂上引证（原文 + 位置）；任一侧可空。
    pub fn with_evidence(
        mut self,
        evidence: impl Into<String>,
        evidence_ref: impl Into<String>,
    ) -> Self {
        self.evidence = evidence.into();
        self.evidence_ref = evidence_ref.into();
        self
    }

    /// 会变的状态事实才有「槽位」：同主语同谓语只能有一条算数。
    ///
    /// 先解标记再算：待确认的正文尾巴挂着〔待确认〕，直接拿来做槽位
    /// 会把它算成另一个主语。
    pub fn slot(&self) -> Option<String> {
        if self.kind != "fact" || self.freshness == crate::freshness::Freshness::Timeless {
            return None;
        }
        let parsed = crate::freshness::parse(&self.summary);
        crate::freshness::slot(&parsed.text)
    }

    /// 注入提示词时带的正文：带时间戳的补一句「截至」，免得被读成此刻。
    pub fn prompt_text(&self) -> String {
        match self.freshness {
            crate::freshness::Freshness::Dated if !self.valid_from.trim().is_empty() => {
                format!("{}（截至 {}）", self.summary, self.valid_from.trim())
            }
            crate::freshness::Freshness::Pointer if !self.pointer.trim().is_empty() => {
                format!("{}（出处：{}）", self.summary, self.pointer.trim())
            }
            _ => self.summary.clone(),
        }
    }

    /// 去空格与标点、统一小写，用来判「同一条事实」。
    ///
    /// 只做精确比对（不含近义）：写入时同批重放要幂等，近义合并交给
    /// 实体笔记那一层（`vault::near_same_fact`），两处职责不要混。
    /// 话中加 `claim:` 前缀，与同字面的事实永不互相顶替。
    pub fn key(&self) -> String {
        let k = normalized_key(&self.summary);
        if self.kind == "claim" {
            format!("claim:{k}")
        } else {
            k
        }
    }
}

/// 把一段正文归一化成可比对的键：去掉待确认标记，只留字母数字并转小写。
///
/// 记忆写入时用它算 `fact_key`；检索层用它给命中项一个稳定的来源标识，
/// 回放测试要靠这个标识断言「召回到了哪一条」。
pub fn normalized_key(text: &str) -> String {
    text.replace(UNCERTAIN_TAG, "")
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// 长期记忆检索命中结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryHit {
    pub id: i64,
    pub summary: String,
    pub keywords: String,
    pub source_round: i64,
    pub created_at: String,
    /// B2 引证原文（模型抽到的 q）；空 = 当时没有
    pub evidence: String,
    /// B2 引证位置（`卷1#12`）；空 = 没定位到
    pub evidence_ref: String,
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

/// Prompt 注入命中：记忆、世界书条目或正文片段。
#[derive(Debug, Clone, PartialEq)]
pub struct PromptHit {
    /// 通道名：`记忆` / `设定` / `正文`。
    pub kind: &'static str,
    pub title: String,
    pub content: String,
    /// 相关性分数：**RRF 融合分，越大越相关**（约 0.03 量级）。
    ///
    /// 以前这里是各通道自己的 bm25 原始分（越小越相关），跨通道没法比，
    /// 混在一起排序就是拍脑袋。现在统一换成 RRF，同一个量纲可直接排序。
    pub score: f64,
    /// 命中来源的可追溯标识：
    /// 记忆 = `fact_key`（提要用归一化正文），世界书 = `source_key`，
    /// 正文 = `vault:<相对路径>#<消息号段>`。
    ///
    /// 回放测试靠它断言「召回到了哪一条」，没有它就只能说「好像召回到了」。
    pub key: Option<String>,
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

/// 注入台账里的一条：这一轮喂给模型的某一个条目（B2）。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InjectionEntry {
    /// 来自哪一块：前情提要 / 实体档案 / 久远旧事 / 检索命中 / 角色状态
    pub channel: String,
    /// 条目的稳定标识：记忆是 fact_key，实体档案是实体名，块级是 recap 等
    pub hit_key: String,
    /// 面板上显示的名字
    pub title: String,
    /// 这条真正进了提示词的字数
    pub chars: usize,
}

/// 线索（B3）：悬而未决的承诺 / 疑问 / 目标。
///
/// 真相在书库 `事件/线索.md`，这张结构只是内存形态与 `threads` 索引表的行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ThreadRow {
    /// 稳定键：`thread_key(kind, subject, relation, object)`
    pub key: String,
    /// 承诺 / 疑问 / 目标
    pub kind: String,
    pub subject: String,
    pub relation: String,
    pub object: String,
    /// open / closed
    pub status: String,
    /// 许下时的轮次（`@开:第N轮`），0 = 没记
    pub open_round: i64,
    /// 了结时的轮次（`@结:第N轮`），0 = 未结
    pub close_round: i64,
    /// 书键（vault 目录名）
    pub book: String,
}

/// 线索键：同一线索的开、结行必须算出同一个键，才能折叠成最新状态。
pub fn thread_key(kind: &str, subject: &str, relation: &str, object: &str) -> String {
    let joined = format!("{} {} {}", subject.trim(), relation.trim(), object.trim());
    format!("{}:{}", kind.trim(), normalized_key(&joined))
}

/// 写一条线索到 `线索.md` 的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadWrite {
    /// 新开了一条悬而未决的线索
    Opened,
    /// 给已有线索补上了 `## 已了`
    Closed,
    /// 同一句已经存在 / 这条线索已经是 open，不重复写
    Duplicate,
    /// 孤立的关闭指令：找不到对应的未了线索，丢弃
    NoOpen,
}

/// 从 `injection_log` 读出的一行（带轮次与时间）。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InjectionLogRow {
    /// 轮次：这一轮落库后的 assistant 消息 id
    pub round: i64,
    pub channel: String,
    pub hit_key: String,
    pub title: String,
    pub chars: usize,
    pub created_at: String,
}
