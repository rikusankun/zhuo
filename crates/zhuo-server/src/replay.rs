//! E6 断线可续：每轮对话的 SSE 事件按序留在内存里，
//! 断线重连时客户端带 `Last-Event-ID`（格式 `轮次:序号`），
//! 服务端把断点之后的内容接着补发完。
//!
//! 只存「最近一轮」：新的一轮开始，旧轮作废——续传场景本来就只有
//! 「这一轮还没拿到手」这一种。进程重启后缓冲没了，客户端会收到
//! 「没找到可续内容」，重发消息即可，账在盘上不会丢。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::response::sse::Event;
use futures_util::stream::Stream;
use std::convert::Infallible;

/// 每轮最多缓存的事件数：一条回复按 8 token/事件算，这够 3 万 token 的回复。
/// 超了就不再可续，宁可报「内容过长」也不无上限吃内存。
const MAX_EVENTS: usize = 4000;

struct TurnReplay {
    /// 这轮的轮次号：换轮之后旧轮作废，防串轮
    turn: u64,
    /// 事件体，按下发顺序
    events: Vec<String>,
    /// 生成任务是否已收尾（发送端已关）
    done: bool,
    /// 事件数超上限：这轮不可续
    truncated: bool,
}

struct ReplayBuffer {
    turns: Mutex<HashMap<String, TurnReplay>>,
    next_turn: Mutex<HashMap<String, u64>>,
}

static BUFFER: OnceLock<ReplayBuffer> = OnceLock::new();

fn buffer() -> &'static ReplayBuffer {
    BUFFER.get_or_init(|| ReplayBuffer {
        turns: Mutex::new(HashMap::new()),
        next_turn: Mutex::new(HashMap::new()),
    })
}

/// 一轮流式回复的句柄：`begin` 拿，流结束 `mark_done` 还。
#[derive(Clone)]
pub struct ReplayHandle {
    chat_id: String,
    turn: u64,
}

impl ReplayHandle {
    pub fn turn(&self) -> u64 {
        self.turn
    }
}

/// 开一轮新的缓冲：同一条对话旧轮作废，返回这轮的句柄。
pub fn begin(chat_id: &str) -> ReplayHandle {
    let b = buffer();
    let turn = {
        let mut next = b.next_turn.lock().unwrap_or_else(|e| e.into_inner());
        let n = next.entry(chat_id.to_string()).or_insert(0);
        *n += 1;
        *n
    };
    b.turns
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            chat_id.to_string(),
            TurnReplay {
                turn,
                events: Vec::new(),
                done: false,
                truncated: false,
            },
        );
    ReplayHandle {
        chat_id: chat_id.to_string(),
        turn,
    }
}

/// 把一个 SSE 事件体记进缓冲（与下发同步）。
pub fn record(h: &ReplayHandle, payload: &str) {
    let mut turns = buffer().turns.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = turns.get_mut(&h.chat_id) {
        if t.turn != h.turn {
            return; // 这轮已被新一轮覆盖，别把旧轮的内容写进新轮
        }
        if t.truncated {
            return;
        }
        if t.events.len() >= MAX_EVENTS {
            t.truncated = true;
            return;
        }
        t.events.push(payload.to_string());
    }
}

/// 发送端关掉（这轮发完了）时标记收尾，续传不再等。
pub fn mark_done(h: &ReplayHandle) {
    let mut turns = buffer().turns.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = turns.get_mut(&h.chat_id) {
        if t.turn == h.turn {
            t.done = true;
        }
    }
}

/// 解析 `Last-Event-ID`：`轮次:序号`。
pub fn parse_last_event_id(value: &str) -> Option<(u64, u64)> {
    let (turn, idx) = value.split_once(':')?;
    Some((turn.trim().parse().ok()?, idx.trim().parse().ok()?))
}

/// 断点之后的内容：等这轮收尾（最多 `timeout`），把 `after_idx` 之后的事件
/// 连同序号一起吐出来。轮次对不上（中间开过新一轮）、内容超上限、
/// 或者压根没有这轮 → `None`。
pub async fn replay_after(
    chat_id: &str,
    turn: u64,
    after_idx: u64,
    timeout: Duration,
) -> Option<Vec<(u64, String)>> {
    let deadline = Instant::now() + timeout;
    loop {
        {
            let turns = buffer().turns.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(t) = turns.get(chat_id) {
                if t.turn != turn {
                    return None; // 中间开过新一轮，旧轮作废
                }
                if t.truncated {
                    return None;
                }
                if t.done {
                    let items: Vec<(u64, String)> = t
                        .events
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| *i as u64 > after_idx)
                        .map(|(i, p)| (i as u64, p.clone()))
                        .collect();
                    return if items.is_empty() { None } else { Some(items) };
                }
            } else {
                return None;
            }
        }
        if Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// 把续传事件流成 SSE：id 保持原来的 `轮次:序号`，客户端能接着记账。
pub fn replay_stream(
    items: Vec<(u64, String)>,
    turn: u64,
) -> std::pin::Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>> {
    Box::pin(futures_util::stream::iter(items.into_iter().map(
        move |(idx, payload)| {
            Ok(Event::default()
                .id(format!("{turn}:{idx}"))
                .data(payload))
        },
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_last_event_id_accepts_turn_and_index() {
        assert_eq!(parse_last_event_id("3:12"), Some((3, 12)));
        assert_eq!(parse_last_event_id(" 3 : 12 "), Some((3, 12)));
        assert_eq!(parse_last_event_id("abc"), None);
        assert_eq!(parse_last_event_id("3"), None);
    }

    #[tokio::test]
    async fn replay_returns_tail_after_the_break_and_waits_for_done() {
        let h = begin("chat-r1");
        for i in 0..5 {
            record(&h, &format!("e{i}"));
        }
        // 还没收尾就续传：等它收尾，断点之后的内容要全回来
        let tail = replay_after("chat-r1", h.turn(), 2, Duration::from_secs(5));
        mark_done(&h);
        let items = tail.await.expect("收尾后能拿回断点之后的内容");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0], (3, "e3".to_string()));
        assert_eq!(items[1], (4, "e4".to_string()));
    }

    #[tokio::test]
    async fn new_turn_invalidates_the_old_one() {
        let h1 = begin("chat-r2");
        record(&h1, "旧轮");
        mark_done(&h1);
        let h2 = begin("chat-r2");
        record(&h2, "新轮0");
        record(&h2, "新轮1");
        mark_done(&h2);
        // 客户端拿着旧轮号来续：轮次对不上，不给内容
        assert!(replay_after("chat-r2", h1.turn(), 0, Duration::from_millis(50))
            .await
            .is_none());
        // 新轮号能续：客户端拿到过第 0 条、断在 0 后面，补 1 之后的内容
        let items = replay_after("chat-r2", h2.turn(), 0, Duration::from_millis(50))
            .await
            .expect("新轮号能续到内容");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].1, "新轮1");
    }

    #[tokio::test]
    async fn unknown_chat_has_nothing_to_replay() {
        assert!(replay_after("chat-r3", 1, 0, Duration::from_millis(50))
            .await
            .is_none());
    }
}
