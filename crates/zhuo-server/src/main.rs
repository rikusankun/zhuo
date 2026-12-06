//! zhuo-server：axum 后端，对接 React 前端与本地 Ollama。
//!
//! 环境变量（全部可选）：
//!   ZHUO_API_BASE   推理端点（默认 zhuo_llm::DEFAULT_BASE = http://localhost:11434/v1）
//!   ZHUO_API_KEY    API key（默认 "ollama"，Ollama 不校验）
//!   ZHUO_MODEL      模型名
//!   ZHUO_CARDS_DIR  角色卡目录（默认 examples/）
//!   ZHUO_WORLD      世界设定 JSON（默认 examples/world.json）
//!   ZHUO_DB         SQLite 记忆库路径（默认 zhuo.db，蓝图低配轨）
//!   ZHUO_PORT       监听端口（默认 1120）
//!   ZHUO_NO_USAGE=1 不请求 stream_options.include_usage

mod config;
mod history_formatter;
mod lore_injector;
mod prompt;
mod providers;
mod routes;
pub mod services;
mod state;
mod system_prompt;

#[cfg(test)]
mod prompt_tests;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{middleware, Router};

/// 纯 Web 形态下允许的本机 Vite 前端来源。
const ALLOWED_ORIGINS: [&str; 2] = ["http://localhost:3020", "http://127.0.0.1:3020"];

fn allowed_origin_header(origin: &str) -> Option<HeaderValue> {
    ALLOWED_ORIGINS
        .contains(&origin)
        .then(|| HeaderValue::from_str(origin).expect("known origins are valid header values"))
}

/// 手写 CORS（不引 tower-http，尊重「能自己写 50 行就不引依赖」红线）。
/// - 带 Origin 且不是白名单：直接 403，连预检也不放行（拒绝其他任何源）；
/// - 带白名单 Origin：只回该具体源 + Vary: Origin，不再用通配符；
/// - 不带 Origin：同源 GET / 健康检查 / 本地脚本，按同源请求放行且不追加 CORS 头。
async fn cors(req: Request<Body>, next: Next) -> Response {
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let allowed_origin = origin.as_deref().and_then(allowed_origin_header);

    if origin.is_some() && allowed_origin.is_none() {
        return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
    }

    let mut res = if req.method() == Method::OPTIONS {
        StatusCode::OK.into_response()
    } else {
        next.run(req).await
    };
    let h = res.headers_mut();
    if let Some(allowed_origin) = allowed_origin {
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, allowed_origin);
        h.insert(header::VARY, HeaderValue::from_static("Origin"));
    }
    h.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET,POST,PUT,PATCH,DELETE,OPTIONS"),
    );
    h.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Content-Type"),
    );
    res
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let st = state::ServerState::from_env()?;
    let port: u16 = std::env::var("ZHUO_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1120);
    let connection = crate::config::connection_settings(&st);

    println!("酌 / zhuo-server");
    let configured = !connection.base_url.trim().is_empty() && !connection.model.trim().is_empty();
    if configured {
        println!("  推理端点   : {}", connection.base_url);
        println!("  模型       : {}", connection.model);
    } else {
        println!("  推理端点   : 尚未配置推理服务，请在设置面板中连接");
        println!("  模型       : 尚未配置推理服务，请在设置面板中连接");
    }
    println!("  角色卡目录 : {:?}", st.cards_dir);
    println!(
        "  数据目录   : {}（global 全局库 + chats/<会话>/chat.db）",
        st.layout.root().display()
    );
    println!(
        "  全局库     : {}（设置 / 会话索引 / 长期记忆 / 世界书）",
        st.layout.global_db().display()
    );
    if !connection.summary_model.trim().is_empty() {
        println!(
            "  提取模型   : {}（每 {} 条未处理消息自动总结一轮）",
            connection.summary_model, st.summary_rounds
        );
    } else {
        println!("  提取模型   : 未启用（可在设置面板选择记忆提取模型）");
    }
    if configured && std::env::var("ZHUO_MODEL").is_err() && connection.model == "qwen2.5-coder:3b"
    {
        println!("  [提示] 未设置 ZHUO_MODEL，默认 qwen2.5-coder:3b；本机缓存的完整名可用 ollama list 查看");
    }
    println!(
        "  GPU 分流     : 主模型 num_gpu={} / 提取模型 num_gpu={}",
        connection
            .num_gpu
            .map_or_else(|| "自动".to_string(), |n| n.to_string()),
        connection
            .summary_num_gpu
            .map_or_else(|| "未设置（按 0 处理）".to_string(), |n| n.to_string())
    );
    if configured {
        println!(
            "  推理通道     : {}",
            if st.ollama_native {
                "Ollama 原生 /api/chat（options.num_gpu 生效）"
            } else {
                "OpenAI 兼容 /v1/chat/completions"
            }
        );
    } else {
        println!("  推理通道     : 未配置，请先在设置面板中填写服务地址与模型");
    }

    let app = Router::new()
        .route("/", get(routes::index))
        .route("/api/cards", get(routes::cards).post(routes::create_card))
        .route("/api/cards/import", post(routes::import_card))
        .route("/api/cards/:id", axum::routing::delete(routes::delete_card))
        .route("/api/cards/:id/export", get(routes::export_card))
        .route(
            "/api/cards/:id/overrides",
            get(routes::get_overrides).put(routes::put_overrides),
        )
        .route("/api/ollama/tags", get(routes::ollama_tags))
        .route("/api/connection/models", post(routes::connection_models))
        .route("/api/compatibility", get(routes::compatibility))
        .route(
            "/api/compatibility/worldbook",
            post(routes::import_worldbook),
        )
        .route("/api/compatibility/preset", post(routes::import_preset))
        .route("/api/compatibility/regex", post(routes::import_regex))
        .route("/api/chat", post(routes::chat::chat))
        .route("/api/warmup", post(routes::chat::warmup))
        .route(
            "/api/chats",
            get(routes::list_chats).post(routes::create_chat),
        )
        .route(
            "/api/chats/:id",
            axum::routing::patch(routes::rename_chat).delete(routes::delete_chat),
        )
        .route(
            "/api/connection",
            get(routes::get_connection).put(routes::set_connection),
        )
        .route(
            "/api/history",
            get(routes::history).delete(routes::clear_history),
        )
        .route(
            "/api/recap",
            get(routes::history::get_recap).put(routes::history::put_recap),
        )
        .route("/api/recap/rebuild", post(routes::history::rebuild_recap))
        .route(
            "/api/messages/:id",
            axum::routing::patch(routes::history::update_message)
                .delete(routes::history::delete_message),
        )
        .route("/api/reset", post(routes::reset))
        .route(
            "/api/memories",
            post(routes::memory::add_memory).get(routes::memory::search_memories),
        )
        .route(
            "/api/memories/:id",
            axum::routing::delete(routes::memory::delete_memory),
        )
        .route("/api/summarize", post(routes::memory::summarize))
        .route("/api/state", get(routes::get_state).put(routes::set_state))
        .route("/api/vault", get(routes::get_vault).put(routes::set_vault))
        .route("/api/vault/export", post(routes::export_vault))
        .route("/api/vault/reclassify", post(routes::reclassify_vault))
        .route("/api/vault/retag", post(routes::retag_vault))
        .route("/api/vault/entity-probe", post(routes::probe_entities))
        .route("/api/vault/notes", get(routes::list_notes))
        .route("/api/vault/promote", post(routes::promote_note))
        .route("/api/vault/import", post(routes::import_vault))
        .layer(middleware::from_fn(cors))
        .with_state(st.clone());

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    println!("  监听       : http://127.0.0.1:{port}");

    // 启动时顺手清一次：上次删除会话时被 Obsidian 占住、没移走的书
    {
        let bg = st.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            let n = routes::vault::prune_orphan_books(&bg);
            if n > 0 {
                println!("[vault] 启动清理：{n} 本已删会话的旧目录移进 _回收站");
            }
            // 再把 Markdown 里改过、加过的地方补回索引（只增不删）
            match bg.hub.import_from_vault() {
                Ok(report) if report.changed() => println!(
                    "[vault] 启动回灌：新增 {} 条，更新 {} 条（{} 个文件）",
                    report.inserted, report.updated, report.files
                ),
                Ok(_) => {}
                Err(e) => eprintln!("[vault] 启动回灌失败(已跳过): {e:#}"),
            }
        });
    }

    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_only_local_vite_origins() {
        assert!(allowed_origin_header("http://localhost:3020").is_some());
        assert!(allowed_origin_header("http://127.0.0.1:3020").is_some());
        assert!(allowed_origin_header("http://192.168.1.2:3020").is_none());
        assert!(allowed_origin_header("https://localhost:3020").is_none());
    }
}
