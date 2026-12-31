//! Markdown 库（原文层）相关接口：查看配置、改路径、导出。
//!
//! 原文用 Markdown 落盘，SQLite 只做可重建的索引缓存。

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use crate::routes::{bad_request, conflict, internal, not_found, ok_json};
use crate::state::ServerState;

#[derive(Deserialize)]
pub struct SetVaultRequest {
    /// 空字符串 = 回到默认位置 <数据根>/vault
    #[serde(default)]
    pub path: String,
}

#[derive(Deserialize)]
pub struct ExportVaultRequest {
    /// 只导出某条会话；留空 = 全库
    #[serde(default)]
    pub chat: String,
}

/// POST /api/vault/reclassify 的入参：一条条目标题 → 目标类目
#[derive(Debug, serde::Deserialize)]
pub struct ReclassifyRequest {
    pub book: String,
    #[serde(default)]
    pub mapping: std::collections::HashMap<String, String>,
}

/// POST /api/vault/entity-probe 的入参
#[derive(Debug, serde::Deserialize)]
pub struct ProbeRequest {
    pub book: String,
    pub query: String,
}

/// GET /api/vault/notes?chat= —— 一条会话的实体笔记及事实行
#[derive(Debug, serde::Deserialize)]
pub struct NotesQuery {
    #[serde(default)]
    pub chat: String,
}

/// POST /api/vault/promote —— 把待确认的一行确认进 `## 记忆`
#[derive(Debug, serde::Deserialize)]
pub struct PromoteRequest {
    #[serde(default)]
    pub chat: String,
    pub category: String,
    pub name: String,
    /// 前端拿回来的原始行，形如 `[身份] 苏菲 担任 恋人 #角色`
    pub line: String,
}

/// 会话 id → 书键（vault 目录名）。空字符串表示找不到。
///
/// 书键是「标题_会话id」，同名会话各自成书，所以这里必须带会话 id。
fn book_of(st: &ServerState, chat: &str) -> String {
    st.hub
        .with_chat(chat, |c| c.meta())
        .ok()
        .flatten()
        .map(|m| zhuo_memory::vault::Vault::book_key(&m.chat_title, chat))
        .unwrap_or_default()
}

fn vault_info(st: &ServerState) -> serde_json::Value {
    let root = st.hub.vault_root();
    // 服务的工作目录可能变，回给前端一律用绝对路径（去掉 Windows 的 \\?\ 前缀）
    let abs = root.canonicalize().unwrap_or_else(|_| {
        std::env::current_dir()
            .map(|cwd| cwd.join(&root))
            .unwrap_or_else(|_| root.clone())
    });
    let abs_text = abs
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();
    let vault = st.hub.vault();
    let scanned = vault.scan().unwrap_or_default();
    let messages: usize = scanned.iter().map(|(_, rows)| rows.len()).sum();
    let chats = st.hub.list_chats(None).map(|v| v.len()).unwrap_or(0);
    let books: Vec<serde_json::Value> = vault
        .list_books()
        .unwrap_or_default()
        .into_iter()
        .map(|(name, count)| json!({ "name": name, "entries": count }))
        .collect();
    json!({
        "path": abs_text,
        "default_path": st.layout.root().join(zhuo_memory::vault::VAULT_DIR).to_string_lossy(),
        "exists": root.is_dir(),
        "files": scanned.len(),
        "messages": messages,
        "chats": chats,
        "books": books,
    })
}

/// 世界书 → 书架条目：标题取第一个触发词，分类留给用户自己整理。
pub fn shelf_entries(book: &zhuo_card::WorldBook) -> Vec<zhuo_memory::vault::BookEntry> {
    book.entries
        .iter()
        .map(|e| {
            let title = e
                .keys
                .first()
                .map(|k| k.trim().to_string())
                .filter(|k| !k.is_empty())
                .unwrap_or_else(|| {
                    e.content
                        .trim()
                        .chars()
                        .take(12)
                        .collect::<String>()
                        .replace('\n', " ")
                });
            zhuo_memory::vault::BookEntry {
                title,
                category: "设定".to_string(),
                keys: e.keys.clone(),
                secondary_keys: e.secondary_keys.clone(),
                content: e.content.clone(),
                constant: e.constant,
                selective: e.selective,
                order: e.order,
                depth: e.scan_depth.map(|d| d as i64),
                enabled: e.enabled,
            }
        })
        .collect()
}

/// 把条目铺进书里：每张角色卡只铺它最近的一条会话，避免同一份世界书复制到所有对话。
/// 返回写入条目数。
pub fn spread_worldbook_to_books(
    st: &ServerState,
    entries: &[zhuo_memory::vault::BookEntry],
) -> usize {
    if entries.is_empty() {
        return 0;
    }
    let Ok(chats) = st.hub.list_chats(None) else {
        return 0;
    };
    let vault = st.hub.vault();
    // 每张卡挑"正文最厚"的那本书：世界设定落到真正在写的那条剧情里
    let mut best: Vec<(String, String, u64)> = Vec::new();
    for chat in chats {
        let key = zhuo_memory::vault::Vault::book_key(&chat.title, &chat.id);
        let size = vault
            .body_file(&key)
            .metadata()
            .map(|m| m.len())
            .unwrap_or(0);
        match best.iter_mut().find(|(card, _, _)| card == &chat.card) {
            Some(slot) if size > slot.2 => {
                slot.1 = key;
                slot.2 = size;
            }
            Some(_) => {}
            None => best.push((chat.card.clone(), key, size)),
        }
    }
    let mut total = 0;
    for (_, key, _) in best {
        total += vault.write_book(&key, entries).unwrap_or_default();
    }
    total
}

/// 导出时顺带把已保存的世界书补进书里。
fn sync_worldbook_to_shelf(st: &ServerState) -> usize {
    let raw = {
        let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
        mem.get_setting("worldbook").ok().flatten()
    };
    let Some(raw) = raw else { return 0 };
    let Ok(book) = serde_json::from_str::<zhuo_card::WorldBook>(&raw) else {
        return 0;
    };
    if book.entries.is_empty() {
        return 0;
    }
    spread_worldbook_to_books(st, &shelf_entries(&book))
}

/// 清理孤儿书：会话已经不在了，库里的目录移进回收站。
///
/// 判定规则在 `StoreHub::prune_orphan_books` 里：**没有归属证据的书一律不删**，
/// 只在目录里留一份说明。这里只做转发。
pub fn prune_orphan_books(st: &ServerState) -> zhuo_memory::PruneReport {
    match st.hub.prune_orphan_books() {
        Ok(report) => report,
        Err(e) => {
            tracing::warn!("[vault] 清理孤儿书失败(已跳过): {e:#}");
            zhuo_memory::PruneReport::default()
        }
    }
}

/// 启动同步的结果。
#[derive(Debug, Clone, Default)]
pub struct StartupSync {
    pub import: zhuo_memory::ImportReport,
    pub prune: zhuo_memory::PruneReport,
    /// OKM 新鲜度体检结果
    pub okm: zhuo_memory::OkmLintReport,
    /// 本次回填成 OKM 格式的老实体笔记数
    pub okm_upgraded: usize,
    /// 索引空了以后从 Markdown 补回的会话数
    pub rebuilt: usize,
}

/// 启动时的同步：**先回灌，再清理**。
///
/// 顺序反了就会删掉用户的东西：老实现是先 prune 再 import，库里还没回灌的
/// 状态一律按「会话已删」处理，Obsidian 里手写的书当场消失。现在先把
/// Markdown 的内容认回索引，认得出的书都保住；实在没主的书只留标记不删。
///
/// 索引整个空了（全局库被删过）时，先按 frontmatter 把会话索引搭回来，
/// 否则回灌认不出任何会话，后面那步清理也就没依据了。
pub fn startup_sync(st: &ServerState) -> StartupSync {
    let mut out = StartupSync::default();
    // F3 开机补账：认领上次进程中断留下的 running 任务（卡超过一小时的回 pending）。
    let res = {
        let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
        mem.reset_stale_extraction_jobs()
    };
    match res {
        Ok(0) => {}
        Ok(n) => tracing::info!(jobs = n, "开机补账：已认领上次中断的整理任务"),
        Err(e) => tracing::warn!("[vault] 认领过期任务失败(已跳过): {e:#}"),
    }
    // 索引空了 = 全局库被删过：先按 Markdown 重建索引
    match st.hub.list_chats(None) {
        Ok(chats) if chats.is_empty() => match st.hub.rebuild_chat_index_from_vault() {
            Ok(report) => {
                out.rebuilt = report.created;
                if report.created > 0 {
                    tracing::info!(
                        chats = report.created,
                        "全局库是空的：已按 Markdown 重建会话索引"
                    );
                }
            }
            Err(e) => tracing::warn!("[vault] 从 Markdown 重建会话索引失败(已跳过): {e:#}"),
        },
        Ok(_) => {}
        Err(e) => tracing::warn!("[vault] 读会话索引失败(已跳过): {e:#}"),
    }
    // 先回灌：Markdown 里改过、加过的正文合并回索引
    // H5：开着增量扫描时只重扫指纹变过的文件（默认关，走全量）。
    let import_result = if crate::state::incremental_import() {
        st.hub.import_from_vault_incremental()
    } else {
        st.hub.import_from_vault()
    };
    match import_result {
        Ok(report) => {
            if report.changed() {
                tracing::info!(
                    inserted = report.inserted,
                    updated = report.updated,
                    files = report.files,
                    "启动回灌完成"
                );
            }
            out.import = report;
        }
        Err(e) => tracing::warn!("[vault] 启动回灌失败(已跳过): {e:#}"),
    }
    // 再清理：这时候索引才是可信的
    out.prune = prune_orphan_books(st);
    if !out.prune.trashed.is_empty() {
        tracing::info!(
            books = out.prune.trashed.len(),
            "启动清理：已删会话的旧目录移进 _回收站"
        );
    }
    // 再回填：老实体笔记缺 date / ai-first / 前置摘要的一次性补齐。
    // 只加不改、幂等，写进用户库的东西多改一个字都是事故。
    match st.hub.vault().upgrade_notes_to_okm() {
        Ok(n) if n > 0 => {
            tracing::info!(
                notes = n,
                "OKM 回填：老实体笔记已补齐 frontmatter 与前置摘要"
            );
            out.okm_upgraded = n;
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("[okm] 回填老笔记失败(已跳过): {e:#}"),
    }
    // 最后体检：笔记里有多少「没写日期的状态断言」。
    // 只报数不改写 —— 自动补日期等于替你编证据。
    match st.hub.okm_lint() {
        Ok(report) => {
            if !report.violations.is_empty() {
                tracing::warn!(
                    checked = report.checked,
                    violations = report.violations.len(),
                    sample = ?report.violations.iter().take(3).collect::<Vec<_>>(),
                    "OKM 体检：有状态事实没盖时间戳（不会自动改，等下一轮状态顶掉或手补）"
                );
            }
            out.okm = report;
        }
        Err(e) => tracing::warn!("[okm] 新鲜度体检失败(已跳过): {e:#}"),
    }
    // C7/C8：图谱开关打开时，开机把没跟上章数的图补一遍（卷账）。
    if crate::config::env_truthy(crate::config::ENV_GRAPH) {
        match st.hub.vault().list_books() {
            Ok(books) => {
                for (book, _) in books {
                    match st.hub.vault().rebuild_graph_if_stale(&book) {
                        Ok(true) => tracing::info!(book, "开机补账：图/卷报告已重建"),
                        Ok(false) => {}
                        Err(e) => tracing::warn!(book, "开机补账：图重建失败(已跳过): {e:#}"),
                    }
                }
            }
            Err(e) => tracing::warn!("[graph] 列书失败(已跳过): {e:#}"),
        }
    }
    // C9：清道夫开关打开时，开机先扫一遍会话库（按四旋钮裁旧历史，书库不动）。
    {
        let (chats, rows) = crate::services::janitor::sweep(st);
        if chats > 0 {
            tracing::info!(chats, rows, "开机补账：清道夫已裁旧历史（书库未动）");
        }
    }
    out
}

/// GET /api/vault —— 当前库位置与规模
pub async fn get_vault(State(st): State<ServerState>) -> Response {
    ok_json(vault_info(&st))
}

/// GET /api/vault/janitor —— 手动扫一遍清道夫（C9），返回这轮裁了多少。
///
/// 开关关着时立即返回 enabled=false；开着时按四旋钮扫一遍全部会话。
pub async fn janitor_vault(State(st): State<ServerState>) -> Response {
    let enabled = crate::config::env_truthy(crate::config::ENV_JANITOR);
    let (chats, rows) = crate::services::janitor::sweep(&st);
    ok_json(json!({
        "enabled": enabled,
        "pruned_chats": chats,
        "pruned_rows": rows,
        "when": crate::config::env_usize_or(crate::config::ENV_JANITOR_WHEN, 4000),
        "keep": crate::config::env_usize_or(crate::config::ENV_JANITOR_KEEP, 2000),
        "min_free": crate::config::env_usize_or(crate::config::ENV_JANITOR_MIN_FREE, 200),
        "protect_secs": crate::config::env_usize_or(crate::config::ENV_JANITOR_PROTECT_SECS, 600),
    }))
}

/// PUT /api/vault { path } —— 切换库位置（空 = 默认）
pub async fn set_vault(
    State(st): State<ServerState>,
    Json(req): Json<SetVaultRequest>,
) -> Response {
    let path = req.path.trim().to_string();
    let stored = if path.is_empty() {
        String::new()
    } else {
        path.clone()
    };
    {
        let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = mem.set_setting("vault_path", &stored) {
            return internal(format!("{e:#}"));
        }
    }
    match st.hub.vault().ensure() {
        Ok(_) => {
            // 换了库位置，新位置上的旧目录也要按新键重排一遍
            if let Err(e) = st.hub.migrate_book_dirs() {
                tracing::warn!("[vault] 切换库位置后迁移书目录失败(已跳过): {e:#}");
            }
            ok_json(json!({"ok": true, "vault": vault_info(&st)}))
        }
        Err(e) => internal(format!("{e:#}")),
    }
}

/// POST /api/vault/import —— 把 Markdown 里改过、加过的正文合并回索引
pub async fn import_vault(State(st): State<ServerState>) -> Response {
    match st.hub.import_from_vault() {
        Ok(report) => ok_json(json!({
            "ok": true,
            "files": report.files,
            "inserted": report.inserted,
            "updated": report.updated,
            "skipped": report.skipped,
            "unmatched": report.unmatched,
            "failed": report.failed,
            "deleted_notes": report.deleted,
            "restored_notes": report.restored,
            "vault": vault_info(&st),
        })),
        Err(e) => internal(format!("{e:#}")),
    }
}

/// POST /api/vault/rebuild —— 从 Markdown 重建索引与长期记忆
///
/// 长期记忆只存在 `zhuo-global.db` 里，库被删了就没了。这个接口是恢复入口：
/// 会话索引、正文、长期记忆都能按盘上的 Markdown 重新搭一遍。
///
/// 重跑是幂等的：同一条事实不会写出两行（唯一索引兜着）。
pub async fn rebuild_vault(State(st): State<ServerState>) -> Response {
    // 全量重建要扫整个库、读每个文件，是阻塞 IO：放阻塞池，别卡住 worker
    let hub = st.hub.clone();
    let report = match tokio::task::spawn_blocking(move || hub.rebuild_from_vault()).await {
        Ok(Ok(report)) => report,
        Ok(Err(e)) => return internal(format!("{e:#}")),
        Err(e) => return internal(format!("重建任务异常退出：{e}")),
    };
    ok_json(json!({
        "ok": true,
        "index": {
            "created": report.index.created,
            "chats": report.index.chats,
            "skipped": report.index.skipped,
        },
        "import": {
            "files": report.import.files,
            "inserted": report.import.inserted,
            "updated": report.import.updated,
            "unmatched": report.import.unmatched,
            "failed": report.import.failed,
        },
        "memories": {
            "books": report.memories.books,
            "inserted": report.memories.inserted,
            "unmatched": report.memories.unmatched,
            "failed": report.memories.failed,
        },
        "chunks": {
            "files": report.chunks.files,
            "chunks": report.chunks.chunks,
            "cards": report.chunks.cards,
            "unmatched": report.chunks.unmatched,
        },
        "vault": vault_info(&st),
    }))
}

/// POST /api/vault/checkpoint —— 把 WAL 里的内容落回主库文件。
///
/// 备份脚本拷的是 `zhuo-global.db` 这一个文件，WAL 里没落盘的数据不在里面。
/// 备份前先调一次这个接口，数据才是完整的。
pub async fn checkpoint_vault(State(st): State<ServerState>) -> Response {
    let hub = st.hub.clone();
    match tokio::task::spawn_blocking(move || hub.global().checkpoint()).await {
        Ok(Ok(())) => ok_json(json!({"ok": true})),
        Ok(Err(e)) => internal(format!("checkpoint 失败：{e:#}")),
        Err(e) => internal(format!("checkpoint 任务异常退出：{e}")),
    }
}

/// POST /api/vault/reclassify { book, mapping: { "标题": "类目" } }
/// 把条目挪到指定类目：只改 frontmatter 的 category/tags 并移动文件，正文与双链不动。
pub async fn reclassify_vault(
    State(st): State<ServerState>,
    Json(req): Json<ReclassifyRequest>,
) -> Response {
    let book = req.book.trim().to_string();
    if book.is_empty() {
        return bad_request("book 不能为空");
    }
    let vault = st.hub.vault();
    let read_vault = vault.clone();
    let read_book_name = book.clone();
    let mut moved = Vec::new();
    let mut kept = Vec::new();
    let mut missing = Vec::new();
    let mut mapping = req.mapping;
    let titles: Vec<String> = mapping.keys().cloned().collect();
    // 一次把整本书的笔记读进来是同步 fs，放阻塞池，别卡 worker
    let existing: std::collections::HashSet<String> =
        match tokio::task::spawn_blocking(move || read_vault.read_book(&read_book_name)).await {
            Ok(Ok(entries)) => entries.into_iter().map(|e| e.title).collect(),
            _ => Default::default(),
        };
    for title in titles {
        let category = match mapping.remove(&title) {
            Some(c) => c.trim().to_string(),
            None => continue,
        };
        if !zhuo_memory::vault::CATEGORIES.contains(&category.as_str()) {
            kept.push(json!({"title": title, "reason": "类目不在五类里"}));
            continue;
        }
        if !existing.contains(&title) {
            missing.push(title);
            continue;
        }
        match vault.move_to_category(&book, &title, &category) {
            Ok(true) => moved.push(json!({"title": title, "category": category})),
            Ok(false) => kept.push(json!({"title": title, "reason": "已是该类目或目标重名"})),
            Err(e) => kept.push(json!({"title": title, "reason": format!("{e:#}")})),
        }
    }
    ok_json(json!({
        "ok": true,
        "moved": moved,
        "skipped": kept,
        "missing": missing,
    }))
}

/// POST /api/vault/retag { book } —— 给老条目补 tags 行，便于 Obsidian 按类目筛
pub async fn retag_vault(
    State(st): State<ServerState>,
    Json(req): Json<ReclassifyRequest>,
) -> Response {
    let book = req.book.trim().to_string();
    if book.is_empty() {
        return bad_request("book 不能为空");
    }
    match st.hub.vault().ensure_tags(&book) {
        Ok(fixed) => ok_json(json!({"ok": true, "fixed": fixed})),
        Err(e) => internal(format!("{e:#}")),
    }
}

/// POST /api/vault/entity-probe { book, query } —— 调试用：看看这句话会注入哪几份实体档案
pub async fn probe_entities(
    State(st): State<ServerState>,
    Json(req): Json<ProbeRequest>,
) -> Response {
    let book = req.book.trim().to_string();
    let query = req.query.trim().to_string();
    if book.is_empty() || query.is_empty() {
        return bad_request("book 与 query 都不能为空");
    }
    let vault = st.hub.vault();
    let block = match tokio::task::spawn_blocking(move || {
        crate::services::lore::entity_block(&vault, &book, &query, 2, 800)
    })
    .await
    {
        Ok(block) => block,
        Err(e) => return internal(format!("实体扫描任务异常退出：{e}")),
    };
    match block {
        Some(block) => ok_json(json!({"ok": true, "block": block})),
        None => ok_json(json!({"ok": true, "block": null, "hint": "没有命中的实体笔记"})),
    }
}

/// GET /api/vault/notes?chat= —— 这本书的实体笔记，按「已确认 / 待确认」分组
///
/// 搬运把事实写进 md，但页面上一直看不见：`/api/memories` 给的是整块提取文本。
/// 这个只读接口补上结构化事实这一层，前端「记忆」面板据此展示和确认。
pub async fn list_notes(
    State(st): State<ServerState>,
    axum::extract::Query(q): axum::extract::Query<NotesQuery>,
) -> Response {
    let book = book_of(&st, q.chat.trim());
    if book.trim().is_empty() {
        return not_found("找不到这条会话").into_response();
    }
    let notes = st.hub.vault().list_entity_notes(&book);
    let pending: usize = notes.iter().map(|n| n.pending.len()).sum();
    ok_json(json!({
        "ok": true,
        "book": book,
        "notes": notes,
        "pending": pending,
    }))
    .into_response()
}

/// GET /api/vault/doctor?chat= — B7 书库体检：纯只读扫描，绝不改任何文件。
pub async fn doctor_vault(
    State(st): State<ServerState>,
    axum::extract::Query(q): axum::extract::Query<NotesQuery>,
) -> Response {
    let book = book_of(&st, q.chat.trim());
    if book.trim().is_empty() {
        return not_found("找不到这条会话").into_response();
    }
    let report = st.hub.vault().doctor(Some(&book));
    ok_json(json!({ "ok": true, "book": book, "report": report })).into_response()
}

#[derive(Debug, serde::Deserialize)]
pub struct HistoryRequest {
    #[serde(default)]
    pub chat: String,
}

/// POST /api/vault/history — B7 手动生成/覆盖 `正史.md`（要求已了线索 ≥3 条）。
pub async fn build_history(
    State(st): State<ServerState>,
    Json(req): Json<HistoryRequest>,
) -> Response {
    let book = book_of(&st, req.chat.trim());
    if book.trim().is_empty() {
        return not_found("找不到这条会话").into_response();
    }
    match crate::services::summarize::recap::generate_history(&st, &book).await {
        Ok(text) => ok_json(json!({ "ok": true, "book": book, "history": text })).into_response(),
        Err(e) => bad_request(format!("{e:#}")).into_response(),
    }
}

/// POST /api/vault/promote —— 确认一条待确认事实
///
/// 走的是 `append_entity_fact`：它内部会先把同正文的待确认行从 `## 待确认`
/// 摘掉，再写进 `## 记忆`，所以这里不需要另写一套搬移逻辑。
pub async fn promote_note(
    State(st): State<ServerState>,
    Json(req): Json<PromoteRequest>,
) -> Response {
    let book = book_of(&st, req.chat.trim());
    if book.trim().is_empty() {
        return not_found("找不到这条会话").into_response();
    }
    let line = req.line.trim();
    if line.is_empty() {
        return bad_request("事实内容为空").into_response();
    }
    match st
        .hub
        .vault()
        .append_entity_fact(&book, req.category.trim(), req.name.trim(), line)
    {
        Ok(true) => ok_json(json!({ "ok": true })).into_response(),
        Ok(false) => conflict("这条已经确认过了").into_response(),
        Err(e) => internal(format!("{e:#}")).into_response(),
    }
}

/// POST /api/vault/evolve —— 让这本书的实体笔记跑一轮「自进化」整理
///
/// 动作全是文本层的确定性整理（合并近义、同槽位纠错、待确认晋升），
/// 每步都写进笔记的 `## 演化` 区，Obsidian 里能直接看到轨迹。
#[derive(Debug, serde::Deserialize)]
pub struct EvolveRequest {
    #[serde(default)]
    pub chat: String,
}

pub async fn evolve_notes(
    State(st): State<ServerState>,
    Json(req): Json<EvolveRequest>,
) -> Response {
    let book = book_of(&st, req.chat.trim());
    if book.trim().is_empty() {
        return not_found("找不到这条会话").into_response();
    }
    let vault = st.hub.vault();
    match tokio::task::spawn_blocking(move || vault.evolve_book(&book)).await {
        Ok(Ok(notes)) => {
            let actions: usize = notes.iter().map(|n| n.actions.len()).sum();
            ok_json(json!({
                "ok": true,
                "notes": notes,
                "actions": actions,
            }))
            .into_response()
        }
        Ok(Err(e)) => internal(format!("{e:#}")).into_response(),
        Err(e) => internal(format!("整理任务异常退出：{e}")).into_response(),
    }
}

/// POST /api/vault/export { chat? } —— 把已有对话写成 Markdown
pub async fn export_vault(
    State(st): State<ServerState>,
    Json(req): Json<ExportVaultRequest>,
) -> Response {
    let chat = req.chat.trim().to_string();
    if chat.is_empty() {
        // 导出前补记卡名，目录才会是「苏菲」而不是哈希 id
        for card in st.list_cards() {
            // 记不下卡名，导出的目录名会回落成哈希 id，用户翻目录时对不上人
            if let Err(e) = st.hub.remember_card_label(&card.id, &card.name) {
                tracing::warn!("[vault] 记录角色显示名失败，目录名可能是 id: {e:#}");
            }
        }
        // 世界书同步进书里
        let shelf_files = sync_worldbook_to_shelf(&st);
        // 导出会重写 Markdown，先给整个库拍一份快照（保留最近 10 份）
        let snapshot = match st.hub.vault().snapshot(10) {
            Ok(path) => path.map(|p| p.to_string_lossy().to_string()),
            Err(e) => {
                tracing::warn!("[vault] 导出前快照失败(继续导出): {e:#}");
                None
            }
        };
        // 已删掉的会话，书也一起收进回收站（没主的书只标记，不删）
        let pruned = prune_orphan_books(&st);
        return match st.hub.export_all_md() {
            Ok((chats, messages)) => ok_json(json!({
                "ok": true,
                "chats": chats,
                "messages": messages,
                "shelf_files": shelf_files,
                "snapshot": snapshot,
                "trashed": pruned.trashed,
                "kept": pruned.kept,
                "vault": vault_info(&st),
            })),
            Err(e) => internal(format!("{e:#}")),
        };
    }
    match st.hub.export_chat_md(&chat) {
        Ok((path, messages)) => ok_json(json!({
            "ok": true,
            "chat": chat,
            "file": path.to_string_lossy(),
            "messages": messages,
            "vault": vault_info(&st),
        })),
        Err(e) => internal(format!("{e:#}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::Arc;
    use zhuo_memory::{Layout, StoreHub};

    /// 落盘的测试实例：库在临时目录里，手写的书、回收站都能验。
    fn temp_state(tag: &str) -> ServerState {
        let mut p = std::env::temp_dir();
        p.push(format!("zhuo_vault_route_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        let layout = Layout::new(p);
        layout.ensure_dirs().unwrap();
        let hub = Arc::new(
            StoreHub::open(layout, Path::new("/nonexistent/zhuo.db")).expect("打开测试库"),
        );
        ServerState::for_test_with_hub(hub)
    }

    /// 用户在 Obsidian 里手写的书，启动同步不能把它当孤儿清掉。
    #[test]
    fn startup_sync_keeps_hand_written_books() {
        let st = temp_state("handwritten");
        st.hub.create_chat("chat-a", "card-1", "甲").unwrap();
        st.hub
            .add_chat_message("chat-a", "card-1", "user", "你好")
            .unwrap();

        // 手写的书：目录里有笔记，但没有会话标记
        let hand = st.hub.vault().book_dir("手写书");
        std::fs::create_dir_all(hand.join("角色")).unwrap();
        let note = hand.join("角色").join("苏菲.md");
        std::fs::write(
            &note,
            "---\ntype: entity\nbook: \"手写书\"\ncategory: \"角色\"\nname: \"苏菲\"\n---\n\n# 苏菲\n\n## 记忆\n\n- [关系] 苏菲 喜欢 咖啡 #角色\n",
        )
        .unwrap();

        let out = startup_sync(&st);
        assert!(note.is_file(), "手写的书不能被当成孤儿删掉");
        assert!(
            out.prune.trashed.is_empty(),
            "没有书该被移进回收站：{:?}",
            out.prune.trashed
        );
        assert!(
            out.prune.kept.iter().any(|k| k == "手写书"),
            "手写的书要留在保留名单里：{:?}",
            out.prune.kept
        );
    }

    /// 全局库被删过（索引空了）时，启动同步要按 Markdown 把会话补回来，
    /// 书也得保住——先清后灌的老顺序会把它们全当孤儿清掉。
    #[test]
    fn startup_sync_rebuilds_a_wiped_index_and_keeps_the_books() {
        let st = temp_state("wiped");
        st.hub.create_chat("chat-a", "card-1", "甲").unwrap();
        st.hub
            .add_chat_message("chat-a", "card-1", "user", "你好")
            .unwrap();
        let book = st.hub.vault().book_dir("甲_chat-a");
        assert!(book.is_dir(), "正文要先落到 Markdown 上");

        // 模拟全局库被删：会话索引空了
        st.hub.global().delete_chat("chat-a").unwrap();
        assert!(st.hub.list_chats(None).unwrap().is_empty());

        let out = startup_sync(&st);
        assert_eq!(out.rebuilt, 1, "索引要按 Markdown 补回来");
        assert!(
            st.hub
                .list_chats(None)
                .unwrap()
                .iter()
                .any(|c| c.id == "chat-a"),
            "重建后会话要重新出现在索引里"
        );
        assert!(book.is_dir(), "书不能被清掉：索引先补回来，清理才有依据");
        assert!(out.prune.trashed.is_empty(), "不该有书被清掉");
    }
}
