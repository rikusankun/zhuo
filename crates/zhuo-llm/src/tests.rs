use super::*;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn sse(data: &[&str]) -> Vec<u8> {
    let mut body = String::new();
    for d in data {
        body.push_str("data: ");
        body.push_str(d);
        body.push_str("\r\n\r\n");
    }
    body.push_str("data: [DONE]\r\n\r\n");
    body.into_bytes()
}

fn delta(s: &str) -> String {
    serde_json::json!({"choices":[{"delta":{"content":s}}]}).to_string()
}

fn tokens(events: &[SseEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            SseEvent::Token(t) => Some(t.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn parser_separates_reasoning_from_content() {
    let frames = [
            serde_json::json!({"choices":[{"delta":{"reasoning_content":"先想"},"finish_reason":null}]})
                .to_string(),
            serde_json::json!({"choices":[{"delta":{"reasoning_content":"再想"},"finish_reason":null}]})
                .to_string(),
            serde_json::json!({"choices":[{"delta":{"content":"你好"},"finish_reason":null}]})
                .to_string(),
            serde_json::json!({"choices":[{"delta":{},"finish_reason":"stop"}]}).to_string(),
        ];
    let mut parser = SseParser::new();
    let refs: Vec<&str> = frames.iter().map(|s| s.as_str()).collect();
    let events = parser.push(&sse(&refs)).unwrap();

    let reasoning: String = events
        .iter()
        .filter_map(|e| match e {
            SseEvent::Reasoning(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(reasoning, "先想再想", "思考不该混进正文");
    assert_eq!(tokens(&events), "你好");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, SseEvent::FinishReason(r) if r == "stop")),
        "结束原因要能读到"
    );
}

#[tokio::test]
async fn reasoning_eating_the_budget_reports_a_clear_error() {
    let frames = [
            serde_json::json!({"choices":[{"delta":{"reasoning_content":"想了很久很久"},"finish_reason":null}]})
                .to_string(),
            serde_json::json!({"choices":[{"delta":{},"finish_reason":"length"}]}).to_string(),
        ];
    let refs: Vec<&str> = frames.iter().map(|s| s.as_str()).collect();
    let base = mock_server(sse(&refs)).await;
    let cfg = StreamConfig {
        base_url: &base,
        api_key: "test-key",
        model: "mock-model",
        include_usage: false,
        dump_path: None,
        response_format: None,
        response_schema: None,
        temperature: None,
        max_tokens: Some(300),
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu: None,
        num_ctx: None,
        think: None,
        ollama_native: false,
        keep_alive: None,
        stop: None,
    };
    let err = stream_chat_ex(&cfg, &[Msg::user("hi")], |_| true)
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("思考"), "{msg}");
    assert!(msg.contains("max_tokens"), "{msg}");
}

#[tokio::test]
async fn empty_content_without_reasoning_is_not_an_error() {
    // 上游直接空终止（不是被截断）：交给上层决定怎么处理，不在这里误报
    let base = mock_server(sse(&[])).await;
    let cfg = StreamConfig {
        base_url: &base,
        api_key: "test-key",
        model: "mock-model",
        include_usage: false,
        dump_path: None,
        response_format: None,
        response_schema: None,
        temperature: None,
        max_tokens: None,
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu: None,
        num_ctx: None,
        think: None,
        ollama_native: false,
        keep_alive: None,
        stop: None,
    };
    let outcome = stream_chat_ex(&cfg, &[Msg::user("hi")], |_| true)
        .await
        .expect("空流不算错误");
    assert!(outcome.content.is_empty());
    assert!(outcome.empty_content_error().is_none());
}

#[test]
fn parser_handles_split_lines_and_utf8() {
    let body = sse(&[&delta("你"), &delta("好"), &delta("，世界")]);
    let mut parser = SseParser::new();
    let mut out = String::new();
    // 逐字节喂入：模拟最极端的 TCP 分包（含中文多字节被切开）
    for b in &body {
        out.push_str(&tokens(&parser.push(&[*b]).unwrap()));
    }
    assert_eq!(out, "你好，世界");
    assert!(parser.done);
}

#[test]
fn parser_handles_chunk_boundaries() {
    let body = sse(&[&delta("A"), &delta("B")]);
    let mid = body.len() / 2;
    let mut parser = SseParser::new();
    let mut out = String::new();
    for part in [&body[..mid], &body[mid..]] {
        out.push_str(&tokens(&parser.push(part).unwrap()));
    }
    assert_eq!(out, "AB");
}

#[test]
fn parser_ignores_non_data_and_broken_json() {
    let body = b": ping\r\n\r\nevent: message\r\ndata: {broken}\r\n\r\ndata: {\"choices\":[{\"delta\":{}}]}\r\n\r\ndata: [DONE]\r\n\r\n";
    let mut parser = SseParser::new();
    let events = parser.push(body).unwrap();
    assert!(tokens(&events).is_empty());
    assert!(parser.done);
}

#[test]
fn parser_accepts_no_space_after_data() {
    let mut parser = SseParser::new();
    let events = parser
        .push(format!("data:{}\n\n", delta("X")).as_bytes())
        .unwrap();
    assert_eq!(tokens(&events), "X");
}

#[test]
fn error_frame_is_an_error() {
    let body = b"data: {\"error\":{\"message\":\"rate limited\",\"type\":\"rate_limit\"}}\r\n\r\n";
    let mut parser = SseParser::new();
    let err = parser.push(body).unwrap_err();
    assert!(err.to_string().contains("rate limited"));
}

#[test]
fn usage_frame_and_string_numbers() {
    let body = b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":\"128\",\"completion_tokens\":7,\"total_tokens\":135}}\r\n\r\ndata: [DONE]\r\n\r\n";
    let mut parser = SseParser::new();
    let events = parser.push(body).unwrap();
    assert!(matches!(
        events.first(),
        Some(SseEvent::Usage(Usage {
            prompt_tokens: Some(128),
            ..
        }))
    ));
    assert_eq!(events.last(), Some(&SseEvent::Done));
}

#[test]
fn usage_frame_reads_reasoning_tokens_from_details_or_top_level() {
    // 真实网关形状：思考数报在 completion_tokens_details 里
    let body = b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":4150,\"completion_tokens\":377,\"total_tokens\":4527,\"completion_tokens_details\":{\"reasoning_tokens\":154}}}\r\n\r\ndata: [DONE]\r\n\r\n";
    let events = SseParser::new().push(body).unwrap();
    assert!(matches!(
        events.first(),
        Some(SseEvent::Usage(Usage {
            reasoning_tokens: Some(154),
            ..
        }))
    ));
    // 有的网关平铺在 usage 顶层
    let body =
        b"data: {\"choices\":[],\"usage\":{\"reasoning_tokens\":31}}\r\n\r\ndata: [DONE]\r\n\r\n";
    let events = SseParser::new().push(body).unwrap();
    assert!(matches!(
        events.first(),
        Some(SseEvent::Usage(Usage {
            reasoning_tokens: Some(31),
            ..
        }))
    ));
}

#[test]
fn empty_content_detected_from_reported_reasoning_tokens_without_reasoning_text() {
    // 网关不下发思考正文、只报数：length 截断 + reasoning_tokens>0 也要认出思考吃光预算
    let outcome = StreamOutcome {
        content: String::new(),
        finish_reason: Some("length".into()),
        usage: Some(Usage {
            completion_tokens: Some(400),
            reasoning_tokens: Some(400),
            ..Default::default()
        }),
        ..Default::default()
    };
    let err = outcome.empty_content_error().expect("应认出思考吃光预算");
    assert!(err.contains("max_tokens"), "{err}");
    assert!(err.contains("400 token"), "{err}");

    // 没截断但光想不说：也要给出可行动的提示，而不是裸「空回复」
    let outcome = StreamOutcome {
        content: String::new(),
        finish_reason: Some("stop".into()),
        usage: Some(Usage {
            completion_tokens: Some(30),
            reasoning_tokens: Some(30),
            ..Default::default()
        }),
        ..Default::default()
    };
    let err = outcome.empty_content_error().expect("应认出只思考没说话");
    assert!(err.contains("重新生成"), "{err}");

    // 没思考证据的空正文不归这类管（交给上层报「空回复」）
    let outcome = StreamOutcome {
        content: String::new(),
        finish_reason: Some("stop".into()),
        ..Default::default()
    };
    assert!(outcome.empty_content_error().is_none());
}

/// 读完整个请求（含 body）再回包，否则过早关闭连接会触发 RST
async fn read_request(sock: &mut tokio::net::TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = sock.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            return buf;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]).to_lowercase();
    let len = headers
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while buf.len() < header_end + len {
        let n = sock.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    buf
}

/// 回包前把完整请求（含 body）记下来，供断言 options.num_gpu 与请求路径。
async fn capture_mock_server(body: Vec<u8>) -> (String, std::sync::Arc<std::sync::Mutex<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let captured = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let sink = captured.clone();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let raw = read_request(&mut sock).await;
        *sink.lock().unwrap() = String::from_utf8_lossy(&raw).to_string();
        let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
        let _ = sock.write_all(head.as_bytes()).await;
        let _ = sock.write_all(&body).await;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            let mut sink = [0u8; 1024];
            loop {
                match sock.read(&mut sink).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        })
        .await;
    });
    (format!("http://{}", addr), captured)
}

fn request_json(captured: &std::sync::Arc<std::sync::Mutex<String>>) -> serde_json::Value {
    let raw = captured.lock().unwrap().clone();
    let body = raw.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
    serde_json::from_str(body).expect("request body is valid JSON")
}

async fn mock_server(body: Vec<u8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let _request = read_request(&mut sock).await;
        let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
        let _ = sock.write_all(head.as_bytes()).await;
        let mid = body.len() / 2;
        let _ = sock.write_all(&body[..mid]).await;
        let _ = sock.write_all(&body[mid..]).await;
        // 等客户端读完并关闭再收连接：直接 shutdown 会因未读数据触发 RST
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            let mut sink = [0u8; 1024];
            loop {
                match sock.read(&mut sink).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        })
        .await;
    });
    format!("http://{}", addr)
}

async fn mock_error_server(body: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let _request = read_request(&mut sock).await;
        let head = format!(
                "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
        let _ = sock.write_all(head.as_bytes()).await;
        let _ = sock.write_all(body.as_bytes()).await;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            let mut sink = [0u8; 1024];
            loop {
                match sock.read(&mut sink).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        })
        .await;
    });
    format!("http://{}", addr)
}

#[tokio::test]
async fn upstream_http_error_includes_response_body() {
    let base = mock_error_server(r#"{"error":"CUDA out of memory"}"#).await;
    let cfg = StreamConfig {
        base_url: &base,
        api_key: "test-key",
        model: "mock-model",
        include_usage: false,
        dump_path: None,
        response_format: None,
        response_schema: None,
        temperature: None,
        max_tokens: None,
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu: Some(99),
        num_ctx: None,
        think: None,
        ollama_native: true,
        keep_alive: None,
        stop: None,
    };
    let err = stream_chat_ex(&cfg, &[Msg::user("hi")], |_| true)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("HTTP 500"), "{err}");
    assert!(err.to_string().contains("CUDA out of memory"), "{err}");
}

#[tokio::test]
async fn stream_chat_against_mock_sse() {
    let base = mock_server(sse(&[&delta("你"), &delta("好")])).await;
    let msgs = vec![Msg::system("sys"), Msg::user("hi")];
    let mut out = String::new();
    stream_chat(&base, "test-key", "mock-model", &msgs, |t| {
        out.push_str(t);
        true
    })
    .await
    .unwrap();
    assert_eq!(out, "你好");
}

#[tokio::test]
async fn stream_chat_ex_collects_usage_and_dumps_bytes() {
    let mut body = format!("data: {}\r\n\r\n", delta("糖葫芦")).into_bytes();
    // usage 帧必须在 [DONE] 之前
    body.extend_from_slice(
            b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":42,\"completion_tokens\":3,\"total_tokens\":45}}\r\n\r\n",
        );
    body.extend_from_slice(b"data: [DONE]\r\n\r\n");
    let base = mock_server(body.clone()).await;
    let mut path = std::env::temp_dir();
    path.push(format!("zhuo_dump_test_{}.sse", std::process::id()));
    let cfg = StreamConfig {
        base_url: &base,
        api_key: "test-key",
        model: "mock-model",
        include_usage: true,
        dump_path: Some(&path),
        response_format: None,
        response_schema: None,
        temperature: None,
        max_tokens: None,
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu: None,
        num_ctx: None,
        think: None,
        ollama_native: false,
        keep_alive: None,
        stop: None,
    };
    let msgs = vec![Msg::user("hi")];
    let out = stream_chat_ex(&cfg, &msgs, |_| true).await.unwrap();
    assert_eq!(out.content, "糖葫芦");
    assert_eq!(out.usage.unwrap().prompt_tokens, Some(42));
    assert_eq!(std::fs::read(&path).unwrap(), body);
    let _ = std::fs::remove_file(&path);
}

/// 慢速 mock：逐字节写入（每字节 yield），用于测试「中断发生在确定的事件边界」
async fn mock_server_slow(body: Vec<u8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let _ = read_request(&mut sock).await;
        let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
        let _ = sock.write_all(head.as_bytes()).await;
        for b in &body {
            let _ = sock.write_all(std::slice::from_ref(b)).await;
            tokio::task::yield_now().await;
        }
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            let mut sink = [0u8; 1024];
            loop {
                match sock.read(&mut sink).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        })
        .await;
    });
    format!("http://{}", addr)
}

/// 用户点「停止生成」：回调返回 false → 立刻断开上游、保留已收内容、不报错
#[tokio::test]
async fn abort_mid_stream_keeps_partial_content() {
    let body = sse(&[&delta("冬"), &delta("堡"), &delta("下"), &delta("雪")]);
    let base = mock_server_slow(body).await;
    let cfg = StreamConfig {
        base_url: &base,
        api_key: "test-key",
        model: "mock-model",
        include_usage: false,
        dump_path: None,
        response_format: None,
        response_schema: None,
        temperature: None,
        max_tokens: None,
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu: None,
        num_ctx: None,
        think: None,
        ollama_native: false,
        keep_alive: None,
        stop: None,
    };
    let msgs = vec![Msg::user("hi")];
    let mut seen = 0usize;
    let out = stream_chat_ex(&cfg, &msgs, |_| {
        seen += 1;
        seen < 2 // 第 2 个 token 时中断
    })
    .await
    .unwrap();
    assert_eq!(
        out.content, "冬堡",
        "中断前已投递的 token 全部保留（含触发中断的那个）"
    );
    assert_eq!(seen, 2, "回调被调用 2 次（第 2 次返回 false）");
    assert!(out.aborted, "aborted 标记为 true");
    assert!(!out.done, "中断的流不算正常收尾");
    assert!(out.usage.is_none(), "中断后不再收 usage");
}

#[test]
fn estimate_tokens_mixes_cjk_and_latin() {
    // 纯中文：每字约 1 token
    assert_eq!(estimate_tokens("冬堡下雪"), 4);
    // 纯拉丁：约每 4 字符 1 token（向上取整）
    assert_eq!(estimate_tokens("hello world"), 3); // 11 非空白字符 -> (11+3)/4 = 3
                                                   // 混合
    let mixed = estimate_tokens("冬堡 hello");
    // 2 个 CJK + 5 个拉丁非空白 -> 2 + (5+3)/4 = 2+2 = 4
    assert_eq!(mixed, 4);
    // 空白不计
    assert_eq!(estimate_tokens("a b c"), 1); // 3 非空白 -> (3+3)/4=1
}

#[test]
fn default_base_points_to_local_ollama() {
    assert_eq!(DEFAULT_BASE, "http://localhost:11434/v1");
    assert_eq!(DEFAULT_API_KEY, "ollama");
}

/// GPU/CPU 分流：原生 /api/chat 请求体必须带 options.num_gpu，且 NDJSON 中文流正确解析
#[tokio::test]
async fn native_channel_sends_num_gpu_and_parses_ndjson() {
    let body = concat!(
            "{\"model\":\"m\",\"message\":{\"role\":\"assistant\",\"content\":\"冬\"},\"done\":false}\n",
            "{\"model\":\"m\",\"message\":{\"role\":\"assistant\",\"content\":\"堡\"},\"done\":false}\n",
            "{\"model\":\"m\",\"done\":true,\"prompt_eval_count\":42,\"eval_count\":2}\n",
        )
        .as_bytes()
        .to_vec();
    let (base, captured) = capture_mock_server(body).await;
    let cfg = StreamConfig {
        base_url: &base,
        api_key: "test-key",
        model: "mock-model",
        include_usage: true,
        dump_path: None,
        response_format: None,
        response_schema: None,
        temperature: Some(0.0),
        max_tokens: Some(64),
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu: Some(0),
        num_ctx: None,
        think: None,
        ollama_native: true,
        keep_alive: None,
        stop: None,
    };
    let out = stream_chat_ex(&cfg, &[Msg::user("hi")], |_| true)
        .await
        .unwrap();
    assert_eq!(out.content, "冬堡");
    assert!(out.done);
    assert_eq!(out.usage.as_ref().unwrap().prompt_tokens, Some(42));
    let raw = captured.lock().unwrap().clone();
    assert!(
        raw.starts_with("POST /api/chat "),
        "必须走 Ollama 原生端点: {raw:?}"
    );
    let req = request_json(&captured);
    assert_eq!(req["options"]["num_gpu"], 0, "GPU 层数原样下发");
    assert_eq!(req["options"]["num_predict"], 64);
    assert_eq!(req["stream"], true);
}

/// num_ctx 必须落在 `options` 里，且和聊天用同一个值。
///
/// 这是「打字后卡 20 多秒」的守门测试：Ollama 一旦发现 num_ctx / num_gpu / keep_alive
/// 和已加载的 runner 不一致，就会卸载重载 18GB 权重。后台提取和聊天只要有一个参数不同，
/// 每轮对话都会付一次重载代价。
#[tokio::test]
async fn native_channel_carries_num_ctx_and_keep_alive() {
    let body = b"{\"model\":\"m\",\"message\":{\"role\":\"assistant\",\"content\":\"ok\"},\"done\":true}\n"
        .to_vec();
    let (base, captured) = capture_mock_server(body).await;
    let cfg = StreamConfig {
        base_url: &base,
        api_key: "test-key",
        model: "mock-model",
        include_usage: false,
        dump_path: None,
        response_format: None,
        response_schema: None,
        temperature: Some(0.0),
        max_tokens: Some(32),
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu: Some(12),
        num_ctx: Some(8192),
        think: Some(false),
        ollama_native: true,
        keep_alive: Some("30m"),
        stop: None,
    };
    stream_chat_ex(&cfg, &[Msg::user("hi")], |_| true)
        .await
        .unwrap();
    let req = request_json(&captured);
    assert_eq!(
        req["options"]["num_ctx"], 8192,
        "上下文长度要下发，否则默认 4096 截断"
    );
    assert_eq!(req["options"]["num_gpu"], 12);
    assert_eq!(req["keep_alive"], "30m", "keep_alive 不同一样会触发重载");
}

/// 关思考必须落在请求体**顶层** `think`，不是 `options.think`。
/// GLM-4.7-Flash / qwen3 是思考模型，思维链会把 num_predict 吃光，
/// `message.content` 返回空串 —— 上层只能看到「卡片不可解析」，日志里没有错误。
#[tokio::test]
async fn native_channel_sends_top_level_think_false() {
    let body = concat!(
        "{\"message\":{\"content\":\"好\"},\"done\":false}\n",
        "{\"done\":true}\n",
    )
    .as_bytes()
    .to_vec();
    let (base, captured) = capture_mock_server(body).await;
    let cfg = StreamConfig {
        base_url: &base,
        api_key: "test-key",
        model: "mock-model",
        include_usage: false,
        dump_path: None,
        response_format: None,
        response_schema: None,
        temperature: None,
        max_tokens: Some(64),
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu: Some(12),
        num_ctx: None,
        think: Some(false),
        ollama_native: true,
        keep_alive: None,
        stop: None,
    };
    stream_chat_ex(&cfg, &[Msg::user("hi")], |_| true)
        .await
        .unwrap();
    let req = request_json(&captured);
    assert_eq!(req["think"], false, "顶层 think:false 才能关掉思维链");
    assert!(
        req["options"].get("think").is_none(),
        "think 不能跑到 options 里，Ollama 不认"
    );
}

/// 不显式指定时不能凭空塞 think 字段：云端 OpenAI 兼容端点对未知参数可能报错。
#[tokio::test]
async fn native_channel_omits_think_when_unset() {
    let body = concat!(
        "{\"message\":{\"content\":\"好\"},\"done\":false}\n",
        "{\"done\":true}\n",
    )
    .as_bytes()
    .to_vec();
    let (base, captured) = capture_mock_server(body).await;
    let cfg = StreamConfig {
        base_url: &base,
        api_key: "test-key",
        model: "mock-model",
        include_usage: false,
        dump_path: None,
        response_format: None,
        response_schema: None,
        temperature: None,
        max_tokens: None,
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu: None,
        num_ctx: None,
        think: None,
        ollama_native: true,
        keep_alive: None,
        stop: None,
    };
    stream_chat_ex(&cfg, &[Msg::user("hi")], |_| true)
        .await
        .unwrap();
    let req = request_json(&captured);
    assert!(req.get("think").is_none(), "没设就不要写字段");
}

/// 原生通道按字节缓冲：中文被逐字节分包也不会切出半个 UTF-8 字符
#[tokio::test]
async fn native_channel_survives_byte_by_byte_utf8_split() {
    let body = concat!(
        "{\"message\":{\"content\":\"糖\"},\"done\":false}\n",
        "{\"message\":{\"content\":\"葫芦\"},\"done\":false}\n",
        "{\"done\":true,\"prompt_eval_count\":7,\"eval_count\":3}\n",
    )
    .as_bytes()
    .to_vec();
    let base = mock_server_slow(body).await;
    let cfg = StreamConfig {
        base_url: &base,
        api_key: "test-key",
        model: "mock-model",
        include_usage: false,
        dump_path: None,
        response_format: None,
        response_schema: None,
        temperature: None,
        max_tokens: None,
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu: Some(99),
        num_ctx: None,
        think: None,
        ollama_native: true,
        keep_alive: None,
        stop: None,
    };
    let out = stream_chat_ex(&cfg, &[Msg::user("hi")], |_| true)
        .await
        .unwrap();
    assert_eq!(out.content, "糖葫芦");
    assert!(out.done);
}

/// 关闭原生通道时，标准 /chat/completions 请求体同样带 options.num_gpu
#[tokio::test]
async fn compat_channel_also_carries_options_num_gpu() {
    let (base, captured) = capture_mock_server(sse(&[&delta("好")])).await;
    let cfg = StreamConfig {
        base_url: &base,
        api_key: "test-key",
        model: "mock-model",
        include_usage: false,
        dump_path: None,
        response_format: None,
        response_schema: None,
        temperature: None,
        max_tokens: None,
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu: Some(99),
        num_ctx: None,
        think: None,
        ollama_native: false,
        keep_alive: None,
        stop: None,
    };
    let out = stream_chat_ex(&cfg, &[Msg::user("hi")], |_| true)
        .await
        .unwrap();
    assert_eq!(out.content, "好");
    let req = request_json(&captured);
    assert_eq!(req["options"]["num_gpu"], 99, "主模型全量上 GPU");
}

#[tokio::test]
async fn first_token_deadline_returns_a_distinct_timeout_error() {
    let body = sse(&[&delta("迟")]);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = read_request(&mut socket).await;
        let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
        let _ = socket.write_all(header.as_bytes()).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = socket.write_all(&body).await;
    });
    let base = format!("http://{addr}");
    let cfg = StreamConfig {
        base_url: &base,
        api_key: "test-key",
        model: "mock-model",
        include_usage: false,
        dump_path: None,
        response_format: None,
        response_schema: None,
        temperature: None,
        max_tokens: None,
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu: None,
        num_ctx: None,
        think: None,
        ollama_native: false,
        keep_alive: None,
        stop: None,
    };
    let error = stream_chat_ex_with_first_token_timeout(
        &cfg,
        &[Msg::user("hi")],
        Some(Duration::from_millis(20)),
        |_| true,
    )
    .await
    .unwrap_err();
    assert_eq!(error.to_string(), FIRST_TOKEN_TIMEOUT_ERROR);
}

/// 首字截止时刻到了，也不影响后面的生成。
///
/// 这条以前靠墙钟赌：mock 服务端写完第一段睡 80ms 再写第二段，客户端首字预算 40ms。
/// 并行跑的时候客户端偶尔抢不到线程，40ms 自己先耗光 → 偶发红（断言变成了
/// 「这台机器当时有多闲」）。现在「截止到了」由测试手动喊
/// （`crate::test_support` 的假时钟），与服务端调度、机器负载都无关。
///
/// 场景没变：第一个 token 在截止时刻之前到，第二个 token 在截止时刻之后到，
/// 后者必须照样读出来。
#[tokio::test(flavor = "current_thread")]
async fn first_token_deadline_does_not_limit_later_generation() {
    // 假时钟：截止时刻由测试推进（生产路径走真计时器，见 crate::test_support）。
    let deadline = crate::test_support::install_deadline_signal();
    // 服务端的「放行」信号：客户端收到第一个 token 才放第二段。
    let release = crate::test_support::Signal::new();
    let body = sse(&[&delta("首"), &delta("尾")]);
    let split = body
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap()
        + 4;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let release_server = release.clone();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = read_request(&mut socket).await;
        let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
        let _ = socket.write_all(header.as_bytes()).await;
        let _ = socket.write_all(&body[..split]).await;
        // 等测试放行：放行时首字预算已经耗尽，第二段是「截止之后」才到的。
        release_server.wait().await;
        let _ = socket.write_all(&body[split..]).await;
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            let mut sink = [0u8; 1024];
            loop {
                match socket.read(&mut sink).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        })
        .await;
    });
    let base = format!("http://{addr}");
    let cfg = StreamConfig {
        base_url: &base,
        api_key: "test-key",
        model: "mock-model",
        include_usage: false,
        dump_path: None,
        response_format: None,
        response_schema: None,
        temperature: None,
        max_tokens: None,
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu: None,
        num_ctx: None,
        think: None,
        ollama_native: false,
        keep_alive: None,
        stop: None,
    };
    let deadline_cb = deadline.clone();
    let release_cb = release.clone();
    let result = stream_chat_ex_with_first_token_timeout(
        &cfg,
        &[Msg::user("hi")],
        Some(Duration::from_millis(40)),
        move |text| {
            if text.contains("首") {
                // 首字到了：此刻宣布「预算耗尽」，同时放行服务端写第二段。
                deadline_cb.fire();
                release_cb.fire();
            }
            true
        },
    )
    .await
    .unwrap();
    assert!(deadline.is_fired(), "首字到了就该宣布预算耗尽");
    assert_eq!(result.content, "首尾");
}

/// 假时钟也得能复现「首字超时报错」：不然上面那条可能变成空断言。
#[tokio::test(flavor = "current_thread")]
async fn manual_deadline_signal_reports_the_first_token_timeout() {
    let deadline = crate::test_support::install_deadline_signal();
    // 服务端收下请求就不吭声：上游一直没吐字。
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = read_request(&mut socket).await;
        let mut sink = [0u8; 1024];
        let _ = tokio::time::timeout(Duration::from_secs(5), socket.read(&mut sink)).await;
    });
    let base = format!("http://{addr}");
    let cfg = StreamConfig {
        base_url: &base,
        api_key: "test-key",
        model: "mock-model",
        include_usage: false,
        dump_path: None,
        response_format: None,
        response_schema: None,
        temperature: None,
        max_tokens: None,
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu: None,
        num_ctx: None,
        think: None,
        ollama_native: false,
        keep_alive: None,
        stop: None,
    };
    // 截止信号先点着：等价于「首字到达之前预算就耗尽了」。
    deadline.fire();
    let error = stream_chat_ex_with_first_token_timeout(
        &cfg,
        &[Msg::user("hi")],
        Some(Duration::from_millis(40)),
        |_| true,
    )
    .await
    .unwrap_err();
    assert_eq!(error.to_string(), FIRST_TOKEN_TIMEOUT_ERROR);
}

/// 兼容通道发送 stop strings：请求体 options.stop 等于传入数组
#[tokio::test]
async fn compat_channel_sends_stop_strings() {
    let (base, captured) = capture_mock_server(sse(&[&delta("好")])).await;
    let stop_strings = vec!["\n旅人:".into(), "\n旅人：".into()];
    let cfg = StreamConfig {
        base_url: &base,
        api_key: "test-key",
        model: "mock-model",
        include_usage: false,
        dump_path: None,
        response_format: None,
        response_schema: None,
        temperature: None,
        max_tokens: None,
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu: None,
        num_ctx: None,
        think: None,
        ollama_native: false,
        keep_alive: None,
        stop: Some(&stop_strings),
    };
    let _ = stream_chat_ex(&cfg, &[Msg::user("hi")], |_| true)
        .await
        .unwrap();
    let req = request_json(&captured);
    let stop = req.get("stop").expect("stop 字段应存在");
    assert_eq!(stop, &serde_json::json!(stop_strings));
}

/// stop = None 时请求体不含 stop 字段
#[tokio::test]
async fn stop_none_omits_field() {
    let (base, captured) = capture_mock_server(sse(&[&delta("好")])).await;
    let cfg = StreamConfig {
        base_url: &base,
        api_key: "test-key",
        model: "mock-model",
        include_usage: false,
        dump_path: None,
        response_format: None,
        response_schema: None,
        temperature: None,
        max_tokens: None,
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu: None,
        num_ctx: None,
        think: None,
        ollama_native: false,
        keep_alive: None,
        stop: None,
    };
    let _ = stream_chat_ex(&cfg, &[Msg::user("hi")], |_| true)
        .await
        .unwrap();
    let req = request_json(&captured);
    assert!(
        !req.as_object().unwrap().contains_key("stop"),
        "stop=None 时不应有 stop 字段: {:?}",
        req
    );
}

/// stop = Some(&[]) 空切片时请求体不含 stop 字段
#[tokio::test]
async fn stop_empty_omits_field() {
    let (base, captured) = capture_mock_server(sse(&[&delta("好")])).await;
    let empty: &[String] = &[];
    let cfg = StreamConfig {
        base_url: &base,
        api_key: "test-key",
        model: "mock-model",
        include_usage: false,
        dump_path: None,
        response_format: None,
        response_schema: None,
        temperature: None,
        max_tokens: None,
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu: None,
        num_ctx: None,
        think: None,
        ollama_native: false,
        keep_alive: None,
        stop: Some(empty),
    };
    let _ = stream_chat_ex(&cfg, &[Msg::user("hi")], |_| true)
        .await
        .unwrap();
    let req = request_json(&captured);
    assert!(
        !req.as_object().unwrap().contains_key("stop"),
        "stop=Some(&[]) 时不应有 stop 字段: {:?}",
        req
    );
}

/// OpenAI 兼容路径：传 6 个 stop strings，请求体只保留前 4 个
#[tokio::test]
async fn compat_channel_truncates_stop_to_four() {
    let (base, captured) = capture_mock_server(sse(&[&delta("好")])).await;
    let stop_strings = vec![
        "a".into(),
        "b".into(),
        "c".into(),
        "d".into(),
        "e".into(),
        "f".into(),
    ];
    let cfg = StreamConfig {
        base_url: &base,
        api_key: "test-key",
        model: "mock-model",
        include_usage: false,
        dump_path: None,
        response_format: None,
        response_schema: None,
        temperature: None,
        max_tokens: None,
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        repetition_penalty: None,
        num_gpu: None,
        num_ctx: None,
        think: None,
        ollama_native: false,
        keep_alive: None,
        stop: Some(&stop_strings),
    };
    let _ = stream_chat_ex(&cfg, &[Msg::user("hi")], |_| true)
        .await
        .unwrap();
    let req = request_json(&captured);
    let stop = req
        .get("stop")
        .expect("stop 字段应存在")
        .as_array()
        .unwrap();
    assert_eq!(
        stop.len(),
        4,
        "OpenAI 兼容层最多 4 个 stop strings: {:?}",
        stop
    );
    assert_eq!(
        stop.as_slice(),
        serde_json::json!(["a", "b", "c", "d"])
            .as_array()
            .unwrap()
            .as_slice()
    );
}

// ---------- P4：三种上游线格式的固定样例 ----------

/// Anthropic Messages 的原始字节流（事件类型 + data 行，原样照抄官方形状）
const ANTHROPIC_SAMPLE: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12}}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"你\"}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"好\"}}\n\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n\n",
);

#[test]
fn anthropic_wire_reads_text_usage_and_stop() {
    let mut parser = crate::wire::VendorParser::new(Wire::Anthropic);
    let events = parser.push(ANTHROPIC_SAMPLE.as_bytes()).unwrap();

    assert_eq!(tokens(&events), "你好", "Anthropic 正文应只取 delta.text");
    assert!(
        events.iter().any(|e| matches!(
            e,
            SseEvent::Usage(Usage {
                prompt_tokens: Some(12),
                completion_tokens: Some(5),
                total_tokens: Some(17),
                ..
            })
        )),
        "prompt token 在 message_start、正文 token 在 message_delta，必须合并成一条用量: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, SseEvent::FinishReason(r) if r == "stop")),
        "end_turn 应归一成 stop"
    );
    assert!(parser.done(), "message_stop 之后应标记结束");
}

#[test]
fn anthropic_wire_survives_byte_by_byte_split() {
    let mut parser = crate::wire::VendorParser::new(Wire::Anthropic);
    let mut out = String::new();
    for b in ANTHROPIC_SAMPLE.as_bytes() {
        out.push_str(&tokens(&parser.push(&[*b]).unwrap()));
    }
    assert_eq!(out, "你好", "逐字节分包（含中文被切开）不该丢字");
}

#[test]
fn anthropic_wire_error_frame_is_an_error() {
    let mut parser = crate::wire::VendorParser::new(Wire::Anthropic);
    let err = parser
        .push(b"event: error\ndata: {\"type\":\"error\",\"error\":{\"message\":\"credit balance is too low\"}}\n\n")
        .unwrap_err();
    assert!(err.to_string().contains("credit balance is too low"));
}

/// Gemini 开 alt=sse 时的形状
const GEMINI_SSE_SAMPLE: &str = concat!(
    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"你\"}],\"role\":\"model\"}}]}\n\n",
    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"好\"}],\"role\":\"model\"}}]}\n\n",
    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":9,\"candidatesTokenCount\":2,\"totalTokenCount\":11}}\n\n",
);

/// 不开 alt=sse 时是一串裸 JSON 对象（被包在数组里），没有 data: 前缀
const GEMINI_BARE_SAMPLE: &str = concat!(
    "[{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"你\"}]}}]}\n",
    ",{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"好\"}]},\"finishReason\":\"MAX_TOKENS\"}]",
    ",\"usageMetadata\":{\"promptTokenCount\":3,\"candidatesTokenCount\":4}}]",
);

#[test]
fn gemini_wire_reads_sse_frames() {
    let mut parser = crate::wire::VendorParser::new(Wire::Gemini);
    let events = parser.push(GEMINI_SSE_SAMPLE.as_bytes()).unwrap();
    assert_eq!(tokens(&events), "你好");
    assert!(
        events.iter().any(|e| matches!(
            e,
            SseEvent::Usage(Usage {
                prompt_tokens: Some(9),
                completion_tokens: Some(2),
                total_tokens: Some(11),
                ..
            })
        )),
        "usageMetadata 要转成统一用量: {events:?}"
    );
    assert!(events
        .iter()
        .any(|e| matches!(e, SseEvent::FinishReason(r) if r == "stop")));
}

#[test]
fn gemini_wire_reads_bare_json_array() {
    let mut parser = crate::wire::VendorParser::new(Wire::Gemini);
    let mut out = String::new();
    let mut finish = None;
    let mut bytes = Vec::new();
    for b in GEMINI_BARE_SAMPLE.as_bytes() {
        bytes.extend_from_slice(&parser.push(&[*b]).unwrap());
    }
    bytes.extend(parser.finish().unwrap());
    for ev in &bytes {
        match ev {
            SseEvent::Token(t) => out.push_str(t),
            SseEvent::FinishReason(r) => finish = Some(r.clone()),
            _ => {}
        }
    }
    assert_eq!(out, "你好", "裸 JSON 对象流也要能切出正文");
    assert_eq!(
        finish.as_deref(),
        Some("length"),
        "MAX_TOKENS 应归一成 length"
    );
}

#[tokio::test]
async fn stream_wire_sends_mapped_request_and_reads_events() {
    // 走真实 HTTP：证明厂商请求也吃的是 stream.rs 里那唯一一段传输循环
    let (base, captured) = capture_mock_server(ANTHROPIC_SAMPLE.as_bytes().to_vec()).await;
    let req = crate::stream::WireRequest {
        url: format!("{base}/v1/messages"),
        headers: vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            ("anthropic-version".to_string(), "2023-06-01".to_string()),
        ],
        body: serde_json::json!({"model":"claude","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"hi"}]}),
        wire: Wire::Anthropic,
        dump_path: None,
        first_token_timeout: Some(Duration::from_secs(10)),
        no_proxy: true,
    };
    let mut got = String::new();
    let outcome = stream_wire(req, |tok| {
        got.push_str(tok);
        true
    })
    .await
    .unwrap();

    assert_eq!(got, "你好");
    assert_eq!(outcome.content, "你好");
    assert_eq!(outcome.usage.and_then(|u| u.total_tokens), Some(17));
    assert!(outcome.done, "收到 message_stop 应视为正常结束");

    let raw = captured.lock().unwrap().clone();
    assert!(raw.starts_with("POST /v1/messages "), "请求路径: {raw}");
    assert!(
        raw.to_lowercase().contains("anthropic-version: 2023-06-01"),
        "厂商头要原样带上: {raw}"
    );
    let body = request_json(&captured);
    assert_eq!(body["model"], "claude");
    assert_eq!(body["stream"], true);
}
