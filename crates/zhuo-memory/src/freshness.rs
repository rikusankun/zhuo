//! OKM 新鲜度三态：一条事实只能是「永恒 / 带时间戳 / 指向真相源」三者之一。
//!
//! 出处：obsidian-second-brain 的 freshness policy ——
//! 「A fact that can change within ~7 days is never written bare.」
//! 裸的现在时断言（「苏菲在冬堡」）今天为真、下周就是谎话，而且读起来仍像真话。
//!
//! 落到 zhuo 的事实行上：行尾带一个标记，事实本体不写标记。
//!
//! ```text
//! - [设定] 苏菲 是 学生 @恒 #角色              ← 永恒（角色底色，不会变）
//! - [状态] 苏菲 位于 冬堡 @于2026-12-09 #地点   ← 带时间戳（会变，写清哪天为真）
//! - [线索] 苏菲 持有 铜钥匙 @源:第一册#12 #物品  ← 指针（真相在正文里，只留引用）
//! ```
//!
//! 不写标记 = 永恒。老数据全是裸行，这条默认值让它们原样成立，
//! 迁移不需要逐条改写。

use crate::types::{normalized_key, UNCERTAIN_TAG};

/// 事实的新鲜度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Freshness {
    /// 不会变：身份、性格、出身、世界规则。
    #[default]
    Timeless,
    /// 会变，但写清了「截至何时为真」：位置、状态、持有物、关系进展。
    Dated,
    /// 真相在别处（正文片段、世界书条目），这里只留引用。
    Pointer,
}

impl Freshness {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Timeless => "timeless",
            Self::Dated => "dated",
            Self::Pointer => "pointer",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim() {
            "dated" => Self::Dated,
            "pointer" => Self::Pointer,
            _ => Self::Timeless,
        }
    }
}

/// 解析后的事实行：干净正文 + 新鲜度信息。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedFact {
    /// 去掉标记的正文，`[类型] 主语 谓语 客体`
    pub text: String,
    pub freshness: Freshness,
    /// 带时间戳的事实：`2026-12-09` 或 `第12轮`；其余为空
    pub valid_from: String,
    /// 指针事实指向的真相源（`第一册#12`、`世界书/冬堡`）；其余为空
    pub pointer: String,
    /// 引证位置（`卷1#12`）；没有引证标记为空
    pub evidence_ref: String,
    /// 引证原文（抽取时的 q）；没有引证标记为空
    pub evidence: String,
}

/// 标记：`@恒` / `@于<when>` / `@源:<ref>` / `@证:<位置>「原文」` / `@废:<原因>`（B6 作废）。
pub const MARK_TIMELESS: &str = "@恒";
pub const MARK_DATED: &str = "@于";
pub const MARK_POINTER: &str = "@源:";
/// B6 作废标记：行尾追加 `@废:第N轮重写`，读取/检索/注入一律跳过带它的行。
pub const VOID_MARK: &str = "@废:";

pub fn is_voided(line: &str) -> bool {
    line.contains(VOID_MARK)
}

/// 给一行打上作废标记（幂等）。标记落在行尾，不删原行。
pub fn mark_void(line: &str, reason: &str) -> String {
    let s = line.trim_end();
    if is_voided(s) {
        return s.to_string();
    }
    format!("{s} {VOID_MARK}{}", reason.trim())
}

/// 去掉行尾的作废标记（恢复用）。
pub fn strip_void(line: &str) -> String {
    match line.find(VOID_MARK) {
        Some(i) => line[..i].trim_end().to_string(),
        None => line.trim_end().to_string(),
    }
}

/// 把一行事实（可带 `- ` 前缀、可带 `#类目` 尾巴）拆成正文与新鲜度。
///
/// 标记只认行尾那一个：`@于2026-12-09` 出现在句子中间当普通文本对待，
/// 免得正文里本来就有个 `@` 就把整条事实判错。
pub fn parse(line: &str) -> ParsedFact {
    let s = line.trim();
    let s = s.strip_prefix("- ").unwrap_or(s).trim();
    // 先去 Dataview 类目标签，再去标记：标签是笔记侧的事，和新鲜度无关
    let s = match s.rfind(" #") {
        Some(i) => s[..i].trim(),
        None => s,
    };
    let s = s.replace(UNCERTAIN_TAG, "");
    let s = s.trim();
    // B2 引证：`@证:<位置>「<原文>」` 排在新鲜度标记之后，先拆掉再判新鲜度，
    // 否则尾巴上的 `@证:` 会挡住 `@恒 / @于 / @源:` 的识别。
    let (body, evidence_ref, evidence) = crate::vault::split_proof(s);
    let s = body.trim();

    if let Some(head) = s.strip_suffix(MARK_TIMELESS) {
        return ParsedFact {
            text: head.trim().to_string(),
            freshness: Freshness::Timeless,
            evidence_ref,
            evidence,
            ..Default::default()
        };
    }
    if let Some(i) = s.rfind(MARK_POINTER) {
        let (head, tail) = s.split_at(i);
        let reference = tail[MARK_POINTER.len()..].trim();
        if !reference.is_empty() {
            return ParsedFact {
                text: head.trim().to_string(),
                freshness: Freshness::Pointer,
                pointer: reference.to_string(),
                evidence_ref,
                evidence,
                ..Default::default()
            };
        }
    }
    if let Some(i) = s.rfind(MARK_DATED) {
        let (head, tail) = s.split_at(i);
        let when = tail[MARK_DATED.len()..].trim();
        // `@于` 后面必须跟点东西，否则当它是正文里恰好出现的两个字
        if !when.is_empty() && !when.contains(char::is_whitespace) {
            return ParsedFact {
                text: head.trim().to_string(),
                freshness: Freshness::Dated,
                valid_from: when.to_string(),
                evidence_ref,
                evidence,
                ..Default::default()
            };
        }
    }
    ParsedFact {
        text: s.to_string(),
        freshness: Freshness::Timeless,
        evidence_ref,
        evidence,
        ..Default::default()
    }
}

/// 给正文补上行尾标记；`Timeless` 不写标记（默认态，少写字）。
pub fn decorate(text: &str, freshness: Freshness, when: &str, pointer: &str) -> String {
    let text = text.trim();
    match freshness {
        Freshness::Timeless => text.to_string(),
        Freshness::Dated if !when.trim().is_empty() => {
            format!("{text} {MARK_DATED}{}", when.trim())
        }
        Freshness::Pointer if !pointer.trim().is_empty() => {
            format!("{text} {MARK_POINTER}{}", pointer.trim())
        }
        // 缺了必需信息就退回永恒：宁可少一个标记，也不要写出「@于」后面空着
        _ => text.to_string(),
    }
}

/// 会随时间变的状态谓语。命中这些词的事实必须带 `@于` 或 `@源:`，
/// 否则就是规范禁止的「裸的现在时断言」。
///
/// 只收真正会漂的词。`是` / `叫` / `属于` 这类多半在描述底色，不该被强求时间戳，
/// 收太宽会把大量永恒设定误判成违规。
pub const STATE_VERBS: &[&str] = &[
    "位于", "在", "身处", "住", "住在", "前往", "来到", "离开", "穿着", "戴着", "持有", "拿着",
    "携带", "拥有", "心情", "情绪", "好感", "年龄", "岁", "等级", "修为", "境界", "血量", "受伤",
    "昏迷",
];

/// 这条事实是不是「一写就过期」的状态断言，却没带任何时间戳。
pub fn is_violation(text: &str) -> bool {
    let parsed = parse(text);
    if parsed.freshness != Freshness::Timeless {
        return false;
    }
    let Some(pred) = predicate_of(&parsed.text) else {
        return false;
    };
    STATE_VERBS.iter().any(|v| pred.contains(v))
}

/// 取 `[类型] 主语 谓语 客体` 里的谓语；格式不对返回 None。
pub fn predicate_of(text: &str) -> Option<&str> {
    let t = text.trim();
    let body = t.strip_prefix('[')?;
    let close = body.find(']')?;
    body[close + 1..].split_whitespace().nth(1)
}

/// 取主语。
pub fn subject_of(text: &str) -> Option<&str> {
    let t = text.trim();
    let body = t.strip_prefix('[')?;
    let close = body.find(']')?;
    body[close + 1..].split_whitespace().next()
}

/// 冲突槽位：同主语 + 同谓语 = 同一个会变的槽。
///
/// 用它判「新事实顶掉旧事实」：苏菲的「位于」只有一个真值，
/// 今天在冬堡、明天在雪原，两条同时算数就是自相矛盾。
///
/// 永恒事实不参与顶替（`fact_slot` 留空），因为两道菜可以同时成立，
/// 「是学生」和「是剑修」也不冲突。
pub fn slot(text: &str) -> Option<String> {
    let (subject, predicate) = (subject_of(text)?, predicate_of(text)?);
    // 谓语本身太泛（一个字的「在」）时，槽位会退化成「谁都在哪」这种大杂烩，
    // 所以要求主语、谓语都不为空即可；宁可用窄了丢一次覆盖，也不要用宽了互相顶掉。
    Some(normalized_key(&format!("{subject}{predicate}")))
}

/// 今天（UTC，`2026-12-09`）。抽取时给状态事实盖的时间戳。
pub fn today() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{:02}-{:02}", if m <= 2 { y + 1 } else { y }, m, d)
}

/// 自动给一条事实行盖新鲜度标记。
///
/// 模型只被要求吐 `[类型] 主语 谓语 客体`，不指望它自觉写 `@于`——
/// 让它选「这条会不会变」它一定会挑时髦的说法。改成规则判定：
/// 谓语是会漂的状态词，就盖当天日期；否则按永恒处理。
///
/// `#类目` 标签在标记之后，Dataview 才不会把标记当成标签的一部分。
pub fn auto_tag_line(line: &str, when: &str) -> String {
    let s = line.trim();
    let (head, tag) = match s.rfind(" #") {
        Some(i) => (s[..i].trim(), &s[i..]),
        None => (s, ""),
    };
    if !is_violation(head) {
        return s.to_string();
    }
    let tagged = format!("{head} {MARK_DATED}{when}");
    if tag.is_empty() {
        tagged
    } else {
        format!("{tagged}{tag}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_line_is_timeless_for_backward_compat() {
        let p = parse("- [设定] 苏菲 是 学生 #角色");
        assert_eq!(p.text, "[设定] 苏菲 是 学生");
        assert_eq!(p.freshness, Freshness::Timeless);
        assert!(p.valid_from.is_empty());
    }

    #[test]
    fn dated_marker_is_stripped_from_body() {
        let p = parse("- [状态] 苏菲 位于 冬堡 @于2026-12-09 #地点");
        assert_eq!(p.text, "[状态] 苏菲 位于 冬堡");
        assert_eq!(p.freshness, Freshness::Dated);
        assert_eq!(p.valid_from, "2026-12-09");
    }

    #[test]
    fn pointer_marker_keeps_reference() {
        let p = parse("- [线索] 苏菲 持有 铜钥匙 @源:第一册#12 #物品");
        assert_eq!(p.text, "[线索] 苏菲 持有 铜钥匙");
        assert_eq!(p.freshness, Freshness::Pointer);
        assert_eq!(p.pointer, "第一册#12");
    }

    #[test]
    fn marker_in_the_middle_is_plain_text() {
        let p = parse("- [设定] 苏菲 说 @于 是 口头禅 #角色");
        assert_eq!(p.freshness, Freshness::Timeless);
        assert!(p.text.contains("@于"));
    }

    #[test]
    fn decorate_round_trips() {
        let line = decorate("[状态] 苏菲 位于 冬堡", Freshness::Dated, "2026-12-09", "");
        assert_eq!(line, "[状态] 苏菲 位于 冬堡 @于2026-12-09");
        assert_eq!(parse(&line).valid_from, "2026-12-09");
    }

    #[test]
    fn proof_marker_is_split_out_before_freshness_markers() {
        let line = "[状态] 苏菲 位于 冬堡 @于2026-12-09 @证:卷1#12「我住在冬堡」 #地点";
        let p = parse(line);
        assert_eq!(p.text, "[状态] 苏菲 位于 冬堡");
        assert_eq!(p.freshness, Freshness::Dated);
        assert_eq!(p.valid_from, "2026-12-09");
        assert_eq!(p.evidence_ref, "卷1#12");
        assert_eq!(p.evidence, "我住在冬堡");

        // 只有原文、没有位置
        let only_q = parse("[身份] 苏菲 是 学徒 @证:「苏菲是学徒」 #角色");
        assert_eq!(only_q.text, "[身份] 苏菲 是 学徒");
        assert_eq!(only_q.evidence_ref, "");
        assert_eq!(only_q.evidence, "苏菲是学徒");

        // 没有标记时字段为空、正文不变
        let bare = parse("[身份] 苏菲 是 学徒 #角色");
        assert!(bare.evidence.is_empty() && bare.evidence_ref.is_empty());
        assert_eq!(bare.text, "[身份] 苏菲 是 学徒");
    }

    #[test]
    fn decorate_without_when_falls_back_to_timeless() {
        let line = decorate("[状态] 苏菲 位于 冬堡", Freshness::Dated, "", "");
        assert_eq!(line, "[状态] 苏菲 位于 冬堡");
    }

    #[test]
    fn state_verb_without_stamp_is_a_violation() {
        assert!(is_violation("[状态] 苏菲 位于 冬堡"));
        assert!(is_violation("[状态] 苏菲 持有 铜钥匙"));
        assert!(!is_violation("[状态] 苏菲 位于 冬堡 @于2026-12-09"));
        assert!(!is_violation("[设定] 苏菲 是 学生"));
    }

    #[test]
    fn slot_groups_same_subject_and_predicate() {
        let a = slot("[状态] 苏菲 位于 冬堡");
        let b = slot("[状态] 苏菲 位于 雪原");
        let c = slot("[状态] 林恩 位于 冬堡");
        assert_eq!(a, b);
        assert_ne!(a, c);
    }
}
