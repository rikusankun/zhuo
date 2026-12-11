use super::*;
use crate::types::*;
use zhuo_card::{activated_entries, WorldBook, WorldEntry};
use zhuo_llm::Msg;

/// 一次提取摊成多行：每条事实一行 + 一条提要，重放不重复写。
/// 旧的唯一键 (card, chat, message) 会在第 2 条就冲突，把同批其余事实全部吞掉。
#[test]
fn memory_rows_split_into_individual_facts() {
    let s = MemoryStore::open_in_memory().unwrap();
    let rows = vec![
        MemoryRow::fact("[身份] 苏菲 是 学生", true, "苏菲 学生"),
        MemoryRow::fact("[事件] 苏菲 描述 昨晚", true, "苏菲 昨晚"),
        MemoryRow::fact(
            format!("[身份] 苏菲 担任 主角 {UNCERTAIN_TAG}"),
            false,
            "苏菲 主角",
        ),
        MemoryRow::batch_summary("提要：苏菲自我介绍并描述昨晚的风"),
    ];
    assert_eq!(
        s.commit_memory_batch_in("苏菲", "chat-1", &rows, 3)
            .unwrap(),
        4
    );
    assert_eq!(s.count_memories("苏菲").unwrap(), 4);

    // 重放同一批：唯一索引拦下，一条都不新增
    assert_eq!(
        s.commit_memory_batch_in("苏菲", "chat-1", &rows, 3)
            .unwrap(),
        0
    );
    assert_eq!(s.count_memories("苏菲").unwrap(), 4);

    // 同一批里不同事实各自成行（旧实现只剩第一条）
    let all = s.list_memories("苏菲", 10).unwrap();
    assert!(all.iter().any(|h| h.summary.contains("苏菲 是 学生")));
    assert!(all.iter().any(|h| h.summary.contains("苏菲 描述 昨晚")));

    // 待确认的既不进 FTS，也不该被检索出来
    let hits = s.search("苏菲", "主角", 10).unwrap();
    assert!(
        hits.iter().all(|h| !h.summary.contains(UNCERTAIN_TAG)),
        "待确认的行不该被检索到: {hits:?}"
    );
    // 已确认的照常检索
    let hits = s.search("苏菲", "学生", 10).unwrap();
    assert!(hits.iter().any(|h| h.summary.contains("苏菲 是 学生")));
    assert_eq!(s.count_uncertain("苏菲").unwrap(), 1);
}

/// 同一件事换个说法写第二遍，不再存成两条。
///
/// 判重放在写入侧而不是检索侧：库里干净，检索结果才不会被同一件事占满名额。
#[test]
fn reworded_fact_is_not_stored_twice() {
    let s = MemoryStore::open_in_memory().unwrap();
    s.commit_memory_batch_in(
        "苏菲",
        "chat-1",
        &[MemoryRow::fact("[身份] 苏菲 是 学生", true, "苏菲 学生")],
        1,
    )
    .unwrap();
    // 换个说法、多一层定语：意思还是「苏菲是学生」
    let n = s
        .commit_memory_batch_in(
            "苏菲",
            "chat-2",
            &[MemoryRow::fact(
                "[身份] 苏菲 是 住在宿舍楼顶的学生",
                true,
                "苏菲 学生",
            )],
            2,
        )
        .unwrap();
    assert_eq!(n, 0, "近义重复不该再写一条");
    assert_eq!(s.count_memories("苏菲").unwrap(), 1);

    // 真不同的两件事要各自成条
    let n = s
        .commit_memory_batch_in(
            "苏菲",
            "chat-3",
            &[MemoryRow::fact("[身份] 苏菲 担任 主角", true, "苏菲 主角")],
            3,
        )
        .unwrap();
    assert_eq!(n, 1, "不同的事不能被杀掉");
    assert_eq!(s.count_memories("苏菲").unwrap(), 2);
}

/// OKM：同主语同谓语的会变事实只留一条生效，旧的不删只打 superseded。
/// 不这么做的话，「苏菲在冬堡」和「苏菲在雪原」会一起被检索出来，模型两边都信。
#[test]
fn dated_fact_supersedes_older_state_in_same_slot() {
    let s = MemoryStore::open_in_memory().unwrap();
    s.commit_memory_batch_in(
        "苏菲",
        "chat-1",
        &[MemoryRow::dated(
            "[状态] 苏菲 位于 冬堡",
            "2026-12-01",
            true,
            "苏菲 冬堡",
        )],
        1,
    )
    .unwrap();
    s.commit_memory_batch_in(
        "苏菲",
        "chat-2",
        &[MemoryRow::dated(
            "[状态] 苏菲 位于 雪原",
            "2026-12-05",
            true,
            "苏菲 雪原",
        )],
        2,
    )
    .unwrap();

    // 检索只应该看到新的那条
    let hits = s.search("苏菲", "苏菲", 10).unwrap();
    assert!(
        hits.iter().any(|h| h.summary.contains("雪原")),
        "新状态要能检索到: {hits:?}"
    );
    assert!(
        hits.iter().all(|h| !h.summary.contains("冬堡")),
        "旧状态该被顶掉: {hits:?}"
    );

    // 顶掉不等于删掉：旧行还在库里，只是不再生效，溯得到
    let (status, by): (String, Option<i64>) = s
        .conn
        .query_row(
            "SELECT status, superseded_by FROM memories WHERE summary LIKE '%冬堡%'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(status, "superseded");
    assert!(by.is_some(), "superseded_by 要指向顶掉它的那条");
}

/// 永恒事实不参与顶替：「是学生」和「是剑修」可以同时成立。
#[test]
fn timeless_facts_do_not_supersede_each_other() {
    let s = MemoryStore::open_in_memory().unwrap();
    s.commit_memory_batch_in(
        "苏菲",
        "chat-1",
        &[
            MemoryRow::fact("[身份] 苏菲 是 学生", true, "苏菲"),
            MemoryRow::fact("[身份] 苏菲 是 剑修", true, "苏菲"),
        ],
        1,
    )
    .unwrap();

    let hits = s.search("苏菲", "苏菲", 10).unwrap();
    assert_eq!(hits.len(), 2, "两条永恒事实都该在: {hits:?}");
}

#[test]
fn uncertain_memories_are_counted_and_tagged_mid() {
    let s = MemoryStore::open_in_memory().unwrap();
    s.add_memory("苏菲", "苏菲 是 学生（身份）", "苏菲", 1)
        .unwrap();
    s.add_memory(
        "苏菲",
        &format!("苏菲 住在 冬堡（地点）{}", UNCERTAIN_TAG),
        "苏菲",
        2,
    )
    .unwrap();

    assert_eq!(s.count_memories("苏菲").unwrap(), 2);
    assert_eq!(s.count_uncertain("苏菲").unwrap(), 1);
    let rows = s.list_memories("苏菲", 10).unwrap();
    let mid = rows.iter().find(|r| r.confidence() == "mid").unwrap();
    assert_eq!(mid.display_summary(), "苏菲 住在 冬堡（地点）");
    assert!(rows.iter().any(|r| r.confidence() == "high"));
}

#[test]
fn turn_commit_is_atomic_and_rejects_foreign_deleted_or_changed_chats() {
    let s = MemoryStore::open_in_memory().unwrap();
    s.create_chat("chat", "card", "test").unwrap();
    assert!(s.add_chat_message("chat", "other", "user", "bad").is_err());
    assert!(s
        .commit_chat_turn("chat", "other", "q", "a", 0, false)
        .is_err());
    s.conn
        .execute_batch(
            "CREATE TRIGGER fail_reply BEFORE INSERT ON messages
            WHEN NEW.role = 'assistant' BEGIN SELECT RAISE(ABORT, 'disk failure'); END;",
        )
        .unwrap();
    assert!(s
        .commit_chat_turn("chat", "card", "q", "a", 0, false)
        .is_err());
    assert!(
        s.chat_history("chat", 10).unwrap().is_empty(),
        "user insert must roll back"
    );
    s.conn.execute_batch("DROP TRIGGER fail_reply;").unwrap();
    s.commit_chat_turn("chat", "card", "q", "a", 0, false)
        .unwrap();
    assert!(s
        .commit_chat_turn("chat", "card", "stale", "bad", 0, false)
        .is_err());
    let last = s.last_chat_message_id("chat").unwrap();
    s.delete_chat("chat").unwrap();
    assert!(s
        .commit_chat_turn("chat", "card", "q", "a", last, false)
        .is_err());
    assert!(s.chat_history("chat", 10).unwrap().is_empty());
}

#[test]
fn regeneration_replaces_reply_and_invalidates_derived_memory() {
    let s = MemoryStore::open_in_memory().unwrap();
    s.create_chat("chat", "card", "test").unwrap();
    s.commit_chat_turn("chat", "card", "question", "old answer", 0, false)
        .unwrap();
    let last = s.last_chat_message_id("chat").unwrap();
    s.commit_memory_batch("card", "old answer summary", last)
        .unwrap();
    s.add_memory("card", "manual memory", "", 0).unwrap();
    s.commit_chat_turn("chat", "card", "question", "new answer", last, true)
        .unwrap();
    let history = s.chat_history("chat", 10).unwrap();
    assert_eq!(
        history,
        vec![Msg::user("question"), Msg::assistant("new answer")]
    );
    assert_eq!(s.count_memories("card").unwrap(), 1);
    assert_eq!(s.count_unprocessed("card").unwrap(), 2);
    assert!(s.search("card", "summary", 10).unwrap().is_empty());
}

#[test]
fn delete_chat_rolls_back_messages_if_chat_delete_fails() {
    let s = MemoryStore::open_in_memory().unwrap();
    s.create_chat("chat", "card", "test").unwrap();
    s.add_chat_message("chat", "card", "user", "keep").unwrap();
    s.conn
        .execute_batch(
            "CREATE TRIGGER fail_delete BEFORE DELETE ON chats
            BEGIN SELECT RAISE(ABORT, 'disk failure'); END;",
        )
        .unwrap();
    assert!(s.delete_chat("chat").is_err());
    assert_eq!(s.chat_history("chat", 10).unwrap()[0].content, "keep");
}

#[test]
fn lore_sync_avoids_reindexing_unchanged_text_and_keeps_constants() {
    let s = MemoryStore::open_in_memory().unwrap();
    let mut entries: Vec<_> = (0..4)
        .map(|i| LoreEntry {
            source_key: i.to_string(),
            title: format!("entry{i}"),
            triggers: "dragon".into(),
            secondary_triggers: String::new(),
            content: format!("dragon lore {i}"),
            constant: false,
            enabled: true,
            selective: false,
            case_sensitive: false,
            match_whole_words: true,
            order: 0,
            scan_depth: None,
        })
        .collect();
    entries.push(LoreEntry {
        source_key: "constant".into(),
        title: "always".into(),
        triggers: String::new(),
        secondary_triggers: String::new(),
        content: "keep this rule".into(),
        constant: true,
        enabled: true,
        selective: false,
        case_sensitive: false,
        match_whole_words: true,
        order: 0,
        scan_depth: None,
    });
    s.replace_lore_entries("card", &entries).unwrap();
    let before: i64 = s
        .conn
        .query_row("SELECT total_changes()", [], |r| r.get(0))
        .unwrap();
    s.replace_lore_entries("card", &entries).unwrap();
    let after: i64 = s
        .conn
        .query_row("SELECT total_changes()", [], |r| r.get(0))
        .unwrap();
    assert_eq!(after, before);
    let hits = s.search_prompt_context("card", "dragon").unwrap();
    assert_eq!(hits.len(), 3);
    // 常驻条目不再无条件塞在第一条：它也得自己跟问题对上。
    // 问不到它，它就不该占位置（否则真实命中的条目被挤掉）。
    assert!(
        hits.iter().all(|h| h.content.starts_with("dragon lore")),
        "查不到常驻条目时不该硬塞：{:?}",
        hits
    );
    // 问得到它，它照样能进候选
    let hits = s.search_prompt_context("card", "rule").unwrap();
    assert!(
        hits.iter().any(|h| h.content == "keep this rule"),
        "常驻条目匹配时应该能召回：{:?}",
        hits
    );
}

fn seed(store: &MemoryStore) {
    store
        .add_memory(
            "苏菲",
            "苏菲最喜欢吃山楂味的糖葫芦，冬天常在冬堡集市买。",
            "糖葫芦,零食",
            3,
        )
        .unwrap();
    store
        .add_memory(
            "苏菲",
            "冬堡常年下雪，冬天屋檐会挂冰凌。",
            "冬堡,天气,雪",
            5,
        )
        .unwrap();
    store
        .add_memory("苏菲", "冬堡学院图书馆的顶层藏着禁书区。", "学院,图书馆", 7)
        .unwrap();
}

#[test]
fn seg_splits_chinese_and_drops_noise() {
    let toks = crate::jieba::seg("你喜欢什么呢？糖葫芦！");
    assert!(toks.contains("糖葫芦"));
    assert!(toks.contains("喜欢"));
    assert!(!toks.contains("的"));
    assert!(!toks.contains("？"));
}

#[test]
fn fts5_query_or_joins_quoted_tokens() {
    let q = crate::jieba::fts5_query("冬堡下雪");
    assert!(q.contains('"'));
    assert!(q.contains(" OR "));
}

#[test]
fn search_hits_relevant_memory() {
    let s = MemoryStore::open_in_memory().unwrap();
    seed(&s);
    let hits = s.search("苏菲", "苏菲喜欢吃什么零食", 5).unwrap();
    assert!(!hits.is_empty());
    assert!(hits[0].summary.contains("糖葫芦"));
    let hits = s.search("苏菲", "冬堡的天气怎么样", 5).unwrap();
    assert!(hits.iter().any(|h| h.summary.contains("下雪")));
    let hits = s.search("苏菲", "股票行情涨跌", 5).unwrap();
    assert!(hits.is_empty(), "无关查询不应命中: {:?}", hits);
}

#[test]
fn memory_block_injects_and_falls_back() {
    let s = MemoryStore::open_in_memory().unwrap();
    seed(&s);
    let block = s.memory_block("苏菲", "苏菲喜欢吃什么零食", 600).unwrap();
    assert!(block.is_some());
    let b = block.unwrap();
    assert!(b.starts_with("[相关记忆]"));
    assert!(b.contains("糖葫芦"));

    assert!(s
        .memory_block("苏菲", "股票行情涨跌", 600)
        .unwrap()
        .is_none());
}

#[test]
fn lore_entries_are_indexed_and_replaced_per_card() {
    let store = MemoryStore::open_in_memory().unwrap();
    let lore = vec![
        LoreEntry {
            source_key: "book:castle".into(),
            title: "冬堡城堡".into(),
            triggers: "冬堡 城堡".into(),
            secondary_triggers: String::new(),
            content: "冬堡城堡位于北方山脉，藏有古老魔法书。".into(),
            constant: false,
            enabled: true,
            selective: false,
            case_sensitive: false,
            match_whole_words: true,
            order: 0,
            scan_depth: None,
        },
        LoreEntry {
            source_key: "card:constant".into(),
            title: "苏菲身份".into(),
            triggers: "苏菲".into(),
            secondary_triggers: String::new(),
            content: "苏菲是一名法师。".into(),
            constant: true,
            enabled: true,
            selective: false,
            case_sensitive: false,
            match_whole_words: true,
            order: 0,
            scan_depth: None,
        },
    ];
    store.replace_lore_entries("card-a", &lore).unwrap();
    store.replace_lore_entries("card-b", &lore[..1]).unwrap();

    let hits = store.search_prompt_context("card-a", "冬堡魔法书").unwrap();
    assert!(hits.iter().any(|hit| hit.content.contains("古老魔法书")));
    // 常驻条目不再无条件塞进结果：问不到它，它就不占位置。
    // （旧版是无条件注入前 3 条常驻，相关条目反而被挤掉。）
    assert!(
        hits.iter().all(|hit| !hit.content.contains("法师")),
        "问不到常驻条目时不该硬塞：{:?}",
        hits
    );
    // 问得到它，它照样能进候选
    let hits = store.search_prompt_context("card-a", "苏菲法师").unwrap();
    assert!(hits.iter().any(|hit| hit.content.contains("法师")));
    assert!(store
        .search_prompt_context("card-b", "冬堡魔法书")
        .unwrap()
        .iter()
        .all(|hit| !hit.content.contains("法师")));

    store.replace_lore_entries("card-a", &[]).unwrap();
    assert!(store
        .search_prompt_context("card-a", "冬堡魔法书")
        .unwrap()
        .is_empty());
}

#[test]
fn prompt_context_returns_at_most_three_hits_per_source() {
    let store = MemoryStore::open_in_memory().unwrap();
    for i in 0..5 {
        store
            .add_memory("card", &format!("共同关键词记忆事实{i}"), "共同关键词", i)
            .unwrap();
    }
    let lore = (0..5)
        .map(|i| LoreEntry {
            source_key: format!("book:{i}"),
            title: format!("共同关键词设定{i}"),
            triggers: "共同关键词".into(),
            secondary_triggers: String::new(),
            content: format!("共同关键词世界事实{i}"),
            constant: false,
            enabled: true,
            selective: false,
            case_sensitive: false,
            match_whole_words: true,
            order: 0,
            scan_depth: None,
        })
        .collect::<Vec<_>>();
    store.replace_lore_entries("card", &lore).unwrap();

    let hits = store.search_prompt_context("card", "共同关键词").unwrap();
    assert_eq!(hits.iter().filter(|hit| hit.kind == "记忆").count(), 3);
    assert_eq!(hits.iter().filter(|hit| hit.kind == "设定").count(), 3);
}

#[test]
fn memory_block_respects_max_chars() {
    let s = MemoryStore::open_in_memory().unwrap();
    for i in 0..10 {
        s.add_memory(
            "苏菲",
            &format!("记忆条目{i:04}：这是一条比较长的记忆内容用来撑字符数。"),
            "",
            i,
        )
        .unwrap();
    }
    let b = s.memory_block("苏菲", "记忆条目", 80).unwrap().unwrap();
    assert!(b.chars().count() <= 80 + 40);
}

#[test]
fn messages_roundtrip_and_clear() {
    let s = MemoryStore::open_in_memory().unwrap();
    s.add_message("苏菲", "user", "你好").unwrap();
    s.add_message("苏菲", "assistant", "要来串糖葫芦吗？")
        .unwrap();
    s.add_message("冬堡", "user", "另一张卡").unwrap();
    let h = s.history("苏菲", 50).unwrap();
    assert_eq!(h.len(), 2);
    assert_eq!(h[0].role, "user");
    assert_eq!(h[1].content, "要来串糖葫芦吗？");
    let h = s.history("苏菲", 1).unwrap();
    assert_eq!(h.len(), 1);
    assert_eq!(h[0].content, "要来串糖葫芦吗？");
    assert_eq!(s.clear_messages("苏菲").unwrap(), 2);
    assert!(s.history("苏菲", 50).unwrap().is_empty());
}

#[test]
fn clear_memories_also_clears_fts() {
    let s = MemoryStore::open_in_memory().unwrap();
    seed(&s);
    assert_eq!(s.count_memories("苏菲").unwrap(), 3);
    s.clear_memories("苏菲").unwrap();
    assert_eq!(s.count_memories("苏菲").unwrap(), 0);
    assert!(s.search("苏菲", "糖葫芦", 5).unwrap().is_empty());
}

#[test]
fn delete_card_data_removes_card_records_and_search_indexes() {
    let s = MemoryStore::open_in_memory().unwrap();
    s.add_memory("card-a", "冬堡学院在北方", "冬堡 学院", 1)
        .unwrap();
    s.add_memory("card-b", "冬堡学院在南方", "冬堡 学院", 1)
        .unwrap();
    s.add_memory("legacy-name", "旧版角色记忆", "旧版 角色", 1)
        .unwrap();
    s.replace_lore_entries(
        "card-a",
        &[LoreEntry {
            source_key: "book:1".into(),
            title: "冬堡".into(),
            triggers: "冬堡".into(),
            secondary_triggers: String::new(),
            content: "冬堡学院".into(),
            constant: false,
            enabled: true,
            selective: false,
            case_sensitive: false,
            match_whole_words: true,
            order: 0,
            scan_depth: None,
        }],
    )
    .unwrap();
    s.create_chat("chat-a", "card-a", "会话").unwrap();
    s.add_chat_message("chat-a", "card-a", "user", "你好")
        .unwrap();
    s.set_state("card-a", &serde_json::json!({"位置": "冬堡"}))
        .unwrap();

    s.delete_card_data("card-a", Some("legacy-name")).unwrap();

    assert_eq!(s.count_memories("card-a").unwrap(), 0);
    assert_eq!(s.count_memories("card-b").unwrap(), 1);
    assert_eq!(s.count_memories("legacy-name").unwrap(), 0);
    assert!(s.search("card-a", "冬堡学院", 10).unwrap().is_empty());
    assert!(s
        .search_prompt_context("card-a", "冬堡学院")
        .unwrap()
        .is_empty());
    assert!(s.list_chats(Some("card-a")).unwrap().is_empty());
    assert!(s.get_state("card-a").unwrap().is_none());
}

#[test]
fn open_file_db_persists_across_connections() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_mem_test_{}.db", std::process::id()));
    let _ = std::fs::remove_file(&p);
    {
        let s = MemoryStore::open(&p).unwrap();
        s.add_memory("苏菲", "苏菲的猫叫雪球，只吃蜂蜜。", "雪球,猫", 2)
            .unwrap();
    }
    let s2 = MemoryStore::open(&p).unwrap();
    let hits = s2.search("苏菲", "苏菲的猫吃什么", 5).unwrap();
    assert!(hits.iter().any(|h| h.summary.contains("雪球")));
    let _ = std::fs::remove_file(&p);
}

#[test]
fn file_database_uses_wal_and_busy_timeout() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_wal_test_{}.db", std::process::id()));
    let _ = std::fs::remove_file(&p);

    let store = MemoryStore::open(&p).unwrap();
    let journal_mode: String = store
        .conn
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    let busy_timeout: i64 = store
        .conn
        .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
        .unwrap();

    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
    assert_eq!(busy_timeout, 5000);
    drop(store);
    let mut wal = p.as_os_str().to_os_string();
    wal.push("-wal");
    let _ = std::fs::remove_file(std::path::PathBuf::from(wal));
    let mut shm = p.as_os_str().to_os_string();
    shm.push("-shm");
    let _ = std::fs::remove_file(std::path::PathBuf::from(shm));
}

#[test]
fn unprocessed_cursor_counts_and_marks() {
    let s = MemoryStore::open_in_memory().unwrap();
    s.add_message("苏菲", "user", "一").unwrap();
    s.add_message("苏菲", "assistant", "二").unwrap();
    s.add_message("冬堡", "user", "别的卡").unwrap();
    assert_eq!(s.count_unprocessed("苏菲").unwrap(), 2);

    let rows = s.unprocessed("苏菲", 10).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].1.content, "一");

    let rows = s.unprocessed("苏菲", 1).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1.content, "一");

    let max_id = rows[0].0;
    assert_eq!(s.mark_processed("苏菲", max_id).unwrap(), 1);
    assert_eq!(s.count_unprocessed("苏菲").unwrap(), 1);
    assert_eq!(s.unprocessed("苏菲", 1).unwrap()[0].1.content, "二");
    assert_eq!(s.count_unprocessed("冬堡").unwrap(), 1);
    assert_eq!(s.mark_processed("苏菲", max_id).unwrap(), 0);
}

#[test]
fn list_memories_returns_recent_desc() {
    let s = MemoryStore::open_in_memory().unwrap();
    for i in 0..3 {
        s.add_memory("苏菲", &format!("记忆{i}"), "", i).unwrap();
    }
    let list = s.list_memories("苏菲", 2).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].summary, "记忆2");
    assert_eq!(list[1].summary, "记忆1");
    assert!(!list[0].created_at.is_empty());
}

#[test]
fn migration_adds_processed_to_legacy_db() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_mem_legacy_{}.db", std::process::id()));
    let _ = std::fs::remove_file(&p);
    {
        let conn = rusqlite::Connection::open(&p).unwrap();
        conn.execute_batch(
            "CREATE TABLE messages (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     card_name TEXT NOT NULL,
                     role TEXT NOT NULL,
                     content TEXT NOT NULL,
                     created_at TEXT NOT NULL DEFAULT (datetime('now'))
                 );
                 CREATE TABLE memories (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     card_name TEXT NOT NULL,
                     summary TEXT NOT NULL,
                     keywords TEXT NOT NULL DEFAULT '',
                     source_round INTEGER NOT NULL DEFAULT 0,
                     created_at TEXT NOT NULL DEFAULT (datetime('now'))
                 );
                 INSERT INTO messages (card_name, role, content) VALUES ('苏菲','user','旧消息');",
        )
        .unwrap();
    }
    let s = MemoryStore::open(&p).unwrap();
    assert_eq!(s.count_unprocessed("苏菲").unwrap(), 1);
    let source_column: i64 = s
        .conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('memories')
                 WHERE name = 'source_message_id'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(source_column, 1);
    let rows = s.unprocessed("苏菲", 10).unwrap();
    assert_eq!(rows[0].1.content, "旧消息");
    let _ = std::fs::remove_file(&p);
}

#[test]
fn legacy_db_upgrade_can_store_many_facts_per_batch() {
    // 旧库：memories 只有一批一行的结构，唯一索引是 (card, chat, message)
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_mem_upgrade_{}.db", std::process::id()));
    let _ = std::fs::remove_file(&p);
    {
        let conn = rusqlite::Connection::open(&p).unwrap();
        conn.execute_batch(
            "CREATE TABLE memories (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     card_name TEXT NOT NULL,
                     summary TEXT NOT NULL,
                     keywords TEXT NOT NULL DEFAULT '',
                     source_round INTEGER NOT NULL DEFAULT 0,
                     source_message_id INTEGER,
                     source_chat_id TEXT NOT NULL DEFAULT '',
                     created_at TEXT NOT NULL DEFAULT (datetime('now','localtime'))
                 );
                 CREATE UNIQUE INDEX idx_memories_card_chat_source
                     ON memories(card_name, source_chat_id, source_message_id)
                     WHERE source_message_id IS NOT NULL;
                 INSERT INTO memories (card_name, summary, source_message_id, source_chat_id)
                     VALUES ('苏菲','[身份] 苏菲 是 学生 〔待确认〕\n提要：自我介绍', 3, 'chat-1');",
        )
        .unwrap();
    }
    let s = MemoryStore::open(&p).unwrap();

    // 旧的多行卡片在升级时被摊开：一条待确认事实 + 一条提要
    assert_eq!(s.count_memories("苏菲").unwrap(), 2);
    let legacy_kind: String = s
        .conn
        .query_row("SELECT kind FROM memories WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(legacy_kind, "summary");
    let recap: (String, String) = s
        .conn
        .query_row("SELECT summary, kind FROM memories WHERE id = 1", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(recap.0, "提要：自我介绍");
    assert_eq!(recap.1, "summary");
    // 待确认的事实留在库里但 confirmed=0，检索不到
    let pending: (String, i64) = s
        .conn
        .query_row(
            "SELECT kind, confirmed FROM memories WHERE id <> 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(pending.0, "fact");
    assert_eq!(pending.1, 0);
    assert!(s.search("苏菲", "学生", 10).unwrap().is_empty());

    // 旧唯一索引会让同批第 2 条起全部静默丢弃，升级后必须能全写进来
    let rows = vec![
        MemoryRow::fact("[身份] 苏菲 是 学生", true, "苏菲"),
        MemoryRow::fact("[事件] 苏菲 描述 昨晚", true, "苏菲"),
        MemoryRow::fact("[立场] 苏菲 效力于 主角", true, "苏菲 主角"),
    ];
    assert_eq!(
        s.commit_memory_batch_in("苏菲", "chat-1", &rows, 5)
            .unwrap(),
        3
    );
    assert_eq!(s.count_memories("苏菲").unwrap(), 5);
    let _ = std::fs::remove_file(&p);
}

#[test]
fn legacy_single_line_card_is_split_into_facts_and_recap() {
    // 线上旧库真实的格式：一条记忆一行，事实之间用空格连接，类型在中文括号里
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_mem_flat_{}.db", std::process::id()));
    let _ = std::fs::remove_file(&p);
    {
        let conn = rusqlite::Connection::open(&p).unwrap();
        conn.execute_batch(
            "CREATE TABLE memories (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     card_name TEXT NOT NULL,
                     summary TEXT NOT NULL,
                     keywords TEXT NOT NULL DEFAULT '',
                     source_round INTEGER NOT NULL DEFAULT 0,
                     source_message_id INTEGER,
                     source_chat_id TEXT NOT NULL DEFAULT '',
                     created_at TEXT NOT NULL DEFAULT (datetime('now','localtime'))
                 );
                 INSERT INTO memories (card_name, summary, source_message_id, source_chat_id)
                     VALUES ('苏菲','苏菲 询问 主角（事件）〔待确认〕 苏菲 描述 昨晚（事件） 提要：风很大', 3, 'chat-1');",
        )
        .unwrap();
    }
    let s = MemoryStore::open(&p).unwrap();

    let mut rows: Vec<(String, String, i64)> = s
        .conn
        .prepare("SELECT summary, kind, confirmed FROM memories ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(rows.len(), 3);
    assert!(rows
        .iter()
        .any(|r| r.0 == "提要：风很大" && r.1 == "summary"));
    assert!(rows
        .iter()
        .any(|r| r.0.contains("苏菲 描述 昨晚") && r.2 == 1));
    assert!(rows
        .iter()
        .any(|r| r.0.contains("苏菲 询问 主角") && r.2 == 0));
    // 待确认那条不许被检索到，确认的那条可以
    let hits = s.search("苏菲", "昨晚", 10).unwrap();
    assert!(hits
        .iter()
        .all(|h| !h.summary.contains(crate::types::UNCERTAIN_TAG)));
    // 再开一次是幂等的
    drop(s);
    let s2 = MemoryStore::open(&p).unwrap();
    assert_eq!(s2.count_memories("苏菲").unwrap(), 3);
    let _ = std::fs::remove_file(&p);
}

#[test]
fn memory_batch_rolls_back_when_cursor_update_fails_and_can_retry() {
    let store = MemoryStore::open_in_memory().unwrap();
    store.add_message("苏菲", "user", "重要事件").unwrap();
    let upto_message_id = store
        .conn
        .query_row("SELECT MAX(id) FROM messages", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap();
    store
        .conn
        .execute_batch(
            "CREATE TRIGGER block_processed_cursor BEFORE UPDATE OF processed ON messages
                 WHEN NEW.processed = 1
                 BEGIN SELECT RAISE(ABORT, 'blocked'); END;",
        )
        .unwrap();

    assert!(store
        .commit_memory_batch("苏菲", "重要事件已记录", upto_message_id)
        .is_err());
    assert_eq!(store.count_memories("苏菲").unwrap(), 0);
    assert_eq!(store.count_unprocessed("苏菲").unwrap(), 1);
    let fts_count: i64 = store
        .conn
        .query_row("SELECT COUNT(*) FROM memories_fts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(fts_count, 0);

    store
        .conn
        .execute_batch("DROP TRIGGER block_processed_cursor;")
        .unwrap();
    assert!(store
        .commit_memory_batch("苏菲", "重要事件已记录", upto_message_id)
        .unwrap());
    assert_eq!(store.count_memories("苏菲").unwrap(), 1);
    assert_eq!(store.count_unprocessed("苏菲").unwrap(), 0);
}

#[test]
fn memory_batch_retry_does_not_duplicate_memory_or_fts() {
    let store = MemoryStore::open_in_memory().unwrap();
    store.add_message("苏菲", "user", "重要事件").unwrap();
    let upto_message_id = store
        .conn
        .query_row("SELECT MAX(id) FROM messages", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap();

    assert!(store
        .commit_memory_batch("苏菲", "重要事件已记录", upto_message_id)
        .unwrap());
    assert!(!store
        .commit_memory_batch("苏菲", "重要事件已记录", upto_message_id)
        .unwrap());

    let fts_count: i64 = store
        .conn
        .query_row(
            "SELECT COUNT(*) FROM memories_fts WHERE card_name = '苏菲'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(store.count_memories("苏菲").unwrap(), 1);
    assert_eq!(fts_count, 1);
    assert_eq!(store.count_unprocessed("苏菲").unwrap(), 0);
}

#[test]
fn message_and_memory_batch_indexes_are_created() {
    let store = MemoryStore::open_in_memory().unwrap();
    for index in [
        "idx_messages_chat_id",
        "idx_messages_unprocessed",
        "idx_memories_card_chat_source_fact",
    ] {
        let count: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                [index],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "missing index {index}");
    }
}

#[test]
fn character_state_roundtrip_upsert_and_reject() {
    let s = MemoryStore::open_in_memory().unwrap();
    assert!(s.get_state("card_a").unwrap().is_none());
    s.set_state(
        "card_a",
        &serde_json::json!({"背包": ["木剑", "药水"], "位置": "冬堡学院", "好感度": 5}),
    )
    .unwrap();
    let st = s.get_state("card_a").unwrap().unwrap();
    assert_eq!(st["位置"], "冬堡学院");
    assert_eq!(st["背包"][0], "木剑");
    s.set_state("card_a", &serde_json::json!({"位置": "集市"}))
        .unwrap();
    let st = s.get_state("card_a").unwrap().unwrap();
    assert_eq!(st["位置"], "集市");
    assert!(st.get("背包").is_none(), "整对象替换，不是合并");
    assert!(s.get_state("card_b").unwrap().is_none());
    assert!(s.set_state("card_a", &serde_json::json!([1, 2])).is_err());
}

#[test]
fn chats_and_settings_roundtrip() {
    let s = MemoryStore::open_in_memory().unwrap();
    let chat = s.create_chat("chat-1", "card-a", "第一幕").unwrap();
    assert_eq!(chat.title, "第一幕");
    s.add_chat_message("chat-1", "card-a", "user", "你好")
        .unwrap();
    s.add_chat_message("chat-1", "card-a", "assistant", "欢迎")
        .unwrap();
    assert_eq!(s.chat_history("chat-1", 20).unwrap().len(), 2);
    s.rename_chat("chat-1", "重逢").unwrap();
    assert_eq!(s.list_chats(Some("card-a")).unwrap()[0].title, "重逢");
    s.set_setting("connection", "{\"model\":\"test\"}").unwrap();
    assert_eq!(
        s.get_setting("connection").unwrap().unwrap(),
        "{\"model\":\"test\"}"
    );
    assert_eq!(s.delete_chat("chat-1").unwrap(), 1);
}

#[test]
fn lore_trigger_matches_sillytavern_standard() {
    let store = MemoryStore::open_in_memory().unwrap();

    let world_book = WorldBook {
        name: "冬堡世界书".into(),
        description: "测试用世界书".into(),
        scan_depth: Some(4),
        entries: vec![
            WorldEntry {
                id: "1".into(),
                keys: vec!["冬堡".into(), "雪祭典".into()],
                secondary_keys: vec!["集市".into()],
                content: "冬堡是北方山城，一年中八个月下雪。每年入冬第一场雪会举办雪祭典。".into(),
                constant: false,
                selective: true,
                case_sensitive: false,
                match_whole_words: true,
                enabled: true,
                order: 10,
                scan_depth: Some(4),
            },
            WorldEntry {
                id: "2".into(),
                keys: vec!["糖葫芦".into()],
                secondary_keys: vec![],
                content: "冰糖葫芦是冬堡集市最常见的小吃，山楂裹糖，冷天糖壳格外脆。".into(),
                constant: false,
                selective: false,
                case_sensitive: false,
                match_whole_words: true,
                enabled: true,
                order: 20,
                scan_depth: None,
            },
            WorldEntry {
                id: "3".into(),
                keys: vec!["苏菲".into()],
                secondary_keys: vec!["雪球".into()],
                content: "苏菲是冬堡学院的学生，养了一只叫雪球的猫，只吃蜂蜜。".into(),
                constant: true,
                selective: true,
                case_sensitive: false,
                match_whole_words: true,
                enabled: true,
                order: 5,
                scan_depth: None,
            },
            WorldEntry {
                id: "4".into(),
                keys: vec!["禁书".into()],
                secondary_keys: vec!["图书馆".into()],
                content: "冬堡学院图书馆顶层藏有禁书区，记录着古老魔法。".into(),
                constant: false,
                selective: true,
                case_sensitive: true,
                match_whole_words: true,
                enabled: true,
                order: 30,
                scan_depth: Some(3),
            },
            WorldEntry {
                id: "5".into(),
                keys: vec!["老约翰".into()],
                secondary_keys: vec!["蜂蜜".into()],
                content: "集市上老约翰的铺子卖雪季前野花酿的蜂蜜。".into(),
                constant: false,
                selective: true,
                case_sensitive: false,
                match_whole_words: true,
                enabled: false,
                order: 40,
                scan_depth: None,
            },
        ],
    };

    let lore_entries: Vec<_> = world_book
        .entries
        .iter()
        .map(|e| LoreEntry {
            source_key: e.id.clone(),
            title: format!("条目{}", e.id),
            triggers: e.keys.join(","),
            secondary_triggers: e.secondary_keys.join(","),
            content: e.content.clone(),
            constant: e.constant,
            enabled: e.enabled,
            selective: e.selective,
            case_sensitive: e.case_sensitive,
            match_whole_words: e.match_whole_words,
            order: e.order,
            scan_depth: e.scan_depth,
        })
        .collect();
    store.replace_lore_entries("测试卡", &lore_entries).unwrap();

    let history = vec![
        Msg::user("苏菲，冬堡的雪祭典是什么时候？"),
        Msg::assistant("每年入冬第一场雪落下的那天，全城会在中央广场点起篝火。"),
        Msg::user("对了，苏菲你店里那只猫叫什么名字？"),
        Msg::assistant("它叫雪球，是三年前我在集市门口捡到的小家伙。"),
        Msg::user("听说冬堡学院图书馆有禁书区？"),
        Msg::assistant("那是传说，顶层藏着古老魔法书，普通学生进不去。"),
    ];

    let history_text: Vec<String> = history.iter().map(|m| m.content.clone()).collect();
    let expected = activated_entries(&world_book, &history_text);

    let actual = store.trigger_lore_entries("测试卡", &history).unwrap();

    let expected_keys: Vec<_> = expected.iter().map(|e| e.id.clone()).collect();
    let actual_keys: Vec<_> = actual.iter().map(|e| e.source_key.clone()).collect();

    println!("zhuo-card (标准) 触发: {:?}", expected_keys);
    println!("zhuo-memory 触发: {:?}", actual_keys);

    assert_eq!(
        actual_keys, expected_keys,
        "触发条目集合必须与 SillyTavern 标准一致"
    );

    assert!(
        actual.iter().any(|e| e.source_key == "3"),
        "常量条目必须触发"
    );
    assert!(
        !actual.iter().any(|e| e.source_key == "1"),
        "全词匹配下冬堡条目不应触发"
    );
    assert!(
        !actual.iter().any(|e| e.source_key == "2"),
        "未提及关键词的条目不应触发"
    );
    assert!(
        !actual.iter().any(|e| e.source_key == "4"),
        "全词匹配下禁书条目不应触发"
    );
    assert!(
        !actual.iter().any(|e| e.source_key == "5"),
        "禁用条目不应触发"
    );

    println!("✅ 世界书触发引擎测试通过：zhuo-memory 与 SillyTavern 标准行为一致");
}
