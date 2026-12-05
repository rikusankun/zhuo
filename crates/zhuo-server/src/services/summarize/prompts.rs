//! 提取 / 提要的提示词与对话消息组装。

use zhuo_llm::Msg;

/// 记忆搬运 SOP（见 `docs/memory-sop.md`）：输出结构化卡片，规则写死，模型只负责生成。
/// 契约一旦变更必须升版本号并重跑验收指标，不允许为迁就某个模型改字段定义。
pub(crate) const EXTRACT_SYSTEM: &str = "你是这本书的记忆管理员。输入是一段角色扮演对话，输出一张记忆卡片，JSON，不要任何解释文字。\n\n输出格式：\n{\"facts\":[{\"s\":\"主体\",\"r\":\"关系词\",\"o\":\"客体\",\"t\":\"类型\",\"q\":\"原文那一句\"}],\"recap\":\"一句话\"}\n\n规则：\n1. t 只能填这六种之一，看定义和例句再选：\n身份 = 某人是什么、多大、干什么。例：苏菲 是 冬堡学院的学生\n关系 = 两个人之间稳定的纽带。例：苏菲 有 主人\n立场 = 对某人某事的持久态度。例：苏菲 信任 主角\n喜好 = 稳定的偏好或厌恶。例：苏菲 喜欢 甜食\n事件 = 发生过并且留下结果的事。例：苏菲 失去 初次\n设定 = 世界的规则、地理、体系。例：冬堡 在 北方\n2. r 是关系词，填一个动词或动词短语：是、有、信任、效力于、居住于、担任、厌恶。r 不能填类型名，也不能填「角色」「地点」「道具」「事件」「设定」。错的：{\"r\":\"关系\"}{\"r\":\"身份\"}。方向必须从 s 指向 o：写「苏菲 效力于 主人」，不写「主人 效力于 苏菲」。\n3. q 是支持这条事实的原话，从输入里原样抄一小段，12 字以内。只抄够看出这句话说的是什么就行，不要抄整句 —— 每多抄一个字都要多生成一个 token，而模型在这里每秒只出 8 个 token。尽量抄；实在找不到对应原句就留空，这条会标成待确认。不要为了凑 q 去编一句话。\n4. 只记录会长期成立的事实。一次性的动作、衣服、姿势、当下的情绪，以及约定、承诺、下次要做什么，都不算事实。\n5. 每条事实不超过 30 字，用第三人称陈述，不要比喻、不要形容气氛。\n6. 一次最多 5 条，只挑最重要的。凑不到 5 条就少写，不要为了凑满而记没用的东西。\n7. s 和 o 用原文里的名字。原文没给名字，或者只有「你」「我」「他」「她」「它」「您」「对方」「主角」这类代词，一律写「主角」。\n8. 没有可记的事就输出 {\"facts\":[],\"recap\":\"\"}。\n9. recap 只写本段的剧情推进，40 字以内。\n10. 不写身体动作。facts 和 recap 都只写结果，不写过程：写「苏菲 失去 初次」，不写具体做了什么。";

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
}
