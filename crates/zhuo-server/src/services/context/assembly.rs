//! 把 `ChatView` 拼成最终 prompt。纯函数：不碰 state、不持锁、不写盘，所以能直接单测。
//!
//! 结构是「稳定前缀优先」：system + 历史在前，检索块塞进最后一条 user 消息，
//! 这样 Ollama 能复用 KV 缓存（详见 `history_formatter`）。

use crate::lore_injector::entry_prefix;
use crate::prompt::{
    assemble_rag_messages_with_budget, budget_chars, budget_history, estimate_prompt_tokens,
    minimal_system_prompt, prompt_chars, retrieval_block,
};
use crate::services::context::view::ChatView;
use zhuo_llm::{estimate_tokens, Msg};
use zhuo_memory::InjectionEntry;

/// 一块上下文占了多少：给前端画「本轮上下文填充条」用。
///
/// 只做统计，不参与拼装——改这里不会让提示词多一个字。
#[derive(Debug, Clone)]
pub struct BlockUsage {
    /// 中文标签，直接显示在面板上（系统提示 / 前情提要 / 历史对话 …）
    pub label: &'static str,
    pub chars: usize,
    pub tokens: usize,
}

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
    /// 检索块实际进 prompt 的字符数，0 = 这一轮没注入。
    ///
    /// 检索命中数（`view.hits.len()`）不等于注入：默认节奏下只有 `needs_context`
    /// 命中的轮次才带检索块。日志里两个数分开记，免得「检索有结果但提示词里没有」
    /// 被当成「记忆没生效」。
    pub retrieval_chars: usize,
    /// 分块占用（系统提示 / 角色状态 / 前情提要 / 实体档案 / 久远旧事 /
    /// 检索命中 / 历史对话 / 本轮输入）。给前端画填充条，不含图片附件。
    pub blocks: Vec<BlockUsage>,
    /// 注入台账（B2）：这一轮**真正进了提示词**的条目（块 / 记忆命中），
    /// 从最终 messages 反推，只读不改提示词。落库由 persist 完成。
    pub ledger: Vec<InjectionEntry>,
}

/// 组装本轮 prompt。超出预算返回给前端看的错误。
///
/// 检索块注入的开关读环境变量（默认关），行为见 [`RetrievalInjection`]。
pub fn build(
    view: &ChatView,
    message: &str,
    context_tokens: Option<u32>,
) -> Result<AssembledPrompt, String> {
    build_with(
        view,
        message,
        context_tokens,
        RetrievalInjection::from_env(),
    )
}

/// 检索块注入开关的环境变量名。
pub const ENV_INJECT_RETRIEVAL: &str = "ZHUO_INJECT_RETRIEVAL";

/// 检索块什么时候进提示词。
///
/// - [`RetrievalInjection::Cadence`]：**默认**。检索块跟着背景块的节奏走——
///   只在 `needs_context` 命中的轮次（开场前两轮、每 6 轮一次，
///   或本轮是指代句/极短句）。**与引入这个开关之前逐字节一致**：
///   关掉开关，提示词一个字节都不变。
/// - [`RetrievalInjection::Always`]：每一轮都注入检索块。提要、实体档案、
///   角色状态仍按原节奏（还是 `needs_context` 说了算），
///   只有检索块不再被挡住。
///
/// 开关是环境变量，不是设置项：设 `ZHUO_INJECT_RETRIEVAL=1` 打开，
/// 去掉变量或设成 `0`/`off` 就回到默认（关）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetrievalInjection {
    Cadence,
    Always,
}

impl RetrievalInjection {
    /// 读环境变量定开关。**默认关**：变量没设就是 [`RetrievalInjection::Cadence`]。
    pub fn from_env() -> Self {
        Self::from_env_value(std::env::var(ENV_INJECT_RETRIEVAL).ok().as_deref())
    }

    /// 纯函数版：给定环境变量的值算出模式。测试直接调它，不去动进程环境。
    pub fn from_env_value(value: Option<&str>) -> Self {
        match value {
            Some(v)
                if matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "on" | "yes"
                ) =>
            {
                Self::Always
            }
            _ => Self::Cadence,
        }
    }
}

/// 组装本轮 prompt，并把注入模式显式传进来（测试与回放用这个）。
pub fn build_with(
    view: &ChatView,
    message: &str,
    context_tokens: Option<u32>,
    injection: RetrievalInjection,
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

    // 背景块只在需要的那一轮注入：它每轮都变，一注入就要重新预填几百 token；
    // 不注入的轮次只有一句新话，llama-server 能直接续上缓存，首字压到几百毫秒。
    let inject = needs_context(view.history.len(), message);
    // 检索块与背景块的节奏解耦：Cadence（默认）跟背景块一起，
    // Always 则每一轮都带检索块。Cadence 分支与开关引入之前逐字节一致。
    let hits_block = match injection {
        RetrievalInjection::Cadence if !inject => None,
        _ => retrieval_block(&view.hits),
    };
    // 在 merge_context 吃掉之前量一下：日志要分开记「命中几条」与「真进了几个字」。
    let retrieval_chars = hits_block
        .as_deref()
        .map(|b| b.chars().count())
        .unwrap_or(0);
    let (recap, entity, state) = if inject {
        (
            view.recap.as_deref(),
            view.entity.as_deref(),
            view.state.as_deref(),
        )
    } else {
        (None, None, None)
    };
    // EverOS 的块跟背景块同一节奏：它每轮都可能变，每轮都带等于每轮都重算前缀。
    let everos = if inject { view.everos.as_deref() } else { None };
    // B3【未完的事】：跟背景块同一节奏；份额固定 5%，只按整行切（契约 R10）。
    let threads = if inject {
        view.threads
            .as_deref()
            .and_then(|t| cap_threads_share(t, budget))
    } else {
        None
    };
    // B4【关系】：跟背景块同一节奏；份额固定 3%，只按整行切（契约 R11）。
    let relations = if inject {
        view.relations
            .as_deref()
            .and_then(|r| cap_relations_share(r, budget))
    } else {
        None
    };
    // C7/C8/D1【图谱】：跟背景块同一节奏；份额固定 3%，只按整行切。
    let graph = if inject {
        view.graph
            .as_deref()
            .and_then(|g| cap_graph_share(g, budget))
    } else {
        None
    };
    // D1【规则】：跟背景块同一节奏；份额固定 2%，只按整行切。
    let rules = if inject {
        view.rules
            .as_deref()
            .and_then(|r| cap_rules_share(r, budget))
    } else {
        None
    };
    let retrieval = merge_context(
        recap,
        entity,
        threads.as_deref(),
        relations.as_deref(),
        everos,
        hits_block,
    );
    // 【图谱】排在背景块最前（在【偏好】之后），只换行拼接。
    let retrieval = match (graph, retrieval) {
        (Some(g), Some(retr)) => Some(format!("{g}\n{retr}")),
        (Some(g), None) => Some(g.to_string()),
        (None, retr) => retr,
    };
    // 【规则】是触发器块：排在【图谱】之后、其他背景之前。
    let retrieval = match (rules, retrieval) {
        (Some(r), Some(retr)) => Some(format!("{r}\n{retr}")),
        (Some(r), None) => Some(r.to_string()),
        (None, retr) => retr,
    };
    // D5【偏好】常驻块：不跟背景节奏走，每轮都带（开关关/书里没写就是 None）。
    // 排在最前面，后面拼不拼背景都不影响它的前缀；内容只在 `偏好.md` 变时才变，
    // 所以它不吃前缀缓存。
    let retrieval = match (view.preferences.as_deref(), retrieval) {
        (Some(pref), Some(retr)) => Some(format!("{pref}\n{retr}")),
        (Some(pref), None) => Some(pref.to_string()),
        (None, retr) => retr,
    };

    let messages = assemble_rag_messages_with_budget(
        &system,
        retrieval.as_deref(),
        state,
        &history_with_examples,
        message,
        budget,
        max_history,
    );

    // 硬截断兜底：内部的按比例裁剪偶尔会被「单条特别长」顶穿（比如一条几百字的
    // 回忆、一段塞满设定的示例）。这里逐条丢掉最老的历史再拼一次，直到装得下。
    // 丢的是历史、不是本轮输入：用户刚说的话被截掉，比少记几轮更容易出错。
    let mut messages = messages;
    let mut history_budget = history_with_examples;
    while prompt_chars(&messages) > budget {
        // 示例（few-shot）在人设里，属稳定前缀，只丢真正的历史
        if history_budget.len() <= examples.len() + 1 {
            break;
        }
        history_budget.remove(examples.len());
        messages = assemble_rag_messages_with_budget(
            &system,
            retrieval.as_deref(),
            state,
            &history_budget,
            message,
            budget,
            max_history,
        );
    }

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

    // 分块计量：只读最终发出去的 messages，所以各块字数相加等于 prompt_chars，
    // 不会把被截掉的 system / 背景 / 老历史也算进去。
    let estimated_tokens = estimate_prompt_tokens(&messages);
    let blocks = measure_blocks(&messages, message);
    let ledger = build_ledger(&messages, message, &view.hits);

    Ok(AssembledPrompt {
        estimated_tokens,
        messages,
        chars,
        history_count,
        examples: examples.len(),
        retrieval_chars,
        blocks,
        ledger,
    })
}

/// 从最终发出去的 `messages` 里反推这一轮真正注入的条目（B2 注入台账）。
///
/// 和 [`measure_blocks`] 用同一套块标记定位：只看真正发出去的文本，
/// 被预算裁掉、被截断的东西不算注入；命中项按 `entry_prefix` 对回 `view.hits`，
/// 拿到稳定 `key`（记忆是 fact_key，面板据此点回原文）。
fn build_ledger(
    messages: &[Msg],
    input: &str,
    hits: &[zhuo_memory::PromptHit],
) -> Vec<InjectionEntry> {
    let Some(last) = messages.last() else {
        return Vec::new();
    };
    let tail = format!("\n\n{input}");
    if last.content.as_str() == input || !last.content.ends_with(tail.as_str()) {
        return Vec::new();
    }
    let ctx = &last.content[..last.content.len() - tail.len()];
    if ctx.is_empty() {
        return Vec::new();
    }
    const MARKERS: [(&str, &str); 10] = [
        ("【偏好】", "偏好"),
        ("【图谱】", "图谱"),
        ("【规则】", "规则"),
        ("【前情提要】", "前情提要"),
        ("【实体档案】", "实体档案"),
        ("【未完的事】", "未完的事"),
        ("【关系】", "关系"),
        ("【久远旧事】", "久远旧事"),
        ("[检索到的设定与记忆]", "检索命中"),
        ("[当前状态]", "角色状态"),
    ];
    let mut positions: Vec<(usize, &str)> = MARKERS
        .iter()
        .filter_map(|(marker, label)| ctx.find(*marker).map(|pos| (pos, *label)))
        .collect();
    positions.sort_by_key(|(pos, _)| *pos);
    let mut ledger: Vec<InjectionEntry> = Vec::new();
    for (i, (pos, label)) in positions.iter().enumerate() {
        let end = positions.get(i + 1).map_or(ctx.len(), |(p, _)| *p);
        let segment = ctx[*pos..end].trim();
        if segment.is_empty() {
            continue;
        }
        match *label {
            // D5 偏好：每条 `- …` 是一个条目
            "偏好" => {
                let mut any = false;
                for line in segment.lines().skip(1) {
                    let line = line.trim();
                    let Some(rest) = line.strip_prefix("- ") else {
                        continue;
                    };
                    let rest = rest.trim();
                    if rest.is_empty() {
                        continue;
                    }
                    ledger.push(InjectionEntry {
                        channel: label.to_string(),
                        hit_key: format!("pref:{}", zhuo_memory::normalized_key(rest)),
                        title: rest.to_string(),
                        chars: line.chars().count(),
                    });
                    any = true;
                }
                if !any {
                    ledger.push(InjectionEntry {
                        channel: label.to_string(),
                        hit_key: "preferences".into(),
                        title: "偏好".into(),
                        chars: segment.chars().count(),
                    });
                }
            }
            "图谱" => {
                for line in segment.lines().skip(1) {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    let body = line.strip_prefix("- ").unwrap_or(line);
                    ledger.push(InjectionEntry {
                        channel: label.to_string(),
                        hit_key: format!("graph:{}", zhuo_memory::normalized_key(body)),
                        title: body.to_string(),
                        chars: line.chars().count(),
                    });
                }
            }
            "规则" => {
                for line in segment.lines().skip(1) {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    let body = line.strip_prefix("- ").unwrap_or(line);
                    ledger.push(InjectionEntry {
                        channel: label.to_string(),
                        hit_key: format!("rule:{}", zhuo_memory::normalized_key(body)),
                        title: body.to_string(),
                        chars: line.chars().count(),
                    });
                }
            }
            "前情提要" => ledger.push(InjectionEntry {
                channel: label.to_string(),
                hit_key: "recap".into(),
                title: "前情提要".into(),
                chars: segment.chars().count(),
            }),
            "实体档案" => {
                // 每个 `### 名字（类目）` 是一份实体档案，逐份记账
                let mut any = false;
                for chunk in segment.split("### ").skip(1) {
                    let chunk = chunk.trim_end();
                    if chunk.trim().is_empty() {
                        continue;
                    }
                    let head = chunk.lines().next().unwrap_or("").trim();
                    let (name, cat) = head
                        .split_once('（')
                        .map(|(n, c)| (n.trim(), c.trim_end_matches('）').trim()))
                        .unwrap_or((head, ""));
                    let title = if cat.is_empty() {
                        name.to_string()
                    } else {
                        format!("{name}（{cat}）")
                    };
                    ledger.push(InjectionEntry {
                        channel: label.to_string(),
                        hit_key: format!("entity:{name}"),
                        title,
                        chars: format!("### {chunk}").chars().count(),
                    });
                    any = true;
                }
                if !any {
                    ledger.push(InjectionEntry {
                        channel: label.to_string(),
                        hit_key: "entity".into(),
                        title: "实体档案".into(),
                        chars: segment.chars().count(),
                    });
                }
            }
            // B3 线索：每条 `- [承诺] …` 是一个条目
            "未完的事" => {
                let mut any = false;
                for line in segment.lines().skip(1) {
                    let line = line.trim();
                    let Some(rest) = line.strip_prefix("- ") else {
                        continue;
                    };
                    let rest = rest.trim();
                    if rest.is_empty() {
                        continue;
                    }
                    ledger.push(InjectionEntry {
                        channel: label.to_string(),
                        hit_key: format!("thread:{}", zhuo_memory::normalized_key(rest)),
                        title: rest.to_string(),
                        chars: line.chars().count(),
                    });
                    any = true;
                }
                if !any {
                    ledger.push(InjectionEntry {
                        channel: label.to_string(),
                        hit_key: "threads".into(),
                        title: "未完的事".into(),
                        chars: segment.chars().count(),
                    });
                }
            }
            // B4 关系：每条 `- a ↔ b：…` 是一对
            "关系" => {
                let mut any = false;
                for line in segment.lines().skip(1) {
                    let line = line.trim();
                    let Some(rest) = line.strip_prefix("- ") else {
                        continue;
                    };
                    let rest = rest.trim();
                    if rest.is_empty() {
                        continue;
                    }
                    ledger.push(InjectionEntry {
                        channel: label.to_string(),
                        hit_key: format!("relation:{}", zhuo_memory::normalized_key(rest)),
                        title: rest.to_string(),
                        chars: line.chars().count(),
                    });
                    any = true;
                }
                if !any {
                    ledger.push(InjectionEntry {
                        channel: label.to_string(),
                        hit_key: "relations".into(),
                        title: "关系".into(),
                        chars: segment.chars().count(),
                    });
                }
            }
            "检索命中" => {
                let mut ordered: Vec<&zhuo_memory::PromptHit> = hits.iter().collect();
                ordered.sort_by(|a, b| b.score.total_cmp(&a.score));
                let mut consumed = vec![false; ordered.len()];
                for line in segment.lines().skip(1) {
                    let line = line.trim();
                    if !line.starts_with("- ") {
                        continue;
                    }
                    let matched = ordered.iter().enumerate().position(|(idx, h)| {
                        !consumed[idx] && line.starts_with(entry_prefix(h).as_str())
                    });
                    match matched {
                        Some(idx) => {
                            consumed[idx] = true;
                            let h = ordered[idx];
                            let title = entry_prefix(h)
                                .trim_start_matches("- ")
                                .trim_end_matches('：')
                                .to_string();
                            ledger.push(InjectionEntry {
                                channel: label.to_string(),
                                hit_key: h.key.clone().unwrap_or_default(),
                                title,
                                chars: line.chars().count(),
                            });
                        }
                        None => {
                            // 对不上命中列表（极端截断/手工背景块）也照样留痕
                            let title = line
                                .split('：')
                                .next()
                                .unwrap_or(line)
                                .trim_start_matches("- ")
                                .trim()
                                .to_string();
                            ledger.push(InjectionEntry {
                                channel: label.to_string(),
                                hit_key: String::new(),
                                title,
                                chars: line.chars().count(),
                            });
                        }
                    }
                }
            }
            _ => ledger.push(InjectionEntry {
                channel: label.to_string(),
                hit_key: if *label == "久远旧事" {
                    "everos"
                } else {
                    "state"
                }
                .into(),
                title: label.to_string(),
                chars: segment.chars().count(),
            }),
        }
    }
    ledger
}

/// 从最终发出去的 `messages` 里量出每一块占了多少。
///
/// 不按拼装前的源文本量：`assemble_rag_messages_with_budget` 会把 system 截短、
/// 把背景块按份额封顶、把早期历史裁短；按源文本量会和真正发出去的提示词对不上。
/// 这里只读 `messages`、不改它，所以各块字数相加恰好等于 [`prompt_chars`]。
fn measure_blocks(messages: &[Msg], input: &str) -> Vec<BlockUsage> {
    let Some(last) = messages.last() else {
        return Vec::new();
    };
    let mut found: Vec<(&'static str, usize, usize)> = Vec::new();
    let push = |found: &mut Vec<(&'static str, usize, usize)>, label: &'static str, text: &str| {
        let chars = text.chars().count();
        if chars > 0 {
            found.push((label, chars, estimate_tokens(text)));
        }
    };

    if let Some(system) = messages.first().filter(|m| m.role == "system") {
        push(&mut found, "系统提示", system.content.as_str());
    }
    if messages.len() >= 2 {
        let middle = &messages[1..messages.len() - 1];
        if !middle.is_empty() {
            let joined = middle
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let chars = middle
                .iter()
                .map(|m| m.content.chars().count())
                .sum::<usize>();
            found.push(("历史对话", chars, estimate_tokens(&joined)));
        }
    }

    // 最后一条 user 消息 = 背景资料（可选） + "\n\n" + 本轮输入
    let tail = format!("\n\n{input}");
    if last.content.as_str() == input {
        push(&mut found, "本轮输入", input);
    } else if last.content.ends_with(tail.as_str()) {
        let ctx = &last.content[..last.content.len() - tail.len()];
        push(&mut found, "本轮输入", input);
        if !ctx.is_empty() {
            const MARKERS: [(&str, &str); 10] = [
                ("【偏好】", "偏好"),
                ("【图谱】", "图谱"),
                ("【规则】", "规则"),
                ("【前情提要】", "前情提要"),
                ("【实体档案】", "实体档案"),
                ("【未完的事】", "未完的事"),
                ("【关系】", "关系"),
                ("【久远旧事】", "久远旧事"),
                ("[检索到的设定与记忆]", "检索命中"),
                ("[当前状态]", "角色状态"),
            ];
            let mut positions: Vec<(usize, &'static str)> = MARKERS
                .iter()
                .filter_map(|(marker, label)| ctx.find(*marker).map(|pos| (pos, *label)))
                .collect();
            positions.sort_by_key(|(pos, _)| *pos);
            let mut accounted_chars = 0usize;
            let mut accounted_tokens = 0usize;
            for (i, (pos, label)) in positions.iter().enumerate() {
                let end = positions.get(i + 1).map_or(ctx.len(), |(p, _)| *p);
                let segment = &ctx[*pos..end];
                let chars = segment.chars().count();
                if chars > 0 {
                    accounted_chars += chars;
                    let tokens = estimate_tokens(segment);
                    accounted_tokens += tokens;
                    found.push((*label, chars, tokens));
                }
            }
            // 背景抬头、块间空行等零碎单独记一笔，保证总字数对得上
            let overhead_chars = ctx.chars().count().saturating_sub(accounted_chars);
            if overhead_chars > 0 {
                let overhead_tokens = estimate_tokens(ctx).saturating_sub(accounted_tokens);
                found.push(("格式与分隔", overhead_chars, overhead_tokens));
            }
        }
    } else {
        // 输入被预算截短过（少见）：不硬拆，整条都算本轮输入
        push(&mut found, "本轮输入（含背景）", last.content.as_str());
    }

    const ORDER: [&str; 15] = [
        "系统提示",
        "角色状态",
        "偏好",
        "图谱",
        "规则",
        "前情提要",
        "实体档案",
        "未完的事",
        "关系",
        "久远旧事",
        "检索命中",
        "历史对话",
        "本轮输入",
        "本轮输入（含背景）",
        "格式与分隔",
    ];
    ORDER
        .iter()
        .filter_map(|label| {
            found
                .iter()
                .copied()
                .find(|entry| entry.0 == *label)
                .map(|entry| BlockUsage {
                    label: entry.0,
                    chars: entry.1,
                    tokens: entry.2,
                })
        })
        .collect()
}

/// 一条消息的指纹：前 48 字 + 总字数。够区分不同的历史条目，又不占内存。
pub fn history_fingerprint(message: &Msg) -> (String, usize) {
    (
        message.content.chars().take(48).collect(),
        message.content.chars().count(),
    )
}

/// 按锚点取历史窗口。
///
/// 关键是「起点固定」：上一轮窗口是从哪条开始的，这一轮就从同一条接着往后再取一条，
/// 这样 prompt 只是一次追加，llama-server 的前缀缓存能整段复用（实测首字 6-7 秒 →
/// 两三百毫秒）。只有累计长度超过高水位才把起点整段前移，一次退到低水位，
/// 之后又能连着好几轮纯追加。
pub fn anchor_history(
    history: Vec<Msg>,
    anchor: Option<&(String, usize)>,
    budget: usize,
    fixed_chars: usize,
) -> (Vec<Msg>, Option<(String, usize)>) {
    let room = budget.saturating_sub(fixed_chars).max(1);
    let hi = room * 75 / 100;
    let lo = room * 40 / 100;
    let len_of = |m: &Msg| m.content.chars().count();
    let mut start = match anchor.and_then(|want| {
        // 取最后一次出现：同一句话在长会话里可能重复出现，取最早那次会把窗口
        // 一下子拉到很久以前，随后又被预算裁回尾部——等于每轮都在滑动。
        history
            .iter()
            .rposition(|m| &history_fingerprint(m) == want)
    }) {
        Some(found) => found,
        None => {
            // 没有锚点（首次、重启、切换会话）：从最新往回装到高水位，起点定在这里
            let mut used = 0usize;
            let mut s = history.len();
            while s > 0 && used + len_of(&history[s - 1]) <= hi {
                used += len_of(&history[s - 1]);
                s -= 1;
            }
            s
        }
    };
    let mut total: usize = history[start..].iter().map(len_of).sum();
    if total > hi {
        // 有锚点但后面又长胖了：一次退到低水位，之后几轮继续纯追加
        while start < history.len() && total > lo {
            total -= len_of(&history[start]);
            start += 1;
        }
    }
    let window = history[start..].to_vec();
    let next = window.first().map(history_fingerprint);
    (window, next)
}

/// 背景块注入节奏：多少条历史注入一次。
///
/// 一台 6G 显存的机器上，prompt 每多几百字，首字就多一两秒。背景块（提要 +
/// 实体档案 + 检索命中）恰好是每轮都在变的那一段，每轮都带等于每轮都慢。
/// 隔几轮注入一次，中间那些轮次就是纯追加，模型靠已缓存的前文照样接得上。
const CONTEXT_EVERY_MESSAGES: usize = 6;

/// 指代句、极短句离不开背景，命中这些线索就提前注入。
const CONTEXT_CUES: [&str; 10] = [
    "她", "他", "它", "这个", "那个", "刚才", "上次", "然后", "接着", "呢",
];

/// 这一轮要不要带背景块。对外可见是为了让 `routes::chat` 用同一把尺子
/// 判断「值不值得为 EverOS 的一次远程检索多等一次往返」。
pub fn needs_context(history_len: usize, message: &str) -> bool {
    // 开场前两轮必须带：模型还不知道这是谁、在哪
    if history_len < 4 {
        return true;
    }
    if history_len.is_multiple_of(CONTEXT_EVERY_MESSAGES) {
        return true;
    }
    let chars = message.chars().count();
    chars <= 12 || CONTEXT_CUES.iter().any(|cue| message.contains(cue))
}

/// 【未完的事】占本轮字数预算的百分比（B3，契约 R10 / V2 §6 份额表）。
pub const THREADS_SHARE_PCT: usize = 5;

/// 【关系】占本轮字数预算的百分比（B4，契约 R11 / V2 §6 份额表）。
pub const RELATIONS_SHARE_PCT: usize = 3;

/// 把一块额外背景裁到本轮预算的 `pct`% 以内：只按整行切；连一个条目都放不下就整块不注入。
fn cap_block_share(text: &str, budget: usize, pct: usize) -> Option<String> {
    let cap = budget * pct / 100;
    if text.chars().count() <= cap {
        return Some(text.to_string());
    }
    let mut out = String::new();
    for line in text.lines() {
        let extra = if out.is_empty() { 0 } else { 1 };
        if out.chars().count() + extra + line.chars().count() > cap {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
    }
    // 只有标题、一条都没装下：不算注入
    if out.lines().count() >= 2 {
        Some(out)
    } else {
        None
    }
}

fn cap_threads_share(text: &str, budget: usize) -> Option<String> {
    cap_block_share(text, budget, THREADS_SHARE_PCT)
}

fn cap_relations_share(text: &str, budget: usize) -> Option<String> {
    cap_block_share(text, budget, RELATIONS_SHARE_PCT)
}

/// 【图谱】的份额（契约 R11 同档：3%）。
const GRAPH_SHARE_PCT: usize = 3;

fn cap_graph_share(text: &str, budget: usize) -> Option<String> {
    cap_block_share(text, budget, GRAPH_SHARE_PCT)
}

/// 【规则】的份额（触发器块，2% 足够 2 条规则）。
const RULES_SHARE_PCT: usize = 2;

fn cap_rules_share(text: &str, budget: usize) -> Option<String> {
    cap_block_share(text, budget, RULES_SHARE_PCT)
}

/// 前情提要 / 实体档案 /【未完的事】/【关系】/ EverOS 旧事 / 检索块合成一段背景文本。
/// 分隔符沿用拆分前的规则：提要块与后面用空行隔开，其余相邻块只换一行。
fn merge_context(
    recap: Option<&str>,
    entity: Option<&str>,
    threads: Option<&str>,
    relations: Option<&str>,
    everos: Option<&str>,
    retrieval: Option<String>,
) -> Option<String> {
    // 预估容量：recap + entity + threads + relations + everos + retrieval + 分隔符
    let mut out = String::with_capacity(
        recap.map_or(0, |s| s.len())
            + entity.map_or(0, |s| s.len())
            + threads.map_or(0, |s| s.len())
            + relations.map_or(0, |s| s.len())
            + everos.map_or(0, |s| s.len())
            + retrieval.as_deref().map_or(0, |s| s.len())
            + 10, // 分隔符预留
    );
    if let Some(recap) = recap {
        out.push_str(&format!("【前情提要】\n{recap}"));
    }
    if let Some(entity) = entity {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(entity);
    }
    // B3【未完的事】自带抬头，直接换行接在实体档案后面
    if let Some(threads) = threads {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(threads);
    }
    // B4【关系】自带抬头，换行接在【未完的事】后面
    if let Some(relations) = relations {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(relations);
    }
    // EverOS 的块自带抬头，直接换行接在实体档案后面
    if let Some(everos) = everos {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(everos);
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

/// 剥掉行首的说话人，返回剩下的部分（冒号留在里面）。
///
/// 小写化会改变字节长度：`İ`（U+0130，2 字节）小写化成 `i` + 组合附加号（3 字节）。
/// 原实现先小写化、再用 `speaker.len()` 去切**原串**，切点落在多字节字符中间
/// 就直接 panic（`&line[speaker.len()..]` 越界或不是字符边界）。
///
/// 这里改成先整行小写化比对（和原实现语义一致），再逐个字符边界试切：
/// 只有「切点之前那段的小写化结果」正好等于说话人，才算命中。
/// 长度对不上（说话人比原串某个前缀长/短）就返回 None，不猜。
fn strip_speaker<'a>(line: &'a str, speaker: &str) -> Option<&'a str> {
    if speaker.is_empty() {
        return None;
    }
    let speaker_lower = speaker.to_lowercase();
    if !line.to_lowercase().starts_with(&speaker_lower) {
        return None;
    }
    // 找原串里对应的字符边界：逐个字符边界试，切点必须让切点之前的小写化结果正好等于说话人
    for (idx, ch) in line.char_indices() {
        let cut = idx + ch.len_utf8();
        if line[..cut].to_lowercase() == speaker_lower {
            let rest = line[cut..].trim_start();
            if rest.starts_with(':') || rest.starts_with('：') {
                return Some(rest);
            }
            return None;
        }
    }
    None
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
            threads: None,
            relations: None,
            preferences: None,
            graph: None,
            rules: None,
            everos: None,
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
    fn context_is_injected_only_on_its_turn() {
        // 开场必带
        assert!(needs_context(0, "外面下雨了吗，今天还要不要出门去钟表店"));
        // 轮到了就带
        assert!(needs_context(6, "外面下雨了吗，今天还要不要出门去钟表店"));
        // 中间的长句不带：这一轮只追加一句话，首字最快
        assert!(!needs_context(
            7,
            "外面下雨了吗，今天还要不要出门去钟表店看看"
        ));
        // 指代句破例
        assert!(needs_context(7, "她刚才说什么来着"));
        // 极短句也破例，否则模型接不住
        assert!(needs_context(7, "嗯？"));
    }

    #[test]
    fn context_off_turns_carry_no_background_block() {
        let mut view = view_with(Some("她刚修好一只怀表。"), None, Vec::new());
        view.history = (0..7)
            .map(|_| Msg::user("一句正常长度的话，不短也不长"))
            .collect();
        let built =
            build(&view, "外面下雨了吗，今天还要不要出门去钟表店", Some(8192)).expect("组装应成功");
        assert!(
            !tail_user(&built.messages).contains("【前情提要】"),
            "非注入轮不该带背景块"
        );
    }

    #[test]
    fn preferences_are_resident_every_round() {
        // 非注入轮（历史 7 条 + 长句）也照样带【偏好】——它是常驻块，不跟背景节奏走
        let mut view = view_with(Some("她刚修好一只怀表。"), None, Vec::new());
        view.history = (0..7)
            .map(|_| Msg::user("一句正常长度的话，不短也不长"))
            .collect();
        view.preferences = Some("【偏好】\n- 回答要短\n- 用白话解释".into());
        let built = build(
            &view,
            "外面下雨了吗，今天还要不要出门去钟表店看看",
            Some(8192),
        )
        .expect("组装应成功");
        let context = tail_user(&built.messages);
        assert!(
            context.contains("【偏好】\n- 回答要短\n- 用白话解释"),
            "常驻偏好必须在背景段最前，实际：{context}"
        );
        assert!(
            !context.contains("【前情提要】"),
            "这一轮不该带背景块，但偏好必须在"
        );

        // 没写偏好时，提示词与引入前逐字节一致：任何位置都不出现【偏好】
        let plain = view_with(None, None, Vec::new());
        let built = build(&plain, "在吗", Some(8192)).expect("组装应成功");
        assert!(
            built
                .messages
                .iter()
                .all(|m| !m.content.contains("【偏好】")),
            "偏好关着时不能留下任何痕迹"
        );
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
    fn prompt_budget_stays_inside_the_server_window() {
        // 这条钉住的是一个曾经真实存在的越界：硬顶 3400 > `-c 3072` 的池子，
        // 靠字符→token 的保守折算才没撞上。以后调常数必须三边一起动。
        let cap = crate::prompt::MAX_PROMPT_TOKENS;
        let reserve = crate::prompt::GENERATION_RESERVE_TOKENS;
        let window = crate::prompt::SERVER_CONTEXT_TOKENS;
        assert!(
            cap + reserve <= window,
            "输入硬顶 {cap} + 生成预留 {reserve} 超过了推理窗口 {window}"
        );
        for ctx in [
            None,
            Some(2048u32),
            Some(3072),
            Some(4096),
            Some(8192),
            Some(16384),
        ] {
            let chars = budget_chars(ctx);
            let tokens = chars * 145 / 100;
            assert!(
                tokens <= cap,
                "上下文 {ctx:?} 的预算 {chars} 字 ≈ {tokens} token，超过硬顶 {cap}"
            );
        }
    }

    #[test]
    fn budget_never_exceeds_hard_token_cap() {
        // 上下文调多大都不许超过 3400 token：8192/16384 曾经能放到 4500/9000 字，
        // 中文按 1.45 token/字折算就是 6500/13000 token，llama-server 直接拒。
        for ctx in [None, Some(2048u32), Some(4096), Some(8192), Some(16384)] {
            let chars = budget_chars(ctx);
            let tokens = chars * 145 / 100;
            let cap = crate::prompt::MAX_PROMPT_TOKENS;
            assert!(
                tokens <= cap,
                "上下文 {ctx:?} 的预算 {chars} 字 ≈ {tokens} token，超过硬顶 {cap}"
            );
        }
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
            key: None,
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

    #[test]
    fn strip_speaker_handles_case_folding_characters() {
        // `İ` 小写化成 `i` + 组合附加号，字节数从 2 变 3：
        // 说话人本身就是 `İ` 时仍然要能剥掉（切点落在字符边界上）
        assert_eq!(strip_speaker("İ: 你好", "İ"), Some(": 你好"));
        assert_eq!(strip_speaker("İ：你好", "İ"), Some("：你好"));
        // 说话人是单字节的 `i`，行首却是多字节的 `İ`：切点会落在字符中间，
        // 旧实现在这里直接 panic。现在认不出来就返回 None，不猜。
        assert_eq!(strip_speaker("İ: 你好", "i"), None);
        // 反过来：说话人更长时也不能越界
        assert_eq!(strip_speaker("İ: 你好", "İİ"), None);
    }

    #[test]
    fn strip_speaker_accepts_full_width_colon_and_rejects_empty_speaker() {
        // 全角冒号照常剥
        assert_eq!(
            strip_speaker("苏菲：今天冷吗？", "苏菲"),
            Some("：今天冷吗？")
        );
        assert_eq!(
            strip_speaker("苏菲: 今天冷吗？", "苏菲"),
            Some(": 今天冷吗？")
        );
        // 冒号之前有空格也行
        assert_eq!(
            strip_speaker("苏菲 ：今天冷吗？", "苏菲"),
            Some("：今天冷吗？")
        );
        // 空说话人永远不匹配
        assert_eq!(strip_speaker("苏菲: 今天冷吗？", ""), None);
        // 没有冒号不算说话人行
        assert_eq!(strip_speaker("苏菲今天冷吗？", "苏菲"), None);
        // 大小写不敏感
        assert_eq!(strip_speaker("SOPHIE: hi", "sophie"), Some(": hi"));
    }

    #[test]
    fn threads_share_never_exceeds_five_percent_and_is_in_ledger() {
        // 超过 5% 的线索块：整行切到预算 5% 以内，且块计量 / 台账都认【未完的事】
        let mut raw = String::from("【未完的事】");
        for i in 1..=10 {
            raw.push_str(&format!("\n- [承诺] 苏菲 答应 会回来第{i}次（第{i}轮起）"));
        }
        let mut view = view_with(None, None, vec![]);
        view.threads = Some(raw);
        let out = build_with(&view, "苏菲呢", None, RetrievalInjection::Cadence).unwrap();
        let prompt = out.messages.last().unwrap().content.clone();
        assert!(prompt.contains("【未完的事】"), "{prompt}");
        let start = prompt.find("【未完的事】").unwrap();
        let tail = &prompt[start..];
        let end = tail.find("\n\n苏菲呢").unwrap_or(tail.len());
        let block = &tail[..end];
        let budget = budget_chars(None);
        let cap = budget * THREADS_SHARE_PCT / 100;
        assert_eq!(THREADS_SHARE_PCT, 5);
        assert!(
            block.chars().count() <= cap,
            "【未完的事】{} 字 > 5% 上限 {cap} 字：{block}",
            block.chars().count()
        );
        assert!(block.lines().count() >= 2, "至少应装下标题 + 一条：{block}");
        assert!(block.contains("会回来第1次"));
        for line in block.lines().skip(1) {
            assert!(
                line.starts_with("- [承诺] 苏菲"),
                "只按整行切，不留半行：{line}"
            );
        }

        let usage = out
            .blocks
            .iter()
            .find(|b| b.label == "未完的事")
            .expect("块计量应有未完的事");
        assert_eq!(usage.chars, block.chars().count());
        let led: Vec<_> = out
            .ledger
            .iter()
            .filter(|e| e.channel == "未完的事")
            .collect();
        assert!(!led.is_empty(), "台账应记下线索条目：{:?}", out.ledger);
        assert!(led[0].title.starts_with("[承诺] 苏菲"), "{:?}", led[0]);
    }

    #[test]
    fn twenty_round_promise_is_injected_then_gone_after_kept() {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_b3_accept_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        let vault = zhuo_memory::Vault::new(&p);
        vault.ensure().unwrap();
        let book = "钟表店";

        // 第 2 轮许下承诺
        vault
            .append_thread(book, "承诺", "苏菲", "答应", "会回来", "open", 2)
            .unwrap();
        // 20 条历史（第 10 轮对话之后）——历史 20 条不是 6 的倍数，靠句中出现当事人名字/指代词触发背景
        let history: Vec<Msg> = (0..20)
            .map(|i| {
                if i % 2 == 0 {
                    Msg::user("今天钟表店开门吗，外面风好大")
                } else {
                    Msg::assistant("开着呢，进来坐一会儿吧。")
                }
            })
            .collect();
        let ask = "苏菲，上次你答应我的事呢？";
        let mut view = view_with(None, None, history);
        view.threads = crate::services::lore::threads_block_with(&vault, book, ask, 800, true);
        assert!(view.threads.is_some(), "许下后问得到");
        let out = build_with(&view, ask, None, RetrievalInjection::Cadence).unwrap();
        let prompt = out.messages.last().unwrap().content.clone();
        assert!(
            prompt.contains("【未完的事】") && prompt.contains("苏菲 答应 会回来"),
            "{prompt}"
        );

        // 默认关（enabled=false）不注入
        assert!(crate::services::lore::threads_block_with(&vault, book, ask, 800, false).is_none());

        // 第 16 轮兑现：只在 ## 已了 追加 @结:
        assert_eq!(
            vault
                .append_thread(book, "承诺", "苏菲", "答应", "会回来", "close", 16)
                .unwrap(),
            zhuo_memory::ThreadWrite::Closed
        );
        view.threads = crate::services::lore::threads_block_with(&vault, book, ask, 800, true);
        assert!(view.threads.is_none(), "兑现后不再注入");
        let out2 = build_with(&view, ask, None, RetrievalInjection::Cadence).unwrap();
        let prompt2 = out2.messages.last().unwrap().content.clone();
        assert!(
            !prompt2.contains("【未完的事】"),
            "兑现后提示词里不该再有【未完的事】：{prompt2}"
        );
        assert!(!prompt2.contains("答应 会回来"));
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn relations_share_never_exceeds_three_percent_and_only_injects_pair_in_sentence() {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_b4_accept_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        let vault = zhuo_memory::Vault::new(&p);
        vault.ensure().unwrap();
        let book = "钟表店";
        let words: Vec<(String, String)> = vec![
            ("信任".into(), "高".into()),
            ("依赖".into(), "中".into()),
            ("愧疚".into(), "低".into()),
            ("亲近".into(), "高".into()),
            ("敬畏".into(), "中".into()),
            ("戒备".into(), "中".into()),
            ("怜悯".into(), "低".into()),
            ("恐惧".into(), "低".into()),
        ];
        vault
            .append_relation(book, "苏菲", "陆山君", &words, "2026-12-17")
            .unwrap();
        vault
            .append_relation(
                book,
                "苏菲",
                "林夏",
                &[("敌意".into(), "高".into())],
                "2026-12-10",
            )
            .unwrap();

        // 只提苏菲：不触发
        let mut view = view_with(None, None, vec![]);
        view.relations =
            crate::services::lore::relations_block_with(&vault, book, "苏菲在干嘛", 800, true);
        assert!(view.relations.is_none(), "只出现一人不注入关系");

        // 提到这一对：注入；一对最多 6 个词；另一对不出现
        let ask = "苏菲，陆山君问你呢";
        view.relations = crate::services::lore::relations_block_with(&vault, book, ask, 800, true);
        assert!(view.relations.is_some(), "一对当事人出现后应注入");
        let out = build_with(&view, ask, None, RetrievalInjection::Cadence).unwrap();
        let prompt = out.messages.last().unwrap().content.clone();
        assert!(prompt.contains("【关系】"), "{prompt}");
        let start = prompt.find("【关系】").unwrap();
        let tail = &prompt[start..];
        let end = tail.find("\n\n").unwrap_or(tail.len());
        let block = &tail[..end];
        let budget = budget_chars(None);
        let cap = budget * RELATIONS_SHARE_PCT / 100;
        assert_eq!(RELATIONS_SHARE_PCT, 3);
        assert!(
            block.chars().count() <= cap,
            "【关系】{} 字 > 3% 上限 {cap} 字：{block}",
            block.chars().count()
        );
        assert!(block.contains("信任(高)"), "{block}");
        assert_eq!(block.matches('(').count(), 6, "一对最多 6 个词：{block}");
        assert!(!block.contains("林夏"), "没出现的另一对不注入：{block}");
        for line in block.lines().skip(1) {
            assert!(line.starts_with("- 苏菲 ↔ 陆山君："), "只按整行切：{line}");
        }

        // 台账与块计量都认【关系】
        let led: Vec<_> = out.ledger.iter().filter(|e| e.channel == "关系").collect();
        assert!(!led.is_empty(), "台账应记下关系条目：{:?}", out.ledger);
        assert!(led[0].title.starts_with("苏菲 ↔ 陆山君："), "{:?}", led[0]);
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn secret_never_reaches_prompt_but_knowledge_and_rumor_do() {
        // B5 验收：`[瞒]` 行永不进提示词；`[知]`/`[信]` 正常注入。
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_b5_secret_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        let vault = zhuo_memory::Vault::new(&p);
        vault.ensure().unwrap();
        let book = "钟表店";
        let dir = vault.book_dir(book).join("角色");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("苏菲.md"),
            "---\ntype: entity\nbook: \"钟表店\"\ncategory: \"角色\"\nname: \"苏菲\"\n---\n\n# 苏菲\n\n## 记忆\n\n- [知] [身份] 苏菲 是 学徒 #角色\n- [信] [传闻] 苏菲 听说 国王病了 #角色\n- [瞒] [秘密] 苏菲 是 王国间谍 #角色\n",
        )
        .unwrap();

        let ask = "苏菲，你到底是谁？";
        let block =
            crate::services::lore::entity_block_with(&vault, book, ask, 2, 800, false, false)
                .expect("实体档案应命中");
        assert!(
            !block.contains("王国间谍"),
            "档案块里不能出现瞒着的事：{block}"
        );
        assert!(block.contains("学徒"));

        let mut view = view_with(None, Some(&block), vec![]);
        view.entity = Some(block.clone());
        let out = build_with(&view, ask, None, RetrievalInjection::Cadence).unwrap();
        let prompt = out.messages.last().unwrap().content.clone();
        assert!(prompt.contains("学徒"), "{prompt}");
        assert!(prompt.contains("国王病了"), "听说/相信的事可注入：{prompt}");
        assert!(
            !prompt.contains("王国间谍"),
            "秘密绝不能出现在提示词里：{prompt}"
        );
        assert!(!prompt.contains("[瞒]"), "连标签都不该出现：{prompt}");
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn voided_fact_never_reaches_prompt() {
        // B6 验收：带 `@废` 的行不注入提示词
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_b6_void_prompt_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        let vault = zhuo_memory::Vault::new(&p);
        vault.ensure().unwrap();
        let book = "钟表店";
        let dir = vault.book_dir(book).join("角色");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("苏菲.md"),
            "---\ntype: entity\nbook: \"钟表店\"\ncategory: \"角色\"\nname: \"苏菲\"\n---\n\n# 苏菲\n\n## 记忆\n\n- [身份] 苏菲 是 学徒 #角色 @证:卷1#7「我是学徒」\n- [身份] 苏菲 是 叛徒 #角色 @废:第7轮重写\n",
        )
        .unwrap();
        let ask = "苏菲是谁？";
        let block =
            crate::services::lore::entity_block_with(&vault, book, ask, 2, 800, false, false)
                .expect("正常行应命中");
        assert!(block.contains("学徒"), "{block}");
        assert!(!block.contains("叛徒"), "作废行不能进档案：{block}");
        assert!(!block.contains("@废"), "{block}");
        let mut view = view_with(None, Some(&block), vec![]);
        view.entity = Some(block);
        let out = build_with(&view, ask, None, RetrievalInjection::Cadence).unwrap();
        let prompt = out.messages.last().unwrap().content.clone();
        assert!(prompt.contains("学徒"));
        assert!(!prompt.contains("叛徒"), "{prompt}");
        let _ = std::fs::remove_dir_all(&p);
    }
}
