//! 记忆卡片的数据结构、枚举归一、名字校验与解析渲染。

use zhuo_memory::{
    relation_level, relation_pair_key, relation_word, sanitize_relation_words, RelationWord,
};

/// 一条通过校验的事实（SOP 第 3 节字段字典）。
#[derive(Debug, Clone, PartialEq)]
pub struct Fact {
    pub s: String,
    pub r: String,
    pub o: String,
    pub t: String,
    pub c: String,
    /// 归档类目：角色 / 地点 / 道具 / 事件 / 设定
    pub cat: String,
    /// 模型抽到的原文引证（q）；B2 起随事实一起落盘，供回看原文
    pub q: String,
    /// 引证在书里的位置（`卷1#12`），由 runner 按消息快照回填；空 = 没定位到
    pub q_ref: String,
    /// 视角标签（B5）：知 / 信 / 瞒；空 = 没标（或开关关着）
    pub p: String,
}

/// 一条「话中」：角色说出口的话（承诺、声称、疑问），不等于事实。
///
/// 关掉 `ZHUO_CLAIM_SPLIT` 时永远为空，旧行为不变。
#[derive(Debug, Clone, PartialEq)]
pub struct Claim {
    pub s: String,
    pub r: String,
    pub o: String,
    /// 原文引证（小模型抄的原话）
    pub q: String,
    /// 置信度：高 / 中（与事实同一套证据规则）
    pub c: String,
}

/// 一条「线索」（B3）：悬而未决的承诺 / 疑问 / 目标。
///
/// 关掉 `ZHUO_THREADS` 时永远为空，旧行为不变。
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadDraft {
    /// 承诺 / 疑问 / 目标（已归一）
    pub kind: String,
    pub s: String,
    pub r: String,
    pub o: String,
    /// 原文引证
    pub q: String,
    /// open = 新许下 / 新出现；close = 兑现或解开
    pub op: String,
    /// 置信度：高 / 中（与事实同一套证据规则）
    pub c: String,
}

/// 一条「关系」（B4）：一对人的情感状态词。
///
/// 关掉 `ZHUO_RELATIONS` 时永远为空，旧行为不变。
#[derive(Debug, Clone, PartialEq)]
pub struct RelationDraft {
    pub a: String,
    pub b: String,
    /// 白名单内的描述词与档位（已去重、按档次排序、最多 6 个）
    pub words: Vec<(String, String)>,
    /// 置信度：高 / 中
    pub c: String,
}

/// 一条「世界状态变化」（B6）：谁·槽位 = 新值。
///
/// 关掉 `ZHUO_WORLD_DELTA` 时永远为空，旧行为不变。
#[derive(Debug, Clone, PartialEq)]
pub struct WorldDraft {
    pub s: String,
    pub k: String,
    pub v: String,
    pub q: String,
    /// 高 = q 前 8 字命中原文且主体在原文出现；中 = 证据不足
    pub c: String,
}

/// 一条「规则」（D1）：如果…就…式的世界规则，落 `设定/规则.md`。
///
/// 聊天时只有消息命中了 if 里的条件词才带进上下文——规则是「触发器」，
/// 不是背景，平时不带、踩到条件才响。
#[derive(Debug, Clone, PartialEq)]
pub struct RuleDraft {
    /// 触发条件（`if` 是保留字，字段名用 `if_`）
    pub if_: String,
    /// 随之发生的事
    pub then_: String,
    /// 原文引证
    pub q: String,
    /// 高 = q 前 8 字命中原文；中 = 证据不足
    pub c: String,
}

/// 一张记忆卡片：若干事实 + 本段剧情推进 + 本轮被校验拦下的条目。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Card {
    pub facts: Vec<Fact>,
    /// 角色说出口的话（`ZHUO_CLAIM_SPLIT` 开启时才解析，默认空）
    pub claims: Vec<Claim>,
    /// 悬而未决的线索（`ZHUO_THREADS` 开启时才解析，默认空）
    pub threads: Vec<ThreadDraft>,
    /// 人与人的情感状态词（`ZHUO_RELATIONS` 开启时才解析，默认空）
    pub relations: Vec<RelationDraft>,
    /// 世界状态变化（`ZHUO_WORLD_DELTA` 开启时才解析，默认空）
    pub worlds: Vec<WorldDraft>,
    /// 如果…就…规则（`ZHUO_RULES` 开启时才解析，默认空）
    pub rules: Vec<RuleDraft>,
    /// 玩家文风/叙事偏好（`ZHUO_STYLE` 开启时才解析，默认空），落 `设定/偏好.md`
    pub style: Vec<String>,
    pub recap: String,
    /// 被校验拦下的条目。以前这些是静默 `continue`，出了问题看不出来 ——
    /// 「c 字段填成类目名导致整整两个月零落盘」就是这么被藏住的。
    pub rejected: Vec<Rejected>,
}

/// 一条被拦下的事实，连同拦下它的原因。
///
/// `reason` 用固定字符串而不是枚举，是为了日志好读、反例回流好分类；
/// 取值：type / relation / empty / invented / body / shape / generic。
#[derive(Debug, Clone, PartialEq)]
pub struct Rejected {
    pub reason: &'static str,
    /// 还原成可读的一行，例如「苏菲 关系 对方」
    pub line: String,
}

/// 归档类目（五类，与 vault::CATEGORIES 一致）。
///
/// 类目由**主体**决定，不由这句话决定，所以模型根本不该判它 ——
/// 事实是挂在主体名下的，「苏菲是学生」进 `角色/苏菲.md` 是因为苏菲是角色，
/// 跟这句话讲的是身份还是关系无关。让模型猜这一层，只会白丢一个字段的准确率。
/// （实测：它把「主人拥有苏菲的教育费用」判成设定，而主人是角色。）
///
/// 先查书里已有的实体表；查不到（新实体头一次出现）再按类型兜底。
fn resolve_cat(subject: &str, t: &str, known: &[(String, String)]) -> &'static str {
    if let Some((_, cat)) = known.iter().find(|(name, _)| name == subject) {
        match cat.as_str() {
            "角色" => return "角色",
            "地点" => return "地点",
            "道具" => return "道具",
            "事件" => return "事件",
            _ => {}
        }
    }
    match t {
        "身份" | "关系" | "喜好" | "立场" => "角色",
        "事件" => "事件",
        _ => "设定",
    }
}

/// 类型枚举（SOP 3.4）。模型常写「事」「事例」这类简写，先归一再判。
fn normalize_type(raw: &str) -> Option<&'static str> {
    let t = raw.trim();
    let hit = match t {
        "身份" | "身份信息" | "资料" | "个人信息" => "身份",
        "关系" | "关系变化" | "情感" | "羁绊" => "关系",
        "喜好" | "偏好" | "兴趣" | "习惯" => "喜好",
        "事件" | "事" | "事例" | "剧情" | "发生的事" | "经历" => "事件",
        "设定" | "规则" | "世界观" | "体系" => "设定",
        "立场" | "态度" | "主张" | "观念" => "立场",
        _ => return None,
    };
    Some(hit)
}

/// 置信枚举（SOP 3.5）：高直接入库，中带〔待确认〕标记。
/// 置信度现在由 `q` 是否真在原文里决定，不再由模型自己声明。
const MAX_SUBJECT: usize = 12;
const MAX_OBJECT: usize = 20;
/// 提要上限。提要会进上下文，太长会挤掉真正的对话；
/// 但 40 字太紧 —— 实测正好切在「随后主角施展魔法安抚」这种半句上。
const MAX_RECAP_CHARS: usize = 80;
/// 原文证据比对时只看 q 的前 8 个字。
const MAX_QUOTE_HEAD: usize = 8;

/// 落盘保留的引证原文上限。一句证据够回看原文即可，不必存整段对话。
const MAX_QUOTE: usize = 48;

/// 身体动作 / 性行为词表。
///
/// 规则 4（只记长期事实，一次性动作不算）和规则 10（只写结果不写过程）已经
/// 明文禁止这类内容，30B 依然每轮都写。加第三轮提示词也没用 —— 实测同一段
/// 对话 24 条输出里 9 条是「苏菲 喜欢 温柔的抽插」这种。既然提示词管不住，
/// 就换成程序在落盘前拦，这样至少库是干净的，而且日志里能看见拦了多少。
///
/// 故意只收强特征词：像「高潮」这种会被正常叙事误用（剧情高潮）的没有收进来。
const BODY_WORDS: [&str; 23] = [
    "抽插",
    "内射",
    "射精",
    "射在",
    "插入",
    "阴茎",
    "阴道",
    "龟头",
    "肉棒",
    "蜜液",
    "乳头",
    "呻吟",
    "娇喘",
    "爱液",
    "私处",
    "花穴",
    "处女膜",
    "阴唇",
    "阴蒂",
    "肛门",
    "乳房",
    "精液",
    "子宫",
];

fn mentions_body(text: &str) -> bool {
    BODY_WORDS.iter().any(|w| text.contains(w))
}
/// 原文没给名字时的唯一占位。`s`/`o` 归一到这里，`name_seen` 直接放过。
const PLACEHOLDER: &str = "主角";
/// 代词不算名字（SOP 1.2）。模型在 RP 对话里看到的字面就是「你」，
/// 照抄下来会在 Obsidian 里长成一张巨大的误反链网 —— 每条含「你」的句子
/// 都可能被挂上去，图谱直接糊掉。所以落盘前一律归一。
const PRONOUNS: [&str; 20] = [
    "你", "我", "他", "她", "它", "您", "咱", "俺", "你们", "我们", "他们", "她们", "它们", "大家",
    // 称呼语：RP 对话里角色不会直呼玩家的真名，喊的是「主人」「大人」这类。
    // 照抄下来会凭空长出一个叫「主人」的实体，反链全挂到它名下。
    "主人", "大人", "殿下", "阁下", "少爷", "小姐",
];

/// 把代词归一成占位名，其他名字原样返回。
fn canonical_actor(name: &str) -> String {
    if PRONOUNS.contains(&name) {
        PLACEHOLDER.to_string()
    } else {
        name.to_string()
    }
}

/// 关系词不能是类型名或类目名。
///
/// 30B 在长上下文里会退化：把 `t` 的值抄进 `r`，产出
/// `苏菲 关系 对方`、`苏菲 身份 冬堡学院的学生` 这种读不通的记录。
/// 这类整条都是废的 —— 关系填错说明模型根本没读懂这句，留着只是脏数据。
///
/// 只认严格枚举名，不认别名：「经历」「剧情」这些既是类型别名也是合法动词，
/// 收进来会误杀 `苏菲 经历 试炼` 这种正常记录。
fn relation_is_typename(r: &str) -> bool {
    matches!(
        r,
        "身份" | "关系" | "喜好" | "事件" | "设定" | "立场" | "角色" | "人物" | "地点" | "道具"
    )
}

/// 形状校验：三元组必须是「短名字 + 短动词 + 短客体」，不能是半句话。
///
/// 实测 30B 会吐出 `陆行舟 从……来 盐场`、`苏菲 记 主角的名字，还答应了…` 这种
/// 把整句塞进字段的记录。它不影响解析，但会一路写进 Obsidian：关系词里带省略号，
/// 反链图上就多出一条永远配不上的边。提示词第 5 条已经写了「第三人称陈述」，
/// 照样每几十条就漏一条，所以落盘前按形状再挡一次。
///
/// 只拦「明显是半句」的形态：标点、省略号、换行，以及以虚词收尾的关系词
/// （「从……来」被切在「从」，读出来就是断的）。整句的判词不在这里管，
/// 那是模型该负责的部分，程序硬判会误杀正常记录。
fn shape_is_broken(s: &str, r: &str, o: &str) -> bool {
    let has_punct = |t: &str| {
        t.contains('…')
            || t.contains('。')
            || t.contains('，')
            || t.contains('、')
            || t.contains('；')
            || t.contains('：')
            || t.contains('\n')
    };
    if has_punct(s) || has_punct(r) || has_punct(o) {
        return true;
    }
    // 关系词是空的，三元组读不成一句话（`苏菲  学生`），落盘后没法反查。
    if r.is_empty() {
        return true;
    }
    matches!(
        r.chars().last(),
        Some('的' | '在' | '从' | '把' | '被' | '和' | '与' | '对' | '向')
    )
}

/// 通用称呼 / 泛称不算实体名。
///
/// `客人`、`旅人`、`陌生人` 这类词在对话里天天出现，但它们不是这本书里的某个人。
/// 给它们建页面的结果是：书目录里长出一个 `设定/客人.md`，然后每个路过的 NPC
/// 的事实都往这一页里堆，最后谁也不是。真正的人物用名字（苏菲、陆行舟）进来。
const GENERIC_ROLES: [&str; 12] = [
    "客人",
    "旅人",
    "旅客",
    "陌生人",
    "路人",
    "对方",
    "男子",
    "女子",
    "老人",
    "小孩",
    "众人",
    "人群",
];

fn is_generic_role(name: &str) -> bool {
    GENERIC_ROLES.contains(&name)
}

/// 提示词自己跑进卡片里的词。
///
/// 实测抓到的原话：`主角 担任 记忆管理员` —— 「记忆管理员」是系统提示词第一句
/// 「你是这本书的记忆管理员」，模型把指令当剧情抄进了事实。这类词在小说正文里
/// 永远不会出现，只要露头就说明这条是模型自言自语，不是剧情。
const PROMPT_WORDS: [&str; 8] = [
    "记忆管理员",
    "记忆卡片",
    "角色扮演",
    "系统提示",
    "主体",
    "客体",
    "recap",
    "\"facts\"",
];

fn echoes_prompt(fields: [&str; 4]) -> bool {
    fields
        .iter()
        .any(|f| PROMPT_WORDS.iter().any(|w| f.contains(w)))
}

fn clamp_chars(s: &str, n: usize) -> String {
    s.trim()
        .chars()
        .take(n)
        .collect::<String>()
        .trim()
        .to_string()
}

/// 按句读截断，避免把提要切成半句。
///
/// `clamp_chars` 是按字数硬切的。以前提要用它截 40 字，实测正好落在
/// 「随后主角施展魔法准备」这种地方 —— 用户看到的提要像断线，还以为是模型的问题。
/// 这里往回收缩到最近的句读，收尾的逗号、顿号换成句号。
fn clamp_sentence(s: &str, n: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= n {
        return t.to_string();
    }
    let head: String = t.chars().take(n).collect();
    let head = head.trim_end();
    for (idx, ch) in head.char_indices().rev() {
        match ch {
            '。' | '！' | '？' | '…' => return head[..=idx].to_string(),
            '；' | '，' | '、' => return format!("{}。", &head[..idx]),
            _ => {}
        }
    }
    head.to_string()
}

/// 名字校验（SOP 5.3）：主体与客体必须在该窗口原文里出现过，否则判为编造。
fn name_seen(name: &str, transcript: &str) -> bool {
    name == PLACEHOLDER || transcript.contains(name)
}

/// 规则条件校验（D1）：条件与对话「擦边对上」即算触发过。
///
/// 三种命中任中其一：整句出现、切词出现（英文按空格分词）、
/// 或滑动的 2 字窗口出现（中文没有分词，2 字窗口就是最粗的词）。
fn rule_condition_seen(if_text: &str, transcript: &str) -> bool {
    condition_seen(if_text, transcript)
}

/// 条件命中判定（D1，提取侧）：见 [`rule_condition_seen`]。
pub(crate) fn condition_seen(cond: &str, haystack: &str) -> bool {
    let trimmed = cond.trim();
    if trimmed.is_empty() {
        return false;
    }
    if haystack.contains(trimmed) {
        return true;
    }
    let tokens: Vec<&str> = trimmed
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.chars().count() >= 2)
        .collect();
    if tokens.iter().any(|t| haystack.contains(t)) {
        return true;
    }
    let chars: Vec<char> = trimmed.chars().collect();
    chars.windows(2).any(|w| {
        let s: String = w.iter().collect();
        haystack.contains(&s)
    })
}

/// 从模型输出里挖出 JSON 值。容忍思维链残留、代码围栏、被 max_tokens 截断。
fn extract_json(raw: &str) -> Option<serde_json::Value> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    // qwen3 等思维链模型：只取 </think> 之后的正文
    let t = if let Some(pos) = t.rfind("</think>") {
        t[pos + "</think>".len()..].trim()
    } else if t.starts_with("<think>") {
        return None;
    } else {
        t
    };
    let (Some(start), Some(end)) = (t.find('{'), t.rfind('}')) else {
        return None;
    };
    if start >= end {
        return None;
    }
    let body = &t[start..=end];
    // 被截断的 JSON 很常见（模型撞到 max_tokens）：逐个回退到上一个完整的对象再补括号
    match serde_json::from_str(body) {
        Ok(v) => Some(v),
        Err(_) => {
            let mut parsed = None;
            // 截断位置恰好落在某个完整对象之后：直接补上数组与对象闭合
            if body.ends_with('}') {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&format!("{body}]}}")) {
                    parsed = Some(v);
                }
            }
            // 否则按「最后一个完整对象 + 逗号」切，截断在字符串中间时也能救回前面的条目
            if parsed.is_none() {
                if let Some(pos) = body.rfind("},") {
                    if let Ok(v) =
                        serde_json::from_str::<serde_json::Value>(&format!("{}]}}", &body[..=pos]))
                    {
                        parsed = Some(v);
                    }
                }
            }
            for (idx, ch) in body.char_indices().rev() {
                if parsed.is_some() {
                    break;
                }
                if ch != '}' {
                    continue;
                }
                let head = &body[..=idx];
                for tail in ["]}", "}]}", "]"] {
                    if let Ok(v) =
                        serde_json::from_str::<serde_json::Value>(&format!("{head}{tail}"))
                    {
                        parsed = Some(v);
                        break;
                    }
                }
                if parsed.is_some() {
                    break;
                }
            }
            parsed
        }
    }
}

/// 解析并校验记忆卡片。不知道书里已有实体时用它（类目全部按类型兜底）。
pub fn parse_card(raw: &str, transcript: &str) -> Option<Card> {
    parse_card_with(raw, transcript, &[])
}

/// 带实体表的版本：`known` 是 `[(名字, 类目)]`，用来给每条事实定归档类目。
///
/// 全部事实被丢弃但 recap 仍可用时返回空事实卡片；
/// 完全解析不出来返回 None（调用方走回退）。
pub fn parse_card_with(raw: &str, transcript: &str, known: &[(String, String)]) -> Option<Card> {
    parse_card_with_claims(raw, transcript, known, false)
}

/// 带话中话分离开关的解析：`claim_split=false` 时与 [`parse_card_with`] 逐字节等价
/// （不看 `claims` 字段，也不改变任何拦截/置信判定）。
pub fn parse_card_with_claims(
    raw: &str,
    transcript: &str,
    known: &[(String, String)],
    claim_split: bool,
) -> Option<Card> {
    parse_card_with_options(raw, transcript, known, claim_split, false)
}

/// 线索类型归一（B3）：只认承诺 / 疑问 / 目标三类，常见别名归并。
fn normalize_thread_kind(raw: &str) -> Option<&'static str> {
    Some(match raw.trim() {
        "承诺" | "约定" | "答应" | "诺言" | "许诺" => "承诺",
        "疑问" | "谜团" | "悬念" | "问题" | "疑惑" | "未知" => "疑问",
        "目标" | "计划" | "打算" | "愿望" | "心愿" => "目标",
        _ => return None,
    })
}

/// 线索动作归一：open（许下/出现）/ close（兑现/解开）。
fn normalize_thread_op(raw: &str) -> Option<&'static str> {
    match raw.trim().to_lowercase().as_str() {
        "" | "open" | "opened" | "开" | "开始" => Some("open"),
        "close" | "closed" | "关" | "关闭" | "了结" | "done" => Some("close"),
        _ => None,
    }
}

/// 带话中 / 线索两个开关的解析（B3）。两个都 `false` 时与 [`parse_card_with`] 完全等价。
pub fn parse_card_with_options(
    raw: &str,
    transcript: &str,
    known: &[(String, String)],
    claim_split: bool,
    threads: bool,
) -> Option<Card> {
    parse_card_with_features(raw, transcript, known, claim_split, threads, false)
}

/// 视角标签归一（B5）：只认 知 / 信 / 瞒，常见别名归并，非法或空返回空串。
fn normalize_perspective(raw: &str) -> &'static str {
    match raw.trim() {
        "知" | "知道" | "亲眼" | "亲历" | "目睹" => "知",
        "信" | "相信" | "听说" | "被告知" | "传闻" => "信",
        "瞒" | "隐瞒" | "瞒着" | "秘密" => "瞒",
        _ => "",
    }
}

/// 带话中 / 线索 / 关系三个开关的解析（B4）。全 `false` 时与 [`parse_card_with`] 完全等价。
pub fn parse_card_with_features(
    raw: &str,
    transcript: &str,
    known: &[(String, String)],
    claim_split: bool,
    threads: bool,
    relations: bool,
) -> Option<Card> {
    parse_card_with_all(
        raw,
        transcript,
        known,
        claim_split,
        threads,
        relations,
        false,
    )
}

/// 带话中 / 线索 / 关系 / 视角四个开关的解析（B5）。
/// 全 `false` 时与 [`parse_card_with`] 完全等价；视角关着时不读 `p` 字段。
pub fn parse_card_with_all(
    raw: &str,
    transcript: &str,
    known: &[(String, String)],
    claim_split: bool,
    threads: bool,
    relations: bool,
    perspective: bool,
) -> Option<Card> {
    parse_card_with_everything(
        raw,
        transcript,
        known,
        claim_split,
        threads,
        relations,
        perspective,
        false,
        false,
        false,
    )
}

/// 带话中 / 线索 / 关系 / 视角 / 世界状态五个开关的解析（B6）。
/// 全 `false` 时与 [`parse_card_with`] 完全等价；世界状态关着时不读 `world` 字段。
#[expect(
    clippy::too_many_arguments,
    reason = "解析器要显式收齐各批次开关，拆结构体反而绕"
)]
pub fn parse_card_with_everything(
    raw: &str,
    transcript: &str,
    known: &[(String, String)],
    claim_split: bool,
    threads: bool,
    relations: bool,
    perspective: bool,
    world_delta: bool,
    rules: bool,
    style: bool,
) -> Option<Card> {
    let v = extract_json(raw)?;

    let mut facts: Vec<Fact> = Vec::new();
    let mut rejected: Vec<Rejected> = Vec::new();
    if let Some(arr) = v.get("facts").and_then(|x| x.as_array()) {
        for item in arr.iter().take(8) {
            let s = item.get("s").and_then(|x| x.as_str()).unwrap_or("").trim();
            let r = item.get("r").and_then(|x| x.as_str()).unwrap_or("").trim();
            let o = item.get("o").and_then(|x| x.as_str()).unwrap_or("").trim();
            let ty = item.get("t").and_then(|x| x.as_str()).unwrap_or("").trim();
            let q = item.get("q").and_then(|x| x.as_str()).unwrap_or("").trim();
            let p = if perspective {
                item.get("p")
                    .and_then(|x| x.as_str())
                    .map(normalize_perspective)
                    .unwrap_or("")
            } else {
                ""
            };
            let line = format!("{s} {r} {o}").trim().to_string();
            // 枚举校验：类型先归一（「事」「事例」→ 事件）。
            let Some(ty) = normalize_type(ty) else {
                rejected.push(Rejected {
                    reason: "type",
                    line,
                });
                continue;
            };
            // 关系词退化：`r` 填成类型名或类目名（`苏菲 关系 对方`）。
            // 这类整条都是废的，直接丢 —— 不像 `c` 那样能降级，因为 r 填错
            // 说明模型没理解这句话，保留下来只是往库里堆脏数据。
            if !r.is_empty() && relation_is_typename(r) {
                rejected.push(Rejected {
                    reason: "relation",
                    line,
                });
                continue;
            }
            // 代词归一：`你`/`我` 不是实体名，落盘后会把整个 Obsidian 图谱拖成一张误反链网。
            let s = canonical_actor(s);
            let o = canonical_actor(o);
            let s = s.as_str();
            let o = o.as_str();
            // 身体动作硬拦：规则 4 和规则 10 已经明写「只记结果不记过程」，
            // 30B 每条都违 —— 实测 24 条输出里 9 条是这类。提示词管不住的，
            // 就让程序在落盘前挡掉。这不是教模型，是把边界从「模型自觉」换成「程序保证」。
            if mentions_body(&line) {
                rejected.push(Rejected {
                    reason: "body",
                    line,
                });
                continue;
            }
            // 置信度不再由模型声明，改由证据决定：**必须拿出原文才算「高」**。
            //
            // 模型自己说「我有把握」是不可靠的 —— 它编造「苏菲的养父」时同样会标「高」。
            // 而编造的东西通常拿不出原句：q 空着，或者 q 根本不在对话里。
            // 这条规则也顺手替掉了原来那个 c 字段（模型曾把类目名填进 c，让整本书两个月零落盘）。
            if s.is_empty() || o.is_empty() {
                rejected.push(Rejected {
                    reason: "empty",
                    line,
                });
                continue;
            }
            // 形状：半句话塞进字段，落盘后是一条永远反查不到的脏边。
            if shape_is_broken(s, r, o) {
                rejected.push(Rejected {
                    reason: "shape",
                    line,
                });
                continue;
            }
            // 泛称：给「客人」建一页，等于给每个路过的人建同一页。
            if is_generic_role(s) {
                rejected.push(Rejected {
                    reason: "generic",
                    line,
                });
                continue;
            }
            // 提示词回声：模型把系统指令当成了剧情（`主角 担任 记忆管理员`）。
            if echoes_prompt([s, r, o, q]) {
                rejected.push(Rejected {
                    reason: "echo",
                    line,
                });
                continue;
            }
            // 归属校验（SOP 5.3）：
            // 主体与客体都没在原文出现 → 整条是编的，丢；
            // 只缺一个 → 保留但降为待确认（宁可留证据，不一次判死）。
            let s_seen = name_seen(s, transcript);
            let o_seen = name_seen(o, transcript);
            if !s_seen && !o_seen {
                rejected.push(Rejected {
                    reason: "invented",
                    line,
                });
                continue;
            }
            // 证据成立三件事：q 非空、q 真在对话里、两头名字都对得上原文。
            // 比对只取 q 的前 8 字：30B 抄中文原话常会改一两个字，整句比对
            // 会把「合理复述」误判成没证据（实测命中率 71% → 83%）。前 8 字
            // 仍能挡住模型自己编的一句话，成本也低。
            let q_head: String = q.chars().take(MAX_QUOTE_HEAD).collect();
            let has_proof = !q_head.is_empty() && transcript.contains(&q_head) && s_seen && o_seen;
            let conf = if has_proof { "高" } else { "中" };
            let subject = clamp_chars(s, MAX_SUBJECT);
            let fact = Fact {
                cat: resolve_cat(&subject, ty, known).to_string(),
                s: subject,
                r: clamp_chars(r, 8),
                o: clamp_chars(o, MAX_OBJECT),
                t: ty.to_string(),
                c: conf.to_string(),
                q: clamp_chars(q, MAX_QUOTE),
                q_ref: String::new(),
                p: p.to_string(),
            };
            // 批内去重：同主体同客体同类型只留一条（保留置信更高的）
            match facts
                .iter_mut()
                .find(|f| f.s == fact.s && f.o == fact.o && f.t == fact.t)
            {
                Some(old) => {
                    if old.c == "中" && fact.c == "高" {
                        *old = fact;
                    }
                }
                None => facts.push(fact),
            }
        }
    }
    // B1 话中话分离：只有开关打开时才读 `claims`；关着时整段不存在，
    // 模型即便回了 claims 也被忽略，旧卡片解析结果逐字节不变。
    let mut claims: Vec<Claim> = Vec::new();
    if claim_split {
        if let Some(arr) = v.get("claims").and_then(|x| x.as_array()) {
            for item in arr.iter().take(6) {
                let s = item.get("s").and_then(|x| x.as_str()).unwrap_or("").trim();
                let r = item.get("r").and_then(|x| x.as_str()).unwrap_or("").trim();
                let o = item.get("o").and_then(|x| x.as_str()).unwrap_or("").trim();
                let q = item.get("q").and_then(|x| x.as_str()).unwrap_or("").trim();
                let line = format!("{s} {r} {o}").trim().to_string();
                if s.is_empty() || o.is_empty() {
                    rejected.push(Rejected {
                        reason: "empty",
                        line,
                    });
                    continue;
                }
                let s = canonical_actor(s);
                let o = canonical_actor(o);
                let s = s.as_str();
                let o = o.as_str();
                if mentions_body(&line) {
                    rejected.push(Rejected {
                        reason: "body",
                        line,
                    });
                    continue;
                }
                if shape_is_broken(s, r, o) {
                    rejected.push(Rejected {
                        reason: "shape",
                        line,
                    });
                    continue;
                }
                if echoes_prompt([s, r, o, q]) {
                    rejected.push(Rejected {
                        reason: "echo",
                        line,
                    });
                    continue;
                }
                let s_seen = name_seen(s, transcript);
                if !s_seen && !name_seen(o, transcript) {
                    rejected.push(Rejected {
                        reason: "invented",
                        line,
                    });
                    continue;
                }
                // 话中的证据规则比事实松一档：只要说话人真在，且原话对得上，
                // 「说出口的内容」可以不是原文逐字（比如转述「会回来」）。
                let q_head: String = q.chars().take(MAX_QUOTE_HEAD).collect();
                let has_proof = !q_head.is_empty() && transcript.contains(&q_head) && s_seen;
                let claim = Claim {
                    s: clamp_chars(s, MAX_SUBJECT),
                    r: clamp_chars(r, 8),
                    o: clamp_chars(o, MAX_OBJECT),
                    q: clamp_chars(q, 48),
                    c: if has_proof { "高" } else { "中" }.to_string(),
                };
                if !claims
                    .iter()
                    .any(|c| c.s == claim.s && c.r == claim.r && c.o == claim.o)
                {
                    claims.push(claim);
                }
            }
        }
    }

    // B3 线索：只有开关打开时才读 `threads`；关着时整段不存在，旧卡片解析结果逐字节不变。
    let mut threads_out: Vec<ThreadDraft> = Vec::new();
    if threads {
        if let Some(arr) = v.get("threads").and_then(|x| x.as_array()) {
            for item in arr.iter().take(8) {
                let raw_kind = item.get("t").and_then(|x| x.as_str()).unwrap_or("").trim();
                let s = item.get("s").and_then(|x| x.as_str()).unwrap_or("").trim();
                let r = item.get("r").and_then(|x| x.as_str()).unwrap_or("").trim();
                let o = item.get("o").and_then(|x| x.as_str()).unwrap_or("").trim();
                let q = item.get("q").and_then(|x| x.as_str()).unwrap_or("").trim();
                let raw_op = item.get("op").and_then(|x| x.as_str()).unwrap_or("").trim();
                let line = format!("{s} {r} {o}").trim().to_string();
                let Some(kind) = normalize_thread_kind(raw_kind) else {
                    rejected.push(Rejected {
                        reason: "type",
                        line,
                    });
                    continue;
                };
                if s.is_empty() || o.is_empty() {
                    rejected.push(Rejected {
                        reason: "empty",
                        line,
                    });
                    continue;
                }
                let Some(op) = normalize_thread_op(raw_op) else {
                    rejected.push(Rejected { reason: "op", line });
                    continue;
                };
                let s = canonical_actor(s);
                let o = canonical_actor(o);
                let s = s.as_str();
                let o = o.as_str();
                if mentions_body(&line) {
                    rejected.push(Rejected {
                        reason: "body",
                        line,
                    });
                    continue;
                }
                if shape_is_broken(s, r, o) {
                    rejected.push(Rejected {
                        reason: "shape",
                        line,
                    });
                    continue;
                }
                if is_generic_role(s) {
                    rejected.push(Rejected {
                        reason: "generic",
                        line,
                    });
                    continue;
                }
                if echoes_prompt([s, r, o, q]) {
                    rejected.push(Rejected {
                        reason: "echo",
                        line,
                    });
                    continue;
                }
                let s_seen = name_seen(s, transcript);
                let o_seen = name_seen(o, transcript);
                if !s_seen && !o_seen {
                    rejected.push(Rejected {
                        reason: "invented",
                        line,
                    });
                    continue;
                }
                let q_head: String = q.chars().take(MAX_QUOTE_HEAD).collect();
                let has_proof = !q_head.is_empty() && transcript.contains(&q_head) && s_seen;
                let draft = ThreadDraft {
                    kind: kind.to_string(),
                    s: clamp_chars(s, MAX_SUBJECT),
                    r: clamp_chars(r, 8),
                    o: clamp_chars(o, MAX_OBJECT),
                    q: clamp_chars(q, MAX_QUOTE),
                    op: op.to_string(),
                    c: if has_proof { "高" } else { "中" }.to_string(),
                };
                match threads_out.iter_mut().find(|t| {
                    t.kind == draft.kind
                        && t.s == draft.s
                        && t.r == draft.r
                        && t.o == draft.o
                        && t.op == draft.op
                }) {
                    Some(old) => {
                        if old.c == "中" && draft.c == "高" {
                            *old = draft;
                        }
                    }
                    None => threads_out.push(draft),
                }
            }
        }
    }

    // B4 关系：只有开关打开时才读 `relations`；关着时整段不存在，旧卡片解析结果逐字节不变。
    let mut relations_out: Vec<RelationDraft> = Vec::new();
    if relations {
        if let Some(arr) = v.get("relations").and_then(|x| x.as_array()) {
            for item in arr.iter().take(6) {
                let a_raw = item.get("a").and_then(|x| x.as_str()).unwrap_or("").trim();
                let b_raw = item.get("b").and_then(|x| x.as_str()).unwrap_or("").trim();
                let line = format!("{a_raw} ↔ {b_raw}");
                if a_raw.is_empty() || b_raw.is_empty() {
                    rejected.push(Rejected {
                        reason: "empty",
                        line,
                    });
                    continue;
                }
                let a = canonical_actor(a_raw);
                let b = canonical_actor(b_raw);
                if a == b {
                    rejected.push(Rejected {
                        reason: "shape",
                        line,
                    });
                    continue;
                }
                if echoes_prompt([a.as_str(), b.as_str(), "", ""]) {
                    rejected.push(Rejected {
                        reason: "echo",
                        line,
                    });
                    continue;
                }
                let a_seen = name_seen(&a, transcript);
                let b_seen = name_seen(&b, transcript);
                if !a_seen && !b_seen {
                    rejected.push(Rejected {
                        reason: "invented",
                        line,
                    });
                    continue;
                }
                let mut raw_words: Vec<(String, String)> = Vec::new();
                let mut bad_word = false;
                if let Some(ws) = item.get("w").and_then(|x| x.as_array()) {
                    for w in ws {
                        let word = w.get("word").and_then(|x| x.as_str()).unwrap_or("");
                        let level = w.get("level").and_then(|x| x.as_str()).unwrap_or("");
                        if relation_word(word).is_some() && relation_level(level).is_some() {
                            raw_words.push((word.to_string(), level.to_string()));
                        } else {
                            bad_word = true;
                        }
                    }
                }
                if bad_word {
                    rejected.push(Rejected {
                        reason: "type",
                        line: format!("{a} ↔ {b}：有不在白名单里的词或档位"),
                    });
                }
                let words: Vec<RelationWord> = sanitize_relation_words(raw_words);
                if words.is_empty() {
                    rejected.push(Rejected {
                        reason: "empty",
                        line,
                    });
                    continue;
                }
                let draft = RelationDraft {
                    a: clamp_chars(&a, MAX_SUBJECT),
                    b: clamp_chars(&b, MAX_SUBJECT),
                    words: words.into_iter().map(|w| (w.word, w.level)).collect(),
                    c: if a_seen || b_seen { "高" } else { "中" }.to_string(),
                };
                let key = relation_pair_key(&draft.a, &draft.b);
                if !relations_out
                    .iter()
                    .any(|r| relation_pair_key(&r.a, &r.b) == key)
                {
                    relations_out.push(draft);
                }
            }
        }
    }

    // B6 世界状态：只有开关打开时才读 `world`；关着时整段不存在，旧卡片解析逐字节不变。
    let mut worlds_out: Vec<WorldDraft> = Vec::new();
    if world_delta {
        if let Some(arr) = v.get("world").and_then(|x| x.as_array()) {
            for item in arr.iter().take(6) {
                let s_raw = item.get("s").and_then(|x| x.as_str()).unwrap_or("").trim();
                let k = item.get("k").and_then(|x| x.as_str()).unwrap_or("").trim();
                let val = item.get("v").and_then(|x| x.as_str()).unwrap_or("").trim();
                let q = item.get("q").and_then(|x| x.as_str()).unwrap_or("").trim();
                let line = format!("{s_raw}.{k} = {val}");
                if s_raw.is_empty() || k.is_empty() || val.is_empty() {
                    rejected.push(Rejected {
                        reason: "empty",
                        line,
                    });
                    continue;
                }
                let s = canonical_actor(s_raw);
                let s_seen = name_seen(&s, transcript);
                if !s_seen && !name_seen(val, transcript) {
                    rejected.push(Rejected {
                        reason: "invented",
                        line,
                    });
                    continue;
                }
                if echoes_prompt([s.as_str(), k, val, q]) {
                    rejected.push(Rejected {
                        reason: "echo",
                        line,
                    });
                    continue;
                }
                let q_head: String = q.chars().take(MAX_QUOTE_HEAD).collect();
                let has_proof = !q_head.is_empty() && transcript.contains(&q_head) && s_seen;
                let draft = WorldDraft {
                    s: clamp_chars(&s, MAX_SUBJECT),
                    k: clamp_chars(k, 8),
                    v: clamp_chars(val, MAX_OBJECT),
                    q: clamp_chars(q, MAX_QUOTE),
                    c: if has_proof { "高" } else { "中" }.to_string(),
                };
                match worlds_out
                    .iter_mut()
                    .find(|w| w.s == draft.s && w.k == draft.k)
                {
                    Some(old) => {
                        if old.c == "中" && draft.c == "高" {
                            *old = draft;
                        }
                    }
                    None => worlds_out.push(draft),
                }
            }
        }
    }

    // D1 规则：只有开关打开时才读 `rules`；关着时整段不存在，旧卡片解析结果逐字节不变。
    let mut rules_out: Vec<RuleDraft> = Vec::new();
    if rules {
        if let Some(arr) = v.get("rules").and_then(|x| x.as_array()) {
            for item in arr.iter().take(6) {
                let if_raw = item.get("if").and_then(|x| x.as_str()).unwrap_or("").trim();
                let then_raw = item
                    .get("then")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .trim();
                let q = item.get("q").and_then(|x| x.as_str()).unwrap_or("").trim();
                let line = format!("如果 {if_raw} → {then_raw}");
                if if_raw.is_empty() || then_raw.is_empty() {
                    rejected.push(Rejected {
                        reason: "empty",
                        line,
                    });
                    continue;
                }
                if mentions_body(&line) {
                    rejected.push(Rejected {
                        reason: "body",
                        line,
                    });
                    continue;
                }
                if echoes_prompt([if_raw, then_raw, q, ""]) {
                    rejected.push(Rejected {
                        reason: "echo",
                        line,
                    });
                    continue;
                }
                // 归属校验：条件词必须真的在对话里出现过——规则得是被「触发」过的
                // 才值得记，凭空推演的规则（「如果下雨 → 地面湿」）是编的。
                if !rule_condition_seen(if_raw, transcript) {
                    rejected.push(Rejected {
                        reason: "invented",
                        line,
                    });
                    continue;
                }
                let q_head: String = q.chars().take(MAX_QUOTE_HEAD).collect();
                let has_proof = !q_head.is_empty() && transcript.contains(&q_head);
                let draft = RuleDraft {
                    if_: clamp_chars(if_raw, 20),
                    then_: clamp_chars(then_raw, 30),
                    q: clamp_chars(q, MAX_QUOTE),
                    c: if has_proof { "高" } else { "中" }.to_string(),
                };
                if !rules_out
                    .iter()
                    .any(|r| r.if_ == draft.if_ && r.then_ == draft.then_)
                {
                    rules_out.push(draft);
                }
            }
        }
    }

    // 文风偏好（借鉴 EverOS）：只有开关打开时才读 `style`；关着时整段不存在，旧行为不变。
    let mut style_out: Vec<String> = Vec::new();
    if style {
        if let Some(arr) = v.get("style").and_then(|x| x.as_array()) {
            for item in arr.iter().take(4) {
                let Some(s) = item.as_str() else { continue };
                let s = s.trim();
                if s.is_empty() {
                    continue;
                }
                // 偏好是写作要求，不该混进身体过程或 prompt 回声。
                if mentions_body(s) || echoes_prompt([s, "", "", ""]) {
                    continue;
                }
                let line = clamp_chars(s, 20);
                if !style_out.iter().any(|x| x == &line) {
                    style_out.push(line);
                }
            }
        }
    }

    let recap = clamp_sentence(
        v.get("recap").and_then(|x| x.as_str()).unwrap_or(""),
        MAX_RECAP_CHARS,
    );
    // 只要模型给了 facts 数组（哪怕全被拦下），就算可解析 —— 拦下的条目要留给日志看。
    // 只有线索、没有事实/提要的卡片也算可解析（B3）。
    if facts.is_empty()
        && recap.is_empty()
        && v.get("facts").is_none()
        && threads_out.is_empty()
        && relations_out.is_empty()
        && worlds_out.is_empty()
        && rules_out.is_empty()
        && style_out.is_empty()
    {
        return None;
    }
    Some(Card {
        facts,
        claims,
        threads: threads_out,
        relations: relations_out,
        worlds: worlds_out,
        rules: rules_out,
        style: style_out,
        recap,
        rejected,
    })
}

/// 把卡片渲染成可入库、可注入上下文的文本（SOP 2 的落库形态）。
pub fn render_card(card: &Card) -> String {
    let mut lines: Vec<String> = Vec::new();
    for f in &card.facts {
        let mark = if f.c == "中" { "〔待确认〕" } else { "" };
        if f.r.is_empty() {
            lines.push(format!("{}：{}（{}）{}", f.s, f.o, f.t, mark));
        } else {
            lines.push(format!("{} {} {}（{}）{}", f.s, f.r, f.o, f.t, mark));
        }
    }
    for c in &card.claims {
        let mark = if c.c == "中" { "〔待确认〕" } else { "" };
        lines.push(format!("[话] {} {} {}（话中）{}", c.s, c.r, c.o, mark));
    }
    if !card.recap.is_empty() {
        lines.push(format!("提要：{}", card.recap));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cat_comes_from_entity_table_then_falls_back_to_type() {
        let known = vec![
            ("苏菲".to_string(), "角色".to_string()),
            ("冬堡".to_string(), "地点".to_string()),
            ("青玉戒指".to_string(), "道具".to_string()),
        ];
        // 表里有：类目跟主体走，跟这句话讲什么无关
        assert_eq!(resolve_cat("苏菲", "设定", &known), "角色");
        assert_eq!(resolve_cat("冬堡", "设定", &known), "地点");
        assert_eq!(resolve_cat("青玉戒指", "身份", &known), "道具");
        // 表里没有（新实体）：按类型兜底
        assert_eq!(resolve_cat("某个新人", "身份", &known), "角色");
        assert_eq!(resolve_cat("某个新人", "关系", &known), "角色");
        assert_eq!(resolve_cat("某个新人", "事件", &known), "事件");
        assert_eq!(resolve_cat("某个新人", "设定", &known), "设定");
    }

    #[test]
    fn entity_stuck_in_settings_bucket_gets_judged_back() {
        // 主体已经在「设定」桶里躺着：本轮类型说的是人，就该判回角色，
        // 由写入侧把笔记搬出去；类型仍是设定，就老老实实留在设定。
        let known = vec![("苏菲".to_string(), "设定".to_string())];
        assert_eq!(resolve_cat("苏菲", "身份", &known), "角色");
        assert_eq!(resolve_cat("苏菲", "关系", &known), "角色");
        assert_eq!(resolve_cat("苏菲", "事件", &known), "事件");
        assert_eq!(resolve_cat("苏菲", "设定", &known), "设定");
    }

    #[test]
    fn card_ignores_category_from_model() {
        // 模型不再填 cat。即使它硬塞一个错的，也以主体现有类目为准。
        let known = vec![("苏菲".to_string(), "角色".to_string())];
        let raw = r#"{"facts":[{"s":"苏菲","r":"是","o":"学生","t":"身份","c":"高","cat":"设定"}],"recap":""}"#;
        let card = parse_card_with(raw, "苏菲是学生。", &known).unwrap();
        assert_eq!(
            card.facts[0].cat, "角色",
            "类目由主体查表决定，不吃模型填的值"
        );
    }

    #[test]
    fn card_parses_and_renders() {
        let raw = r#"{"facts":[{"s":"苏菲","r":"是","o":"冬堡学院的学生","t":"身份","c":"高"},{"s":"苏菲","r":"拒绝","o":"屈服","t":"立场","c":"中"}],"recap":"苏菲表明立场。"}"#;
        let card = parse_card(raw, "苏菲是冬堡学院的学生，她拒绝屈服。").unwrap();
        assert_eq!(card.facts.len(), 2);
        let text = render_card(&card);
        assert!(text.contains("苏菲 是 冬堡学院的学生（身份）"));
        assert!(text.contains("〔待确认〕"), "中置信要带标记");
        assert!(text.contains("提要：苏菲表明立场。"));
    }

    #[test]
    fn card_downgrades_unseen_object() {
        // 客体是概括性表述、原文没有原字 → 不丢，降为待确认（SOP 5.3）
        let raw =
            r#"{"facts":[{"s":"主人","r":"是","o":"苏菲的养父","t":"身份","c":"高"}],"recap":""}"#;
        let card = parse_card(raw, "主人资助苏菲成长。").unwrap();
        assert_eq!(card.facts.len(), 1);
        assert_eq!(card.facts[0].c, "中");
        assert!(render_card(&card).contains("〔待确认〕"));
    }

    #[test]
    fn card_drops_fully_invented() {
        // 主体、客体都不在原文 → 整条是编的，丢（SOP 5.3）
        let raw =
            r#"{"facts":[{"s":"张三","r":"是","o":"李四的师兄","t":"身份","c":"高"}],"recap":""}"#;
        let card = parse_card(raw, "苏菲是学生。").unwrap();
        assert!(card.facts.is_empty());
    }

    #[test]
    fn card_keeps_half_matched_as_pending() {
        // 主体是编的、客体在原文 → 保留但降为待确认，不丢
        let raw = r#"{"facts":[{"s":"张三","r":"是","o":"学生","t":"身份","c":"高"}],"recap":""}"#;
        let card = parse_card(raw, "苏菲是学生。").unwrap();
        assert_eq!(card.facts.len(), 1);
        assert_eq!(card.facts[0].c, "中");
    }

    #[test]
    fn card_normalizes_type_aliases() {
        // 模型爱写「事」「事例」，归一成「事件」
        for alias in ["事", "事例", "剧情", "经历"] {
            let raw = format!(
                r#"{{"facts":[{{"s":"苏菲","r":"经历","o":"试炼","t":"{alias}","c":"高"}}],"recap":""}}"#
            );
            let card = parse_card(&raw, "苏菲经历了试炼。").unwrap();
            assert_eq!(card.facts.len(), 1, "别名 {alias} 应被归一");
            assert_eq!(card.facts[0].t, "事件");
        }
    }

    #[test]
    fn card_requires_enum_values() {
        // 类型非法 → 丢；置信非法 → 降级为「中」保留（见 parse_card 里的说明）
        let raw = r#"{"facts":[{"s":"苏菲","r":"是","o":"学生","t":"心情","c":"高"},{"s":"苏菲","r":"是","o":"学生","t":"身份","c":"可能"}],"recap":""}"#;
        let card = parse_card(raw, "苏菲是学生。").unwrap();
        assert_eq!(card.facts.len(), 1, "类型非法仍要丢");
        assert_eq!(card.facts[0].t, "身份");
        assert_eq!(card.facts[0].c, "中", "非法置信降级为中，不丢整条");
    }

    #[test]
    fn card_survives_confidence_filled_with_category() {
        // 历史事故：30B 曾把类目名填进置信字段（"c":"角色"），旧逻辑整条丢弃，
        // 导致整本书的实体笔记一条都没落盘。c 字段已经废弃（置信改由 q 判），
        // 这里继续锁住「多出来的字段不能把事实带走」。
        let raw = r#"{"facts":[{"s":"苏菲","r":"是","o":"冬堡学院","t":"身份","c":"角色","cat":"角色"}],"recap":""}"#;
        let card = parse_card(raw, "我是苏菲，冬堡学院的学生。").unwrap();
        assert_eq!(card.facts.len(), 1, "c 填成类目名时不能整条丢弃");
        assert_eq!(card.facts[0].c, "中");
        assert_eq!(card.facts[0].cat, "角色", "cat 本身照常生效");
    }

    #[test]
    fn card_dedupes_within_batch() {
        // 前一条没有原文证据、后一条有 —— 同一条事实应保留被原文撑住的那条
        let raw = r#"{"facts":[{"s":"苏菲","r":"是","o":"学生","t":"身份"},{"s":"苏菲","r":"是","o":"学生","t":"身份","q":"苏菲是学生"}],"recap":""}"#;
        let card = parse_card(raw, "苏菲是学生。").unwrap();
        assert_eq!(card.facts.len(), 1);
        assert_eq!(card.facts[0].c, "高", "同一条保留置信更高的");
    }

    #[test]
    fn card_clamps_lengths() {
        let long_o = "学生".repeat(20);
        let raw = format!(
            r#"{{"facts":[{{"s":"苏菲","r":"是","o":"{long_o}","t":"身份","c":"高"}}],"recap":"{}"}}"#,
            "剧".repeat(80)
        );
        let card = parse_card(&raw, &format!("苏菲是{long_o}。")).unwrap();
        assert!(card.facts[0].o.chars().count() <= MAX_OBJECT);
        assert!(card.recap.chars().count() <= MAX_RECAP_CHARS);
    }

    #[test]
    fn recap_is_cut_on_a_sentence_boundary() {
        // 以前按字数硬切，提要会停在「随后主角施展魔法安抚」这种半句上
        let s = "苏菲与主角在地下室发生性关系，初次破处后主角带她离开并照顾，随后主角施展魔法安抚，然后两人一起睡下。";
        let cut = clamp_sentence(s, 30);
        assert!(cut.ends_with('。'), "必须以句号收尾：{cut}");
        assert!(cut.starts_with("苏菲与主角在地下室"), "开头不能被砍：{cut}");
        assert!(!cut.contains("随后主角施展"), "不能把半句留在末尾：{cut}");
    }

    #[test]
    fn recap_shorter_than_limit_is_kept_whole() {
        // 没超上限就一个字都不许动，句读留着原样
        let s = "苏菲跟着主角走进了冬堡的酒馆，坐下点了两杯热酒。";
        assert_eq!(clamp_sentence(s, MAX_RECAP_CHARS), s);
    }

    #[test]
    fn card_empty_is_legal() {
        let card = parse_card(r#"{"facts":[],"recap":""}"#, "随便聊聊。").unwrap();
        assert!(card.facts.is_empty());
        assert_eq!(render_card(&card), "");
    }

    #[test]
    fn card_think_block_and_fence_tolerated() {
        let raw = "```json\n<think>先看身份</think>\n{\"facts\":[{\"s\":\"苏菲\",\"r\":\"是\",\"o\":\"学生\",\"t\":\"身份\",\"c\":\"高\"}],\"recap\":\"\"}\n```";
        let card = parse_card(raw, "苏菲是学生。").unwrap();
        assert_eq!(card.facts.len(), 1);
    }

    #[test]
    fn card_repairs_truncated_json() {
        // 撞到 max_tokens 被截断：保留已完整的对象，补上括号
        let raw = r#"{"facts":[{"s":"苏菲","r":"是","o":"学生","t":"身份","c":"高"},{"s":"苏菲","r":"喜欢","o":"甜食","t":"喜好","c":"高"},{"s":"苏菲","r":"害"#;
        let card = parse_card(raw, "苏菲是学生，她喜欢甜食。").unwrap();
        assert_eq!(card.facts.len(), 2);
    }

    #[test]
    fn card_caps_at_eight_facts() {
        let one = |i: usize| format!(r#"{{"s":"苏菲","r":"记","o":"事{i}","t":"事件","c":"高"}}"#);
        let facts: Vec<String> = (0..12).map(one).collect();
        let raw = format!(r#"{{"facts":[{}],"recap":""}}"#, facts.join(","));
        let trans: String = (0..12).map(|i| format!("苏菲记了事{i}。")).collect();
        let card = parse_card(&raw, &trans).unwrap();
        assert_eq!(card.facts.len(), 8);
    }

    #[test]
    fn confidence_requires_quoted_proof() {
        // 合同：模型必须拿出原文才算「高」。编造的东西通常拿不出原句，
        // 这比让它自己声明「我有把握」可靠得多。
        let trans = "苏菲：我是苏菲，冬堡学院的学生。";
        let raw = r#"{"facts":[
            {"s":"苏菲","r":"是","o":"冬堡学院的学生","t":"身份","q":"我是苏菲，冬堡学院的学生"},
            {"s":"苏菲","r":"有","o":"主人","t":"关系","q":"我是你的主人"}
        ],"recap":""}"#;
        let card = parse_card(raw, trans).unwrap();
        assert_eq!(card.facts.len(), 2);
        assert_eq!(card.facts[0].c, "高", "q 真在原文里");
        assert_eq!(card.facts[1].c, "中", "q 对不上原文，不许算高");
    }

    #[test]
    fn confidence_downgrades_without_quote() {
        // 没给 q：即使两头名字都对得上原文，也只能算待确认
        let raw = r#"{"facts":[{"s":"苏菲","r":"是","o":"学生","t":"身份"}],"recap":""}"#;
        let card = parse_card(raw, "苏菲是学生。").unwrap();
        assert_eq!(card.facts[0].c, "中");
    }

    #[test]
    fn quote_rewording_still_counts_as_proof() {
        // 模型抄原话常改一两个字：只要前 8 字对得上就认，否则合理复述会被误杀
        // q 后半段和原文顺序不同（依赖/信任对调），前 8 字一致就该认
        let raw = r#"{"facts":[{"s":"苏菲","r":"信任","o":"主角","t":"立场","q":"她的眼神中充满了依赖和信任"}],"recap":""}"#;
        let card = parse_card(raw, "苏菲：她的眼神中充满了对你无条件的信任。").unwrap();
        assert_eq!(card.facts[0].c, "高", "只改了几个字，不该判成没证据");
    }

    #[test]
    fn card_garbage_falls_through() {
        assert!(parse_card("", "x").is_none());
        assert!(parse_card("我记下了。", "x").is_none());
        assert!(parse_card("{ broken }", "x").is_none());
    }

    #[test]
    fn card_maps_honorific_to_placeholder() {
        // RP 里角色喊的是「主人」，不是玩家的名字。照抄会凭空长出一个叫「主人」的实体。
        let raw = r#"{"facts":[{"s":"苏菲","r":"效力于","o":"主人","t":"关系","q":"苏菲：主人"}],"recap":""}"#;
        let card = parse_card(raw, "苏菲：主人，我效力于您。").unwrap();
        assert_eq!(card.facts[0].o, "主角");
    }

    #[test]
    fn card_maps_pronoun_to_placeholder() {
        // 回归：模型直接把「你」当角色名，写出了 `角色/你.md`。
        // 「你」在每句对话里都出现，会通过 name_seen，然后变成全库最大的误反链节点。
        let trans = "你温柔地对苏菲说：别怕。";
        let raw =
            r#"{"facts":[{"s":"你","r":"温柔地对待","o":"苏菲","t":"关系","c":"高"}],"recap":""}"#;
        let card = parse_card(raw, trans).unwrap();
        assert_eq!(card.facts.len(), 1);
        assert_eq!(card.facts[0].s, "主角", "「你」必须归一成占位名");
        assert_eq!(card.facts[0].o, "苏菲");
    }

    #[test]
    fn card_records_why_each_fact_was_dropped() {
        // 合同：拦下的条目必须留痕。下次模型换个花样填错字段时，
        // 日志里要能立刻看出是哪一类错，而不是像「c 事故」那样静默两个月。
        let trans = "苏菲是冬堡学院的学生。";
        let raw = r#"{"facts":[
            {"s":"苏菲","r":"是","o":"学生","t":"心情","c":"高","cat":"角色"},
            {"s":"苏菲","r":"身份","o":"学生","t":"身份","c":"高","cat":"角色"},
            {"s":"","r":"是","o":"学生","t":"身份","c":"高","cat":"角色"},
            {"s":"张三","r":"是","o":"李四","t":"身份","c":"高","cat":"角色"},
            {"s":"苏菲","r":"是","o":"学生","t":"身份","c":"高","cat":"角色"}
        ],"recap":""}"#;
        let card = parse_card(raw, trans).unwrap();
        assert_eq!(card.facts.len(), 1, "只有最后一条合法");
        let reasons: Vec<&str> = card.rejected.iter().map(|r| r.reason).collect();
        assert_eq!(reasons, vec!["type", "relation", "empty", "invented"]);
        assert!(
            card.rejected[1].line.contains("身份"),
            "留痕要带上原始那一行，否则看不出来它填错了什么"
        );
    }

    #[test]
    fn card_drops_body_actions() {
        // 规则 4 / 10 明写不许记一次性身体动作，30B 每轮都违 —— 改由程序兜底
        let trans = "苏菲很舒服，我们继续抽插，最后内射了。";
        let raw = r#"{"facts":[
            {"s":"苏菲","r":"喜欢","o":"温柔的抽插","t":"喜好","q":"苏菲很舒服"},
            {"s":"主角","r":"完成","o":"内射","t":"事件","q":"最后内射了"}
        ],"recap":""}"#;
        let card = parse_card(raw, trans).unwrap();
        assert!(card.facts.is_empty(), "身体动作不该落库");
        assert_eq!(card.rejected.len(), 2);
        assert!(card.rejected.iter().all(|r| r.reason == "body"));
    }

    #[test]
    fn card_drops_relation_filled_with_type_name() {
        // 回归：`苏菲 关系 对方` / `苏菲 身份 冬堡学院的学生` —— r 抄了 t 的值。
        let trans = "苏菲是冬堡学院的学生，她和你第一次见面。";
        let raw = r#"{"facts":[
            {"s":"苏菲","r":"关系","o":"对方","t":"关系","c":"高"},
            {"s":"苏菲","r":"身份","o":"冬堡学院的学生","t":"身份","c":"高"},
            {"s":"苏菲","r":"是","o":"冬堡学院的学生","t":"身份","c":"高"}
        ],"recap":""}"#;
        let card = parse_card(raw, trans).unwrap();
        assert_eq!(card.facts.len(), 1, "r 填类型名的两条要丢");
        assert_eq!(card.facts[0].r, "是");
        assert_eq!(card.facts[0].o, "冬堡学院的学生");
    }

    /// 回归：三元组必须是「名字 + 动词 + 客体」，不能是半句话。
    /// 线上真实抽出来过 `陆行舟 从……来 盐场`、`苏菲 记 陆行舟的名字，还答应…`，
    /// 写进 Obsidian 就是一条永远配不上的边。
    #[test]
    fn card_drops_half_sentence_triplets() {
        let trans =
            "陆行舟：我从北边的盐场来，走了三天。苏菲：我记你名字，还答应你。苏菲爱吃糖葫芦。";
        let raw = r#"{"facts":[
            {"s":"陆行舟","r":"从……来","o":"盐场","t":"事件","q":"我从北边的盐场来"},
            {"s":"苏菲","r":"记","o":"陆行舟的名字，还答应","t":"事件","q":"我记你名字"},
            {"s":"苏菲","r":"","o":"糖葫芦","t":"喜好","q":"苏菲爱吃糖葫芦"},
            {"s":"苏菲","r":"爱吃","o":"糖葫芦","t":"喜好","q":"苏菲爱吃糖葫芦"}
        ],"recap":""}"#;
        let card = parse_card(raw, trans).unwrap();
        assert_eq!(card.facts.len(), 1, "只有最后一条形状是对的");
        assert_eq!(card.facts[0].r, "爱吃");
        let reasons: Vec<&str> = card.rejected.iter().map(|r| r.reason).collect();
        assert_eq!(reasons, vec!["shape", "shape", "shape"]);
    }

    /// 回归：泛称不建实体页。线上真的长出过 `设定/客人.md`。
    #[test]
    fn card_rejects_generic_role_as_subject() {
        let trans = "客人点了一串糖葫芦，苏菲递过去。";
        let raw = r#"{"facts":[
            {"s":"客人","r":"点了","o":"糖葫芦","t":"事件","q":"客人点了一串糖葫芦"},
            {"s":"苏菲","r":"递","o":"糖葫芦","t":"事件","q":"苏菲递过去"}
        ],"recap":""}"#;
        let card = parse_card(raw, trans).unwrap();
        assert_eq!(card.facts.len(), 1, "「客人」不该成为实体");
        assert_eq!(card.facts[0].s, "苏菲");
        assert_eq!(card.rejected[0].reason, "generic");
    }

    /// 回归：模型抄提示词。线上真的抽到过 `主角 担任 记忆管理员`。
    #[test]
    fn card_drops_prompt_echo_facts() {
        let trans = "苏菲递过一串糖葫芦，陆行舟接了。";
        let raw = r#"{"facts":[
            {"s":"主角","r":"担任","o":"记忆管理员","t":"身份","q":"你是这本书的记忆管理员"},
            {"s":"苏菲","r":"递给","o":"糖葫芦","t":"事件","q":"苏菲递过一串糖葫芦"}
        ],"recap":""}"#;
        let card = parse_card(raw, trans).unwrap();
        assert_eq!(card.facts.len(), 1, "提示词里的话不该变成事实");
        assert_eq!(card.facts[0].s, "苏菲");
        assert_eq!(card.rejected[0].reason, "echo");
    }

    #[test]
    fn claim_split_is_opt_in_and_never_turns_claims_into_facts() {
        // 「我会回来的」只是角色说出口的话，不是已发生的事实。
        let trans = "苏菲：我会回来的。";
        let raw = r#"{"recap":"苏菲说她还会回来。","facts":[],"claims":[{"s":"苏菲","r":"说","o":"会回来","q":"我会回来的"}]}"#;
        let on = parse_card_with_claims(raw, trans, &[], true).unwrap();
        assert!(on.facts.is_empty(), "话中不能进事实：{:?}", on.facts);
        assert_eq!(on.claims.len(), 1);
        assert_eq!(on.claims[0].s, "苏菲");
        assert_eq!(on.claims[0].o, "会回来");
        assert_eq!(on.claims[0].c, "高");
        let rendered = render_card(&on);
        assert!(rendered.contains("[话] 苏菲 说 会回来"), "{rendered}");
        assert!(!rendered.contains("（事件）"), "话中不该伪装成事实类型");

        // 开关关着：claims 被整段忽略，与旧解析结果一致
        let off = parse_card_with_claims(raw, trans, &[], false).unwrap();
        assert!(off.claims.is_empty());
        assert!(off.facts.is_empty());
        assert_eq!(render_card(&off), "提要：苏菲说她还会回来。");
    }
}

#[cfg(test)]
mod b3_thread_tests {
    use super::*;

    const TRANS: &str = "苏菲：我答应你，一定会回来。";

    #[test]
    fn threads_parse_only_when_switch_on() {
        let raw = r#"{"facts":[],"recap":"苏菲答应回来。","threads":[
            {"t":"承诺","s":"苏菲","r":"答应","o":"会回来","q":"我答应你，一定会回来","op":"open"},
            {"t":"胡扯","s":"苏菲","r":"是","o":"学生","q":"一定会回来","op":"open"},
            {"t":"疑问","s":"苏菲","r":"想知道","o":"师父的死因","q":"师父死因不明","op":"close"}
        ]}"#;
        let off = parse_card(raw, TRANS).expect("关着时按旧逻辑解析");
        assert!(off.threads.is_empty(), "开关关着时不该解析 threads");

        let on = parse_card_with_options(raw, TRANS, &[], false, true).expect("开着时可解析");
        assert_eq!(on.threads.len(), 2, "{:?}", on.threads);
        let p = &on.threads[0];
        assert_eq!(
            (p.kind.as_str(), p.s.as_str(), p.r.as_str(), p.o.as_str()),
            ("承诺", "苏菲", "答应", "会回来")
        );
        assert_eq!(p.op, "open");
        assert_eq!(p.c, "高", "q 在原文且当事人出现在原文");
        let q = &on.threads[1];
        assert_eq!(q.kind, "疑问");
        assert_eq!(q.op, "close");
        assert_eq!(q.c, "中", "q 对不上原文，只能是中置信");
        assert!(
            on.rejected.iter().any(|r| r.reason == "type"),
            "未知类型应进 rejected：{:?}",
            on.rejected
        );
    }

    #[test]
    fn threads_alias_kind_and_dedupe() {
        let raw = r#"{"facts":[],"recap":"","threads":[
            {"t":"约定","s":"苏菲","r":"答应","o":"会回来","q":"我答应你，一定会回来","op":"open"},
            {"t":"承诺","s":"苏菲","r":"答应","o":"会回来","q":"一定会回来","op":"open"},
            {"t":"目标","s":"苏菲","r":"要","o":"找到师父","q":"师父死因不明","op":"close"}
        ]}"#;
        let on = parse_card_with_options(raw, TRANS, &[], false, true).expect("可解析");
        assert_eq!(on.threads.len(), 2, "同一条线索不写两遍：{:?}", on.threads);
        assert_eq!(on.threads[0].kind, "承诺", "约定归一为承诺");
        assert_eq!(on.threads[0].c, "高", "后一条高置信应顶替前一条中置信");
        assert_eq!(on.threads[1].kind, "目标");
        assert_eq!(on.threads[1].op, "close");
    }
}

#[cfg(test)]
mod b4_relation_tests {
    use super::*;

    const TRANS: &str = "苏菲看着陆山君说：我会一直信任你的。";

    #[test]
    fn relations_parse_only_when_switch_on() {
        let raw = r#"{"facts":[],"recap":"苏菲信任陆山君。","relations":[
            {"a":"苏菲","b":"陆山君","w":[{"word":"信任","level":"高"},{"word":"依赖","level":"中"}]},
            {"a":"苏菲","b":"陆山君","w":[{"word":"戒备","level":"高"}]},
            {"a":"陆山君","b":"师父","w":[{"word":"敬畏","level":"高"}]}
        ]}"#;
        let off = parse_card(raw, TRANS).expect("关着时按旧逻辑解析");
        assert!(off.relations.is_empty(), "开关关着时不解析 relations");

        let on =
            parse_card_with_features(raw, TRANS, &[], false, false, true).expect("开着时可解析");
        assert_eq!(on.relations.len(), 2, "同一对只留一条：{:?}", on.relations);
        assert_eq!(on.relations[0].a, "苏菲");
        assert_eq!(on.relations[0].b, "陆山君");
        assert_eq!(on.relations[0].words.len(), 2);
        assert_eq!(on.relations[0].c, "高");
        assert_eq!(on.relations[1].a, "陆山君");
        assert_eq!(on.relations[1].b, "师父");
        assert_eq!(on.relations[1].c, "高", "陆山君在原文里就能算高");
    }

    #[test]
    fn relations_filter_whitelist_and_cap_six() {
        let raw = r#"{"facts":[],"recap":"x","relations":[
            {"a":"苏菲","b":"陆山君","w":[
                {"word":"信任","level":"High"},{"word":"依赖","level":"中"},{"word":"亲近","level":"高"},
                {"word":"敬畏","level":"中"},{"word":"戒备","level":"中"},{"word":"愧疚","level":"低"},
                {"word":"恐惧","level":"低"},{"word":"仇恨世界","level":"高"}
            ]}
        ]}"#;
        let on = parse_card_with_features(raw, TRANS, &[], false, false, true).expect("可解析");
        let r = &on.relations[0];
        assert_eq!(r.words.len(), 6, "最多 6 个词：{:?}", r.words);
        assert!(
            !r.words.iter().any(|(w, _)| w == "恐惧"),
            "超了丢最低档：{:?}",
            r.words
        );
        assert!(
            on.rejected.iter().any(|x| x.reason == "type"),
            "非白名单词应记一条 rejected：{:?}",
            on.rejected
        );
    }

    mod b5_perspective_tests {
        use super::*;

        const TRANS: &str = "苏菲：我是王国间谍。苏菲：钥匙在这。";

        #[test]
        fn perspective_field_parses_only_when_switch_on() {
            let raw = r#"{"facts":[
                {"s":"苏菲","r":"是","o":"王国间谍","t":"身份","q":"苏菲：我是王国间谍。","p":"瞒"},
                {"s":"苏菲","r":"有","o":"铜钥匙","t":"事件","q":"苏菲：钥匙在这。","p":"听说"}
            ],"recap":"苏菲亮出了身份。"}"#;
            let off =
                parse_card_with_all(raw, TRANS, &[], false, false, false, false).expect("可解析");
            assert!(off.facts.iter().all(|f| f.p.is_empty()), "开关关着时不读 p");

            let on =
                parse_card_with_all(raw, TRANS, &[], false, false, false, true).expect("可解析");
            let secret = on
                .facts
                .iter()
                .find(|f| f.o == "王国间谍")
                .expect("间谍事实");
            assert_eq!(secret.p, "瞒");
            let told = on.facts.iter().find(|f| f.o == "铜钥匙").expect("钥匙事实");
            assert_eq!(told.p, "信", "听说 应归一到 信");
            assert_eq!(secret.c, "高", "视角不影响置信度判定");
        }

        #[test]
        fn world_field_parses_only_when_switch_on() {
            let raw = r#"{"facts":[],"world":[{"s":"苏菲","k":"位置","v":"雪原","q":"苏菲：我到了雪原。"}],"recap":"苏菲到了雪原。"}"#;
            let trans = "苏菲：我到了雪原。";
            let off = parse_card_with_everything(
                raw,
                trans,
                &[],
                false,
                false,
                false,
                false,
                false,
                false,
                false,
            )
            .expect("可解析");
            assert!(off.worlds.is_empty(), "开关关着时不读 world");
            let on = parse_card_with_everything(
                raw,
                trans,
                &[],
                false,
                false,
                false,
                false,
                true,
                false,
                false,
            )
            .expect("可解析");
            assert_eq!(on.worlds.len(), 1);
            assert_eq!(on.worlds[0].s, "苏菲");
            assert_eq!(on.worlds[0].k, "位置");
            assert_eq!(on.worlds[0].v, "雪原");
            assert_eq!(on.worlds[0].c, "高");
        }

        #[test]
        fn rules_field_parses_only_when_switch_on_and_guards_invented() {
            let raw = r#"{"facts":[],"rules":[
                {"if":"苏菲提到妹妹","then":"她变得沉默","q":"我一提到妹妹"},
                {"if":"天下雨","then":"地面湿","q":""}
            ],"recap":"苏菲讲了妹妹的事。"}"#;
            let trans = "苏菲：我一提到妹妹，就难受。";
            let off = parse_card_with_everything(
                raw,
                trans,
                &[],
                false,
                false,
                false,
                false,
                false,
                false,
                false,
            )
            .expect("可解析");
            assert!(off.rules.is_empty(), "开关关着时不读 rules");

            let on = parse_card_with_everything(
                raw,
                trans,
                &[],
                false,
                false,
                false,
                false,
                false,
                true,
                false,
            )
            .expect("可解析");
            assert_eq!(
                on.rules.len(),
                1,
                "条件词没出现的规则是编的，应被拦：{:?}",
                on.rules
            );
            assert_eq!(on.rules[0].if_, "苏菲提到妹妹");
            assert_eq!(on.rules[0].then_, "她变得沉默");
            assert_eq!(on.rules[0].c, "高");
            assert!(
                on.rejected.iter().any(|x| x.reason == "invented"),
                "编造规则要留 rejected：{:?}",
                on.rejected
            );
        }

        #[test]
        fn style_field_parses_only_when_switch_on_and_dedups() {
            let raw =
                r#"{"facts":[],"style":["不要翻译腔","不要翻译腔","多写环境氛围","苏菲感到开心"]}"#;
            let trans = "玩家：别用翻译腔，多写点环境。苏菲感到开心。";
            let off = parse_card_with_everything(
                raw,
                trans,
                &[],
                false,
                false,
                false,
                false,
                false,
                false,
                false,
            )
            .expect("可解析");
            assert!(off.style.is_empty(), "开关关着时不读 style");

            let on = parse_card_with_everything(
                raw,
                trans,
                &[],
                false,
                false,
                false,
                false,
                false,
                false,
                true,
            )
            .expect("可解析");
            // 去重后只剩两条写作偏好；「苏菲感到开心」是角色事实不是文风，但提取器不在此拦
            // （它不含身体过程词、也非 prompt 回声），由模型自律 + 偏好块只读玩家要求兜底。
            assert!(on.style.contains(&"不要翻译腔".to_string()));
            assert!(on.style.contains(&"多写环境氛围".to_string()));
            assert_eq!(
                on.style.iter().filter(|x| *x == "不要翻译腔").count(),
                1,
                "重复偏好要去重"
            );
        }
    }
}
