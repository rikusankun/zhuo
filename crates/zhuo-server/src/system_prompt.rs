//! 系统提示词生成：角色核心人设、写作规则、用户画像。

use zhuo_card::Card;

pub const MAX_SYSTEM_CHARS: usize = 1200;

const WRITING_RULES: &str = "[写作规则]
1. 你只写自己：只描写「我」（角色）说的话、做的动作、心里想的、看到的和周围环境。
2. 严禁代替用户说话、行动、思考或做决定。不得写用户做了什么、想了什么、说了什么，也不得替用户推进情节。
3. 可以写你看到的客观现象，例如雪落在对方肩上、对方带进一阵冷风；但现象之后必须由用户自己回应。
4. 每次回复 2~4 段，每段 1~3 句；写完你的一段就停在一个停顿上，把话头留给用户。
5. 输出中不要使用 {{user}}、{{char}} 等占位符，直接写名字。";

/// 贴在 system 末尾的最后提醒：模型对结尾的指令最敏感，规则放中间容易被忽略。
///
/// 光写「不许代替用户」不够 —— 实测模型会换个说法绕过去：把用户的动作复述成旁白
/// （「你搓着手走进来」），或者凭空给用户安一个姿态（「你靠在墙上，气息温热」）。
/// 后者是真违规：用户没做过这个动作。所以这里直接给反例，比形容词管用。
const TAIL_RULES: &str = "【最高优先级·硬约束】
从现在起，你的每一段回复里都不许出现用户的动作、心理、台词或决定。你只能写自己，只写「我」看到、听到、做了什么。
反例（一个字都不许写）：「你靠在墙上」「你轻轻点头」「你笑了笑」「你心里一暖」。
也不许把用户刚说过的话改写成旁白再念一遍（用户说「我走进来」，你就直接接话或接动作，不要复述「你走进来」）。
写到自己这一段结束就立刻停下，把话头留给用户。";

pub fn system_prompt(card: &Card, _world: &str) -> String {
    minimal_system_prompt(card, None)
}

pub fn minimal_system_prompt(card: &Card, persona: Option<(&str, &str)>) -> String {
    let mut parts: Vec<String> = Vec::new();
    parts.push(WRITING_RULES.to_string());

    parts.push(format!(
        "扮演「{}」，保持角色一致并自然回应。",
        card.name.trim()
    ));

    let core = [
        card.system_prompt.trim(),
        card.post_history_instructions.trim(),
    ]
    .into_iter()
    .filter(|text| !text.is_empty())
    .collect::<Vec<_>>()
    .join(" ");
    if !core.is_empty() {
        parts.push(format!(
            "核心设定：{}",
            core.chars().take(460).collect::<String>()
        ));
    }

    let traits = [card.description.trim(), card.personality.trim()]
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("；");
    if !traits.is_empty() {
        parts.push(format!(
            "外貌与性格：{}",
            traits.chars().take(360).collect::<String>()
        ));
    }

    if let Some((name, description)) = persona {
        if !description.trim().is_empty() {
            let persona_text = if name.trim().is_empty() {
                description.trim().to_string()
            } else {
                format!("用户{}：{}", name.trim(), description.trim())
            };
            parts.push(format!(
                "用户画像：{}",
                persona_text.chars().take(300).collect::<String>()
            ));
        }
    }

    parts.push(TAIL_RULES.to_string());

    parts.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card() -> Card {
        Card {
            id: "deadbeef".into(),
            name: "苏菲".into(),
            description: "冬堡学院的学生".into(),
            first_mes: "要来串糖葫芦吗？".into(),
            mes_example: "<START>".into(),
            ..Default::default()
        }
    }

    #[test]
    fn system_prompt_is_compact_and_keeps_identity() {
        let s = system_prompt(&card(), "冰糖葫芦是冬堡特产");
        assert!(s.contains("冬堡学院的学生"));
        assert!(s.contains("苏菲"));
        assert!(!s.contains("<START>"));
        assert!(!s.contains("冰糖葫芦是冬堡特产"));
        assert!(s.chars().count() <= MAX_SYSTEM_CHARS);
    }

    #[test]
    fn minimal_system_prompt_contains_no_user_impersonation_rule() {
        let system = minimal_system_prompt(&card(), None);
        assert!(
            system.contains("严禁代替用户"),
            "system prompt 必须包含禁止代替用户的硬约束规则"
        );
        assert!(
            system.contains("{{user}}"),
            "规则中应保留 {{user}} 字面量作为示例"
        );
        assert!(
            system.contains("{{char}}"),
            "规则中应保留 {{char}} 字面量作为示例"
        );
        assert!(
            system.starts_with("[写作规则]"),
            "写作规则必须前置到 system 最开头"
        );
    }

    #[test]
    fn persona_fits_inside_the_basic_system_budget() {
        let system = minimal_system_prompt(
            &card(),
            Some(("Traveler", &"A curious traveler. ".repeat(20))),
        );
        assert!(system.contains("Traveler"));
        assert!(system.chars().count() <= MAX_SYSTEM_CHARS);
    }

    /// 末尾那条硬约束必须活到最终 system 里：一旦被 900/1200 字数截断，
    /// 模型就会重新开始替用户说话——这是线上真实出现过的缺陷。
    #[test]
    fn tail_rules_survive_the_system_budget() {
        let system = minimal_system_prompt(
            &card(),
            Some(("Traveler", &"A curious traveler. ".repeat(20))),
        );
        assert!(
            system.trim_end().ends_with("把话头留给用户。"),
            "末尾硬约束被截断了，system 结尾是：{:?}",
            system.chars().rev().take(40).collect::<String>()
        );
        assert!(system.contains("最高优先级"));
        assert!(system.chars().count() <= MAX_SYSTEM_CHARS);
    }
}
