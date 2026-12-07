//! 把 `ChatView` 拼成最终 prompt。纯函数：不碰 state、不持锁、不写盘，所以能直接单测。
//!
//! 结构是「稳定前缀优先」：system + 历史在前，检索块塞进最后一条 user 消息，
//! 这样 Ollama 能复用 KV 缓存（详见 `history_formatter`）。

use crate::prompt::{
    assemble_rag_messages_with_budget, budget_chars, budget_history, estimate_prompt_tokens,
    minimal_system_prompt, prompt_chars, retrieval_block,
};
use crate::services::context::view::ChatView;
use zhuo_llm::Msg;

/// 组装结果，附带日志与预算校验需要的统计量。
pub struct AssembledPrompt {
    pub messages: Vec<Msg>,
    /// 总字符数（用于预算断言与日志）
    pub chars: usize,
    /// 估算 token（日志用）
    pub estimated_tokens: usize,
    /// 真正带进 prompt 的历史条数（不含 few-shot 示例与本轮输入）
    pub history_count: usize,
    /// few-shot 示例条数
    pub examples: usize,
}

/// 组装本轮 prompt。超出预算返回给前端看的错误。
pub fn build(
    view: &ChatView,
    message: &str,
    context_tokens: Option<u32>,
) -> Result<AssembledPrompt, String> {
    let persona = view
        .persona
        .as_ref()
        .map(|(name, desc)| (name.as_str(), desc.as_str()));
    let system = minimal_system_prompt(&view.card, persona);
    let budget = budget_chars(context_tokens);
    let max_history = budget_history(context_tokens);

    let examples = example_messages(&view.card, &view.user_name);
    let mut history_with_examples = examples.clone();
    history_with_examples.extend(view.history.iter().cloned());

    let retrieval = merge_context(
        view.recap.as_deref(),
        view.entity.as_deref(),
        retrieval_block(&view.hits),
    );

    let messages = assemble_rag_messages_with_budget(
        &system,
        retrieval.as_deref(),
        view.state.as_deref(),
        &history_with_examples,
        message,
        budget,
        max_history,
    );

    let history_count = messages
        .iter()
        .filter(|m| m.role == "user" || m.role == "assistant")
        .count()
        .saturating_sub(1 + examples.len());
    let chars = prompt_chars(&messages);
    if chars > budget {
        return Err(format!(
            "Prompt 长度限制失效：{chars} 字，上限为 {budget} 字"
        ));
    }

    Ok(AssembledPrompt {
        estimated_tokens: estimate_prompt_tokens(&messages),
        messages,
        chars,
        history_count,
        examples: examples.len(),
    })
}

/// 前情提要 / 实体档案 / 检索块合成一段背景文本。
///
/// 分隔符沿用拆分前的规则：提要块与后面用空行隔开，实体与检索块之间只换一行。
fn merge_context(
    recap: Option<&str>,
    entity: Option<&str>,
    retrieval: Option<String>,
) -> Option<String> {
    let mut out = String::new();
    if let Some(recap) = recap {
        out.push_str(&format!("【前情提要】\n{recap}"));
    }
    if let Some(entity) = entity {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(entity);
    }
    if let Some(retrieval) = retrieval {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&retrieval);
    }
    (!out.is_empty()).then_some(out)
}

/// 从角色卡的 mes_example 里取出第一段示例对话，转成 few-shot 消息。
/// ST 约定：示例以 `<START>` 分段，行首用 `{{char}}:` / `{{user}}:` 区分说话人。
fn example_messages(card: &zhuo_card::Card, user_name: &str) -> Vec<Msg> {
    let raw = card.mes_example.trim();
    if raw.is_empty() {
        return Vec::new();
    }
    let block = raw
        .split("<START>")
        .map(str::trim)
        .find(|part| !part.is_empty())
        .unwrap_or("");
    let char_name = card.name.trim();
    let mut out = Vec::new();
    for line in block.lines().take(16) {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (role, body) = if let Some(rest) = strip_speaker(line, "{{char}}") {
            ("assistant", rest)
        } else if let Some(rest) = strip_speaker(line, "{{user}}") {
            ("user", rest)
        } else if let Some(rest) = strip_speaker(line, char_name) {
            ("assistant", rest)
        } else if let Some(rest) = strip_speaker(line, user_name) {
            ("user", rest)
        } else {
            continue;
        };
        let body = body
            .trim()
            .trim_start_matches(':')
            .trim_start_matches('：')
            .trim();
        if body.is_empty() {
            continue;
        }
        let content = body
            .replace("{{user}}", user_name)
            .replace("{{char}}", char_name)
            .chars()
            .take(280)
            .collect::<String>();
        out.push(Msg::new(role, content));
    }
    out
}

fn strip_speaker<'a>(line: &'a str, speaker: &str) -> Option<&'a str> {
    if speaker.is_empty() {
        return None;
    }
    let lower = line.to_lowercase();
    let speaker_lower = speaker.to_lowercase();
    if !lower.starts_with(&speaker_lower) {
        return None;
    }
    let rest = &line[speaker.len()..];
    let rest = rest.trim_start();
    if rest.starts_with(':') || rest.starts_with('：') {
        Some(rest)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zhuo_memory::PromptHit;

    fn view_with(recap: Option<&str>, entity: Option<&str>, history: Vec<Msg>) -> ChatView {
        ChatView {
            card: zhuo_card::Card {
                name: "苏菲".into(),
                id: "sophie".into(),
                description: "钟表店的学徒".into(),
                ..Default::default()
            },
            persona: None,
            chat_id: "chat-1".into(),
            expected_last_id: 0,
            history,
            hits: Vec::new(),
            book_title: "钟表店".into(),
            recap: recap.map(str::to_string),
            state: None,
            entity: entity.map(str::to_string),
            user_name: "旅人".into(),
        }
    }

    fn tail_user(messages: &[Msg]) -> &str {
        messages
            .last()
            .map(|m| m.content.as_str())
            .expect("prompt 至少有一条 user")
    }

    #[test]
    fn recap_and_entity_share_one_context_block() {
        let view = view_with(
            Some("她刚修好一只怀表。"),
            Some("【实体档案】苏菲(角色)"),
            Vec::new(),
        );
        let built = build(&view, "今天开店吗？", Some(8192)).expect("组装应成功");
        let context = tail_user(&built.messages);
        assert!(
            context.contains("【前情提要】\n她刚修好一只怀表。"),
            "前情提要要带标注头，实际：{context}"
        );
        assert!(
            context.contains("【实体档案】苏菲(角色)"),
            "实体档案不能丢，实际：{context}"
        );
        assert!(
            context.find("【前情提要】").unwrap() < context.find("【实体档案】").unwrap(),
            "顺序必须是提要在前、档案在后"
        );
        assert!(context.ends_with("今天开店吗？"), "本轮输入必须在最后");
    }

    #[test]
    fn without_recap_or_entity_only_the_input_remains() {
        let view = view_with(None, None, Vec::new());
        let built = build(&view, "在吗", Some(8192)).expect("组装应成功");
        let context = tail_user(&built.messages);
        assert!(
            !context.contains("【前情提要】"),
            "没有提要就不该出现标注头"
        );
        assert!(context.ends_with("在吗"), "本轮输入必须原样留在最后");
        assert_eq!(built.history_count, 0, "空历史时历史条数为 0");
    }

    #[test]
    fn oversized_history_is_truncated_within_budget() {
        let long = "一".repeat(400);
        let history: Vec<Msg> = (0..40)
            .map(|i| {
                let role = if i % 2 == 0 { "user" } else { "assistant" };
                Msg::new(role, long.clone())
            })
            .collect();
        // 1024 token 的上下文 → 预算被抬到 1200 字下限，远小于 40×400 字
        let view = view_with(None, None, history);
        let built = build(&view, "继续说", Some(1024)).expect("截断后不应超预算");

        assert!(
            built.chars <= budget_chars(Some(1024)),
            "组装结果必须落在预算内：{} > {}",
            built.chars,
            budget_chars(Some(1024))
        );
        assert!(
            built.history_count < 40,
            "超预算时必须丢历史，实际保留 {} 条",
            built.history_count
        );
        assert!(
            tail_user(&built.messages).ends_with("继续说"),
            "截断不能吃掉本轮输入"
        );
    }

    #[test]
    fn message_budget_failure_is_reported() {
        // 单条输入就超过 1200 字预算：截断逻辑会砍输入，仍应落在预算内，
        // 所以这里验证的是「不会 panic 且给出结论」，不是必然失败。
        let view = view_with(None, None, Vec::new());
        let built = build(&view, &"长".repeat(5000), Some(1024));
        match built {
            Ok(built) => assert!(
                built.chars <= budget_chars(Some(1024)),
                "要么报错，要么真的塞进预算"
            ),
            Err(msg) => assert!(
                msg.contains("Prompt 长度限制失效"),
                "错误文案要说明超预算：{msg}"
            ),
        }
    }

    #[test]
    fn retrieval_hits_are_merged_after_entity() {
        let mut view = view_with(None, Some("【实体档案】苏菲(角色)"), Vec::new());
        view.hits = vec![PromptHit {
            kind: "memory",
            title: "怀表".into(),
            content: "苏菲把怀表还给旅人。".into(),
            score: 1.0,
        }];
        let built = build(&view, "怀表修好了吗", Some(8192)).expect("组装应成功");
        let context = tail_user(&built.messages);
        assert!(
            context.find("【实体档案】").unwrap() < context.find("怀表").unwrap(),
            "检索块要排在实体档案之后，实际：{context}"
        );
    }

    fn card_with_example(example: &str) -> zhuo_card::Card {
        zhuo_card::Card {
            name: "苏菲".into(),
            description: "".into(),
            first_mes: "".into(),
            mes_example: example.into(),
            ..Default::default()
        }
    }

    #[test]
    fn parses_st_example_into_turns() {
        let card = card_with_example(
            "<START>\n{{user}}: 今天冷吗？\n{{char}}: 冷，你把手给我。\n{{char}}：我买了糖葫芦。",
        );
        let msgs = example_messages(&card, "旅人");
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0].role, "user");
        assert!(msgs[0].content.contains("今天冷吗？"));
        assert_eq!(msgs[1].role, "assistant");
        assert!(msgs[1].content.contains("你把手给我"));
        assert_eq!(msgs[2].role, "assistant");
        assert!(msgs[2].content.contains("糖葫芦"));
    }

    #[test]
    fn keeps_only_first_block_and_ignores_unknown_lines() {
        let card = card_with_example("<START>\n苏菲: 你好\n随便一句话\n<START>\n{{user}}: 第二段");
        let msgs = example_messages(&card, "旅人");
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].role, "assistant");
        assert!(msgs[0].content.contains("你好"));
    }

    #[test]
    fn empty_example_yields_nothing() {
        assert!(example_messages(&card_with_example(""), "旅人").is_empty());
        assert!(example_messages(&card_with_example("<START>"), "旅人").is_empty());
    }
}
