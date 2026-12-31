//! 提取 / 提要的提示词与对话消息组装。

use zhuo_llm::Msg;

/// 记忆搬运契约（见 `docs/进度.md` 第 4 节）：输出结构化卡片，规则写死，模型只负责生成。
/// 契约一旦变更必须升版本号并重跑验收指标，不允许为迁就某个模型改字段定义。
pub(crate) const EXTRACT_SYSTEM: &str = "你是这本书的记忆管理员。输入一段角色扮演对话，输出一张记忆卡片（JSON），不要任何解释。\n\n格式：\n{\"recap\":\"一句话\",\"facts\":[{\"s\":\"主体\",\"r\":\"关系词\",\"o\":\"客体\",\"t\":\"类型\",\"q\":\"原话\"}]}\n\n规则：\n1. t 六选一：身份=是什么/多大/干什么；关系=两人间稳定的纽带；立场=对某人某事的持久态度；喜好=稳定的偏好或厌恶；事件=发生过并且留下结果的事；设定=世界的规则/地理/体系。\n2. r 是动词或动词短语（是、有、信任、效力于、担任）。不能填类型名，错的是 {\"r\":\"关系\"}、{\"r\":\"身份\"}。方向从 s 指向 o：写「苏菲 效力于 主人」。\n3. q 是从输入里原样抄的一小段，12 字以内，越短越好。找不到对应原句就留空，这条会标待确认。不要编。\n4. 只记长期成立的事实。一次性动作、衣着、姿势、当下情绪、约定、承诺、下次要做的事都不算；身体过程一律不记。\n5. 每条不超过 30 字，第三人称陈述，不加比喻和气氛描写。\n6. 最多 5 条，只挑最重要的；凑不到就少写。\n7. s 和 o 用原文里的名字。只有「你/我/他/她/它/您/对方/主角」这类代词的，一律写「主角」。\n8. 没有可记的事就输出 {\"recap\":\"\",\"facts\":[]}。\n9. recap 先写，用一句完整的话说清本段剧情推进。这句话必须以「。」结尾。宁可只写一件事，也不能写到一半停住。\n10. 整个 JSON 压成一行输出，不要换行、不要缩进、不要空格对齐。多出来的空白会拖慢生成，还容易被截断。\n11. 只记对话里真实发生的事。系统指令里的身份词（如「记忆管理员」）不属于剧情，绝不能写进事实。";

/// 卡片解析失败时的退路：旧版纯文本提示词，重试一次。
pub(crate) const EXTRACT_SYSTEM_LEGACY: &str = "你是对话记忆压缩器。你会收到一段角色扮演对话的记录，把它提炼成 1~2 句第三人称中文事实陈述，只保留持久事实（喜好、身份、关系、发生的事件），忽略寒暄与一次性问答。只输出陈述文本，不要续写对话。";

/// 前情提要专用提示词：只要一段剧情提要，不要两段、不要复述原话。
pub(crate) const RECAP_SYSTEM: &str = "你是剧情提要编辑。把给你的一段剧情记录改写成第三人称中文提要：只写谁、在哪、关系、已经发生了什么事、现在处于什么处境。用叙述语气，不要抄原话，不要出现「用户说」「角色说」「对话记录」这些字样，不要重复句子，300 字以内，只输出提要正文。";

/// 模型爱加的段落标签，逐句剥掉。
pub(crate) const RECAP_TAGS: [&str; 8] = [
    "前情提要：",
    "前情提要:",
    "前情：",
    "前情:",
    "剧情提要：",
    "记忆：",
    "记忆:",
    "摘要：",
];

/// 话中话分离（B1）的额外提示词：只在 `ZHUO_CLAIM_SPLIT=1` 时拼在 `EXTRACT_SYSTEM` 后面。
/// 关着时提示词与引入前逐字节一致。
pub(crate) const EXTRACT_CLAIMS_ADDON: &str = "\n\n12. 另加一个 claims 数组，只记角色说出口的话、答应、声称、疑问（例如「我会回来」「我答应你」），格式 {\"s\":\"说话人\",\"r\":\"说\",\"o\":\"说出口的内容\",\"q\":\"原话\"}；这些不算 facts，不要写进 facts。没有就输出空数组 []。整个 JSON 仍压成一行，结构为 {\"recap\":\"一句话\",\"facts\":[...],\"claims\":[...]}。";

/// 话中话分离开关（默认关）。
pub(crate) fn claim_split_enabled() -> bool {
    crate::config::env_truthy(crate::config::ENV_CLAIM_SPLIT)
}

/// 线索开关（B3，默认关）。
pub(crate) fn threads_enabled() -> bool {
    crate::config::env_truthy(crate::config::ENV_THREADS)
}

/// 线索（B3）的额外提示词：只在 `ZHUO_THREADS=1` 时拼在提取系统提示词后面。
/// 关着时提示词与引入前逐字节一致。
pub(crate) const EXTRACT_THREADS_ADDON: &str = "\n\n12. 另加一个 threads 数组，只记悬而未决的事：承诺（答应要做的事）、疑问（想知道还没答案的事）、目标（正在追求的事）。每项格式 {\"t\":\"承诺\",\"s\":\"当事人\",\"r\":\"关系词\",\"o\":\"内容\",\"q\":\"原话\",\"op\":\"open\"}；兑现或解开时再写一条 op:\"close\" 的，t/s/r/o 和许下时保持一致。这些不算 facts，不要写进 facts。没有就输出 []。整个 JSON 结构为 {\"recap\":\"一句话\",\"facts\":[...],\"threads\":[...]}。";

/// 话中 + 线索同时打开时的版本：编号接在 claims 的第 12 条后面。
pub(crate) const EXTRACT_THREADS_ADDON_WITH_CLAIMS: &str = "\n\n13. 另加一个 threads 数组，只记悬而未决的事：承诺（答应要做的事）、疑问（想知道还没答案的事）、目标（正在追求的事）。每项格式 {\"t\":\"承诺\",\"s\":\"当事人\",\"r\":\"关系词\",\"o\":\"内容\",\"q\":\"原话\",\"op\":\"open\"}；兑现或解开时再写一条 op:\"close\" 的，t/s/r/o 和许下时保持一致。这些不算 facts，不要写进 claims，也不要写进 facts。没有就输出 []。整个 JSON 结构为 {\"recap\":\"一句话\",\"facts\":[...],\"claims\":[...],\"threads\":[...]}。";

/// 带话中话分离开关的提取 prompt 组装（单测用）。`false` 时与旧 `extract_prompt` 完全相同。
#[cfg(test)]
pub(crate) fn extract_prompt_with(
    transcript: &str,
    entities: &[String],
    claim_split: bool,
) -> Vec<Msg> {
    extract_prompt_with_all(transcript, entities, claim_split, false)
}

/// 关系账本开关（B4，默认关）。
pub(crate) fn relations_enabled() -> bool {
    crate::config::env_truthy(crate::config::ENV_RELATIONS)
}

/// 关系（B4）的额外提示词：编号接在当前最后一条后面（12 = 只有基础，13 = 多了 claims 或 threads，14 = 多了 claims + threads）。
pub(crate) fn relations_addon(number: usize, claim_split: bool, threads: bool) -> String {
    let mut keys = vec!["\"recap\":\"一句话\"", "\"facts\":[...]"];
    if claim_split {
        keys.push("\"claims\":[...]");
    }
    if threads {
        keys.push("\"threads\":[...]");
    }
    keys.push("\"relations\":[...]");
    format!(
        "\n\n{number}. 另加一个 relations 数组，只记人与人之间的情感状态词变化：每项格式 {{\"a\":\"苏菲\",\"b\":\"陆山君\",\"w\":[{{\"word\":\"信任\",\"level\":\"高\"}}]}}。word 只能是 信任、依赖、亲近、敬畏、戒备、敌意、愧疚、亏欠、疏远、爱慕、恐惧、怜悯 之一，level 只能是 低、中、高；一对最多 6 个词。这些不算 facts，不要写进 facts。没有就输出 []。整个 JSON 结构为 {{{}}}。",
        keys.join(",")
    )
}

/// 带话中 / 线索两个开关的提取 prompt 组装（B3 单测用）。两个都是 `false` 时与旧 `extract_prompt` 逐字节一致。
#[cfg(test)]
pub(crate) fn extract_prompt_with_all(
    transcript: &str,
    entities: &[String],
    claim_split: bool,
    threads: bool,
) -> Vec<Msg> {
    extract_prompt_with_features(transcript, entities, claim_split, threads, false)
}

/// 视角与秘密（B5）：事实行可带 `[知]/[信]/[瞒]`，句中的秘密永不进提示词。默认关。
pub(crate) fn perspective_enabled() -> bool {
    crate::config::env_truthy(crate::config::ENV_PERSPECTIVE)
}

/// 视角（B5）的额外提示词：给每条 fact 一个可选的 p 字段，不改变卡片结构。
pub(crate) fn perspective_addon(number: usize) -> String {
    format!(
        "\n\n{number}. 每条 facts 可选带一个 p 字段，标出这条事实的视角：知=角色亲眼看见或亲历，信=角色听别人说的、未必属实，瞒=角色自己知道但不想让人知道。拿不准就不写 p。例：{{\"s\":\"苏菲\",\"r\":\"是\",\"o\":\"王国间谍\",\"t\":\"身份\",\"q\":\"原话\",\"p\":\"瞒\"}}。"
    )
}

/// 世界状态开关（B6，默认关）。
pub(crate) fn world_delta_enabled() -> bool {
    crate::config::env_truthy(crate::config::ENV_WORLD_DELTA)
}

/// 世界状态（B6）的额外提示词：只记会变的世界状态槽位（位置/持有/状态），
/// 每条带 `s/k/v/q`，写进 `事件/世界状态.md`。
pub(crate) fn world_addon(
    number: usize,
    claim_split: bool,
    threads: bool,
    relations: bool,
) -> String {
    let mut keys = vec!["\"recap\":\"一句话\"", "\"facts\":[...]"];
    if claim_split {
        keys.push("\"claims\":[...]");
    }
    if threads {
        keys.push("\"threads\":[...]");
    }
    if relations {
        keys.push("\"relations\":[...]");
    }
    keys.push("\"world\":[...]");
    format!(
        "\n\n{number}. 另加一个 world 数组，只记会变的世界状态（谁在哪里、拿着什么、当前状态），每项格式 {{\"s\":\"苏菲\",\"k\":\"位置\",\"v\":\"雪原\",\"q\":\"原话\"}}；s 是主体，k 是槽位（2~6 字，如 位置、持有、状态），v 是新值，q 是原文引证。没有就输出 []。这些不算 facts，不要写进 facts。整个 JSON 结构为 {{{}}}。",
        keys.join(",")
    )
}

/// 规则通道开关（D1，默认关）。
pub(crate) fn rules_enabled() -> bool {
    crate::config::env_truthy(crate::config::ENV_RULES)
}

/// 文风偏好开关（借鉴 EverOS SKILL.md，默认关）。
pub(crate) fn style_enabled() -> bool {
    crate::config::env_truthy(crate::config::ENV_STYLE)
}

/// 文风偏好的额外提示词：只记玩家对叙事/文风的持久偏好与修正，
/// 写进 `设定/偏好.md`，由 D5 常驻注入。区别于 facts（角色事实）与 rules（世界规则）。
pub(crate) fn style_addon(
    number: usize,
    claim_split: bool,
    threads: bool,
    relations: bool,
    world: bool,
    rules: bool,
) -> String {
    let mut keys = vec!["\"recap\":\"一句话\"", "\"facts\":[...]"];
    if claim_split {
        keys.push("\"claims\":[...]");
    }
    if threads {
        keys.push("\"threads\":[...]");
    }
    if relations {
        keys.push("\"relations\":[...]");
    }
    if world {
        keys.push("\"world\":[...]");
    }
    if rules {
        keys.push("\"rules\":[...]");
    }
    keys.push("\"style\":[...]");
    format!(
        "\n\n{number}. 另加一个 style 数组，只记玩家对写作风格的持久偏好或明确修正（例如「不要翻译腔」「多描写环境氛围」「少替主角做决定」「回复简短些」），每项是一句不超过 20 字的偏好陈述。只记玩家反复要求或明确纠正过的写作偏好，不记角色事实、不记剧情、不记一次性要求。没有就输出 []。这些不算 facts，不要写进 facts。整个 JSON 结构为 {{{}}}。",
        keys.join(",")
    )
}

/// 规则（D1）的额外提示词：只记「如果…就…」式的条件规则，
/// 写进 `设定/规则.md`，聊天时消息命中条件词才带进上下文。
pub(crate) fn rules_addon(
    number: usize,
    claim_split: bool,
    threads: bool,
    relations: bool,
    world: bool,
) -> String {
    let mut keys = vec!["\"recap\":\"一句话\"", "\"facts\":[...]"];
    if claim_split {
        keys.push("\"claims\":[...]");
    }
    if threads {
        keys.push("\"threads\":[...]");
    }
    if relations {
        keys.push("\"relations\":[...]");
    }
    if world {
        keys.push("\"world\":[...]");
    }
    keys.push("\"rules\":[...]");
    format!(
        "\n\n{number}. 另加一个 rules 数组，只记「如果…就…」式的世界规则（例如「如果苏菲提到妹妹，她就变得沉默」），每项格式 {{\"if\":\"触发条件\",\"then\":\"随之发生的事\",\"q\":\"原话\"}}；if 写清触发条件（不超过 20 字），then 写后果（不超过 30 字）。这些不算 facts，不要写进 facts。没有就输出 []。整个 JSON 结构为 {{{}}}。",
        keys.join(",")
    )
}

/// 带话中 / 线索 / 关系 / 视角 / 世界状态 / 规则 / 文风七个开关的提取 prompt 组装（D1 + 增1）。
/// 全 `false` 时与旧 `extract_prompt` 逐字节一致。
#[expect(
    clippy::too_many_arguments,
    reason = "组装器要显式收齐各批次开关，拆结构体反而绕"
)]
pub(crate) fn extract_prompt_with_all_features(
    transcript: &str,
    entities: &[String],
    claim_split: bool,
    threads: bool,
    relations: bool,
    perspective: bool,
    world_delta: bool,
    rules: bool,
    style: bool,
) -> Vec<Msg> {
    if !claim_split && !threads && !relations && !perspective && !world_delta && !rules && !style {
        return extract_prompt(transcript, entities);
    }
    let mut system = String::from(EXTRACT_SYSTEM);
    if claim_split {
        system.push_str(EXTRACT_CLAIMS_ADDON);
    }
    if threads {
        system.push_str(if claim_split {
            EXTRACT_THREADS_ADDON_WITH_CLAIMS
        } else {
            EXTRACT_THREADS_ADDON
        });
    }
    if relations {
        let number = 12 + usize::from(claim_split) + usize::from(threads);
        system.push_str(&relations_addon(number, claim_split, threads));
    }
    let mut number = 12 + usize::from(claim_split) + usize::from(threads) + usize::from(relations);
    if perspective {
        system.push_str(&perspective_addon(number));
        number += 1;
    }
    if world_delta {
        system.push_str(&world_addon(number, claim_split, threads, relations));
        number += 1;
    }
    if rules {
        system.push_str(&rules_addon(
            number,
            claim_split,
            threads,
            relations,
            world_delta,
        ));
        number += 1;
    }
    if style {
        system.push_str(&style_addon(
            number,
            claim_split,
            threads,
            relations,
            world_delta,
            rules,
        ));
    }
    prompt_with(&system, transcript, entities, "输出记忆卡片（JSON）：")
}

/// 带话中 / 线索 / 关系 / 视角四个开关的提取 prompt 组装（B5，测试用）。
/// 全 `false` 时与旧 `extract_prompt` 逐字节一致。
#[cfg(test)]
pub(crate) fn extract_prompt_with_options(
    transcript: &str,
    entities: &[String],
    claim_split: bool,
    threads: bool,
    relations: bool,
    perspective: bool,
) -> Vec<Msg> {
    extract_prompt_with_all_features(
        transcript,
        entities,
        claim_split,
        threads,
        relations,
        perspective,
        false,
        false,
        false,
    )
}

/// 带话中 / 线索 / 关系三个开关的提取 prompt 组装（B4，测试用）。全 `false` 时与旧 `extract_prompt` 逐字节一致。
#[cfg(test)]
pub(crate) fn extract_prompt_with_features(
    transcript: &str,
    entities: &[String],
    claim_split: bool,
    threads: bool,
    relations: bool,
) -> Vec<Msg> {
    extract_prompt_with_options(transcript, entities, claim_split, threads, relations, false)
}

/// 组装提取 prompt。要点：
/// 1. 不用 `[user]/[assistant]` 这类形似 chat 模板的前缀——小模型会把它当对话续写；
/// 2. 指令放在 transcript **之后**——小模型对结尾 token 的注意力更强；
/// 3. 带上库内已有实体名，减少模型自己起名字（SOP 1.3）。
pub(crate) fn extract_prompt(transcript: &str, entities: &[String]) -> Vec<Msg> {
    prompt_with(
        EXTRACT_SYSTEM,
        transcript,
        entities,
        "输出记忆卡片（JSON）：",
    )
}

/// 两种提取共用同一套组装规则。
fn prompt_with(system: &str, transcript: &str, entities: &[String], tail: &str) -> Vec<Msg> {
    let lines = quote_lines(transcript);
    let known = if entities.is_empty() {
        String::new()
    } else {
        let list: String = entities
            .iter()
            .take(60)
            .cloned()
            .collect::<Vec<_>>()
            .join("、");
        format!("书中已有实体：{list}\n\n")
    };
    let user = format!("{known}对话记录：\n{lines}\n\n{tail}");
    vec![Msg::system(system), Msg::user(user)]
}

/// 组装前情提要 prompt：把已有提要和新对话合写成一段。
pub(crate) fn recap_prompt(transcript: &str, prior: &str) -> Vec<Msg> {
    let lines = quote_lines(transcript);
    let prior = if prior.trim().is_empty() {
        "（还没有）".to_string()
    } else {
        prior.trim().to_string()
    };
    let user = format!(
        "已有提要：\n{prior}\n\n最近对话：\n{lines}\n\n请写一段合并后的剧情提要，300 字以内，只写一段，不要重复："
    );
    vec![Msg::system(RECAP_SYSTEM), Msg::user(user)]
}

/// 把 `[user] / [assistant]` 转成不带说话人标签的叙事行，避免模型照着复述对话。
pub(crate) fn quote_lines(transcript: &str) -> String {
    transcript
        .lines()
        .map(|l| {
            let body = l
                .strip_prefix("[user] ")
                .or_else(|| l.strip_prefix("[assistant] "))
                .unwrap_or(l);
            format!("· {}", body.trim())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 切段（C2）的系统提示词：只输出切点，不解释。
pub(crate) const SEGMENT_SYSTEM: &str = "你是对话切段器。把一段角色扮演对话按话题切成 2~4 段，输出 JSON：{\"cuts\":[6,12]}——cuts 里是新话题第一句的序号（从 1 起，第一段不用写）。切在话题转换处：换了场景、换了话题、或一件事告一段落。只有一个话题就输出 {\"cuts\":[]}。只输出这一行 JSON，不要解释。";

/// 切段提示词组装（C2）。
pub(crate) fn segment_prompt(transcript: &str) -> Vec<Msg> {
    let lines = quote_lines(transcript);
    let user = format!("对话记录：\n{lines}\n\n请按话题切段，输出切点（JSON）：");
    vec![Msg::system(SEGMENT_SYSTEM), Msg::user(user)]
}

/// 先猜再比（C3）的预测系统提示词。
pub(crate) const PREDICT_SYSTEM: &str = "你是记忆预测器。下面给出这本书目前的剧情提要、已有实体和关系账本，请预测「接下来的对话里很可能继续成立、值得记下来的长期事实」，输出 JSON：{\"facts\":[{\"s\":\"苏菲\",\"r\":\"是\",\"o\":\"学生\"}]}，最多 8 条，只写你真正有把握的。只输出这一行 JSON，不要解释。";

/// 预测提示词组装（C3）：输入只有「已知」，不含新对话——模型猜的越多、提取时越能看出意外。
pub(crate) fn predict_prompt(recap: &str, entities: &[String], relations: &str) -> Vec<Msg> {
    let recap = if recap.trim().is_empty() {
        "（还没有）".to_string()
    } else {
        recap.trim().to_string()
    };
    let known = if entities.is_empty() {
        String::new()
    } else {
        format!(
            "已有实体：{}\n\n",
            entities
                .iter()
                .take(40)
                .cloned()
                .collect::<Vec<_>>()
                .join("、")
        )
    };
    let rels = if relations.trim().is_empty() {
        String::new()
    } else {
        format!("关系账本：\n{relations}\n\n")
    };
    let user = format!(
        "{known}{rels}当前剧情提要：\n{recap}\n\n请预测接下来会继续成立的长期事实（JSON）："
    );
    vec![Msg::system(PREDICT_SYSTEM), Msg::user(user)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user_content(msgs: &[Msg]) -> &str {
        &msgs[1].content
    }

    #[test]
    fn extract_prompt_carries_known_entities() {
        // 库里已有实体时必须写进提示词，否则模型自己起名字，
        // 再被 name_seen 判成编造、白降一档置信（SOP 1.3）。
        let msgs = extract_prompt("苏菲走进了冬堡的集市。", &["冬堡".into(), "苏菲".into()]);
        let user = user_content(&msgs);
        assert!(
            user.contains("书中已有实体：冬堡、苏菲"),
            "已有实体应原样带入：{user}"
        );
        // 指令必须仍在 transcript 之后——小模型对结尾 token 的注意力更强
        assert!(user.contains("输出记忆卡片（JSON）："));
        assert!(
            user.find("冬堡") < user.find("输出记忆卡片"),
            "实体清单要排在结尾指令之前"
        );
    }

    #[test]
    fn extract_prompt_without_entities_has_no_header() {
        // 没有任何已有实体时不能凭空造一个空的「书中已有实体：」前缀
        let msgs = extract_prompt("苏菲走进了冬堡的集市。", &[]);
        let user = user_content(&msgs);
        assert!(!user.contains("书中已有实体"), "空库不该出现该前缀");
        assert!(user.starts_with("对话记录："));
    }

    #[test]
    fn extract_prompt_caps_entity_list_at_sixty() {
        let many: Vec<String> = (0..100).map(|i| format!("实体{i}")).collect();
        let msgs = extract_prompt("随便一段对话。", &many);
        let user = user_content(&msgs);
        assert!(user.contains("实体59"), "第 60 个应保留");
        assert!(!user.contains("实体60"), "第 61 个起应被截断");
    }

    #[test]
    fn quote_lines_strips_speaker_prefixes() {
        let out = quote_lines("[user] 你好\n[assistant] 欢迎");
        assert_eq!(out, "· 你好\n· 欢迎");
    }

    #[test]
    fn claim_split_prompt_is_opt_in_and_byte_identical_when_off() {
        let off = extract_prompt_with("苏菲：我会回来的。", &[], false);
        let plain = extract_prompt("苏菲：我会回来的。", &[]);
        assert_eq!(
            off[0].content, plain[0].content,
            "关着时系统提示词逐字节不变"
        );
        assert_eq!(off[1].content, plain[1].content);

        let on = extract_prompt_with("苏菲：我会回来的。", &[], true);
        assert!(on[0].content.starts_with(EXTRACT_SYSTEM));
        assert!(on[0].content.contains("claims"));
        assert!(on[0].content.contains("不算 facts"));
    }

    #[test]
    fn threads_prompt_is_opt_in_and_composes_with_claims() {
        let off = extract_prompt_with_all("苏菲：我会回来的。", &[], false, false);
        let plain = extract_prompt("苏菲：我会回来的。", &[]);
        assert_eq!(
            off[0].content, plain[0].content,
            "关着时系统提示词逐字节不变"
        );
        assert_eq!(off[1].content, plain[1].content);

        let on = extract_prompt_with_all("苏菲：我会回来的。", &[], false, true);
        assert!(on[0].content.starts_with(EXTRACT_SYSTEM));
        assert!(on[0].content.contains("threads"));
        assert!(on[0].content.contains("\"op\":\"open\""));
        assert!(on[0].content.contains("threads\":[...]"));
        assert!(!on[0].content.contains("claims"));

        let both = extract_prompt_with_all("苏菲：我会回来的。", &[], true, true);
        assert!(both[0].content.contains("claims"));
        assert!(both[0].content.contains("threads"));
        assert!(both[0]
            .content
            .contains("\"claims\":[...],\"threads\":[...]"));
    }

    #[test]
    fn relations_prompt_is_opt_in_and_numbers_itself() {
        let plain = extract_prompt("苏菲：我会回来的。", &[]);
        let off = extract_prompt_with_features("苏菲：我会回来的。", &[], false, false, false);
        assert_eq!(
            off[0].content, plain[0].content,
            "关着时系统提示词逐字节不变"
        );
        assert_eq!(off[1].content, plain[1].content);

        let only = extract_prompt_with_features("苏菲：我会回来的。", &[], false, false, true);
        let sys = &only[0].content;
        assert!(sys.starts_with(EXTRACT_SYSTEM));
        assert!(sys.contains("relations"));
        assert!(sys.contains("\n\n12. 另加一个 relations 数组"), "{sys}");
        assert!(sys.contains("\"relations\":[...]"));
        assert!(
            sys.contains("信任、依赖、亲近、敬畏、戒备、敌意、愧疚、亏欠、疏远、爱慕、恐惧、怜悯")
        );

        let all = extract_prompt_with_features("苏菲：我会回来的。", &[], true, true, true);
        let sys = &all[0].content;
        assert!(sys.contains("claims") && sys.contains("threads") && sys.contains("relations"));
        assert!(sys.contains("\n\n14. 另加一个 relations 数组"), "{sys}");
        assert!(
            sys.contains("\"claims\":[...],\"threads\":[...],\"relations\":[...]"),
            "{sys}"
        );
    }

    #[test]
    fn perspective_prompt_is_opt_in_and_numbers_after_other_addons() {
        let plain = extract_prompt("苏菲：我会回来的。", &[]);
        let off =
            extract_prompt_with_options("苏菲：我会回来的。", &[], false, false, false, false);
        assert_eq!(
            off[0].content, plain[0].content,
            "关着时系统提示词逐字节不变"
        );
        assert_eq!(off[1].content, plain[1].content);

        let only =
            extract_prompt_with_options("苏菲：我会回来的。", &[], false, false, false, true);
        let sys = &only[0].content;
        assert!(sys.starts_with(EXTRACT_SYSTEM));
        assert!(
            sys.contains("\n\n12. 每条 facts 可选带一个 p 字段"),
            "{sys}"
        );
        assert!(sys.contains("知=角色亲眼看见") && sys.contains("瞒=角色自己知道"));

        let all = extract_prompt_with_options("苏菲：我会回来的。", &[], true, true, true, true);
        assert!(
            all[0]
                .content
                .contains("\n\n15. 每条 facts 可选带一个 p 字段"),
            "{}",
            all[0].content
        );

        let plain = extract_prompt("苏菲：我到了雪原。", &[]);
        let off = extract_prompt_with_all_features(
            "苏菲：我到了雪原。",
            &[],
            false,
            false,
            false,
            false,
            false,
            false,
            false,
        );
        assert_eq!(off[0].content, plain[0].content);
        let on = extract_prompt_with_all_features(
            "苏菲：我到了雪原。",
            &[],
            false,
            false,
            false,
            false,
            true,
            false,
            false,
        );
        let sys = &on[0].content;
        assert!(sys.contains("\n\n12. 另加一个 world 数组"), "{sys}");
        assert!(sys.contains("{\"recap\":\"一句话\",\"facts\":[...],\"world\":[...]}"));
    }

    #[test]
    fn rules_prompt_is_opt_in_and_numbers_after_world() {
        let plain = extract_prompt("苏菲：我会回来的。", &[]);
        let off = extract_prompt_with_all_features(
            "苏菲：我会回来的。",
            &[],
            false,
            false,
            false,
            false,
            false,
            false,
            false,
        );
        assert_eq!(
            off[0].content, plain[0].content,
            "关着时系统提示词逐字节不变"
        );
        assert_eq!(off[1].content, plain[1].content);

        let only = extract_prompt_with_all_features(
            "苏菲：我会回来的。",
            &[],
            false,
            false,
            false,
            false,
            false,
            true,
            false,
        );
        let sys = &only[0].content;
        assert!(sys.starts_with(EXTRACT_SYSTEM));
        assert!(sys.contains("\n\n12. 另加一个 rules 数组"), "{sys}");
        assert!(sys.contains("{\"recap\":\"一句话\",\"facts\":[...],\"rules\":[...]}"));

        let all = extract_prompt_with_all_features(
            "苏菲：我会回来的。",
            &[],
            true,
            true,
            true,
            true,
            true,
            true,
            false,
        );
        let sys = &all[0].content;
        assert!(sys.contains("\n\n17. 另加一个 rules 数组"), "{sys}");
        assert!(
            sys.contains("\"claims\":[...],\"threads\":[...],\"relations\":[...],\"world\":[...],\"rules\":[...]"),
            "{sys}"
        );
    }

    #[test]
    fn style_addon_only_when_on_and_lists_style_key() {
        let off = extract_prompt_with_all_features(
            "苏菲：你好。",
            &[],
            false,
            false,
            false,
            false,
            false,
            false,
            false,
        );
        assert!(!off[0].content.contains("style"), "关着时不出现 style");
        let on = extract_prompt_with_all_features(
            "苏菲：你好。",
            &[],
            false,
            false,
            false,
            false,
            false,
            false,
            true,
        );
        let sys = &on[0].content;
        assert!(sys.contains("另加一个 style 数组"), "{sys}");
        assert!(sys.contains("\"style\":[...]"), "{sys}");
        assert!(sys.contains("不要翻译腔"), "{sys}");
        // style 单独开（rules 关）时，keys 里不该混进 rules
        assert!(!sys.contains("\"rules\":[...]"), "{sys}");
    }
}
