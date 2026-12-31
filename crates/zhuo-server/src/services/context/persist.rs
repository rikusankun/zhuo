//! 写：落库一轮对话，以及之后的后台搬运（记忆提取 + 前情提要重压）。
//!
//! 后台那条链故意不 await：它跑几十秒，挡住的是玩家下一条消息。

use crate::config::connection_settings;
use crate::services::everos;
use crate::services::memory_service;
use crate::services::summarize;
use crate::state::ServerState;
use zhuo_memory::InjectionEntry;

/// 写入一轮问答。`expected_last_id` 是乐观并发检查，不匹配会报错而不是覆盖别人的写入。
///
/// `ledger`（B2 注入台账）：这一轮真正喂给模型的条目；落库成功后记进
/// `injection_log`（只写日志，失败只打警告，不影响这一轮已经存好的对话）。
#[expect(
    clippy::too_many_arguments,
    reason = "落库还要带 B2 注入台账，参数到 8 个；拆结构体改动面比收益大"
)]
pub fn commit_turn(
    st: &ServerState,
    chat_id: &str,
    card_key: &str,
    input: &str,
    processed: &str,
    expected_last_id: i64,
    regenerate: bool,
    ledger: &[InjectionEntry],
) -> anyhow::Result<()> {
    st.hub.commit_chat_turn(
        chat_id,
        card_key,
        input,
        processed,
        expected_last_id,
        regenerate,
    )?;
    // round 用落库后的 assistant 消息 id：和记忆的 source_round 同一个坐标轴。
    let round = st
        .hub
        .with_chat(chat_id, |c| c.last_message_id())
        .unwrap_or(0);
    record_injection_ledger(st, chat_id, round, ledger);
    Ok(())
}

/// 记一轮注入台账。`ZHUO_INJECT_LOG` 默认开，显式设 0 才关。
fn record_injection_ledger(st: &ServerState, chat_id: &str, round: i64, ledger: &[InjectionEntry]) {
    if !crate::config::env_truthy_default_on(crate::config::ENV_INJECT_LOG) {
        return;
    }
    if ledger.is_empty() || round <= 0 {
        return;
    }
    let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(e) = mem.record_injection_log(chat_id, round, ledger) {
        tracing::warn!("[inject-log] 台账写入失败(已跳过): {e:#}");
    }
}

/// 异步上下文里的落库入口：整段丢进阻塞线程池。
///
/// 落库是 SQLite + 文件 IO，全是阻塞调用，SQLite 的 `busy_timeout` 还是 5 秒：
/// 抢不到锁时这一调用会把线程堵满 5 秒。直接写在 async 上下文里，
/// 堵住的是 tokio 的 worker —— 一条慢写就能让整台机器的请求排队。
///
/// 所以这里用 `spawn_blocking` 把它挪出 worker：worker 只负责等结果，
/// 真正卡住的是阻塞池的线程（tokio 给它单独开了一百条）。
#[expect(
    clippy::too_many_arguments,
    reason = "与同步版 commit_turn 一一对应，多带一个 B2 注入台账参数"
)]
pub async fn commit_turn_blocking(
    st: ServerState,
    chat_id: String,
    card_key: String,
    input: String,
    processed: String,
    expected_last_id: i64,
    regenerate: bool,
    ledger: Vec<InjectionEntry>,
) -> anyhow::Result<()> {
    tokio::task::spawn_blocking(move || {
        commit_turn(
            &st,
            &chat_id,
            &card_key,
            &input,
            &processed,
            expected_last_id,
            regenerate,
            &ledger,
        )
    })
    .await
    .map_err(|e| anyhow::anyhow!("落库任务异常退出：{e}"))?
}

/// 落库成功后踢一轮后台搬运。
///
/// 前置条件：至少配了一个模型（后台模型留空即跟随主模型），或者开了 EverOS
/// 旁挂（它自己带模型，不占这里的配置）。两条都没有才整段跳过。
/// 提取完成且「提要是空的」或「已落后 24 条以上」时，顺带重压前情提要。
pub fn spawn_after_turn(st: ServerState, card_key: String, chat_id: String) {
    let has_extraction = !connection_settings(&st).extraction_model().is_empty();
    let everos_cfg = everos::EverosConfig::from_env().filter(|c| c.write);
    if !has_extraction && everos_cfg.is_none() {
        return;
    }
    tokio::spawn(async move {
        if has_extraction {
            let card = card_key.clone();
            let chat = chat_id.clone();
            let result = memory_service::summarize_card(&st, &card, &chat, false).await;
            match result {
                Ok(memory_service::SummaryOutcome::Completed(summary)) => {
                    tracing::info!("[summarize] {card}: 自动提取 -> {summary}");
                    if needs_recap(&st, &chat) {
                        match summarize::rebuild_recap(&st, &card, &chat).await {
                            Ok(recap) => tracing::info!(
                                "[recap] {card}: 更新 -> {}",
                                recap.chars().take(40).collect::<String>()
                            ),
                            Err(e) => tracing::warn!("[recap] {card}: 更新失败(已跳过): {e:#}"),
                        }
                    }
                }
                Ok(memory_service::SummaryOutcome::Disabled)
                | Ok(memory_service::SummaryOutcome::Busy)
                | Ok(memory_service::SummaryOutcome::Skipped) => {}
                Err(e) => tracing::warn!("[summarize] {card}: 提取失败(已跳过): {e:#}"),
            }
        }
        // EverOS 自己抽自己的：排在本地提取之后，同样等场上安静再动，
        // 免得两套抽取和聊天抢同一份权重。
        if let Some(cfg) = everos_cfg {
            everos::flush_when_quiet(&st, &cfg, &chat_id).await;
        }
    });
}

/// 提要为空，或已落后 24 条以上才重压，避免每轮都占主模型。
fn needs_recap(st: &ServerState, chat_id: &str) -> bool {
    let meta = st.hub.with_chat(chat_id, |c| c.meta()).ok().flatten();
    let empty = meta
        .as_ref()
        .map(|m| m.summary.trim().is_empty())
        .unwrap_or(true);
    let upto: i64 = {
        let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
        mem.get_setting(&format!("recap_upto:{chat_id}"))
            .ok()
            .flatten()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    };
    let last = st
        .hub
        .with_chat(chat_id, |c| c.last_message_id())
        .unwrap_or(0);
    empty || last - upto >= 24
}

/// F3 开机补账：重启后先把「积压到门槛、却因为关机没被整理」的会话补上。
///
/// 平时是聊完一轮才踢搬运；机器直接关了（或崩溃）时，这批积压要等到
/// 下一次聊天才被处理——开机第一句会正好卡在几十秒的提取上。
/// 所以开机就扫一遍：积压到门槛的会话立刻排队补账，最多补 3 本，
/// 不把刚启动的机器占成「开机即满负荷」。
const MAX_STARTUP_BACKLOG: usize = 3;

pub fn spawn_startup_backlog(st: ServerState) {
    if !st.summary_enabled() {
        return;
    }
    let mut backlog: Vec<(String, String)> = Vec::new();
    let chats = match st.hub.list_chats(None) {
        Ok(chats) => chats,
        Err(e) => {
            tracing::warn!("[summarize] 开机补账：读会话列表失败(已跳过): {e:#}");
            return;
        }
    };
    for chat in chats {
        let unprocessed = st
            .hub
            .with_chat(&chat.id, |c| c.count_unprocessed())
            .unwrap_or(0);
        if unprocessed >= st.summary_rounds {
            backlog.push((st.card_key(&chat.card), chat.id.clone()));
            tracing::info!(
                chat = chat.id.as_str(),
                unprocessed,
                "开机补账：发现积压，排队整理"
            );
        }
        if backlog.len() >= MAX_STARTUP_BACKLOG {
            break;
        }
    }
    if backlog.is_empty() {
        return;
    }
    tokio::spawn(async move {
        // 一本一本来：summarize_card 自己会等场上安静 6 秒再动，
        // 这里顺序执行是怕刚开机就同时开好几路模型调用。
        for (card, chat) in backlog {
            match memory_service::summarize_card(&st, &card, &chat, false).await {
                Ok(_) => {}
                Err(e) => tracing::warn!("[summarize] {card}/{chat}: 开机补账失败(已跳过): {e:#}"),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// 落库阻塞时，runtime 不能跟着卡住。
    ///
    /// 单线程 runtime 上最容易看出差别：另一个线程占住全局库 300ms，
    /// 落库要等它释放。如果落库直接跑在 runtime 线程上，这 300ms 里
    /// 连一个 `sleep(50ms)` 都调度不了——线上表现就是所有请求排队。
    #[tokio::test(flavor = "current_thread")]
    async fn commit_turn_blocking_keeps_the_runtime_responsive() {
        let st = crate::state::ServerState::for_test();
        st.hub.create_chat("chat-a", "card-1", "甲").unwrap();

        // 模拟另一个线程正在写全局库（SQLite 抢锁时就是这样等住的）
        let holder = st.memory.clone();
        let busy = tokio::task::spawn_blocking(move || {
            let _guard = holder.lock().unwrap_or_else(|e| e.into_inner());
            std::thread::sleep(Duration::from_millis(300));
        });

        let started = Instant::now();
        let tick = tokio::spawn(async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            Instant::now()
        });

        // 落库要走全局库（提交后更新会话时间），这段时间它是等着的
        let commit = commit_turn_blocking(
            st.clone(),
            "chat-a".to_string(),
            "card-1".to_string(),
            "你好".to_string(),
            "在的".to_string(),
            0,
            false,
            Vec::new(),
        );
        let _ = commit.await;
        let ticked = tick.await.expect("计时任务要跑完");
        busy.await.expect("占锁的线程要退出");

        assert!(
            ticked.duration_since(started) < Duration::from_millis(250),
            "落库期间 runtime 被堵住了（计时任务拖到 {:?} 才醒）",
            ticked.duration_since(started)
        );
    }

    /// B2：落库成功时把本轮注入台账一起写进 injection_log。
    #[test]
    fn commit_turn_writes_injection_ledger() {
        let st = crate::state::ServerState::for_test();
        st.hub.create_chat("chat-ledger", "card-1", "甲").unwrap();
        let last = st
            .hub
            .with_chat("chat-ledger", |c| c.last_message_id())
            .unwrap();
        let ledger = vec![
            InjectionEntry {
                channel: "前情提要".into(),
                hit_key: "recap".into(),
                title: "前情提要".into(),
                chars: 42,
            },
            InjectionEntry {
                channel: "检索命中".into(),
                hit_key: "fact:苏菲".into(),
                title: "[记忆] 苏菲".into(),
                chars: 18,
            },
        ];
        commit_turn(
            &st,
            "chat-ledger",
            "card-1",
            "你好",
            "在的",
            last,
            false,
            &ledger,
        )
        .unwrap();

        let mem = st.memory.lock().unwrap_or_else(|e| e.into_inner());
        let rows = mem.list_injection_log("chat-ledger", 10).unwrap();
        assert_eq!(rows.len(), 2, "两条注入都要有台账");
        assert_eq!(rows[0].channel, "前情提要");
        assert_eq!(rows[1].hit_key, "fact:苏菲");
        assert_eq!(
            rows[0].round,
            last + 2,
            "round = 落库后的 assistant 消息 id"
        );
    }
}
