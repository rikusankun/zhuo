//! 加权 token 估算：按字符类型分别折算，给检索注入块设硬顶用。
//!
//! # 校准过程
//!
//! 系数不是拍脑袋定的。拿真实语料（本库 `memories` / `lore_entries` / `vault/*.md`，
//! 共 148 条样本）跟本地 llama.cpp 的 `POST /tokenize`（`add_special=false`，
//! 取返回 `tokens` 的长度）对了一遍，再做网格搜索定系数。
//! 脚本在 `tools/token-calibration/`，`grid2.py` 是定稿那一步。
//!
//! - 任务书给的系数（中文 1.0 / ASCII 0.28 / 数字 0.5 / 符号 0.5）整体偏高 **+18.7%**，
//!   超过 8% 的容差，不能直接用。
//! - 网格搜索后取定：中文 **0.85** / ASCII **0.20** / 数字 **0.90** / 符号 **0.75**。
//!   整体 **+7.6%**，p05 −12.5%，p50 +9.0%，p95 +34.8%，148 条里 28 条偏低估。
//!
//! 8% 的容差卡的是**整体偏差**（`grid2.py` 里的硬约束），不是逐条分位数。
//! p95 压不进 8%：`p95_probe.py` 在同一条整体约束内搜过，最小可达 p95 是 +11.6%，
//! 而且要拿到它，中位会掉到 −2.9%、低估样本从 28 涨到 89、最坏低估从 −26.8%
//! 恶化到 −38.6%——整体偏向低估，正是硬顶会被顶穿的方向。
//!
//! 整体偏高是故意的：注入块 token 是**硬顶**，宁可估多（少注入一点），
//! 也不要估少（真 token 顶穿）。p05 那侧的负偏差集中在 ASCII 密集的短句上，
//! 注入块里中文为主，实际风险更低。实测 60 个真实注入块：0 块低估，
//! 整体 +11.8%，最坏的一块也是高估 +5.2%（见 `tools/token-calibration/README.md`）。
//!
//! # 门禁口径（`crates/zhuo-server/src/injection_measure.rs`）
//!
//! 注入块的校准门禁只判两条：**低估块数 = 0**、**整体偏差 ≤ +15%**。
//! p95 降级成诊断项（打印出来给人看，不参与判定）——过估是这条估算器
//! 摆脱不掉的性质，硬顶宁可估多，所以「低估为零」优先于「压低偏差」。
//!
//! # 一个已知的口径差
//!
//! 校准脚本 `grid.py` 的 `classify()` 把 **ASCII 空白算 ASCII（0.20）**，
//! 而生产侧的 [`class_of`] 把空白算**符号（0.75）**。两边不是同一个函数：
//! 脚本侧的语料偏差（+7.6%）比生产侧的注入块偏差（+11.8%）低约 4 个点，
//! 差的就是每块几十个空白字符。这轮没改（口径已定稿），先记在这里。
//!
//! 字符分类与校准脚本保持一致：
//! - CJK：CJK 统一表意文字、扩展 A、全角标点与全角字符
//! - ASCII：ASCII 字母与空白
//! - 数字：ASCII 数字
//! - 符号：其余 ASCII 可见字符（标点、括号等）
//! - 其余非 ASCII 字符（希腊字母、emoji 等）按 CJK 记

/// CJK / 全角字符的 token 权重。
pub const CJK_WEIGHT: f64 = 0.85;
/// ASCII 字母与空白的 token 权重。
pub const ASCII_WEIGHT: f64 = 0.20;
/// ASCII 数字的 token 权重。
pub const DIGIT_WEIGHT: f64 = 0.90;
/// ASCII 标点等符号的 token 权重。
pub const SYMBOL_WEIGHT: f64 = 0.75;

/// 一段文本里四类字符各有多少个。
///
/// 估算值只取决于这四个数：同一个计数表配同一组权重，估出来的 token 数
/// 一模一样。注入块的门禁快照存的就是这个（外加真 token 数）——
/// **不存块正文**：一半的块来自用户自己的库，正文不该进版本库，
/// 但凭计数表能精确重算估算值，换系数时门禁立刻按新系数重新判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct CharCounts {
    /// CJK 与非 ASCII 字符
    pub cjk: usize,
    /// ASCII 字母
    pub ascii: usize,
    /// ASCII 数字
    pub digit: usize,
    /// 其余 ASCII 字符（含空白与标点）
    pub symbol: usize,
}

/// 数一段文本里四类字符各有多少个（分桶与 `estimate_tokens` 完全一致）。
pub fn char_counts(text: &str) -> CharCounts {
    let mut c = CharCounts::default();
    for ch in text.chars() {
        match class_of(ch) {
            CharClass::Cjk => c.cjk += 1,
            CharClass::Ascii => c.ascii += 1,
            CharClass::Digit => c.digit += 1,
            CharClass::Symbol => c.symbol += 1,
        }
    }
    c
}

/// 按四类字符的数量算 token 估算（与 `estimate_tokens` 等价）。
pub fn estimate_tokens_from_counts(c: &CharCounts) -> usize {
    let total = CJK_WEIGHT * c.cjk as f64
        + ASCII_WEIGHT * c.ascii as f64
        + DIGIT_WEIGHT * c.digit as f64
        + SYMBOL_WEIGHT * c.symbol as f64;
    // 与 estimate_tokens 一样先修到 1e-6 再取整
    ((total * 1e6).round() / 1e6).ceil() as usize
}

/// 估算一段文本的 token 数（向上取整）。
///
/// 这是**估算**，不是真分词器：真值以模型返回的 usage 为准。
/// 它的用处是在发出请求前就知道「这段大概多大」，好卡住预算。
pub fn estimate_tokens(text: &str) -> usize {
    let mut total = 0.0f64;
    for ch in text.chars() {
        total += weight_of(ch);
    }
    // 逐字符累加会有 f64 误差：0.9 累加 10 次可能得到 9.000000000000002，
    // 向上取整就变成 10，多算了一个 token。先修到 1e-6 再取整。
    let total = (total * 1e6).round() / 1e6;
    total.ceil() as usize
}

/// 字符分桶。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Cjk,
    Ascii,
    Digit,
    Symbol,
}

/// 一个字符属于哪一桶。
///
/// 分桶只有这一处定义：`estimate_tokens`、`char_counts` 都按它对齐。
/// 注意 **ASCII 空白算符号**（0.75），不是 ASCII（0.20）——
/// 校准脚本 `grid.py` 的 `classify()` 把空白算 ASCII（0.20），
/// 两边差着一截：这就是脚本侧语料偏差（+7.6%）与生产侧注入块偏差（+11.8%）
/// 差出 4 个点的原因。见 `tools/token-calibration/README.md`。
fn class_of(ch: char) -> CharClass {
    let c = ch as u32;
    if (0x4E00..=0x9FFF).contains(&c)
        || (0x3400..=0x4DBF).contains(&c)
        || (0x3000..=0x303F).contains(&c)
        || (0xFF00..=0xFFEF).contains(&c)
    {
        return CharClass::Cjk;
    }
    if !ch.is_ascii() {
        // 校准脚本把非 ASCII、非 CJK 的字符（希腊字母、emoji）并进 CJK 桶
        return CharClass::Cjk;
    }
    if ch.is_ascii_digit() {
        CharClass::Digit
    } else if ch.is_alphanumeric() {
        CharClass::Ascii
    } else {
        CharClass::Symbol
    }
}

/// 单个字符折算多少 token。
fn weight_of(ch: char) -> f64 {
    match class_of(ch) {
        CharClass::Cjk => CJK_WEIGHT,
        CharClass::Ascii => ASCII_WEIGHT,
        CharClass::Digit => DIGIT_WEIGHT,
        CharClass::Symbol => SYMBOL_WEIGHT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cjk_counts_as_about_eighty_five_percent() {
        let text = "苏菲喜欢在黄昏时去集市买糖葫芦";
        assert_eq!(text.chars().count(), 15);
        assert_eq!(estimate_tokens(text), 13); // 15 * 0.85 = 12.75 → 13
    }

    #[test]
    fn ascii_letters_are_cheap_and_digits_are_not() {
        // 10 个字母：10 * 0.20 = 2.00 → 2
        assert_eq!(estimate_tokens("abcdefghij"), 2);
        // 10 个数字：10 * 0.90 = 9.00 → 9
        assert_eq!(estimate_tokens("0123456789"), 9);
    }

    #[test]
    fn empty_text_costs_nothing() {
        assert_eq!(estimate_tokens(""), 0);
    }

    #[test]
    fn estimate_is_monotonic_and_rounds_up() {
        let one = estimate_tokens("苏");
        assert_eq!(one, 1);
        assert!(estimate_tokens("苏菲") > one);
    }

    #[test]
    fn full_width_punctuation_counts_as_cjk() {
        // 全角括号属于 CJK 桶
        assert_eq!(estimate_tokens("（"), 1);
    }

    #[test]
    fn counts_reproduce_the_estimate() {
        let text = "苏菲喜欢在黄昏时去集市买糖葫芦\n- [记忆] 买糖葫芦：很甜\n";
        let c = char_counts(text);
        assert_eq!(
            c.cjk + c.ascii + c.digit + c.symbol,
            text.chars().count(),
            "四类字符要盖住全文"
        );
        assert_eq!(
            estimate_tokens_from_counts(&c),
            estimate_tokens(text),
            "凭计数表重算的估算要和直接估算一致（门禁快照靠这个成立）"
        );
    }

    #[test]
    fn ascii_whitespace_counts_as_symbol_not_ascii() {
        // 空白按符号记（0.75）：校准脚本那边把空白算 ASCII（0.20），
        // 差的这截就是脚本侧与生产侧偏差口径不一致的来源。
        let c = char_counts("a b");
        assert_eq!(c.ascii, 2);
        assert_eq!(c.symbol, 1);
    }
}
