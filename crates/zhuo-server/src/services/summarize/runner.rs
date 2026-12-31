//! 提取与提要的业务编排：快照对话、调模型、解析写回、实体落盘。

use anyhow::Result;
use zhuo_llm::Msg;
use zhuo_memory::{MemoryRow, UNCERTAIN_TAG};

use crate::state::ServerState;

use super::card::{
    parse_card_with_everything, render_card, Card, Claim, Fact, RelationDraft, RuleDraft,
    ThreadDraft, WorldDraft,
};
use super::model::{call_recap_model, call_summary_model};
use super::prompts::{
    claim_split_enabled, extract_prompt_with_all_features, perspective_enabled, quote_lines,
    recap_prompt, relations_enabled, rules_enabled, style_enabled, threads_enabled,
    world_delta_enabled, EXTRACT_SYSTEM_LEGACY,
};
use super::recap::{clean_recap, looks_like_transcript};
use super::summary::extract_summary;

/// 一键重建前情提要：把会话里最近 40 条消息（含已处理过的）压缩成一段。
/// 老会话没有前情提要时用它补一次。
pub async fn rebuild_recap(st: &ServerState, _card: &str, chat_id: &str) -> Result<String> {
    let rows = st.hub.with_chat(chat_id, |c| c.history(40))?;
    anyhow::ensure!(!rows.is_empty(), "这段对话还没有消息");
    let transcript = rows
        .iter()
        .map(|m| format!("[{}] {}", m.role, m.content))
        .collect::<Vec<_>>()
        .join("\n");
    let prior = st
        .hub
        .with_chat(chat_id, |c| c.meta())
        .ok()
        .flatten()
        .map(|m| m.summary)
        .unwrap_or_default();
    let msgs = recap_prompt(&transcript, &prior);
    let raw = call_recap_model(st, &msgs, 400).await?;
    let recap = clean_recap(&raw).unwrap_or_default();
    anyhow::ensure!(!recap.is_empty(), "模型没给出可用的前情提要，稍后再试");
    anyhow::ensure!(
        !looks_like_transcript(&recap),
        "模型在复述原文而不是写提要，稍后再试"
    );
    st.hub.with_chat(chat_id, |c| c.set_summary(&recap))?;
    // 重建出来的这段也留一章：注入侧优先读章，不落章的话这次重建等于没生效
    let last_id = st.hub.with_chat(chat_id, |c| c.last_message_id())?;
    if let Err(e) = st.hub.with_chat(chat_id, |c| {
        let start = c
            .recent_chapters(1)?
            .last()
            .map(|(_, end, _)| *end + 1)
            .unwrap_or(1);
        c.append_chapter(start, last_id, &recap).map(|_| ())
    }) {
        tracing::warn!("[recap] 分章提要落库失败(已跳过): {e:#}");
    }
    // 提要同时写进 Markdown 的 摘要/，Obsidian 里也能直接看到「前面发生了什么」
    if let Err(e) = st.hub.sync_vault_recap(chat_id) {
        tracing::warn!("[vault] 提要落盘失败(已跳过): {e:#}");
    }
    // 记下这次压缩到第几条，自动刷新时据此判断要不要再跑
    let last_id = st.hub.with_chat(chat_id, |c| c.last_message_id())?;
    {
        let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
        // 记不下这次压到第几条，下次自动刷新会把同一段再压一遍（多花一次模型调用）
        if let Err(e) = mem.set_setting(&format!("recap_upto:{chat_id}"), &last_id.to_string()) {
            tracing::warn!("[recap] 游标写入失败，下次可能重复压缩: {e:#}");
        }
    }
    Ok(recap)
}

/// 执行一次提取。返回 Ok(Some(summary)) 表示成功写入；
/// Ok(None) 表示本轮跳过（消息不足 / 模型输出不可解析）；Err 只在最底层 IO 故障时出现。
pub async fn run_extraction(
    st: &ServerState,
    card: &str,
    chat_id: &str,
    force: bool,
) -> Result<Option<String>> {
    let connection = crate::config::connection_settings(st);
    // 留空即跟随主模型；只有连主模型都没配才真的没法提取
    if connection.extraction_model().is_empty() {
        return Ok(None);
    }

    // 1) 快照未处理对话（只读本条会话的 chat.db，短临界区，不跨 await 持锁）
    let (transcript, upto_id, snapshot, book) = {
        let hub = &st.hub;
        let count = hub.with_chat(chat_id, |c| c.count_unprocessed())?;
        // 自动触发时攒够一轮才动；手动「立即整理」有几条搬几条
        if !force && count < st.summary_rounds {
            return Ok(None); // 还不够一轮批量，等下次触发
        }
        if count == 0 {
            return Ok(None);
        }
        // 40 条：30B-A3B 的 context 只有 4096，实测 60 条长对话会到 4405 token
        // 直接被 Ollama 400 打回，整轮白跑。提示词瘦身后（省了约 240 token）
        // 40 条是新的上限，下面还有字符数兜底。
        let rows = hub.with_chat(chat_id, |c| c.unprocessed(40))?;
        let upto_id = rows.last().map(|(id, _)| *id).unwrap_or(0);
        let mut transcript = rows
            .iter()
            .map(|(_, m)| format!("[{}] {}", m.role, m.content))
            .collect::<Vec<_>>()
            .join("\n");
        // 兜底：条数放宽后，长段对话更容易顶到 context。按字符数硬截，
        // 宁可从尾部丢几条，也比整轮 400 白跑强（SOP 1.4）。
        // 中文在 GLM 分词里约 1.4 token/字：4600 字 ≈ 6400 token，直接顶爆 4096 的
        // 上下文（llama-server 会 400，甚至把整个进程带走）。2000 字留着给指令和输出。
        const MAX_TRANSCRIPT_CHARS: usize = 2000;
        if transcript.chars().count() > MAX_TRANSCRIPT_CHARS {
            transcript = transcript.chars().take(MAX_TRANSCRIPT_CHARS).collect();
            tracing::warn!("[summarize] {card}: 单轮对话超过 {MAX_TRANSCRIPT_CHARS} 字，已截尾");
        }
        // 书键就是 vault 里的目录名，用来读这本书已有的实体清单
        let book = hub
            .with_chat(chat_id, |c| c.meta())
            .ok()
            .flatten()
            .map(|m| zhuo_memory::vault::Vault::book_key(&m.chat_title, chat_id))
            .unwrap_or_default();
        (transcript, upto_id, rows, book)
    };
    if transcript.trim().is_empty() {
        return Ok(None);
    }

    // 2) 喂上这本书已有的实体名（SOP 1.3）：模型不必自己起名字，
    //    就不会被 name_seen 判成编造而白降一档置信。
    //    名单必须定序——同一本书每次喂进去的顺序不一致，temperature=0 也复现不出同样的卡片。
    //    只取角色/地点/道具/事件四个类目，不含「设定」：见 `Vault::entity_names` 的说明。
    // 归档判定用的表要含「设定」桶（`note_categories`）：新实体第一次出现时若被判成设定，
    // 之后就永远困在设定里、进不了实体清单。带上它，下一轮就能判回实体类目并搬出来。
    // 喂模型的名单还是 `entity_index`（不含设定），两件事分开。
    let known_cats: Vec<(String, String)> = if book.trim().is_empty() {
        Vec::new()
    } else {
        st.hub.vault().note_categories(&book)
    };
    let entity_index: Vec<(String, String)> = if book.trim().is_empty() {
        Vec::new()
    } else {
        st.hub.vault().entity_index(&book)
    };
    // 只会喂「这段对话里真的出现过」的实体名。
    //
    // 以前是把整本书的实体名一股脑塞进去（最多 60 个），但其中绝大多数在这段
    // 对话里根本没露面 —— 白占 context，还分散注意力。4096 的窗口里，
    // 省下的几百 token 就是能多塞几条对话。
    // 全被筛掉时退回前 20 个：新书第一次提取没有历史实体，得让模型知道大致有哪些名字。
    let entities: Vec<String> = {
        let hit: Vec<String> = entity_index
            .iter()
            .map(|(n, _)| n.clone())
            .filter(|n| transcript.contains(n.as_str()))
            .collect();
        if hit.is_empty() {
            entity_index
                .iter()
                .take(20)
                .map(|(n, _)| n.clone())
                .collect()
        } else {
            hit
        }
    };

    // 3) 开关与切段（C2）：话题边界切段后逐段提取；切段失败退回一整段。
    let claim_split = claim_split_enabled();
    let threads_on = threads_enabled();
    let relations_on = relations_enabled();
    let perspective_on = perspective_enabled();
    let world_on = world_delta_enabled();
    let rules_on = rules_enabled();
    let style_on = style_enabled();
    let segmenter_on = crate::config::env_truthy(crate::config::ENV_SEGMENTER);
    let predictor_on = crate::config::env_truthy(crate::config::ENV_PREDICTOR);
    let segments: Vec<Vec<(i64, zhuo_llm::Msg)>> = if segmenter_on && snapshot.len() >= 8 {
        let segs = super::segment::segment_rows(st, &snapshot).await;
        if segs.len() > 1 {
            tracing::info!(
                "[summarize] {card}: 按话题切成 {} 段（{} 条）",
                segs.len(),
                snapshot.len()
            );
        }
        segs
    } else {
        vec![snapshot.clone()]
    };

    // C3 先猜再比：预测只看「已知」（提要 + 实体 + 关系账本），不看这段新对话；
    // 提取完把没猜中的标成意外，写进 标记/<日期>.md。
    let predicted = if predictor_on {
        let recap_hint = st
            .hub
            .with_chat(chat_id, |c| {
                let chapters = c.recent_chapters(2)?;
                let meta_summary = c.meta()?.map(|m| m.summary).unwrap_or_default();
                let mut parts: Vec<String> = chapters.into_iter().map(|(_, _, s)| s).collect();
                if !meta_summary.trim().is_empty() {
                    parts.push(meta_summary);
                }
                Ok(parts.join("；"))
            })
            .unwrap_or_default();
        let relations_text = st
            .hub
            .vault()
            .read_relations(&book)
            .into_iter()
            .map(|r| {
                format!(
                    "{} ↔ {}：{}",
                    r.a,
                    r.b,
                    r.descriptors
                        .iter()
                        .map(|w| w.word.clone())
                        .collect::<Vec<_>>()
                        .join("、")
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        super::segment::predict_facts(st, &recap_hint, &entities, &relations_text).await
    } else {
        Vec::new()
    };

    // 手动「立即整理」是用户明确指令：只避开正在生成的回复，不再多等 6 秒安静
    let wait = if force {
        crate::services::summarize::model::BusyWait::Idle
    } else {
        crate::services::summarize::model::BusyWait::Quiet
    };
    // 320 是「5 条事实 + 一句话提要」的单行 JSON 实测上限（约 260 token），留一点余量。
    // 原来给 512，模型会拿多出来的额度写缩进和空行 —— 生成时间直接翻倍，
    // 而缩进对解析毫无用处（serde 不认缩进，只认逗号）。
    // B3/B4 多出线索、关系数组时相应放宽。
    let max_tokens = if world_on {
        1120
    } else if relations_on {
        960
    } else if threads_on {
        800
    } else if claim_split {
        560
    } else if perspective_on {
        400
    } else {
        320
    };

    // 4) 逐段提取 → 合并去重；解析不出来退回纯文本提示词（SOP 5.1 回退）。
    // 每段只喂自己的对话，提取的注意力不会被别的话题稀释；跨段重复的条目按
    // 主谓宾去重，段与段交界处模型重复看见同一句也不至于写两遍。
    let mut summary_parts: Vec<String> = Vec::new();
    let mut fallback = false;
    let mut facts: Vec<Fact> = Vec::new();
    let mut claims: Vec<Claim> = Vec::new();
    let mut threads: Vec<ThreadDraft> = Vec::new();
    let mut relations: Vec<RelationDraft> = Vec::new();
    let mut worlds: Vec<WorldDraft> = Vec::new();
    let mut rules: Vec<RuleDraft> = Vec::new();
    let mut styles: Vec<String> = Vec::new();
    let mut recaps: Vec<String> = Vec::new();
    let mut saw_any = false;
    for (seg_idx, seg) in segments.iter().enumerate() {
        let transcript_seg = seg
            .iter()
            .map(|(_, m)| format!("[{}] {}", m.role, m.content))
            .collect::<Vec<_>>()
            .join("\n");
        if transcript_seg.trim().is_empty() {
            continue;
        }
        let msgs = extract_prompt_with_all_features(
            &transcript_seg,
            &entities,
            claim_split,
            threads_on,
            relations_on,
            perspective_on,
            world_on,
            rules_on,
            style_on,
        );
        // 只有第一段遵守「安静 6 秒」：同一批的后续段之间本来就没有新聊天
        let first_wait = if seg_idx == 0 {
            wait
        } else {
            crate::services::summarize::model::BusyWait::Idle
        };
        let raw = call_summary_model(st, &msgs, max_tokens, first_wait, true).await?;
        match parse_card_with_everything(
            &raw,
            &transcript_seg,
            &known_cats,
            claim_split,
            threads_on,
            relations_on,
            perspective_on,
            world_on,
            rules_on,
            style_on,
        ) {
            Some(parsed) => {
                report_card_quality(card, &parsed);
                let rendered = render_card(&parsed);
                if rendered.trim().is_empty()
                    && parsed.threads.is_empty()
                    && parsed.relations.is_empty()
                    && parsed.worlds.is_empty()
                    && parsed.rules.is_empty()
                    && parsed.style.is_empty()
                {
                    // 空段是合法结果：这段没有值得记的事
                    continue;
                }
                saw_any = true;
                // B2 引证定位：每条事实的原文证据 q 落在哪条消息、哪一卷（`卷1#12`）。
                // 定位不到就留空——宁可不写位置，也不瞎指一条。
                let mut seg_facts = parsed.facts;
                attach_quote_refs(st, &book, seg, &mut seg_facts);
                merge_unique(&mut facts, seg_facts, |f| {
                    format!("{}|{}|{}|{}", f.s, f.r, f.o, f.t)
                });
                merge_unique(&mut claims, parsed.claims, |x| format!("{}|{}", x.s, x.o));
                merge_unique(&mut threads, parsed.threads, |x| {
                    zhuo_memory::thread_key(&x.kind, &x.s, &x.r, &x.o)
                });
                merge_unique(&mut worlds, parsed.worlds, |x| format!("{}|{}", x.s, x.k));
                merge_unique(&mut relations, parsed.relations, |x| {
                    zhuo_memory::relation_pair_key(&x.a, &x.b)
                });
                merge_unique(&mut rules, parsed.rules, |x| {
                    format!("{}|{}", x.if_, x.then_)
                });
                merge_unique(&mut styles, parsed.style, |x| x.clone());
                if !parsed.recap.trim().is_empty() {
                    recaps.push(parsed.recap);
                }
                if !rendered.trim().is_empty() {
                    summary_parts.push(rendered);
                }
            }
            None => {
                let head: String = raw.chars().take(80).collect();
                tracing::warn!(
                    "[summarize] {card}: 第{}段卡片不可解析，回退纯文本: {head:?}",
                    seg_idx + 1
                );
                let legacy = format!(
                    "对话记录：\n{}\n\n请把以上对话提炼成 1~2 句第三人称事实陈述，直接输出：",
                    quote_lines(&transcript_seg)
                );
                let msgs = vec![Msg::system(EXTRACT_SYSTEM_LEGACY), Msg::user(legacy)];
                let raw2 = call_summary_model(st, &msgs, 512, first_wait, false).await?;
                match extract_summary(&raw2) {
                    Some(s) => {
                        fallback = true;
                        saw_any = true;
                        summary_parts.push(s);
                    }
                    None => {
                        let head: String = raw2.chars().take(80).collect();
                        tracing::warn!(
                            "[summarize] {card}: 第{}段回退仍不可解析，跳过该段: {head:?}",
                            seg_idx + 1
                        );
                    }
                }
            }
        }
    }
    if !saw_any {
        // 所有段都空：没有值得记的事，只推进游标、不写记忆
        st.hub.mark_processed(chat_id, upto_id)?;
        return Ok(None);
    }
    let summary = summary_parts.join("\n");
    let recap = recaps.join("；");
    if fallback {
        tracing::warn!("[summarize] {card}: 本次有段落走纯文本回退");
    }
    // C3 意外标记：没猜中的条数写进 标记/<日期>.md（每天一行，只增不删）
    if predictor_on && !facts.is_empty() {
        let surprise = super::segment::surprise_count(&facts, &predicted);
        let mut names: Vec<String> = facts.iter().map(|f| f.s.clone()).collect();
        names.sort();
        names.dedup();
        let line = format!("意外 {surprise}/{} · 实体 {}", facts.len(), names.len());
        if let Err(e) =
            st.hub
                .vault()
                .append_daily_mark(&book, &zhuo_memory::freshness::today(), &line)
        {
            tracing::warn!("[summarize] 意外标记落盘失败(已跳过): {e:#}");
        }
    }

    // 5) 写回全局记忆库 + 推进本会话游标 + 刷新会话摘要
    //
    // 一条事实一行入库（提要单独一行）。以前是把 `render_card` 的整段塞进一行，
    // 检索命中一条就把整批事实连同〔待确认〕一起塞进提示词。
    let stamp = zhuo_memory::freshness::today();
    let mut rows = memory_rows(&facts, &recap, &stamp);
    if claim_split && !claims.is_empty() {
        rows.extend(claim_rows(&claims, &stamp));
    }
    let (inserted, total_rows) = {
        let hub = &st.hub;
        if hub.with_chat(chat_id, |c| c.unprocessed(snapshot.len()))? != snapshot {
            return Ok(None); // Deleted, cleared or regenerated while the model was running.
        }
        let total = rows.len();
        let inserted = {
            let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
            if rows.is_empty() {
                0
            } else {
                mem.commit_memory_batch_in(card, chat_id, &rows, upto_id)?
            }
        };
        hub.mark_processed(chat_id, upto_id)?;
        (inserted, total)
    };
    // 记一条数：重放时 inserted 会小于 total（唯一索引拦下），这行就是证据
    tracing::info!("[summarize] {card}: 记忆入库 {inserted}/{total_rows} 条（message {upto_id}）");

    // 6) 提要分章保存：每整理一批留一章，各章互不顶替。
    //
    // 以前只有 chat_meta 里一格 summary，每轮覆盖，于是「第三章那会儿」
    // 一定查不到。这一步失败只记日志：提要没落成不该把记忆写坏的整轮推翻。
    if !recap.trim().is_empty() {
        let chapter = st.hub.with_chat(chat_id, |c| {
            let start = c
                .recent_chapters(1)?
                .last()
                .map(|(_, end, _)| *end + 1)
                .unwrap_or(1);
            c.append_chapter(start, upto_id, recap.trim())
        });
        match chapter {
            Ok(Some(_)) => tracing::info!("[recap] {card}: 新增一章提要（{upto_id}）"),
            Ok(None) => {}
            Err(e) => tracing::warn!("[recap] 分章提要落库失败(已跳过): {e:#}"),
        }
    }

    // 7) 角色类事实顺手落进 `角色/<主体>.md`：文件即数据库，Obsidian 里能直接看到。
    //
    // 这里刻意不看 `inserted`：记忆行是幂等的（ON CONFLICT DO NOTHING），
    // 一旦某一轮把记忆行提交了、笔记却因为目录写失败等原因没落成，
    // 之后重跑永远补不上 —— 「两个月零落盘」就有这一半原因。
    // `append_entity_fact` 自己按整行去重，重复调用只会多读一次文件，不会写出重复内容。
    if claim_split {
        write_entity_notes(st, chat_id, &facts, &claims);
    } else {
        write_entity_notes(st, chat_id, &facts, &[]);
    }
    // B3 线索：开关打开时把本轮线索追加进 `事件/线索.md`，并刷新 threads 索引。
    if threads_on && !threads.is_empty() {
        apply_threads(st, &book, &threads, upto_id);
    }
    // B4 关系：开关打开时把本轮关系状态追加进 `事件/关系.md`，并刷新 relation_state 索引。
    if relations_on && !relations.is_empty() {
        apply_relations(st, &book, &relations, &zhuo_memory::freshness::today());
    }
    if world_on && !worlds.is_empty() {
        apply_world(st, &book, &worlds, upto_id);
    }
    // D1 规则：开关打开时把本轮「如果…就…」追加进 `设定/规则.md`（只增不删）。
    if rules_on && !rules.is_empty() {
        let pairs: Vec<(String, String)> = rules
            .iter()
            .map(|r| (r.if_.clone(), r.then_.clone()))
            .collect();
        if let Err(e) = st.hub.vault().append_rules(&book, &pairs) {
            tracing::warn!("[summarize] 规则落盘失败(已跳过): {e:#}");
        }
    }
    // 文风偏好（借鉴 EverOS）：开关打开时把本轮玩家写作要求追加进 `设定/偏好.md`（只增不删）。
    // D5 偏好块每轮读它注进提示词，于是「别用翻译腔」这类要求会被持续记住。
    if style_on && !styles.is_empty() {
        if let Err(e) = st.hub.vault().append_preferences(&book, &styles) {
            tracing::warn!("[summarize] 文风偏好落盘失败(已跳过): {e:#}");
        }
    }
    // C7/C8 卷账：开关打开时，正文或关系变了就重建图与卷报告（毫秒级）。
    // 失败只记日志：图是检索增强，不因它推翻这一轮已经落盘的记忆。
    if crate::config::env_truthy(crate::config::ENV_GRAPH) {
        match st.hub.vault().rebuild_graph_if_stale(&book) {
            Ok(true) => tracing::info!("[graph] {card}: 图/卷报告已重建"),
            Ok(false) => {}
            Err(e) => tracing::warn!("[graph] 重建失败(已跳过): {e:#}"),
        }
    }
    // C9 清道夫：整理完顺手扫一遍（开关关着时立即返回，代价是几次计数查询）。
    // 刚整理完的这轮让游标往前走了一段，正是「可裁又不误伤」的时机。
    crate::services::janitor::sweep(st);
    Ok(Some(summary))
}

/// 把本轮关系写进 `事件/关系.md`（B4）并刷新这本书的 `relation_state` 索引。
///
/// 只写高置信（至少一方在原文里出现）的关系；中置信的只留日志。
/// 描述词白名单 / 去重 / 最多 6 个由 `append_relation` 再兜一次底。
fn apply_relations(st: &ServerState, book: &str, relations: &[RelationDraft], today: &str) {
    if book.trim().is_empty() {
        return;
    }
    let vault = st.hub.vault();
    for r in relations {
        if r.c != "高" {
            tracing::info!("[relations] {book}: 中置信关系不落盘：{} ↔ {}", r.a, r.b);
            continue;
        }
        match vault.append_relation(book, &r.a, &r.b, &r.words, today) {
            Ok(zhuo_memory::RelationWrite::Updated) => {
                tracing::info!(
                    "[relations] {book}: 关系已更新 {} ↔ {}（{} 个词）",
                    r.a,
                    r.b,
                    r.words.len()
                )
            }
            Ok(zhuo_memory::RelationWrite::Duplicate) => {}
            Err(e) => tracing::warn!("[relations] {book}: 关系落盘失败(已跳过): {e:#}"),
        }
    }
    let rows = vault.read_relations(book);
    let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(e) = mem.replace_relations(book, &rows) {
        tracing::warn!("[relations] {book}: 关系索引刷新失败(已跳过): {e:#}");
    }
}

/// 把本轮世界状态变化写进 `事件/世界状态.md`（B6）。
///
/// 只写高置信（有原文证据）的变化；中置信只留日志。
fn apply_world(st: &ServerState, book: &str, worlds: &[WorldDraft], round: i64) {
    if book.trim().is_empty() {
        return;
    }
    let vault = st.hub.vault();
    for w in worlds {
        if w.c != "高" {
            tracing::info!(
                "[world] {book}: 中置信世界状态不落盘：{}.{} = {}",
                w.s,
                w.k,
                w.v
            );
            continue;
        }
        match vault.append_world_delta(book, round, &w.s, &w.k, &w.v) {
            Ok(true) => {
                tracing::info!("[world] {book}: 世界状态已更新 {}.{} = {}", w.s, w.k, w.v)
            }
            Ok(false) => {}
            Err(e) => tracing::warn!("[world] {book}: 世界状态落盘失败(已跳过): {e:#}"),
        }
    }
}

/// 把本轮线索写进 `事件/线索.md`（B3）并刷新这本书的 `threads` 索引。
///
/// 只写高置信（有原文证据）的线索；中置信的只留日志，不让猜测变成「悬案」。
/// 孤立的关闭指令由 `append_thread` 返回 `NoOpen`，这里记一行日志后丢弃。
fn apply_threads(st: &ServerState, book: &str, threads: &[ThreadDraft], round: i64) {
    if book.trim().is_empty() {
        return;
    }
    let vault = st.hub.vault();
    for th in threads {
        if th.c != "高" {
            tracing::info!(
                "[threads] {book}: 中置信线索不落盘：{} {} {} {}",
                th.kind,
                th.s,
                th.r,
                th.o
            );
            continue;
        }
        let label = format!("{} {} {} {}", th.kind, th.s, th.r, th.o);
        match vault.append_thread(book, &th.kind, &th.s, &th.r, &th.o, &th.op, round) {
            Ok(zhuo_memory::ThreadWrite::Opened) => {
                tracing::info!("[threads] {book}: 新线索 {label}")
            }
            Ok(zhuo_memory::ThreadWrite::Closed) => {
                tracing::info!("[threads] {book}: 线索已了 {label}")
            }
            Ok(zhuo_memory::ThreadWrite::Duplicate) => {}
            Ok(zhuo_memory::ThreadWrite::NoOpen) => {
                tracing::info!(
                    "[threads] {book}: 孤立的关闭指令已丢弃（没有对应的未了线索）：{label}"
                )
            }
            Err(e) => tracing::warn!("[threads] {book}: 线索落盘失败(已跳过): {e:#}"),
        }
    }
    // 索引跟着 Markdown 刷新：真相永远以文件为准
    let rows = vault.read_threads(book);
    let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(e) = mem.replace_threads(book, &rows) {
        tracing::warn!("[threads] {book}: 线索索引刷新失败(已跳过): {e:#}");
    }
}

/// 合并多段提取的结果：按自定义键去重，先来的留下（段序 = 时间序）。
fn merge_unique<T, K: Eq + std::hash::Hash>(
    out: &mut Vec<T>,
    items: Vec<T>,
    key: impl Fn(&T) -> K,
) {
    let mut seen: std::collections::HashSet<K> = out.iter().map(&key).collect();
    for item in items {
        if seen.insert(key(&item)) {
            out.push(item);
        }
    }
}

/// 把一张卡片摊成入库行：每条事实一行，提要单独一行。
///
/// 待确认的事实照样入库（面板上要能看见模型在猜什么），但 `confirmed=false`，
/// 不进 FTS、不进提示词。以前整段一起写，命中一条就把待确认的猜测喂回模型，
/// 猜错的地方下一轮继续被"证实"。
pub(crate) fn memory_rows(facts: &[Fact], recap: &str, stamp: &str) -> Vec<MemoryRow> {
    let mut rows = Vec::with_capacity(facts.len() + 1);
    for fact in facts {
        let subject = fact.s.trim();
        if subject.is_empty() {
            continue;
        }
        let p = fact.p.trim();
        let prefix = if p.is_empty() {
            String::new()
        } else {
            format!("[{p}] ")
        };
        let body = format!(
            "{prefix}[{}] {} {} {}",
            fact.t.trim(),
            subject,
            fact.r.trim(),
            fact.o.trim().trim_end_matches('。')
        );
        // B5：`[瞒]` 是藏起来的事，永远不进检索（confirmed=false → 不建 FTS），
        // 只留在库里给面板看；其余视角标签照常按置信度决定是否可检索。
        let confirmed = fact.c != "中" && p != "瞒";
        // OKM 新鲜度：谓语会漂的事实（位于/持有/穿着/好感…）当场盖上日期，
        // 不写日期的状态断言过两天就是谎话，而且读起来还像真话。
        let body = if confirmed {
            zhuo_memory::freshness::auto_tag_line(&body, stamp)
        } else {
            format!("{body} {UNCERTAIN_TAG}")
        };
        // 主语和客体都进关键词：玩家可能只提到其中一侧
        let keywords = format!("{} {}", subject, fact.o.trim());
        rows.push(
            MemoryRow::from_line(&body, confirmed, keywords)
                .with_evidence(fact.q.trim(), fact.q_ref.trim()),
        );
    }
    let recap = recap.trim();
    if !recap.is_empty() {
        rows.push(MemoryRow::batch_summary(format!("提要：{recap}")));
    }
    rows
}

/// 把每条事实的原文证据 q 对应到快照里的哪条消息、哪一卷，回填 `q_ref`。
///
/// 认 q 的前 8 个字（与校验置信度用的同一把尺）；同句出现多次取离现在最近的那条。
fn attach_quote_refs(st: &ServerState, book: &str, snapshot: &[(i64, Msg)], facts: &mut [Fact]) {
    if book.trim().is_empty() || snapshot.is_empty() {
        return;
    }
    let vault = st.hub.vault();
    for fact in facts.iter_mut() {
        let q = fact.q.trim();
        if q.is_empty() {
            continue;
        }
        let head: String = q.chars().take(8).collect();
        if head.is_empty() {
            continue;
        }
        let Some((msg_id, _)) = snapshot
            .iter()
            .rev()
            .find(|(_, m)| m.content.contains(&head))
        else {
            continue;
        };
        let volume = vault.volume_of_message(book, *msg_id);
        fact.q_ref = format!("卷{volume}#{msg_id}");
    }
}

/// 把一张卡片里的「话中」摊成入库行：`kind = 'claim'`、`fact_key` 带 `claim:` 前缀、
/// 不进 FTS，也不参与事实的近似去重与槽位顶替。
pub(crate) fn claim_rows(claims: &[Claim], _stamp: &str) -> Vec<MemoryRow> {
    let mut rows = Vec::with_capacity(claims.len());
    for c in claims {
        let s = c.s.trim();
        if s.is_empty() {
            continue;
        }
        let body = format!(
            "[话] {} {} {}",
            s,
            c.r.trim(),
            c.o.trim().trim_end_matches('。')
        );
        let confirmed = c.c != "中";
        let body = if confirmed {
            body
        } else {
            format!("{body} {UNCERTAIN_TAG}")
        };
        let keywords = format!("{} {}", s, c.o.trim());
        rows.push(MemoryRow::claim(body, confirmed, keywords).with_evidence(c.q.trim(), ""));
    }
    rows
}

/// 把这一轮卡片的成色打进日志。
///
/// 以前校验失败是静默 `continue`，于是「c 字段被填成类目名、八条全丢、
/// 整整两个月零落盘」这种事故，在日志里一句痕迹都不留。没有这几个数，
/// 调提示词就只能靠肉眼扫输出，改好改坏都说不清。
fn report_card_quality(card_id: &str, card: &Card) {
    let pending = card.facts.iter().filter(|f| f.c == "中").count();
    let count = |reason: &str| card.rejected.iter().filter(|x| x.reason == reason).count();
    if card.rejected.is_empty() {
        tracing::info!(
            "[summarize] {card_id}: 卡片 {} 条（待确认 {pending}），无丢弃",
            card.facts.len()
        );
        return;
    }
    tracing::warn!(
        "[summarize] {card_id}: 卡片 {} 条（待确认 {pending}），拦下 {} 条（类型 {} / 关系词 {} / 空字段 {} / 编造 {} / 身体动作 {}）",
        card.facts.len(),
        card.rejected.len(),
        count("type"),
        count("relation"),
        count("empty"),
        count("invented"),
        count("body"),
    );
    // 只打前三条，够看清模型当前在哪儿犯错；要全量就走反例回流
    for r in card.rejected.iter().take(3) {
        tracing::warn!("[summarize] {card_id}: 丢弃({}) {}", r.reason, r.line);
    }
}

/// 待补写的一条实体事实：笔记写失败时进队列，下一轮先补它。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct PendingNote {
    book: String,
    category: String,
    note: String,
    line: String,
    confirmed: bool,
    /// 客体与关系词：写成功后据此加双链，不用再从行文本里反解
    #[serde(default)]
    object: String,
    #[serde(default)]
    relation: String,
}

/// 补写队列上限。写不进去通常是权限/文件被占用，积太多说明盘上真有问题，
/// 留一小把够定位，也不至于把设置表撑大。
const MAX_PENDING_NOTES: usize = 200;

fn pending_key(chat_id: &str) -> String {
    format!("note_retry:{chat_id}")
}

fn load_pending(st: &ServerState, chat_id: &str) -> Vec<PendingNote> {
    let raw = {
        let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
        mem.get_setting(&pending_key(chat_id)).ok().flatten()
    };
    raw.filter(|text| !text.trim().is_empty())
        .and_then(|text| serde_json::from_str::<Vec<PendingNote>>(&text).ok())
        .unwrap_or_default()
}

fn save_pending(st: &ServerState, chat_id: &str, notes: &[PendingNote]) {
    let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
    let key = pending_key(chat_id);
    // 空串表示「没有欠账」，读回来时按空队列处理，不额外留一行垃圾设置
    let text = if notes.is_empty() {
        String::new()
    } else {
        match serde_json::to_string(notes) {
            Ok(v) => v,
            Err(e) => {
                // 队列存不下就等于这批事实丢了，务必留痕
                tracing::warn!(
                    "[vault] 补写队列序列化失败，{} 条事实只能丢: {e}",
                    notes.len()
                );
                return;
            }
        }
    };
    if let Err(e) = mem.set_setting(&key, &text) {
        tracing::warn!("[vault] 补写队列写盘失败，下一轮无法自动补: {e:#}");
    }
}

/// 把本轮的「身份 / 关系 / 设定」事实按主体归档到对应类目。
/// 只写文件，不改内存库；写失败的进补写队列，下一轮先补。
///
/// 为什么要有队列：游标在调用本函数之前就推进了，一旦这步写失败，
/// 那批事实只留在记忆表里、Obsidian 里永远没有，重跑也补不上——
/// 「两个月零落盘」的另一半原因就是这个。
fn write_entity_notes(st: &ServerState, chat_id: &str, facts: &[Fact], claims: &[Claim]) {
    let stamp = zhuo_memory::freshness::today();
    // 先取上轮欠的，再拼本轮新的；两边都按行去重，重复调用不会写重
    let mut queue: Vec<PendingNote> = load_pending(st, chat_id);
    if facts.is_empty() && queue.is_empty() && claims.is_empty() {
        return;
    }
    let Ok(Some(meta)) = st.hub.with_chat(chat_id, |c| c.meta()) else {
        if !queue.is_empty() {
            tracing::warn!(
                "[vault] {chat_id}: 读不到会话元数据，{} 条实体事实留着下次补",
                queue.len()
            );
        }
        return;
    };
    let book = zhuo_memory::vault::Vault::book_key(&meta.chat_title, chat_id);
    if book.trim().is_empty() {
        return;
    }

    for fact in facts {
        // 中置信 = 模型报了事实、但没抄到对得上的原文证据。以前这里直接 `continue`：
        // 实测每轮 3 条里有 2 条是中置信，等于三分之二的产出白跑，下一轮还得
        // 把同一段重新抽一遍。现在落进 `## 待确认` 区块，可见、可筛，也不算进设定。
        let confirmed = fact.c != "中";
        let category = fact.cat.as_str();
        let subject = fact.s.trim();
        if subject.is_empty() {
            continue;
        }
        // 事件不按主体开文件，统一进一本「大事记」，按时间顺着读
        let note = if category == "事件" {
            "大事记"
        } else {
            subject
        };
        // 观察行走 basic-memory 那套 `- [类型] 事实 #标签`，Dataview 能直接查。
        // 会变的状态事实由 `auto_tag_line` 补 `@于<今天>`：笔记是真相源，
        // 索引能重建，标记丢了就再也补不回来，所以必须在落盘这一层盖上。
        // B5 视角标签：开关打开且模型标了 p 时，行首带 `[知]/[信]/[瞒] `。
        // 关着时 p 永远为空，行与之前逐字节一致。
        let p = fact.p.trim();
        let prefix = if p.is_empty() {
            String::new()
        } else {
            format!("[{p}] ")
        };
        let tagged = zhuo_memory::freshness::auto_tag_line(
            &format!(
                "{prefix}[{}] {} {} {} #{}",
                fact.t,
                subject,
                fact.r.trim(),
                fact.o.trim(),
                category
            ),
            &stamp,
        );
        // B2 引证标记：开关打开才把 `@证:<位置>「<原文>」` 写进笔记，
        // 这样 vault rebuild（从笔记重读）之后引证仍在。默认关，笔记逐字节不变。
        let line = if crate::config::env_truthy(crate::config::ENV_MEMORY_PROOF) {
            zhuo_memory::vault::attach_proof(&tagged, &fact.q_ref, &fact.q)
        } else {
            tagged
        };
        queue.push(PendingNote {
            book: book.clone(),
            category: category.to_string(),
            note: note.to_string(),
            line: line.trim_end_matches('。').to_string(),
            confirmed,
            object: fact.o.trim().trim_end_matches('。').to_string(),
            relation: fact.r.trim().trim_end_matches('。').to_string(),
        });
    }

    let vault = st.hub.vault();
    let known = vault.note_titles(&book);
    let mut retry: Vec<PendingNote> = Vec::new();
    for item in queue {
        // 以前这条主体被判成「设定」、笔记落在 `设定/<名字>.md`，之后每轮都跟着留在设定里，
        // 实体清单永远看不到它。这一轮判出了实体类目，就把旧笔记搬过去，别新开一份。
        if item.category != "设定" && item.note != "大事记" {
            match vault.note_category(&item.book, &item.note) {
                Some(current) if current == "设定" => {
                    match vault.move_entity_note(&item.book, &item.note, &current, &item.category) {
                        Ok(true) => tracing::info!(
                            "[vault] {} 从 设定 搬到 {}：{}",
                            item.note,
                            item.category,
                            item.book
                        ),
                        Ok(false) => {}
                        Err(e) => tracing::warn!("[vault] 迁移笔记类目失败（先原地写入）: {e:#}"),
                    }
                }
                _ => {}
            }
        }
        let written = if item.confirmed {
            vault.append_entity_fact(&item.book, &item.category, &item.note, &item.line)
        } else {
            vault.append_entity_pending(&item.book, &item.category, &item.note, &item.line)
        };
        if let Err(e) = written {
            tracing::warn!(
                "[vault] 实体笔记落盘失败，已进补写队列（{}）: {e:#}",
                item.note
            );
            retry.push(item);
            continue;
        }
        // 客体已经是书里真实存在的节点，就把这层关系写成带关系词的双链。
        // 待确认的不加双链：双链在 Obsidian 里看起来就是「已被采信的关系」。
        if !item.confirmed || item.relation.is_empty() {
            continue;
        }
        if item.object.is_empty() || item.object == item.note || !known.contains(&item.object) {
            continue;
        }
        let rel = format!("{} [[{}]]", item.relation, item.object);
        if let Err(e) = vault.append_entity_fact(&item.book, &item.category, &item.note, &rel) {
            tracing::warn!("[vault] 关系行落盘失败(已跳过): {e:#}");
        }
    }
    retry.truncate(MAX_PENDING_NOTES);
    save_pending(st, chat_id, &retry);

    // 话中（B1）：只写 `## 话中`，永不进 `## 记忆`；中置信的进 `## 待确认`。
    if !claims.is_empty() {
        let index = vault.entity_index(&book);
        for claim in claims {
            let s = claim.s.trim();
            if s.is_empty() {
                continue;
            }
            let category = index
                .iter()
                .find(|(name, _)| name == s)
                .map(|(_, cat)| cat.clone())
                .unwrap_or_else(|| "角色".to_string());
            let line = format!(
                "[话] {} {} {} #{}",
                s,
                claim.r.trim(),
                claim.o.trim().trim_end_matches('。'),
                category
            );
            let written = if claim.c == "中" {
                vault.append_entity_pending(&book, &category, s, &format!("{line} {UNCERTAIN_TAG}"))
            } else {
                vault.append_entity_claim(&book, &category, s, &line)
            };
            if let Err(e) = written {
                tracing::warn!("[vault] 话中落盘失败(已跳过): {e:#}");
            }
        }
    }
}
