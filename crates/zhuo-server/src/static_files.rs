//! 静态前端托管：找到 `dist/` 就直接吐文件，让发布形态只剩一个 exe。
//!
//! 手写而不是引 `tower-http`，沿用仓库「能自己写 50 行就不引依赖」的红线。
//! 只做四件事：定位 dist、把 URI 映射到文件、按扩展名给 Content-Type、SPA 回退到 index.html。

use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};

/// 定位前端产物目录，优先级：`ZHUO_DIST` > 当前目录 `dist/` > 可执行文件同级 `dist/`。
///
/// 前两条覆盖 `cargo run` 与在仓库根手动跑二进制；第三条让「拷走 exe + dist 文件夹」
/// 这种最土的发布方式也能直接跑。
pub fn locate() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("ZHUO_DIST") {
        let path = PathBuf::from(dir);
        if path.join("index.html").is_file() {
            return Some(path);
        }
    }
    let cwd = PathBuf::from("dist");
    if cwd.join("index.html").is_file() {
        return Some(cwd);
    }
    let beside_exe = std::env::current_exe().ok()?.parent()?.join("dist");
    beside_exe
        .join("index.html")
        .is_file()
        .then_some(beside_exe)
}

/// 处理所有非 API 请求。`root` 为 None 时退化成原来的健康检查行为。
pub async fn serve(root: Option<&Path>, uri_path: &str) -> Response {
    let Some(root) = root else {
        return match uri_path {
            "/" => (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json")],
                r#"{"status":"zhuo-server ok"}"#,
            )
                .into_response(),
            _ => (
                StatusCode::NOT_FOUND,
                "前端产物未构建：先 npm run build，或用 npm run dev 走 Vite",
            )
                .into_response(),
        };
    };

    // 浏览器每次打开页面都会自己探一次图标，dist 里没有就必然 404。
    // 这不是错误，回 204 把日志里的假红点去掉（真要图标就放 dist/favicon.ico）。
    if uri_path == "/favicon.ico" && !root.join("favicon.ico").is_file() {
        return StatusCode::NO_CONTENT.into_response();
    }

    // /api 不该落到这里；真落到了说明是拼错的路由，别拿 index.html 糊过去。
    if uri_path.starts_with("/api") {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }

    let Some(rel) = sanitize(uri_path) else {
        return (StatusCode::BAD_REQUEST, "bad path").into_response();
    };
    let candidate = if rel.as_os_str().is_empty() {
        root.join("index.html")
    } else {
        root.join(&rel)
    };

    if candidate.is_file() {
        return file_response(&candidate, uri_path).await;
    }
    // SPA 回退：没有扩展名的路径交给前端路由，带扩展名的静态资源找不到就 404。
    if rel.extension().is_none() {
        return file_response(&root.join("index.html"), "/index.html").await;
    }
    (StatusCode::NOT_FOUND, "not found").into_response()
}

/// 把 URI 路径变成安全的相对路径：先百分号解码，再拒绝任何 `..` 与非法字符。
fn sanitize(uri_path: &str) -> Option<PathBuf> {
    let decoded = percent_decode(uri_path)?;
    let trimmed = decoded.trim_start_matches('/');
    if trimmed.is_empty() {
        return Some(PathBuf::new());
    }
    let mut out = PathBuf::new();
    for part in trimmed.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        if part.contains('\0') || part.contains('\\') || part.contains(':') {
            return None;
        }
        out.push(part);
    }
    Some(out)
}

/// 只处理 `%XX`，够挡住 `%2e%2e%2f` 这类绕过；非法序列直接判失败。
fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3)?;
            let text = std::str::from_utf8(hex).ok()?;
            out.push(u8::from_str_radix(text, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

async fn file_response(path: &Path, uri_path: &str) -> Response {
    let Ok(body) = tokio::fs::read(path).await else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "read failed").into_response();
    };
    // Vite 产物是带 hash 的，改内容必然改名，可以永久缓存；index.html 必须每次回源。
    let cache = if uri_path.starts_with("/assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let mut res = Response::new(Body::from(body));
    let headers = res.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(mime_for(path)),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    res
}

fn mime_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("html") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") | Some("map") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("wasm") => "application/wasm",
        Some("txt") | Some("md") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_rejects_traversal_and_keeps_normal_paths() {
        let normal: Vec<String> = sanitize("/assets/index-abc.js")
            .expect("正常资源路径必须通过")
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            normal,
            vec!["assets".to_string(), "index-abc.js".to_string()],
            "正常资源路径应原样保留"
        );
        assert!(sanitize("/../etc/passwd").is_none(), "上级目录必须拒绝");
        assert!(
            sanitize("/assets/%2e%2e/%2e%2e/secret").is_none(),
            "百分号编码的穿越必须拒绝"
        );
        assert!(sanitize("/assets/a%00b").is_none(), "NUL 字节必须拒绝");
        assert_eq!(
            sanitize("/").map(|p| p.as_os_str().is_empty()),
            Some(true),
            "根路径映射为空相对路径（即 index.html）"
        );
    }

    #[test]
    fn mime_covers_build_outputs() {
        assert_eq!(mime_for(Path::new("a.html")), "text/html; charset=utf-8");
        assert_eq!(
            mime_for(Path::new("a.js")),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(mime_for(Path::new("a.css")), "text/css; charset=utf-8");
        assert_eq!(mime_for(Path::new("a.unknown")), "application/octet-stream");
    }
}
