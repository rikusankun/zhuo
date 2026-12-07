use crate::history_formatter::assemble_rag_messages_with_budget;
use crate::system_prompt::{minimal_system_prompt, MAX_SYSTEM_CHARS};
use zhuo_card::Card;
use zhuo_llm::Msg;

/// 测试用的默认预算：≈4000 token 的中文上下文，最近 6 条历史。
const BUDGET: usize = 2600;
const MAX_HISTORY: usize = 6;

fn assemble_rag_messages(
    system: &str,
    retrieval: Option<&str>,
    state: Option<&str>,
    history: &[Msg],
    input: &str,
) -> Vec<Msg> {
    assemble_rag_messages_with_budget(
        system,
        retrieval,
        state,
        history,
        input,
        BUDGET,
        MAX_HISTORY,
    )
}

#[test]
fn final_prompt_keeps_only_recent_six_and_never_exceeds_limit() {
    let history = (0..20)
        .map(|i| Msg::user(format!("历史{i} {}", "旧".repeat(130))))
        .collect::<Vec<_>>();
    let messages = assemble_rag_messages(
        &"系统".repeat(250),
        Some(&"检索".repeat(300)),
        Some(&"状态".repeat(300)),
        &history,
        &"当前".repeat(900),
    );
    assert!(crate::history_formatter::prompt_chars(&messages) <= BUDGET);
    assert!(messages[0].content.starts_with(&"系统".repeat(250)));
    assert_eq!(
        messages
            .iter()
            .filter(|message| message.role == "system")
            .count(),
        1
    );
    assert!(messages.len() <= MAX_HISTORY + 2);
    assert!(messages
        .last()
        .is_some_and(|message| message.content.contains("当前")));
    assert_eq!(messages.last().unwrap().role, "user");
}

#[test]
fn retrieved_context_and_state_ride_in_the_last_user_message() {
    let messages = assemble_rag_messages(
        "base",
        Some("[检索]\n设定"),
        Some("[当前状态]\n位置：冬堡"),
        &[],
        "hi",
    );
    // system 只放人设与写作规则，多轮之间保持不变，命中 Ollama 前缀缓存
    assert_eq!(messages[0].role, "system");
    assert_eq!(messages[0].content, "base");
    assert_eq!(
        messages
            .iter()
            .filter(|message| message.role == "system")
            .count(),
        1
    );
    let last = messages.last().unwrap();
    assert_eq!(last.role, "user");
    assert!(last.content.contains("[检索]\n设定"));
    assert!(last.content.contains("[当前状态]\n位置：冬堡"));
    assert!(last.content.ends_with("hi"));
}

#[test]
fn short_history_is_kept_whole_instead_of_sliding() {
    // 历史窗口按预算装填，不做「最近 N 条」的滑动：滑动会让每轮 prompt 整体平移一格，
    // llama-server 的前缀缓存就一个 token 也复用不上（实测首字 6-7 秒）。
    let history = (0..10)
        .map(|index| Msg::user(format!("history-{index}")))
        .collect::<Vec<_>>();
    let messages = assemble_rag_messages("system", None, None, &history, "latest");
    let retained = messages[1..messages.len() - 1]
        .iter()
        .map(|message| message.content.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        retained,
        [
            "history-0",
            "history-1",
            "history-2",
            "history-3",
            "history-4",
            "history-5",
            "history-6",
            "history-7",
            "history-8",
            "history-9"
        ]
    );
}

#[test]
fn stored_system_messages_are_not_replayed_as_chat_history() {
    let history = vec![
        Msg::system("old full system prompt"),
        Msg::user("previous question"),
        Msg::assistant("previous answer"),
    ];
    let messages = assemble_rag_messages("compact system", None, None, &history, "latest");
    assert!(messages
        .iter()
        .all(|message| message.content != "old full system prompt"));
    assert_eq!(
        messages
            .iter()
            .filter(|message| message.role == "system")
            .count(),
        1
    );
}

#[test]
fn assemble_rag_messages_keeps_writing_rules_under_long_persona() {
    let long_card = Card {
        id: "longcard".into(),
        name: "苏菲".into(),
        description: "冬堡学院的三年级学生，擅长制作冰糖葫芦，性格安静内向，喜欢在图书馆阅读古籍，讨厌嘈杂的集市，每天傍晚都会去集市门口的老约翰铺子买一份蜂蜜，养了一只名叫雪球的三花猫，猫只吃蜂蜜不吃猫粮，冬堡集市是她每周必去的地方，她还在学院剧团担任幕后道具管理，对舞台灯光有独特见解。".repeat(3),
        first_mes: "要来串糖葫芦吗？".into(),
        mes_example: "<START>".into(),
        system_prompt: "你是苏菲，冬堡学院的学生。你性格安静，擅长制作冰糖葫芦，养了一只猫叫雪球。你讨厌嘈杂，喜欢图书馆，每天傍晚去老约翰铺子买蜂蜜。".repeat(5),
        post_history_instructions: "记住用户的偏好，不要重复已经说过的话。".into(),
        ..Default::default()
    };
    let persona_desc =
        "一位好奇的旅人，四处游历，喜欢记录所见所闻，对冬堡的传说和民俗有浓厚兴趣。".repeat(10);
    let messages = assemble_rag_messages(
        &minimal_system_prompt(&long_card, Some(("Traveler", &persona_desc))),
        None,
        None,
        &[],
        "你好",
    );
    let system_content = &messages[0].content;
    assert!(
        system_content.contains("[写作规则]"),
        "最终 system 必须包含写作规则"
    );
    assert!(
        system_content.contains("严禁代替用户说话、行动或做决定"),
        "最终 system 必须完整保留禁止代替用户的硬约束"
    );
    assert!(
        system_content.contains("不要使用 {{user}}、{{char}} 等占位符"),
        "最终 system 必须保留占位符规则"
    );
    assert!(
        system_content.contains("冬堡学院的三年级学生"),
        "最终 system 必须保留角色描述的关键信息"
    );
    assert!(
        system_content.chars().count() <= MAX_SYSTEM_CHARS,
        "system 长度 {} 超过上限 {}",
        system_content.chars().count(),
        MAX_SYSTEM_CHARS
    );
    assert!(
        crate::history_formatter::prompt_chars(&messages) <= BUDGET,
        "总 prompt 长度 {} 超过上限 {}",
        crate::history_formatter::prompt_chars(&messages),
        BUDGET
    );
}

#[test]
fn assemble_rag_messages_writing_rules_survives_all_persona_sizes() {
    let base_card = |extra_desc: &str| Card {
        id: "sizecard".into(),
        name: "苏菲".into(),
        description: format!("冬堡学院的学生，{}", extra_desc),
        first_mes: "要来串糖葫芦吗？".into(),
        mes_example: "<START>".into(),
        system_prompt: "你是苏菲，冬堡学院的学生。".into(),
        post_history_instructions: "".into(),
        ..Default::default()
    };

    let cases = [
        ("short", "喜欢糖葫芦。"),
        ("medium", &"喜欢糖葫芦，每天傍晚去集市买蜂蜜，养了一只叫雪球的猫。".repeat(5)),
        ("long", &"喜欢糖葫芦，每天傍晚去集市买蜂蜜，养了一只叫雪球的三花猫，猫只吃蜂蜜不吃猫粮，冬堡集市是她每周必去的地方，她还在学院剧团担任幕后道具管理，对舞台灯光有独特见解，经常在图书馆阅读古籍，讨厌嘈杂的环境，性格安静内向。".repeat(10)),
    ];

    for (name, extra_desc) in cases {
        let card = base_card(extra_desc);
        let messages =
            assemble_rag_messages(&minimal_system_prompt(&card, None), None, None, &[], "你好");
        let system_content = &messages[0].content;
        assert!(
            system_content.contains("[写作规则]"),
            "[{name}] 最终 system 必须包含写作规则"
        );
        assert!(
            system_content.contains("严禁代替用户说话、行动或做决定"),
            "[{name}] 最终 system 必须完整保留禁止代替用户的硬约束"
        );
        assert!(
            system_content.chars().count() <= MAX_SYSTEM_CHARS,
            "[{name}] system 长度 {} 超过上限 {}",
            system_content.chars().count(),
            MAX_SYSTEM_CHARS
        );
    }
}
