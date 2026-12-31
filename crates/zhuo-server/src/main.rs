//! zhuo-server：axum 后端，对接 React 前端与本地 Ollama。
//!
//! 连接配置只有一个来源：`config::connection_settings()`，优先级
//! **网页设置面板 > 环境变量 > 内置默认**（某字段面板没填过才吃环境变量）。
//! 面板里的值存在全局库的 `connection` 设置项。
//! 连接相关环境变量（可选，全部可由面板覆盖）：
//!   ZHUO_API_BASE   OpenAI 兼容地址（如 http://127.0.0.1:11434/v1）
//!   ZHUO_API_KEY    接口 key（Ollama 随便填）
//!   ZHUO_MODEL      主聊天模型名（不设则留空，前端显示「未配置模型」）
//!   ZHUO_SUMMARY_MODEL 记忆提取模型名（不设 = 跟随主模型，不额外加载权重）
//!   ZHUO_MAIN_NUM_GPU  主模型 GPU 层数
//! 其余环境变量只影响运行参数（全部可选）：
//!   ZHUO_CARDS_DIR  角色卡目录（默认 examples/）
//!   ZHUO_WORLD      世界设定 JSON（默认 examples/world.json）
//!   ZHUO_DB         SQLite 记忆库路径（默认 zhuo.db，蓝图低配轨）
//!   ZHUO_PORT       监听端口（默认 1120）
//!   ZHUO_NO_USAGE=1 不请求 stream_options.include_usage
//!   ZHUO_DIST       前端产物目录（默认找 ./dist 或 exe 同级 dist；找到就直接托管）
//!   ZHUO_INJECT_RETRIEVAL 检索块注入开关（**默认关**；设 1/true/on/yes 才每轮都注入检索块，
//!                      不设则只在 needs_context 命中的轮次注入 = 与开关引入前一致）

mod config;
mod history_formatter;
mod logging;
mod lore_injector;
mod metrics;
mod prompt;
mod providers;
mod replay;
mod routes;
pub mod services;
mod state;
mod static_files;
mod system_prompt;

#[cfg(test)]
mod assembly_injection;

#[cfg(test)]
mod assembly_replay;

#[cfg(test)]
mod backup_e2e;

#[cfg(test)]
mod contract_tests;

#[cfg(test)]
mod injection_measure;

#[cfg(test)]
mod memory_eval;

#[cfg(test)]
mod prompt_tests;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{middleware, Router};
use std::future::IntoFuture;

/// 允许跨域的来源：前端可能跑在 Vite（3020），也可能由本服务自己托管（同端口）。
#[derive(Clone)]
struct CorsAllow {
    origins: Vec<String>,
}

impl CorsAllow {
    fn for_port(port: u16) -> Self {
        Self {
            origins: vec![
                "http://localhost:3020".to_string(),
                "http://127.0.0.1:3020".to_string(),
                format!("http://localhost:{port}"),
                format!("http://127.0.0.1:{port}"),
            ],
        }
    }

    fn header(&self, origin: &str) -> Option<HeaderValue> {
        self.origins
            .iter()
            .any(|allowed| allowed == origin)
            .then(|| HeaderValue::from_str(origin).expect("known origins are valid header values"))
    }
}

/// 手写 CORS（不引 tower-http，尊重「能自己写 50 行就不引依赖」红线）。
/// - 带 Origin 且不是白名单：直接 403，连预检也不放行（拒绝其他任何源）；
/// - 带白名单 Origin：只回该具体源 + Vary: Origin，不再用通配符；
/// - 不带 Origin：同源 GET / 健康检查 / 本地脚本，按同源请求放行且不追加 CORS 头。
async fn cors(State(allow): State<CorsAllow>, req: Request<Body>, next: Next) -> Response {
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let allowed_origin = origin.as_deref().and_then(|o| allow.header(o));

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
    let dist = static_files::locate();

    logging::init();
    routes::mark_started();
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "酌 / zhuo-server 启动");
    let configured = !connection.base_url.trim().is_empty() && !connection.model.trim().is_empty();
    if configured {
        tracing::info!(endpoint = %connection.base_url, model = %connection.model, "推理服务");
    } else {
        tracing::warn!("推理服务尚未配置，请在设置面板中连接");
    }
    tracing::info!(dir = %st.cards_dir.display(), "角色卡目录");
    tracing::info!(
        source = %crate::config::config_source(&st),
        "配置来源（面板 > 环境变量 > 内置默认）"
    );
    tracing::info!(
        dir = %st.layout.root().display(),
        "数据目录（global 全局库 + chats/<会话>/chat.db）"
    );
    tracing::info!(
        db = %st.layout.global_db().display(),
        "全局库（设置 / 会话索引 / 长期记忆 / 世界书）"
    );
    if !connection.extraction_model().is_empty() {
        tracing::info!(
            model = connection.extraction_model(),
            separate = connection.extraction_is_separate(),
            rounds = st.summary_rounds,
            "提取模型（留空跟随主模型；按未处理消息轮数自动总结）"
        );
    } else {
        tracing::warn!("提取模型未启用：主模型也没配，先在设置面板选一个模型");
    }
    tracing::info!(
        main = connection.num_gpu.map_or_else(
            || format!("未设置（回落 {} 层）", crate::config::DEFAULT_NUM_GPU),
            |n| n.to_string()
        ),
        summary = connection
            .extraction_num_gpu()
            .map_or_else(|| "跟随主模型".to_string(), |n| n.to_string()),
        "GPU 分流 num_gpu"
    );
    if configured {
        tracing::info!(
            channel = if st.ollama_native {
                "Ollama 原生 /api/chat（options.num_gpu 生效）"
            } else {
                "OpenAI 兼容 /v1/chat/completions"
            },
            "推理通道"
        );
    }

    // 没找到 dist 时 fallback 仍会回 "/" 的健康检查 JSON，行为与旧版一致。
    let spa_root = dist.clone();
    let app =
        Router::new()
            .route("/api/health", get(routes::health))
            .route("/metrics", get(routes::metrics))
            .route("/api/ps", get(routes::connection::ollama_ps))
            .route("/api/cards", get(routes::cards).post(routes::create_card))
            .route("/api/cards/import", post(routes::import_card))
            .route("/api/cards/import-many", post(routes::import_cards))
            .route("/api/cards/:id", axum::routing::delete(routes::delete_card))
            .route("/api/cards/:id/export", get(routes::export_card))
            .route(
                "/api/cards/:id/overrides",
                get(routes::get_overrides).put(routes::put_overrides),
            )
            .route("/api/ollama/tags", get(routes::ollama_tags))
            .route("/api/connection/models", post(routes::connection_models))
            .route(
                "/api/connection/book",
                put(routes::connection::set_book_connection),
            )
            .route("/api/compatibility", get(routes::compatibility))
            .route(
                "/api/compatibility/worldbook",
                post(routes::import_worldbook),
            )
            .route("/api/compatibility/preset", post(routes::import_preset))
            .route("/api/compatibility/regex", post(routes::import_regex))
            .route("/api/compatibility/chat", post(routes::import_chat))
            .route("/api/chat", post(routes::chat::chat))
            .route("/api/warmup", post(routes::warmup))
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
            .route("/api/memories/export", get(routes::memory::export_memories))
            .route("/api/memories/source", get(routes::memory::memory_source))
            .route(
                "/api/memories/restore",
                post(routes::memory::restore_memory),
            )
            .route("/api/injections", get(routes::history::injection_log))
            .route("/api/summarize", post(routes::memory::summarize))
            .route("/api/state", get(routes::get_state).put(routes::set_state))
            .route("/api/vault", get(routes::get_vault).put(routes::set_vault))
            .route("/api/vault/export", post(routes::export_vault))
            .route("/api/vault/rebuild", post(routes::rebuild_vault))
            .route("/api/vault/checkpoint", post(routes::checkpoint_vault))
            .route("/api/vault/reclassify", post(routes::reclassify_vault))
            .route("/api/vault/retag", post(routes::retag_vault))
            .route("/api/vault/entity-probe", post(routes::probe_entities))
            .route("/api/vault/notes", get(routes::list_notes))
            .route("/api/vault/doctor", get(routes::vault::doctor_vault))
            .route("/api/vault/history", post(routes::vault::build_history))
            .route("/api/vault/promote", post(routes::promote_note))
            .route("/api/vault/evolve", post(routes::evolve_notes))
            .route("/api/vault/import", post(routes::import_vault))
            .route("/api/vault/janitor", get(routes::vault::janitor_vault))
            // 兜底：API 之外的一切请求交给静态托管（找不到 dist 就只回健康检查）
            .fallback(move |req: Request<Body>| {
                let root = spa_root.clone();
                async move {
                    static_files::serve(root.as_deref(), req.uri().path(), req.headers()).await
                }
            })
            .layer(middleware::from_fn_with_state(
                CorsAllow::for_port(port),
                cors,
            ))
            // 放最外层：能拿到 CORS 之后的最终状态码，也能给 403 的跨域拒绝打上 id
            .layer(middleware::from_fn(logging::trace_request))
            .with_state(st.clone());

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    match &dist {
        Some(dir) => tracing::info!(dir = %dir.display(), "前端已内置托管（无需 Node）"),
        None => tracing::warn!("未找到 dist/，仅提供 API（开发请用 npm run dev）"),
    }
    tracing::info!(url = %format!("http://127.0.0.1:{port}"), "监听");

    // 启动时顺手同步一次：先把 Markdown 回灌进索引，再清理孤儿目录
    // （顺序反了会把用户手写的书当孤儿清掉，见 routes::vault::startup_sync）
    {
        let bg = st.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            // 扫盘 + 写库都是阻塞 IO：放阻塞池，别占着 worker
            let sync =
                match tokio::task::spawn_blocking(move || routes::vault::startup_sync(&bg)).await {
                    Ok(sync) => sync,
                    Err(e) => {
                        tracing::warn!("[vault] 启动同步任务异常退出: {e}");
                        return;
                    }
                };
            if sync.rebuilt > 0 {
                tracing::info!(chats = sync.rebuilt, "启动同步：已按 Markdown 补回会话索引");
            }
            if !sync.prune.kept.is_empty() {
                tracing::info!(
                    books = sync.prune.kept.len(),
                    "启动同步：无主的书已保留（目录里留了标记说明原因）"
                );
            }
        });
    }
    // F3 开机补账：重启后把积压到门槛的会话排进整理队列，不用等下一轮聊天。
    {
        let bg = st.clone();
        tokio::spawn(async move {
            // 让启动同步先回灌完，账对齐了再补
            tokio::time::sleep(std::time::Duration::from_secs(6)).await;
            crate::services::context::persist::spawn_startup_backlog(bg);
        });
    }

    // 优雅退出：Ctrl+C（Windows 控制台）或 SIGTERM（Unix）。信号一到停止接新连接，
    // 给在途请求最多 8 秒收尾；超时强退——未完成的整理带着 jobs 租约，
    // 下次启动由 startup_sync 认领补账，账不会丢。
    async fn signal_fired() {
        #[cfg(unix)]
        {
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("注册 SIGTERM 失败");
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
    }

    // axum 0.7 的 WithGracefulShutdown 只实现 IntoFuture 不实现 Future：
    // .await 可以，但 pin!/select! 要的是真 Future，得先 .into_future()。
    let serve = axum::serve(listener, app)
        .with_graceful_shutdown(async {
            signal_fired().await;
            tracing::warn!("收到退出信号：停止接新请求，等在途工作收尾（最多 8 秒）");
        })
        .into_future();
    tokio::pin!(serve);

    let force_exit = async {
        signal_fired().await;
        tokio::time::sleep(std::time::Duration::from_secs(8)).await;
        tracing::warn!("等在途工作超 8 秒，强退；未完成的整理留着租约，下次启动认领补账");
    };

    tokio::select! {
        res = &mut serve => match res {
            Ok(()) => tracing::info!("在途工作已收尾，正常退出"),
            Err(e) => return Err(e.into()),
        },
        _ = force_exit => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_local_vite_and_self_origin_only() {
        let allow = CorsAllow::for_port(1120);
        assert!(
            allow.header("http://localhost:3020").is_some(),
            "Vite 开发源应放行"
        );
        assert!(
            allow.header("http://127.0.0.1:3020").is_some(),
            "Vite 开发源应放行"
        );
        assert!(
            allow.header("http://127.0.0.1:1120").is_some(),
            "后端自己托管前端时，同源 POST 会带 Origin，必须放行"
        );
        assert!(
            allow.header("http://localhost:1120").is_some(),
            "同上，localhost 写法"
        );
        assert!(
            allow.header("http://192.168.1.2:3020").is_none(),
            "局域网来源应拒绝"
        );
        assert!(
            allow.header("https://localhost:3020").is_none(),
            "非 http 应拒绝"
        );
        assert!(
            allow.header("http://127.0.0.1:9999").is_none(),
            "其他端口应拒绝"
        );
    }
}
