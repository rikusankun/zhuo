use axum::extract::{Path, Query, State};
use axum::response::Response;
use axum::Json;
use base64::Engine;
use serde_json::json;

use crate::config::{connection_settings, RegexScript};
use crate::routes::{
    bad_request, conflict, internal, not_found, ok_json, CreateCardRequest, ExportQuery,
    ImportCardRequest, ImportCardsRequest, ImportChatRequest,
};
use crate::services::lore::card_lore_entries;
use crate::state::ServerState;

pub async fn cards(State(st): State<ServerState>) -> Response {
    use crate::prompt::system_prompt;
    let list = st.list_cards();
    ok_json(json!(list
        .iter()
        .map(|c| {
            json!({
                "id": c.id,
                "name": c.name,
                "description": c.description,
                "first_mes": c.first_mes,
                "mes_example": c.mes_example,
                "system": system_prompt(c, ""),
            })
        })
        .collect::<Vec<_>>()))
}

pub async fn create_card(
    State(st): State<ServerState>,
    Json(req): Json<CreateCardRequest>,
) -> Response {
    let name = req.name.trim();
    if name.is_empty() {
        return bad_request("角色名称不能为空");
    }

    let raw = json!({
        "name": name,
        "description": req.description.trim(),
        "first_mes": req.first_mes.trim(),
        "system_prompt": req.system_prompt.trim(),
    });
    let card = match zhuo_card::Card::from_json(raw) {
        Ok(card) => card,
        Err(e) => return internal(format!("角色信息无效：{e:#}")),
    };
    if st.find_card(&card.id).is_ok() {
        return conflict("相同内容的角色已存在，或角色 ID 冲突");
    }
    let path = st.cards_dir.join(format!("{}.json", card.id));
    let bytes = match serde_json::to_vec_pretty(&card.raw) {
        Ok(bytes) => bytes,
        Err(e) => return internal(format!("序列化角色卡失败：{e}")),
    };
    if let Err(e) = std::fs::create_dir_all(&*st.cards_dir) {
        return internal(format!("创建角色卡目录失败：{e}"));
    }
    let mut file = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return conflict("相同内容的角色已存在")
        }
        Err(e) => return internal(format!("保存角色卡失败：{e}")),
    };
    let write_result = std::io::Write::write_all(&mut file, &bytes);
    drop(file);
    if let Err(e) = write_result {
        let mut message = format!("保存角色卡失败：{e}");
        if let Err(remove_error) = std::fs::remove_file(&path) {
            message = format!("{message}；清理不完整文件也失败：{remove_error}");
        }
        return internal(message);
    }

    let result = (|| -> anyhow::Result<()> {
        let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
        let worldbook = match mem.get_setting("worldbook")? {
            Some(raw) => Some(serde_json::from_str::<zhuo_card::WorldBook>(&raw)?),
            None => None,
        };
        let entries = card_lore_entries(&card, &st.world, worldbook.as_ref(), &[], &[], None);
        mem.replace_lore_entries(&card.id, &entries)?;
        Ok(())
    })();
    if let Err(e) = result {
        let mut message = format!("索引角色设定失败：{e:#}");
        if let Err(remove_error) = std::fs::remove_file(&path) {
            message = format!("{message}；清理角色卡文件也失败：{remove_error}");
        }
        return internal(message);
    }

    ok_json(json!({
        "ok": true,
        "card": {
            "id": card.id,
            "name": card.name,
            "description": card.description,
            "first_mes": card.first_mes,
        }
    }))
}

pub async fn delete_card(State(st): State<ServerState>, Path(id): Path<String>) -> Response {
    let card = match st.find_card(&id) {
        Ok(card) if card.id == id => card,
        Ok(_) => return bad_request("删除角色必须使用角色 ID"),
        Err(e) => return internal(format!("{e:#}")),
    };
    let paths = st.card_source_paths(&card.id);
    if paths.is_empty() {
        return not_found("找不到角色卡源文件");
    }
    let Some(_guard) = st.extraction_guard(&card.id) else {
        return conflict("角色正在整理记忆，请稍后再删除");
    };
    let legacy_name = (st
        .list_cards()
        .iter()
        .filter(|candidate| candidate.name == card.name)
        .count()
        == 1)
        .then_some(card.name.as_str());

    let result = (|| -> anyhow::Result<()> {
        let sources = paths
            .iter()
            .map(|path| std::fs::read(path).map(|bytes| (path, bytes)))
            .collect::<std::io::Result<Vec<_>>>()?;
        for (index, (path, _)) in sources.iter().enumerate() {
            if let Err(error) = std::fs::remove_file(path) {
                for (removed, bytes) in &sources[..index] {
                    std::fs::write(removed, bytes)?;
                }
                anyhow::bail!("删除角色卡失败，已恢复文件：{error}");
            }
        }

        // 先清该角色的会话库目录，再清全局数据；任一失败都回滚角色卡文件
        st.hub
            .delete_card_chats(&card.id, legacy_name.unwrap_or(&card.id))
            .map_err(|error| anyhow::anyhow!("删除会话库失败：{error:#}"))?;

        let delete_result = st
            .memory
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .delete_card_data(&card.id, legacy_name);
        if let Err(error) = delete_result {
            for (path, source) in &sources {
                if let Err(restore_error) = std::fs::write(path, source) {
                    anyhow::bail!(
                        "删除角色数据失败：{error:#}；恢复角色卡文件也失败：{restore_error}"
                    );
                }
            }
            return Err(anyhow::anyhow!(
                "删除角色数据失败，角色卡文件已恢复：{error:#}"
            ));
        }
        Ok(())
    })();

    match result {
        Ok(()) => ok_json(json!({"ok":true})),
        Err(e) => internal(format!("{e:#}")),
    }
}

/// 导入一张卡（字节已就位）：写文件 + 建索引。
///
/// 返回 `Ok((card_id, name, created))`；`Err` 是给用户看的一句话。
/// 单张导入与批量导入共用这一段，免得两条路的容错行为慢慢走偏。
fn import_card_bytes(st: &ServerState, bytes: &[u8]) -> Result<(String, String, bool), String> {
    let raw = zhuo_card::parse_card_bytes(bytes).map_err(|e| format!("无法解析角色卡：{e}"))?;
    let card = zhuo_card::Card::from_json(raw).map_err(|e| format!("角色卡字段无效：{e:#}"))?;
    let is_png = bytes.starts_with(b"\x89PNG\r\n\x1a\n");
    if let Ok(existing) = st.find_card(&card.id) {
        if existing.raw != card.raw {
            return Err("角色 ID 冲突，未覆盖已有角色".into());
        }
    }
    let ext = if is_png { "png" } else { "json" };
    let path = st.cards_dir.join(format!("{}.{}", card.id, ext));
    let created = (|| -> std::io::Result<bool> {
        std::fs::create_dir_all(&*st.cards_dir)?;
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if zhuo_card::load_card(&path).is_ok_and(|existing| existing.raw == card.raw) {
                    return Ok(false);
                }
                return Err(e);
            }
            Err(e) => return Err(e),
        };
        let result = std::io::Write::write_all(&mut file, bytes);
        drop(file);
        if let Err(e) = result {
            std::fs::remove_file(&path)?;
            return Err(e);
        }
        Ok(true)
    })()
    .map_err(|e| format!("写角色卡文件失败：{e:#}"))?;

    let index_result = (|| -> anyhow::Result<()> {
        let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
        let worldbook = mem
            .get_setting("worldbook")?
            .map(|raw| serde_json::from_str::<zhuo_card::WorldBook>(&raw))
            .transpose()?;
        let entries = card_lore_entries(&card, &st.world, worldbook.as_ref(), &[], &[], None);
        mem.replace_lore_entries(&card.id, &entries)
    })();
    if let Err(e) = index_result {
        if created {
            let _ = std::fs::remove_file(&path);
        }
        return Err(format!("索引角色设定失败：{e:#}"));
    }
    Ok((card.id, card.name, created))
}

/// 批量导入角色卡：一次拖进来一屋子卡。
///
/// 一张失败不影响其他张——逐张返回结果，前端按条显示。
pub async fn import_cards(
    State(st): State<ServerState>,
    Json(req): Json<ImportCardsRequest>,
) -> Response {
    let mut imported = Vec::new();
    let mut failed = Vec::new();
    let mut created = 0usize;
    for file in req.files {
        let bytes = match base64::engine::general_purpose::STANDARD.decode(file.data.trim()) {
            Ok(v) => v,
            Err(e) => {
                failed.push(
                    json!({"filename": file.filename, "error": format!("不是有效的 Base64：{e}")}),
                );
                continue;
            }
        };
        match import_card_bytes(&st, &bytes) {
            Ok((id, name, is_new)) => {
                if is_new {
                    created += 1;
                }
                imported.push(
                    json!({"filename": file.filename, "id": id, "name": name, "created": is_new}),
                );
            }
            Err(error) => failed.push(json!({"filename": file.filename, "error": error})),
        }
    }
    ok_json(json!({
        "ok": failed.is_empty(),
        "total": imported.len() + failed.len(),
        "created": created,
        "imported": imported,
        "failed": failed,
    }))
}

pub async fn import_card(
    State(st): State<ServerState>,
    Json(req): Json<ImportCardRequest>,
) -> Response {
    let bytes = match base64::engine::general_purpose::STANDARD.decode(req.data.trim()) {
        Ok(v) => v,
        Err(e) => return internal(format!("角色卡不是有效的 Base64：{e}")),
    };
    match import_card_bytes(&st, &bytes) {
        Ok((id, name, _created)) => {
            let card = st.find_card(&id).ok();
            let description = card
                .as_ref()
                .map(|c| c.description.clone())
                .unwrap_or_default();
            let first_mes = card
                .as_ref()
                .map(|c| c.first_mes.clone())
                .unwrap_or_default();
            ok_json(json!({
                "ok": true,
                "card": {"id": id, "name": name, "description": description, "first_mes": first_mes},
                "filename": req.filename
            }))
        }
        Err(e) => {
            if e.contains("冲突") {
                conflict(&e)
            } else {
                internal(e)
            }
        }
    }
}

/// 导入 SillyTavern 的聊天记录（`.jsonl`），变成 zhuo 的一个会话。
///
/// 老用户换过来最疼的就是"历史搬不过来"，所以这条要能承接：
/// 逐条按原顺序写回，系统旁白和空消息跳过并报数（不假装导入成功）。
pub async fn import_chat(
    State(st): State<ServerState>,
    Json(req): Json<ImportChatRequest>,
) -> Response {
    let card = match st.find_card(&req.card) {
        Ok(v) => v,
        Err(_) => return not_found(format!("找不到角色卡：{}", req.card)),
    };
    let bytes = match base64::engine::general_purpose::STANDARD.decode(req.data.trim()) {
        Ok(v) => v,
        Err(e) => return bad_request(format!("聊天记录不是有效的 Base64：{e}")),
    };
    let parsed = match zhuo_card::parse_st_chat_jsonl(&bytes) {
        Ok(v) => v,
        Err(e) => return bad_request(format!("{e}")),
    };

    let title = if !req.title.trim().is_empty() {
        req.title.trim().to_string()
    } else {
        let stem = req
            .filename
            .rsplit('/')
            .next()
            .unwrap_or(&req.filename)
            .trim_end_matches(".jsonl")
            .to_string();
        if stem.is_empty() {
            "导入的聊天".to_string()
        } else {
            stem
        }
    };
    let id = format!(
        "chat-{}-i{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
        parsed.messages.len()
    );
    if let Err(e) = st.hub.create_chat(&id, &card.id, &title) {
        return internal(format!("建会话失败：{e:#}"));
    }
    let _ = st.hub.remember_card_label(&card.id, &card.name);

    let mut written = 0usize;
    for msg in &parsed.messages {
        match st
            .hub
            .add_chat_message(&id, &card.id, msg.role, &msg.content)
        {
            Ok(()) => written += 1,
            Err(e) => {
                // 写到一半失败：把已经写进去的说清楚，别让用户以为全成了
                return internal(format!(
                    "导入中断：已写入 {written} 条后失败（{e:#}）；会话 {} 保留可用",
                    id
                ));
            }
        }
    }
    ok_json(json!({
        "ok": true,
        "chat": {"id": id, "title": title, "card": card.id},
        "messages": written,
        "skipped": parsed.skipped,
        "empty": parsed.empty,
    }))
}

pub async fn export_card(
    State(st): State<ServerState>,
    Path(id): Path<String>,
    Query(q): Query<ExportQuery>,
) -> Response {
    let card = match st.find_card(&id) {
        Ok(c) => c,
        Err(e) => return internal(format!("{e:#}")),
    };
    let v2 = card.to_v2_json();
    if q.format.eq_ignore_ascii_case("png") {
        let Some(path) = st.card_source_path(&card.id) else {
            return not_found("找不到角色卡源文件");
        };
        let source = match std::fs::read(path) {
            Ok(v) => v,
            Err(e) => return internal(format!("{e:#}")),
        };
        if !source.starts_with(b"\x89PNG") {
            return not_found("该角色没有 PNG 源图，请导出 V2 JSON");
        }
        match zhuo_card::write_v2_png(&source, &v2) {
            Ok(bytes) => ok_json(json!({
                "filename": format!("{}.png", card.name),
                "mime": "image/png",
                "data": base64::engine::general_purpose::STANDARD.encode(bytes)
            })),
            Err(e) => internal(format!("{e:#}")),
        }
    } else {
        let bytes = match serde_json::to_vec_pretty(&v2) {
            Ok(v) => v,
            // 以前是 unwrap_or_default()：序列化失败会导出一份空文件，用户拿到手才发现
            Err(e) => return internal(format!("导出角色卡失败：{e}")),
        };
        ok_json(json!({
            "filename": format!("{}.json", card.name),
            "mime": "application/json",
            "data": base64::engine::general_purpose::STANDARD.encode(bytes)
        }))
    }
}

pub async fn import_worldbook(
    State(st): State<ServerState>,
    Json(req): Json<ImportCardRequest>,
) -> Response {
    let bytes = match base64::engine::general_purpose::STANDARD.decode(req.data.trim()) {
        Ok(v) => v,
        Err(e) => return internal(format!("{e:#}")),
    };
    let book = match zhuo_card::parse_world_book_bytes(&bytes) {
        Ok(v) => v,
        Err(e) => return internal(format!("{e:#}")),
    };
    // 这里写的是设置表里的世界书，序列化失败就等于把整本世界书清空，绝不能吞
    let raw = match serde_json::to_string(&book) {
        Ok(v) => v,
        Err(e) => return internal(format!("世界书序列化失败：{e}")),
    };
    let count = book.entries.len();
    let shelf = crate::routes::vault::shelf_entries(&book);
    let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
    match mem.set_setting("worldbook", &raw) {
        Ok(()) => {
            for card in st.list_cards() {
                let entries = card_lore_entries(&card, &st.world, Some(&book), &[], &[], None);
                if let Err(e) = mem.replace_lore_entries(&card.id, &entries) {
                    return internal(format!("保存世界书索引失败：{e:#}"));
                }
            }
            drop(mem);
            // 一个对话 = 一本书：只铺进每张卡最近的那条会话，不复制到所有会话
            let shelf_files = crate::routes::vault::spread_worldbook_to_books(&st, &shelf);
            ok_json(json!({"ok":true,"name":book.name,"entries":count,"shelf_files":shelf_files}))
        }
        Err(e) => internal(format!("{e:#}")),
    }
}

pub async fn import_preset(
    State(st): State<ServerState>,
    Json(req): Json<ImportCardRequest>,
) -> Response {
    let bytes = match base64::engine::general_purpose::STANDARD.decode(req.data.trim()) {
        Ok(v) => v,
        Err(e) => return internal(format!("{e:#}")),
    };
    let v: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return internal(format!("预设 JSON 无效：{e}")),
    };
    let mut cfg = connection_settings(&st);
    if let Some(n) = v.get("temperature").and_then(serde_json::Value::as_f64) {
        cfg.temperature = n as f32
    }
    if let Some(n) = v.get("top_p").and_then(serde_json::Value::as_f64) {
        cfg.top_p = n as f32
    }
    if let Some(n) = v
        .get("frequency_penalty")
        .and_then(serde_json::Value::as_f64)
    {
        cfg.frequency_penalty = n as f32
    }
    if let Some(n) = v
        .get("presence_penalty")
        .and_then(serde_json::Value::as_f64)
    {
        cfg.presence_penalty = n as f32
    }
    if let Some(n) = v
        .get("repetition_penalty")
        .or_else(|| v.get("rep_pen"))
        .and_then(serde_json::Value::as_f64)
    {
        cfg.repetition_penalty = n as f32
    }
    if let Some(n) = v
        .get("openai_max_tokens")
        .or_else(|| v.get("max_tokens"))
        .and_then(serde_json::Value::as_u64)
    {
        cfg.max_tokens = n.clamp(1, 32768) as u32
    }
    if let Some(m) = v
        .get("openai_model")
        .or_else(|| v.get("custom_model"))
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
    {
        cfg.model = m.into()
    }
    let result = super::connection::set_connection(State(st.clone()), Json(cfg)).await;
    if !result.status().is_success() {
        return result;
    }
    let mut response = super::connection::connection_view(&st);
    response["ok"] = json!(true);
    ok_json(response)
}

pub async fn import_regex(
    State(st): State<ServerState>,
    Json(req): Json<ImportCardRequest>,
) -> Response {
    let bytes = match base64::engine::general_purpose::STANDARD.decode(req.data.trim()) {
        Ok(v) => v,
        Err(e) => return internal(format!("{e:#}")),
    };
    let value: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return internal(format!("Regex JSON 无效：{e}")),
    };
    let scripts: Vec<RegexScript> = if value.is_array() {
        serde_json::from_value(value).unwrap_or_default()
    } else {
        serde_json::from_value(value)
            .map(|v| vec![v])
            .unwrap_or_default()
    };
    if scripts.is_empty() {
        return not_found("未找到有效的 ST Regex 脚本");
    }
    let Ok(payload) = serde_json::to_string(&scripts) else {
        return bad_request("正则脚本序列化失败");
    };
    let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
    match mem.set_setting("regex_scripts", &payload) {
        Ok(()) => ok_json(json!({"ok":true,"scripts":scripts})),
        Err(e) => internal(format!("{e:#}")),
    }
}

fn overrides_key(id: &str) -> String {
    format!("card_overrides:{id}")
}

/// GET /api/cards/:id/overrides —— 角色补充设定（不动角色卡文件本身）。
pub async fn get_overrides(State(st): State<ServerState>, Path(id): Path<String>) -> Response {
    let card = match st.find_card(&id) {
        Ok(card) => card,
        Err(e) => return internal(format!("{e:#}")),
    };
    let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
    let parsed = mem
        .get_setting(&overrides_key(&card.id))
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .unwrap_or_else(|| json!({}));
    ok_json(parsed)
}

/// PUT /api/cards/:id/overrides
pub async fn put_overrides(
    State(st): State<ServerState>,
    Path(id): Path<String>,
    Json(v): Json<serde_json::Value>,
) -> Response {
    let card = match st.find_card(&id) {
        Ok(card) => card,
        Err(e) => return internal(format!("{e:#}")),
    };
    let text = |key: &str| {
        v.get(key)
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let clean = json!({
        "mes_example": text("mes_example"),
        "system_prompt": text("system_prompt"),
        "post_history": text("post_history"),
        "description": text("description"),
    });
    let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
    match mem.set_setting(&overrides_key(&card.id), &clean.to_string()) {
        Ok(()) => ok_json(json!({"ok": true})),
        Err(e) => internal(format!("{e:#}")),
    }
}
