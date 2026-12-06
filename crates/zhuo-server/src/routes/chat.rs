use axum::extract::{Path, Query, State};
use axum::response::sse::Sse;
use axum::Json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc::unbounded_channel;

use crate::config::{api_base_url, connection_settings, uses_native_ollama, RegexScript};
use crate::prompt::{
    assemble_rag_messages_with_budget, budget_chars, budget_history, estimate_prompt_tokens,
    minimal_system_prompt, prompt_chars, render_state, retrieval_block,
};
use crate::providers::{provider_for, LlmEvent};
use crate::routes::SseStream;
use crate::routes::{
    generation_error_message, prompt_payload, sse_error, unfold_rx, ChatRequest, CreateChatRequest,
    RenameChatRequest, DEFAULT_USER_NAME,
};
use crate::services::lore::card_lore_entries;
use crate::services::{lore, memory_service};
use crate::state::ServerState;
use serde_json::json;
use zhuo_llm::{StreamConfig, StreamOutcome};

pub async fn chat(State(st): State<ServerState>, Json(req): Json<ChatRequest>) -> Sse<SseStream> {
    if req.message.trim().is_empty() {
        return sse_error("消息不能为空".into());
    }
    let connection = connection_settings(&st);
    let (
        card_key,
        active_chat,
        expected_last_id,
        mut msgs,
        prompt_hits,
        history_count,
        char_name,
        user_name,
    ) = {
        let mut card = match st.find_card(&req.card) {
            Ok(c) => c,
            Err(e) => return sse_error(format!("{e:#}")),
        };
        let chat_id = if req.chat_id.is_empty() {
            format!("legacy-{}", card.id)
        } else {
            req.chat_id.clone()
        };
        // 会话索引在全局库，原始消息在会话库——两段锁分开取，避免交叉持锁
        let active_chat = {
            let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
            match mem.get_chat(&chat_id) {
                Ok(Some(c)) if c.card == card.id => c,
                Ok(Some(_)) => return sse_error("会话不属于当前角色".into()),
                Ok(None) if req.chat_id.is_empty() => {
                    match mem.create_chat(&chat_id, &card.id, "默认对话") {
                        Ok(c) => c,
                        Err(e) => return sse_error(format!("create chat: {e:#}")),
                    }
                }
                Ok(None) => return sse_error("会话不存在，请刷新后重试".into()),
                Err(e) => return sse_error(format!("read chat: {e:#}")),
            }
        };
        if let Err(e) = st.hub.with_chat(&chat_id, |c| {
            c.ensure_meta(&chat_id, &card.id, &active_chat.title)
        }) {
            return sse_error(format!("init chat db: {e:#}"));
        }
        let expected_last_id = match st.hub.with_chat(&chat_id, |c| c.last_message_id()) {
            Ok(id) => id,
            Err(e) => return sse_error(format!("read last message: {e:#}")),
        };
        let mut history = match st.hub.with_chat(&chat_id, |c| c.history(200)) {
            Ok(h) => h,
            Err(e) => return sse_error(format!("read history: {e:#}")),
        };
        // 设定回读：这本书目录下的 Markdown 设定也进索引，
        // 在 Obsidian 里改完下一句就生效（文件即数据库，不靠手动导入）
        // ⚠️ 必须在拿 memory 锁之前做完：hub.vault() / with_chat() 内部会再读全局设置，
        // 而 std::sync::Mutex 不可重入，持锁调用会把自己锁死、连着整个 worker 卡住。
        let book_title = st
            .hub
            .with_chat(&chat_id, |c| c.meta())
            .ok()
            .flatten()
            .map(|m| m.chat_title)
            .unwrap_or_default();
        let book_entries = if book_title.trim().is_empty() {
            Vec::new()
        } else {
            match st.hub.vault().read_book(&book_title) {
                Ok(entries) => entries,
                Err(e) => {
                    eprintln!("[vault] 设定回读失败(已跳过): {e:#}");
                    Vec::new()
                }
            }
        };
        // 前情提要 + 实体档案也走 hub/vault，同样必须在拿锁之前取好
        let recap = st
            .hub
            .with_chat(&chat_id, |c| c.meta())
            .ok()
            .flatten()
            .map(|m| m.summary.trim().to_string())
            .filter(|s| !s.is_empty());
        let recap_chars = recap.as_ref().map(|s| s.chars().count()).unwrap_or(0);
        let entity = if book_title.trim().is_empty() {
            None
        } else {
            lore::entity_block(&st.hub.vault(), &book_title, &req.message, 2, 800)
        };
        let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
        // 角色补充设定：覆盖卡里为空/想改的字段，不动原始角色卡文件
        if let Ok(Some(raw)) = mem.get_setting(&format!("card_overrides:{}", card.id)) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                let apply = |field: &str, target: &mut String| {
                    if let Some(text) = v.get(field).and_then(|x| x.as_str()) {
                        if !text.trim().is_empty() {
                            *target = text.trim().to_string();
                        }
                    }
                };
                apply("mes_example", &mut card.mes_example);
                apply("system_prompt", &mut card.system_prompt);
                apply("post_history", &mut card.post_history_instructions);
                apply("description", &mut card.description);
            }
        }
        if req.regenerate {
            let len = history.len();
            if len < 2
                || history[len - 1].role != "assistant"
                || history[len - 2].role != "user"
                || history[len - 2].content != req.message
            {
                return sse_error("只能重新生成最后一轮已保存的回复".into());
            }
            history.truncate(len - 2);
        }
        let worldbook = match mem.get_setting("worldbook") {
            Ok(Some(raw)) => match serde_json::from_str::<zhuo_card::WorldBook>(&raw) {
                Ok(book) => Some(book),
                Err(e) => return sse_error(format!("parse saved worldbook: {e}")),
            },
            Ok(None) => None,
            Err(e) => return sse_error(format!("read saved worldbook: {e:#}")),
        };
        let mut scan: Vec<_> = history.iter().map(|m| m.content.clone()).collect();
        scan.push(req.message.clone());
        let mut lore = card_lore_entries(
            &card,
            &st.world,
            worldbook.as_ref(),
            &req.lore_entries,
            &req.world_info,
            Some(&scan),
        );
        if !book_entries.is_empty() {
            lore.extend(lore::vault_lore_entries(&book_title, &book_entries));
        }
        if let Err(e) = mem.replace_lore_entries(&card.id, &lore) {
            return sse_error(format!("index character lore: {e:#}"));
        }
        let hits = match mem.search_prompt_context(&card.id, &req.message) {
            Ok(hits) => hits,
            Err(e) => return sse_error(format!("retrieve prompt context: {e:#}")),
        };
        let retrieval = retrieval_block(&hits);
        let retrieval = match (recap, entity, retrieval) {
            (Some(recap), Some(entity), Some(rb)) => {
                Some(format!("【前情提要】\n{recap}\n\n{entity}\n{rb}"))
            }
            (Some(recap), Some(entity), None) => Some(format!("【前情提要】\n{recap}\n\n{entity}")),
            (Some(recap), None, Some(rb)) => Some(format!("【前情提要】\n{recap}\n\n{rb}")),
            (Some(recap), None, None) => Some(format!("【前情提要】\n{recap}")),
            (None, Some(entity), Some(rb)) => Some(format!("{entity}\n{rb}")),
            (None, Some(entity), None) => Some(entity),
            (None, None, other) => other,
        };
        let state = match mem.get_state(&card.id) {
            Ok(state) => state.and_then(|state| render_state(&state)),
            Err(e) => return sse_error(format!("read character state: {e:#}")),
        };
        let persona = req
            .persona
            .as_ref()
            .map(|persona| (persona.name.as_str(), persona.description.as_str()));
        let user_name = persona
            .map(|(n, _)| n.to_string())
            .unwrap_or_else(|| DEFAULT_USER_NAME.to_string());
        let system = minimal_system_prompt(&card, persona);
        let budget = budget_chars(connection.context_tokens);
        let max_history = budget_history(connection.context_tokens);
        let examples = example_messages(&card, &user_name);
        let mut history_with_examples = examples.clone();
        history_with_examples.extend(history.iter().cloned());
        let messages = assemble_rag_messages_with_budget(
            &system,
            retrieval.as_deref(),
            state.as_deref(),
            &history_with_examples,
            &req.message,
            budget,
            max_history,
        );
        let history_count = messages
            .iter()
            .filter(|message| message.role == "user" || message.role == "assistant")
            .count()
            .saturating_sub(1 + examples.len());
        let chars = prompt_chars(&messages);
        if chars > budget {
            return sse_error(format!(
                "Prompt 长度限制失效：{chars} 字，上限为 {budget} 字"
            ));
        }
        eprintln!(
            "[prompt] card={} chars={} budget={} estimated_tokens={} retrieved={} recap={} history={} examples={}",
            card.name,
            chars,
            budget,
            estimate_prompt_tokens(&messages),
            hits.len(),
            recap_chars,
            history_count,
            examples.len()
        );
        (
            card.id,
            active_chat.id,
            expected_last_id,
            messages,
            hits,
            history_count,
            card.name.clone(),
            user_name,
        )
    };

    let (tx, rx) = unbounded_channel::<String>();
    let client_aborted = Arc::new(AtomicBool::new(false));
    let client_aborted_clone = client_aborted.clone();
    let client_aborted_for_close = client_aborted.clone();
    // 将图像附加到最后一条用户消息（多模态内容）
    if !req.images.is_empty() {
        if let Some(last) = msgs.last_mut() {
            if last.role == "user" {
                for img in &req.images {
                    // 只把真正的图片塞进 prompt，别让别的附件混进来
                    if !img.mime.is_empty() && !img.mime.starts_with("image/") {
                        continue;
                    }
                    last.content.push_str(&format!("\n![Image]({})", img.url));
                }
            }
        }
    }
    let prompt_size = prompt_chars(&msgs);
    let estimated_tokens = estimate_prompt_tokens(&msgs);
    let _ = tx.send(
        prompt_payload(&prompt_hits, prompt_size, estimated_tokens, history_count).to_string(),
    );

    let connection_clone = connection.clone();
    let native = uses_native_ollama(&connection, st.ollama_native);
    let base = api_base_url(&connection, native);
    let key = connection_clone.api_key;
    let model = req
        .model
        .as_deref()
        .unwrap_or(&connection_clone.model)
        .to_string();
    let st2 = st.clone();
    let input = if req.display_message.trim().is_empty() {
        req.message.clone()
    } else {
        req.display_message.clone()
    };
    let regex_scripts: Vec<RegexScript> = st
        .memory
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_setting("regex_scripts")
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();

    // 场上出现玩家请求：后台搬运要等这条聊天彻底跑完才许动（拉条先攻）
    let chat_guard = st.chat_priority();
    tokio::spawn(async move {
        let _chat_guard = chat_guard;
        let stop_strings: Vec<String> = [
            format!("\n{}:", user_name),
            format!("\n{}：", user_name),
            format!("\n{}:", char_name),
            format!("\n{}：", char_name),
        ]
        .into_iter()
        .collect();
        // 只有线格式与 OpenAI 不同的厂商才走适配器；ollama / openai / custom 等
        // 一律走 zhuo-llm 这一个传输层（原生 NDJSON 与 SSE 都在里面收口），
        // 避免两套解析各修各的、修了一边漏一边。
        let provider = provider_for(&connection_clone.provider);

        let mut partial = String::new();
        let result = if let Some(provider) = provider {
            let url = provider.chat_url(&connection, &model);
            let headers = provider.build_headers(&key);
            let body = provider.build_request_body(
                msgs.clone(),
                &model,
                connection_clone.temperature,
                connection_clone.max_tokens,
                connection_clone.top_p,
                Some(stop_strings.clone()),
            );
            let tx2 = tx.clone();
            let should_stop = move || client_aborted_clone.load(Ordering::Relaxed);
            let stream_result = provider.stream_chat(
                url,
                headers,
                body,
                Box::new(move |event| match event {
                    LlmEvent::Token(tok) => {
                        let _ = tx2.send(json!({ "token": tok }).to_string());
                    }
                    LlmEvent::Usage(Some(n)) => {
                        let _ = tx2.send(json!({ "usage": { "total_tokens": n } }).to_string());
                    }
                    _ => {}
                }),
                &should_stop,
            );
            match tokio::time::timeout(std::time::Duration::from_secs(300), stream_result).await {
                Ok(Ok(full_text)) => {
                    partial = full_text.clone();
                    Some(Ok(zhuo_llm::StreamOutcome {
                        content: full_text,
                        aborted: false,
                        ..Default::default()
                    }))
                }
                Ok(Err(e)) => Some(Err(anyhow::anyhow!(e))),
                Err(_) => Some(Err(anyhow::anyhow!("provider request timed out"))),
            }
        } else {
            // 统一传输层：ollama 走原生 NDJSON（num_gpu 才生效），其余走 OpenAI SSE
            let cfg = StreamConfig {
                base_url: base.as_str(),
                api_key: key.as_str(),
                model: model.as_str(),
                include_usage: st2.include_usage,
                dump_path: None,
                response_format: None,
                temperature: Some(connection_clone.temperature),
                max_tokens: Some(connection_clone.max_tokens),
                top_p: Some(connection_clone.top_p),
                frequency_penalty: Some(connection_clone.frequency_penalty),
                presence_penalty: Some(connection_clone.presence_penalty),
                repetition_penalty: Some(connection_clone.repetition_penalty),
                num_gpu: (connection_clone.provider == "ollama")
                    .then_some(connection_clone.num_gpu)
                    .flatten(),
                ollama_native: native,
                keep_alive: Some("30m"),
                stop: Some(&stop_strings),
                // 本地思考模型（GLM-4.7-Flash / qwen3）不关思考会返回空正文。
                // 云端走 SSE，这个字段根本不会进请求体，设了无害。
                think: (connection_clone.provider == "ollama").then_some(false),
            };
            // 首字超时按通道区分：本地大模型冷加载要读十几 GB 权重（实测 19GB 模型
            // 首次进显存远超 30 秒），云端只是网络往返，卡住就是真挂了。
            let first_token_timeout = if connection_clone.provider == "ollama" {
                std::time::Duration::from_secs(240)
            } else {
                std::time::Duration::from_secs(30)
            };
            let generation = zhuo_llm::stream_chat_ex_with_first_token_timeout(
                &cfg,
                &msgs,
                Some(first_token_timeout),
                |tok| {
                    if client_aborted.load(Ordering::Relaxed) {
                        return false;
                    }
                    partial.push_str(tok);
                    tx.send(json!({ "token": tok }).to_string()).is_ok()
                },
            );
            tokio::select! {
                result = generation => Some(result),
                _ = tx.closed() => None,
            }
        };
        let result = match result {
            None => Ok(StreamOutcome {
                content: partial.clone(),
                aborted: true,
                ..Default::default()
            }),
            Some(Err(e)) if !partial.is_empty() => {
                let _ = tx.send(json!({"error": generation_error_message(&e)}).to_string());
                Ok(StreamOutcome {
                    content: partial.clone(),
                    aborted: true,
                    ..Default::default()
                })
            }
            Some(result) => result,
        };

        match result {
            Ok(StreamOutcome { content, usage, .. }) if !content.is_empty() => {
                let mut processed = lore::apply_output_regex(&content, &regex_scripts);
                for token in ["{{user}}", "{{User}}", "{{USER}}"] {
                    processed = processed.replace(token, &user_name);
                }
                for token in ["{{char}}", "{{Char}}", "{{CHAR}}"] {
                    processed = processed.replace(token, &char_name);
                }
                if let Err(e) = st2.hub.commit_chat_turn(
                    &active_chat,
                    &card_key,
                    &input,
                    &processed,
                    expected_last_id,
                    req.regenerate,
                ) {
                    let _ = tx.send(json!({"error":format!("保存对话失败：{e:#}")}).to_string());
                    let _ = tx.send("[DONE]".into());
                    return;
                }
                let _ =
                    tx.send(json!({"processed": processed, "raw_content": content}).to_string());
                if let Some(u) = usage {
                    let _ = tx.send(json!({ "usage": u }).to_string());
                }

                if !connection_settings(&st2).summary_model.trim().is_empty() {
                    let st3 = st2.clone();
                    let cn = card_key.clone();
                    let chat_for_summary = active_chat.clone();
                    tokio::spawn(async move {
                        let r = memory_service::summarize_card(&st3, &cn, &chat_for_summary, false)
                            .await;
                        match r {
                            Ok(memory_service::SummaryOutcome::Completed(s)) => {
                                eprintln!("[summarize] {cn}: 自动提取 -> {s}");
                                // 前情提要：为空或已落后 24 条以上才重压，避免每轮都占主模型
                                let need_recap = {
                                    let meta = st3
                                        .hub
                                        .with_chat(&chat_for_summary, |c| c.meta())
                                        .ok()
                                        .flatten();
                                    let empty = meta
                                        .as_ref()
                                        .map(|m| m.summary.trim().is_empty())
                                        .unwrap_or(true);
                                    let upto: i64 = {
                                        let mem =
                                            st3.memory.lock().unwrap_or_else(|e| e.into_inner());
                                        mem.get_setting(&format!("recap_upto:{chat_for_summary}"))
                                            .ok()
                                            .flatten()
                                            .and_then(|v| v.parse().ok())
                                            .unwrap_or(0)
                                    };
                                    let last = st3
                                        .hub
                                        .with_chat(&chat_for_summary, |c| c.last_message_id())
                                        .unwrap_or(0);
                                    empty || last - upto >= 24
                                };
                                if need_recap {
                                    match crate::services::summarize::rebuild_recap(
                                        &st3,
                                        &cn,
                                        &chat_for_summary,
                                    )
                                    .await
                                    {
                                        Ok(recap) => eprintln!(
                                            "[recap] {cn}: 更新 -> {}",
                                            recap.chars().take(40).collect::<String>()
                                        ),
                                        Err(e) => {
                                            eprintln!("[recap] {cn}: 更新失败(已跳过): {e:#}")
                                        }
                                    }
                                }
                            }
                            Ok(memory_service::SummaryOutcome::Disabled)
                            | Ok(memory_service::SummaryOutcome::Busy)
                            | Ok(memory_service::SummaryOutcome::Skipped) => {}
                            Err(e) => eprintln!("[summarize] {cn}: 提取失败(已跳过): {e:#}"),
                        }
                    });
                }
            }
            Ok(_) => {
                let _ = tx.send(json!({ "error": "空回复" }).to_string());
            }
            Err(e) => {
                let _ = tx.send(json!({ "error": generation_error_message(&e) }).to_string());
            }
        }
        let _ = tx.send("[DONE]".into());
    });

    let on_close = move || {
        client_aborted_for_close.store(true, Ordering::Relaxed);
    };
    let stream = unfold_rx(rx, Some(Box::new(on_close)));
    Sse::new(stream)
}

pub async fn list_chats(
    State(st): State<ServerState>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<serde_json::Value> {
    let card = q.get("card").map(|s| st.card_key(s));
    let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
    match mem.list_chats(card.as_deref()) {
        Ok(v) => Json(json!(v)),
        Err(e) => Json(json!({"error": format!("{e:#}")})),
    }
}

pub async fn create_chat(
    State(st): State<ServerState>,
    Json(req): Json<CreateChatRequest>,
) -> Json<serde_json::Value> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let card = match st.find_card(&req.card) {
        Ok(v) => v,
        Err(e) => return Json(json!({"error": format!("{e:#}")})),
    };
    let id = format!(
        "chat-{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let title = if req.title.trim().is_empty() {
        "新对话"
    } else {
        req.title.trim()
    };
    let created = st.hub.create_chat(&id, &card.id, title);
    match created {
        Ok(chat) => {
            // Markdown 目录用卡名而不是哈希 id，便于直接翻看
            let _ = st.hub.remember_card_label(&card.id, &card.name);
            if !card.first_mes.trim().is_empty() {
                let mut first = card.first_mes.clone();
                for token in ["{{user}}", "{{User}}", "{{USER}}"] {
                    first = first.replace(token, DEFAULT_USER_NAME);
                }
                for token in ["{{char}}", "{{Char}}", "{{CHAR}}"] {
                    first = first.replace(token, &card.name);
                }
                let _ = st.hub.add_chat_message(&id, &card.id, "assistant", &first);
            }
            Json(json!(chat))
        }
        Err(e) => Json(json!({"error": format!("{e:#}")})),
    }
}

pub async fn rename_chat(
    State(st): State<ServerState>,
    Path(id): Path<String>,
    Json(req): Json<RenameChatRequest>,
) -> Json<serde_json::Value> {
    if req.title.trim().is_empty() {
        return Json(json!({"error":"标题不能为空"}));
    }
    match st.hub.rename_chat(&id, req.title.trim()) {
        Ok(n) => Json(json!({"ok": n > 0})),
        Err(e) => Json(json!({"error":format!("{e:#}")})),
    }
}

pub async fn delete_chat(
    State(st): State<ServerState>,
    Path(id): Path<String>,
) -> Json<serde_json::Value> {
    match st.hub.delete_chat(&id) {
        Ok(n) => Json(json!({"ok": n > 0})),
        Err(e) => Json(json!({"error":format!("{e:#}")})),
    }
}

/// 从角色卡的 mes_example 里取出第一段示例对话，转成 few-shot 消息。
/// ST 约定：示例以 `<START>` 分段，行首用 `{{char}}:` / `{{user}}:` 区分说话人。
fn example_messages(card: &zhuo_card::Card, user_name: &str) -> Vec<zhuo_llm::Msg> {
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
        out.push(zhuo_llm::Msg::new(role, content));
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

/// 预热：打开会话时把主模型先读进显存，免得第一条消息干等二十秒。
/// 只发一个两字请求，结果丢弃；失败无所谓（比如服务没开）。
pub async fn warmup(State(st): State<ServerState>) -> Json<serde_json::Value> {
    let connection = connection_settings(&st);
    if connection.provider != "ollama" {
        return Json(json!({ "ok": false, "skipped": "only ollama needs warmup" }));
    }
    let native = uses_native_ollama(&connection, st.ollama_native);
    let base = api_base_url(&connection, native);
    let model = connection.model.clone();
    let reported = model.clone();
    tokio::spawn(async move {
        let cfg = StreamConfig {
            base_url: base.as_str(),
            api_key: connection.api_key.as_str(),
            model: model.as_str(),
            include_usage: false,
            dump_path: None,
            response_format: None,
            temperature: Some(0.0),
            max_tokens: Some(1),
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            repetition_penalty: None,
            num_gpu: connection.num_gpu,
            ollama_native: native,
            keep_alive: Some("30m"),
            stop: None,
            think: (connection.provider == "ollama").then_some(false),
        };
        let _ = zhuo_llm::stream_chat_ex(&cfg, &[zhuo_llm::Msg::user("hi")], |_| true).await;
    });
    Json(json!({ "ok": true, "model": reported }))
}

#[cfg(test)]
mod example_tests {
    use super::example_messages;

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
