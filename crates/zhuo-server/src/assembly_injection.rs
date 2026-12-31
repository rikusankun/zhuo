//! assembly 注入开关的测试。
//!
//! 开关：`ZHUO_INJECT_RETRIEVAL`（默认 **关**）。关掉时提示词必须与
//! 引入开关之前**逐字节一致**——这一点由黄金快照钉住：
//! `tests/fixtures/assembly_off_golden.json` 是改动前的代码真实产出的，
//! 里面存着两个用例（带背景块的轮次 / 不带背景块的轮次）的完整消息。
//!
//! 打开时（`RetrievalInjection::Always`）只多一件事：检索块每一轮都进提示词，
//! 位置不变（实体档案之后、本轮输入之前）。

use serde::Deserialize;

use crate::services::context::assembly::{self, RetrievalInjection};
use crate::services::context::view::ChatView;
use zhuo_llm::Msg;
use zhuo_memory::PromptHit;

/// 黄金快照（改动前的真实输出）。
const GOLDEN_JSON: &str = include_str!("../tests/fixtures/assembly_off_golden.json");

#[derive(Deserialize, serde::Serialize)]
struct Golden {
    cases: Vec<GoldenCase>,
}

#[derive(Deserialize, serde::Serialize)]
struct GoldenCase {
    name: String,
    messages: Vec<GoldenMsg>,
    chars: usize,
    estimated_tokens: usize,
}

#[derive(Deserialize, serde::Serialize)]
struct GoldenMsg {
    role: String,
    content: String,
}

// ---------- 造用例（黄金快照就是用这两个视图生成的，动了快照就失效） ----------

fn card() -> zhuo_card::Card {
    zhuo_card::Card {
        name: "苏菲".into(),
        id: "sophie".into(),
        description: "钟表店的学徒".into(),
        mes_example: "<START>\n{{user}}: 今天冷吗？\n{{char}}: 冷，你把手给我。".into(),
        ..Default::default()
    }
}

fn hits() -> Vec<PromptHit> {
    vec![
        PromptHit {
            kind: "记忆",
            title: "长期记忆".into(),
            content: "苏菲答应旅人，攒够三十枚银币就去看一次海。".into(),
            score: 0.9,
            key: None,
        },
        PromptHit {
            kind: "设定",
            title: "钟表店".into(),
            content: "钟表店开在老城第三条巷子，门口挂着一只不走的老钟。".into(),
            score: 0.8,
            key: Some("imported-book:2:1".into()),
        },
        PromptHit {
            kind: "正文",
            title: "苏菲18/正文/卷1.md".into(),
            content: "黄昏时她把糖葫芦递过来，说这是今天第一串。".into(),
            score: 0.7,
            key: Some("vault:苏菲18/正文/卷1.md#90-92".into()),
        },
    ]
}

fn view(history: Vec<Msg>) -> ChatView {
    ChatView {
        card: card(),
        persona: None,
        chat_id: "chat-1".into(),
        expected_last_id: 0,
        history,
        hits: hits(),
        book_title: "钟表店".into(),
        recap: Some("她刚修好一只怀表。".into()),
        state: Some("地点：钟表店".into()),
        entity: Some("【实体档案】苏菲(角色)\n年龄：17".into()),
        threads: None,
        relations: None,
        preferences: None,
        graph: None,
        rules: None,
        everos: None,
        user_name: "旅人".into(),
    }
}

/// 带背景块的轮次：历史不足 4 条，`needs_context` 必为真。
fn gated_view() -> ChatView {
    view(vec![
        Msg::user("你也在看这条街吗？"),
        Msg::assistant("嗯，这条街灯坏了一半。"),
    ])
}

/// 不带背景块的轮次：历史 7 条 + 长句，两个门控条件都不命中。
fn ungated_view() -> ChatView {
    let history = (0..7)
        .map(|i| {
            if i % 2 == 0 {
                Msg::user("外面下雨了吗，今天还要不要出门去钟表店看看")
            } else {
                Msg::assistant("雨停了，我把伞收起来了。")
            }
        })
        .collect();
    view(history)
}

fn last_user(messages: &[Msg]) -> &str {
    messages
        .last()
        .map(|m| m.content.as_str())
        .expect("prompt 至少有一条 user")
}

// ---------- 测试 ----------

/// **开关默认是关**：不设环境变量就是 `Cadence`（= 现在的行为）。
#[test]
fn switch_defaults_to_off() {
    assert_eq!(
        RetrievalInjection::from_env_value(None),
        RetrievalInjection::Cadence,
        "默认必须是关"
    );
    for off in ["0", "off", "false", "no", "", "  "] {
        assert_eq!(
            RetrievalInjection::from_env_value(Some(off)),
            RetrievalInjection::Cadence,
            "{off:?} 应该算关"
        );
    }
    for on in ["1", "true", "on", "yes", "ON", " True "] {
        assert_eq!(
            RetrievalInjection::from_env_value(Some(on)),
            RetrievalInjection::Always,
            "{on:?} 应该算开"
        );
    }
    // 真实环境变量读出来的结果，必须跟上面这套规则一致
    let raw = std::env::var(assembly::ENV_INJECT_RETRIEVAL).ok();
    assert_eq!(
        RetrievalInjection::from_env(),
        RetrievalInjection::from_env_value(raw.as_deref()),
        "from_env 必须和 from_env_value 同一套规则"
    );
}

/// **关 = 原样**：提示词必须与引入开关之前逐字节一致。
///
/// 黄金快照是改动前的代码真实产出的（两个用例：带背景块 / 不带背景块）。
#[test]
fn switch_off_reproduces_the_golden_snapshot() {
    let built_cases = vec![
        ("gated", gated_view(), "怀表修好了吗"),
        (
            "ungated",
            ungated_view(),
            "外面下雨了吗，今天还要不要出门去钟表店看看",
        ),
    ];

    // 有意改动提示词组装后，用 ZHUO_BLESS_GOLDEN=1 重新录制快照：
    // 这是"改了就必须承认改了"的显式动作，不会在普通测试里悄悄发生。
    if std::env::var("ZHUO_BLESS_GOLDEN").is_ok_and(|v| v == "1") {
        let mut cases = Vec::new();
        for (name, view, message) in &built_cases {
            let built =
                assembly::build_with(view, message, Some(4096), RetrievalInjection::Cadence)
                    .expect("组装应成功");
            cases.push(GoldenCase {
                name: (*name).to_string(),
                messages: built
                    .messages
                    .iter()
                    .map(|m| GoldenMsg {
                        role: m.role.clone(),
                        content: m.content.clone(),
                    })
                    .collect(),
                chars: built.chars,
                estimated_tokens: built.estimated_tokens,
            });
        }
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/assembly_off_golden.json"
        );
        let json = serde_json::to_string_pretty(&Golden { cases }).expect("快照应能序列化");
        std::fs::write(path, json).expect("快照应能写入");
        eprintln!("已重新录制黄金快照：{path}");
        return;
    }

    let golden: Golden = serde_json::from_str(GOLDEN_JSON).expect("黄金快照应能解析");
    assert!(
        golden.cases.len() >= 2,
        "黄金快照至少要有两个用例，实际 {} 个",
        golden.cases.len()
    );

    for (name, view, message) in &built_cases {
        let expected = golden
            .cases
            .iter()
            .find(|c| c.name == *name)
            .unwrap_or_else(|| panic!("黄金快照里没有 {name} 这个用例"));
        let built = assembly::build_with(view, message, Some(4096), RetrievalInjection::Cadence)
            .expect("组装应成功");

        let actual: Vec<GoldenMsg> = built
            .messages
            .iter()
            .map(|m| GoldenMsg {
                role: m.role.clone(),
                content: m.content.clone(),
            })
            .collect();
        assert_eq!(
            actual.len(),
            expected.messages.len(),
            "[{name}] 消息条数变了：关掉开关必须和现在完全一致"
        );
        for (i, (a, e)) in actual.iter().zip(expected.messages.iter()).enumerate() {
            assert_eq!(a.role, e.role, "[{name}] 第 {i} 条的角色变了");
            assert_eq!(a.content, e.content, "[{name}] 第 {i} 条的内容变了");
        }
        assert_eq!(built.chars, expected.chars, "[{name}] 总字数变了");
        assert_eq!(
            built.estimated_tokens, expected.estimated_tokens,
            "[{name}] 估算 token 变了"
        );
    }
}

/// **开 = 插入位置正确**：检索块在实体档案之后、本轮输入之前。
#[test]
fn switch_on_inserts_the_retrieval_block_at_the_designated_position() {
    let view = gated_view();
    let built = assembly::build_with(
        &view,
        "怀表修好了吗",
        Some(4096),
        RetrievalInjection::Always,
    )
    .expect("组装应成功");
    let text = last_user(&built.messages);

    let recap = text
        .find("【前情提要】")
        .expect("带背景块的轮次要有前情提要");
    let entity = text
        .find("【实体档案】")
        .expect("带背景块的轮次要有实体档案");
    let block = text
        .find("[检索到的设定与记忆]")
        .expect("打开开关后这一轮必须有检索块");
    let input = text.find("怀表修好了吗").expect("本轮输入要在");
    assert!(recap < entity, "提要在档案之前");
    assert!(entity < block, "检索块要排在实体档案之后");
    assert!(block < input, "检索块要排在本轮输入之前");
    assert!(text.ends_with("怀表修好了吗"), "本轮输入必须在最后");
}

/// **开 = 门控不再挡检索块**：非注入轮也带检索块（提要/档案/状态仍按原节奏）。
#[test]
fn switch_on_injects_on_turns_the_cadence_gate_would_skip() {
    let view = ungated_view();
    let message = "外面下雨了吗，今天还要不要出门去钟表店看看";

    let off = assembly::build_with(&view, message, Some(4096), RetrievalInjection::Cadence)
        .expect("组装应成功");
    assert!(
        !last_user(&off.messages).contains("[检索到的设定与记忆]"),
        "关掉开关时这一轮本来就不带检索块（背景块的节奏挡住了）"
    );

    let on = assembly::build_with(&view, message, Some(4096), RetrievalInjection::Always)
        .expect("组装应成功");
    let text = last_user(&on.messages);
    assert!(
        text.contains("[检索到的设定与记忆]"),
        "打开开关后这一轮也要带检索块，实际：{text}"
    );
    assert!(
        !text.contains("【前情提要】"),
        "提要仍按原节奏，这一轮不该出现"
    );
    assert!(text.ends_with(message), "本轮输入必须在最后");
}

/// **开关不改变 prompt 的结构**：角色顺序、条数都一致，只是多了一段检索块。
#[test]
fn switch_does_not_change_the_prompt_structure() {
    let view = gated_view();
    let off = assembly::build_with(
        &view,
        "怀表修好了吗",
        Some(4096),
        RetrievalInjection::Cadence,
    )
    .expect("组装应成功");
    let on = assembly::build_with(
        &view,
        "怀表修好了吗",
        Some(4096),
        RetrievalInjection::Always,
    )
    .expect("组装应成功");

    let roles = |built: &assembly::AssembledPrompt| -> Vec<String> {
        built.messages.iter().map(|m| m.role.clone()).collect()
    };
    assert_eq!(
        roles(&off),
        roles(&on),
        "开关只该影响内容，不该影响消息条数与角色顺序"
    );
    assert_eq!(
        off.messages.first().map(|m| m.role.as_str()),
        Some("system"),
        "system 必须在最前"
    );
}

/// **预算不超**：打开开关后也一样。
#[test]
fn switch_on_never_exceeds_the_budget() {
    for ctx in [None, Some(2048u32), Some(4096), Some(8192)] {
        let view = gated_view();
        let built = assembly::build_with(&view, "怀表修好了吗", ctx, RetrievalInjection::Always)
            .expect("组装应成功");
        let budget = crate::prompt::budget_chars(ctx);
        assert!(
            built.chars <= budget,
            "上下文 {ctx:?}：{} 字，超过预算 {budget} 字",
            built.chars
        );
    }
}

/// **无命中不插入**：检索块一个都没有时，提示词里不该出现检索块的抬头。
#[test]
fn no_hits_means_no_block() {
    let mut view = gated_view();
    view.hits = Vec::new();
    for injection in [RetrievalInjection::Cadence, RetrievalInjection::Always] {
        let built =
            assembly::build_with(&view, "怀表修好了吗", Some(4096), injection).expect("组装应成功");
        assert!(
            !last_user(&built.messages).contains("[检索到的设定与记忆]"),
            "{injection:?}：没有命中就不该有检索块"
        );
    }
}
