//! 启发式 token 估算（非真实分词器，真值以 StreamOutcome.usage 为准）。

/// 轻量 token 估算（**启发式，非真实分词器**）：
/// - CJK / 全角字符按 1 token/字（cl100k 对常见汉字多为单 token）
/// - 其余非空白字符按 ~4 字符/token 折算
///
/// 用途：DRY_RUN 自检 prompt 体积、远端 key 到位前先估基线。
///
/// 真值仍以 StreamOutcome.usage 为准（远端支持 include_usage 时）。
pub fn estimate_tokens(text: &str) -> usize {
    let mut cjk = 0usize;
    let mut other = 0usize;
    for c in text.chars() {
        if is_cjk(c) {
            cjk += 1;
        } else if !c.is_whitespace() {
            other += 1;
        }
    }
    cjk + other.div_ceil(4)
}

fn is_cjk(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c)
        || ('\u{3400}'..='\u{4dbf}').contains(&c)
        || ('\u{20000}'..='\u{2a6df}').contains(&c)
        || ('\u{3000}'..='\u{303f}').contains(&c)
        || ('\u{ff00}'..='\u{ffef}').contains(&c)
}
