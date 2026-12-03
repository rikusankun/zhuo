//! Markdown 库（原文层）相关接口：查看配置、改路径、导出。
//!
//! 原文用 Markdown 落盘，SQLite 只做可重建的索引缓存。

use axum::extract::State;
use axum::Json;
use serde::Deserialize;
use serde_json::json;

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

fn vault_info(st: &ServerState) -> serde_json::Value {
    let root = st.hub.vault_root();
    let vault = st.hub.vault();
    let scanned = vault.scan().unwrap_or_default();
    let messages: usize = scanned.iter().map(|(_, rows)| rows.len()).sum();
    let chats = st.hub.list_chats(None).map(|v| v.len()).unwrap_or(0);
    json!({
        "path": root.to_string_lossy(),
        "default_path": st.layout.root().join(zhuo_memory::vault::VAULT_DIR).to_string_lossy(),
        "exists": root.is_dir(),
        "files": scanned.len(),
        "messages": messages,
        "chats": chats,
    })
}

/// GET /api/vault —— 当前库位置与规模
pub async fn get_vault(State(st): State<ServerState>) -> Json<serde_json::Value> {
    Json(vault_info(&st))
}

/// PUT /api/vault { path } —— 切换库位置（空 = 默认）
pub async fn set_vault(
    State(st): State<ServerState>,
    Json(req): Json<SetVaultRequest>,
) -> Json<serde_json::Value> {
    let path = req.path.trim().to_string();
    let stored = if path.is_empty() {
        String::new()
    } else {
        path.clone()
    };
    {
        let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = mem.set_setting("vault_path", &stored) {
            return Json(json!({"error": format!("{e:#}")}));
        }
    }
    match st.hub.vault().ensure() {
        Ok(_) => Json(json!({"ok": true, "vault": vault_info(&st)})),
        Err(e) => Json(json!({"error": format!("{e:#}")})),
    }
}

/// POST /api/vault/export { chat? } —— 把已有对话写成 Markdown
pub async fn export_vault(
    State(st): State<ServerState>,
    Json(req): Json<ExportVaultRequest>,
) -> Json<serde_json::Value> {
    let chat = req.chat.trim().to_string();
    if chat.is_empty() {
        // 导出前补记卡名，目录才会是「苏菲」而不是哈希 id
        for card in st.list_cards() {
            let _ = st.hub.remember_card_label(&card.id, &card.name);
        }
        return match st.hub.export_all_md() {
            Ok((chats, messages)) => Json(json!({
                "ok": true,
                "chats": chats,
                "messages": messages,
                "vault": vault_info(&st),
            })),
            Err(e) => Json(json!({"error": format!("{e:#}")})),
        };
    }
    match st.hub.export_chat_md(&chat) {
        Ok((path, messages)) => Json(json!({
            "ok": true,
            "chat": chat,
            "file": path.to_string_lossy(),
            "messages": messages,
            "vault": vault_info(&st),
        })),
        Err(e) => Json(json!({"error": format!("{e:#}")})),
    }
}
