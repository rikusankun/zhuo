use super::*;

fn row(id: i64, role: &str, content: &str) -> MessageRow {
    MessageRow {
        id,
        role: role.into(),
        content: content.into(),
        created_at: "2026-12-03 21:14:00".into(),
    }
}

#[test]
fn new_entity_note_carries_okm_frontmatter_and_preamble() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_okm_note_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    vault
        .append_entity_fact("翁法书", "角色", "苏菲", "[身份] 苏菲 是 学徒 #角色")
        .unwrap();

    let path = vault.book_dir("翁法书").join("角色").join("苏菲.md");
    let text = fs::read_to_string(&path).unwrap();

    // 通用 frontmatter：date / type / ai-first 三件套
    assert!(text.contains("date: "), "缺 date: {text}");
    assert!(text.contains("type: entity"));
    assert!(text.contains("ai-first: true"));
    // 规范要求的前置摘要段落，未来 agent 靠它 10 秒判断相关性
    assert!(text.contains("## For future agent"), "缺前置摘要: {text}");
    // 原有内容一个字都不能丢
    assert!(text.contains("[身份] 苏菲 是 学徒 #角色"));
}

/// 老笔记没有 date / ai-first / 前置摘要，读的时候不能因此认不出来。
#[test]
fn legacy_note_gets_okm_fields_backfilled_once() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_okm_backfill_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    let dir = vault.book_dir("旧书").join("角色");
    fs::create_dir_all(&dir).unwrap();
    let legacy = "---\ntype: entity\nbook: \"旧书\"\ncategory: \"角色\"\ntags: [\"entity\", \"角色\"]\nname: \"林恩\"\naliases: []\n---\n\n# 林恩\n\n## 记忆\n\n- [身份] 林恩 是 剑修 #角色\n";
    fs::write(dir.join("林恩.md"), legacy).unwrap();
    // 正文笔记不是实体笔记，回填时必须一个字都不动
    let chat = "---\ntype: chat\nbook: \"旧书\"\n---\n\n# 正文\n";
    fs::write(dir.join("正文.md"), chat).unwrap();

    let changed = vault.upgrade_notes_to_okm().unwrap();
    assert_eq!(changed, 1, "只有那篇实体笔记该被改");

    let text = fs::read_to_string(dir.join("林恩.md")).unwrap();
    assert!(text.contains("date: "), "缺 date: {text}");
    assert!(text.contains("ai-first: true"), "缺 ai-first: {text}");
    assert_eq!(
        text.matches("## For future agent").count(),
        1,
        "摘要只该有一段"
    );
    // 只做加法：原有 frontmatter 字段和事实行全在
    assert!(text.contains("name: \"林恩\""));
    assert!(text.contains("- [身份] 林恩 是 剑修 #角色"));
    assert!(text.contains("type: entity"), "原有字段被弄丢: {text}");
    assert!(
        text.starts_with("---\n"),
        "frontmatter 开头被改动了: {text}"
    );

    // 幂等：第二遍不该再改，也不该插第二段摘要
    assert_eq!(vault.upgrade_notes_to_okm().unwrap(), 0);
    let again = fs::read_to_string(dir.join("林恩.md")).unwrap();
    assert_eq!(again, text);

    assert_eq!(fs::read_to_string(dir.join("正文.md")).unwrap(), chat);
}

#[test]
fn links_become_relations_edges_once() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_okm_rel_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    vault
        .append_entity_fact("翁法书", "角色", "苏菲", "[关系] 苏菲 亲吻 [[林恩]] #角色")
        .unwrap();
    vault
        .append_entity_fact("翁法书", "角色", "苏菲", "[关系] 苏菲 师从 [[卡尔]] #角色")
        .unwrap();
    // 指向自己、指向同一个人的重复链接都不该重复成边
    vault
        .append_entity_fact(
            "翁法书",
            "角色",
            "苏菲",
            "[关系] 苏菲 看向 [[林恩]] 又看 [[苏菲]] #角色",
        )
        .unwrap();

    let path = vault.book_dir("翁法书").join("角色").join("苏菲.md");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("relations:"), "缺 relations: {text}");
    assert_eq!(
        text.matches("[[林恩]]\"]]").count() + text.matches("\"[[林恩]]\"").count(),
        1,
        "林恩 只该有一条边: {text}"
    );
    assert!(text.contains("\"[[卡尔]]\""));
    assert!(!text.contains("\"[[苏菲]]\""), "自己不该成边: {text}");
    // 事实行原样保留，链接没被吃掉
    assert!(text.contains("- [关系] 苏菲 亲吻 [[林恩]] #角色"));
}

#[test]
fn legacy_note_without_okm_fields_still_parses() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_okm_legacy_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    let dir = vault.book_dir("旧书").join("角色");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("林恩.md"),
        "---\ntype: entity\nbook: \"旧书\"\ncategory: \"角色\"\ntags: [\"entity\", \"角色\"]\nname: \"林恩\"\naliases: []\n---\n\n# 林恩\n\n## 记忆\n\n- [身份] 林恩 是 剑修 #角色\n",
    )
    .unwrap();

    let notes = vault.list_entity_notes("旧书");
    let note = notes
        .iter()
        .find(|n| n.name == "林恩")
        .expect("老笔记要能读到");
    assert!(note.memory.iter().any(|l| l.contains("剑修")));
}

#[test]
fn entity_note_moves_between_categories_without_losing_facts() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_move_entity_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    // 先按错误类目写进「设定」桶
    vault
        .append_entity_fact("搬书", "设定", "苏菲", "[身份] 苏菲 是 钟表店学徒 #设定")
        .unwrap();
    assert_eq!(vault.note_category("搬书", "苏菲").as_deref(), Some("设定"));
    assert!(
        vault.entity_index("搬书").is_empty(),
        "设定桶里的笔记不进实体清单"
    );

    assert!(vault
        .move_entity_note("搬书", "苏菲", "设定", "角色")
        .unwrap());
    assert_eq!(vault.note_category("搬书", "苏菲").as_deref(), Some("角色"));
    assert_eq!(
        vault.entity_index("搬书"),
        vec![("苏菲".into(), "角色".into())]
    );

    let note = p.join("搬书").join("角色").join("苏菲.md");
    let text = fs::read_to_string(&note).unwrap();
    assert!(text.contains("category: \"角色\""), "{text}");
    assert!(text.contains("[\"entity\", \"角色\","), "{text}");
    assert!(text.contains("苏菲 是 钟表店学徒"), "正文不能丢：{text}");
    assert!(!p.join("搬书").join("设定").join("苏菲.md").exists());

    // 目标已存在时不覆盖、返回 false
    vault
        .append_entity_fact("搬书", "设定", "苏菲", "[身份] 另一个人也叫苏菲 #设定")
        .unwrap();
    assert!(
        !vault
            .move_entity_note("搬书", "苏菲", "设定", "角色")
            .unwrap(),
        "目标已存在就不能覆盖"
    );
    let _ = fs::remove_dir_all(&p);
}

#[test]
fn note_categories_includes_the_settings_bucket() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_note_cats_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    vault
        .append_entity_fact("查书", "设定", "灵根", "[设定] 灵根 分 五行 #设定")
        .unwrap();
    vault
        .append_entity_fact("查书", "角色", "苏菲", "[身份] 苏菲 是 学徒 #角色")
        .unwrap();
    let cats = vault.note_categories("查书");
    assert!(cats.contains(&("灵根".to_string(), "设定".to_string())));
    assert!(cats.contains(&("苏菲".to_string(), "角色".to_string())));
    assert!(
        vault.entity_index("查书").iter().all(|(_, c)| c != "设定"),
        "entity_index 仍然不带设定"
    );
    let _ = fs::remove_dir_all(&p);
}

#[test]
fn parses_aliases_from_every_supported_spelling() {
    let listy = "---\ntype: entity\nname: \"苏菲\"\naliases: [\"小苏\", \"师姐\"]\n---\n\n# 苏菲\n";
    assert_eq!(Vault::parse_aliases(listy), vec!["小苏", "师姐"]);

    let comma = "---\ntype: entity\nalias: 小苏, 师姐\n---\n";
    assert_eq!(Vault::parse_aliases(comma), vec!["小苏", "师姐"]);

    let chinese = "---\ntype: entity\n别名: 小苏、师姐\n---\n";
    assert_eq!(Vault::parse_aliases(chinese), vec!["小苏", "师姐"]);

    let quoted = "---\ntype: entity\naliases: [“小苏”]\n---\n";
    assert_eq!(Vault::parse_aliases(quoted), vec!["小苏"]);
}

#[test]
fn aliases_only_come_from_frontmatter_and_are_deduped() {
    // 正文里写「别名」不算
    let body_only = "---\ntype: entity\n---\n\n别名: 小苏\n";
    assert!(Vault::parse_aliases(body_only).is_empty());
    // 没有 frontmatter 的普通笔记直接返回空
    assert!(Vault::parse_aliases("# 苏菲\n\n别名: 小苏").is_empty());
    // 重复的别名只留一个，空项丢掉
    let dup = "---\naliases: [小苏, 小苏, , 师姐]\n---\n";
    assert_eq!(Vault::parse_aliases(dup), vec!["小苏", "师姐"]);
    // 超过 8 个别名时截断
    let many = format!(
        "---\naliases: [{}]\n---\n",
        (0..12)
            .map(|i| format!("别{i}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    assert_eq!(Vault::parse_aliases(&many).len(), 8);
}

#[test]
fn round_trip_preserves_messages() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_vault_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();

    let rows = vec![
        row(1, "user", "你还记得那件事吗？"),
        row(2, "assistant", "记得。\n\n那本你不该碰的书。"),
    ];
    let path = vault
        .write_chat("苏菲", "sophie", "chat-1794867732162-1", "苏菲18", &rows)
        .unwrap();
    assert!(path.exists());
    assert!(path.to_string_lossy().contains("苏菲18"));

    let parsed = Vault::parse_file(&path).unwrap();
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].id, 1);
    assert_eq!(parsed[0].content, "你还记得那件事吗？");
    assert_eq!(parsed[1].role, "assistant");
    assert!(parsed[1].content.contains("那本你不该碰的书"));

    // 追加只增不改
    vault
        .append_rows(
            "苏菲",
            "sophie",
            "chat-1794867732162-1",
            "苏菲18",
            &[row(3, "user", "晚安")],
        )
        .unwrap();
    let parsed = Vault::parse_file(&path).unwrap();
    assert_eq!(parsed.len(), 3);
    assert_eq!(parsed[2].content, "晚安");

    // frontmatter 要留成 Dataview 能查的形状，且追加后统计字段同步更新
    let text = fs::read_to_string(&path).unwrap();
    let (front, _) = split_front(&text);
    assert_eq!(front_field(front, "type"), Some("chat"));
    // book 写目录键（标题_会话id），chat 保留会话 id
    assert_eq!(
        front_field(front, "book"),
        Some("苏菲18_chat-1794867732162-1")
    );
    assert_eq!(front_field(front, "chat"), Some("chat-1794867732162-1"));
    assert_eq!(front_field(front, "volume"), Some("1"));
    assert_eq!(front_field(front, "start"), Some("2026-12-03T21:14:00"));
    assert_eq!(front_field(front, "messages"), Some("3"));
    assert_eq!(front_field(front, "characters"), Some("[\"苏菲\"]"));

    let _ = fs::remove_dir_all(&p);
}

#[test]
fn book_entries_round_trip() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_shelf_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();

    let entries = vec![BookEntry {
        title: "苏菲".into(),
        category: "角色".into(),
        keys: vec!["苏菲".into(), "sophie".into()],
        secondary_keys: vec!["学院".into()],
        content: "冬堡学院的学生，怕黑。".into(),
        constant: false,
        selective: true,
        order: 100,
        depth: Some(4),
        enabled: true,
    }];
    vault.write_book("冬堡学院", &entries).unwrap();

    let path = p.join("冬堡学院").join("角色").join("苏菲.md");
    assert!(path.exists(), "分类目录应自动建好");
    assert!(
        p.join("冬堡学院").join("正文").is_dir(),
        "每本书要有正文目录"
    );
    assert!(p.join("冬堡学院").join("道具").is_dir());

    let back = vault.read_book("冬堡学院").unwrap();
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].title, "苏菲");
    assert_eq!(back[0].category, "角色");
    assert_eq!(back[0].keys, vec!["苏菲", "sophie"]);
    assert_eq!(back[0].order, 100);
    assert!(back[0].content.contains("怕黑"));

    let books = vault.list_books().unwrap();
    assert_eq!(books, vec![("冬堡学院".to_string(), 1)]);

    let _ = fs::remove_dir_all(&p);
}

#[test]
fn recap_lands_in_summary_dir() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_recap_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();

    let path = vault
        .write_summary(
            "苏菲18",
            "chat-1",
            42,
            "2026-12-03 21:14:00",
            "两人从冬堡走到镇上。",
        )
        .unwrap();
    assert!(path.ends_with("摘要/提要.md") || path.ends_with("摘要\\提要.md"));

    let text = fs::read_to_string(&path).unwrap();
    let (front, body) = split_front(&text);
    assert_eq!(front_field(front, "type"), Some("recap"));
    assert_eq!(front_field(front, "book"), Some("苏菲18_chat-1"));
    assert_eq!(front_field(front, "up_to_message"), Some("42"));
    assert_eq!(front_field(front, "updated"), Some("2026-12-03T21:14:00"));
    assert!(body.contains("冬堡"));

    let _ = fs::remove_dir_all(&p);
}

/// §5.1 分章提要文件化：章节写进 `## 分章`、能原样读回，
/// 且 `read_summary` 不含章节（老读法行为不变）。
#[test]
fn chapters_roundtrip_through_summary_file() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_chapters_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();

    let chapters = vec![
        (1, 20, "两人在冬堡相识。".to_string()),
        (21, 40, "同行南下，途经雪原。".to_string()),
    ];
    let path = vault
        .write_summary_with_chapters(
            "苏菲18",
            "chat-1",
            40,
            "2026-12-03 21:14:00",
            "两人从冬堡走到镇上。",
            &chapters,
        )
        .unwrap();
    let book = "苏菲18_chat-1";
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("## 分章"), "{text}");
    assert!(text.contains("- 消息 1~20：两人在冬堡相识。"), "{text}");

    // 读回：章节按顺序、字段完整
    let back = vault.read_chapters(book);
    assert_eq!(back, chapters, "章节应原样读回");
    // 滚动提要：不含章节小节，老读法拿到的还是那一段
    let summary = vault.read_summary(book).unwrap();
    assert_eq!(summary, "两人从冬堡走到镇上。");
    assert!(!summary.contains("分章"));

    // 文件里没有分章小节时读回空
    vault
        .write_summary("苏菲18", "chat-1", 40, "2026-12-03 21:14:00", "只有一段。")
        .unwrap();
    assert!(vault.read_chapters(book).is_empty());

    let _ = fs::remove_dir_all(&p);
}

#[test]
fn wikilinks_stay_in_store_and_strip_on_prompt() {
    let lore = "---\ntype: lore\nbook: \"苏菲18\"\ncategory: \"设定\"\nkeys: [\"灵根\"]\nsecondary_keys: []\nconstant: true\nselective: true\norder: 0\ndepth: null\nenabled: true\n---\n\n[[灵根]]分五行，[[修真境界|境界]]共九层，见 [[万界大陆]]。\n";
    let entry = parse_lore(lore).unwrap();
    // 进库时保留双链，这样导出写回文件不会丢关系
    assert_eq!(
        entry.content,
        "[[灵根]]分五行，[[修真境界|境界]]共九层，见 [[万界大陆]]。"
    );
    // 进提示词前才剥成纯文字
    assert_eq!(
        strip_wikilinks(&entry.content),
        "灵根分五行，境界共九层，见 万界大陆。"
    );
    // 没有闭合的括号原样保留，不吞字
    assert_eq!(strip_wikilinks("前 [[未闭合"), "前 [[未闭合");
}

#[test]
fn manual_link_section_survives_reimport_and_reexport() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_links_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();

    let entry = BookEntry {
        title: "灵根".into(),
        category: "设定".into(),
        keys: vec!["灵根".into()],
        secondary_keys: vec![],
        content: "灵根分五行。".into(),
        constant: true,
        selective: true,
        order: 0,
        depth: None,
        enabled: true,
    };
    vault
        .write_book("测试书", std::slice::from_ref(&entry))
        .unwrap();
    let path = vault.book_dir("测试书").join("设定").join("灵根.md");
    let mut text = fs::read_to_string(&path).unwrap();
    text.push_str("\n## 相关\n\n- [[修真境界]] — 境界进阶的前提\n");
    fs::write(&path, &text).unwrap();

    // 读进库：关系段不进 content，双链保留
    let read = vault.read_book("测试书").unwrap();
    assert_eq!(read[0].content, "灵根分五行。");

    // 再导出：手写的关系段必须还在
    vault.write_book("测试书", &read).unwrap();
    let after = fs::read_to_string(&path).unwrap();
    assert!(after.contains("## 相关"), "导出后丢掉了相关段");
    assert!(after.contains("[[修真境界]]"), "导出后丢掉了双链");
    assert!(after.contains("灵根分五行。"));

    // 正文里带双链时，导出也不能把它们抹掉
    let mut with_inline = read[0].clone();
    with_inline.content = "灵根分五行，见 [[修真境界]]。".into();
    let mut body = fs::read_to_string(&path).unwrap();
    body = body.replace("灵根分五行。", "灵根分五行，见 [[修真境界]]。");
    fs::write(&path, &body).unwrap();
    vault
        .write_book("测试书", std::slice::from_ref(&with_inline))
        .unwrap();
    let after_inline = fs::read_to_string(&path).unwrap();
    assert!(
        after_inline.contains("见 [[修真境界]]。"),
        "导出把正文里的双链抹掉了"
    );

    let _ = fs::remove_dir_all(&p);
}

#[test]
fn snapshot_copies_books_and_prunes_old_ones() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_snap_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(p.join("vault"));
    vault.ensure().unwrap();
    let book = vault.book_dir("测试书").join("设定");
    fs::create_dir_all(&book).unwrap();
    fs::write(book.join("灵根.md"), "---\ntype: lore\n---\n\n灵根分五行。").unwrap();

    // 造假的三份旧快照；新的一份进来后最老的 100 被裁掉
    let snaps = p.join(SNAPSHOT_DIR);
    for old in ["100", "200", "300"] {
        fs::create_dir_all(snaps.join(old)).unwrap();
    }
    let created = vault.snapshot(3).unwrap().unwrap();
    assert!(created.join("测试书").join("设定").join("灵根.md").exists());
    assert!(!snaps.join("100").exists(), "最老的快照应被裁掉");
    assert!(snaps.join("200").exists() && snaps.join("300").exists());
    assert_eq!(
        fs::read_dir(&snaps).unwrap().flatten().count(),
        3,
        "快照数量应被裁到 keep 份"
    );

    let _ = fs::remove_dir_all(&p);
}

#[test]
fn aliases_merge_into_existing_note() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_alias_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(p.join("vault"));
    vault.ensure().unwrap();
    let dir = vault.book_dir("测试书").join("角色");
    fs::create_dir_all(&dir).unwrap();

    assert!(vault
        .append_entity_fact("测试书", "角色", "维尔", "- [关系] 维尔 是 导师 #角色")
        .unwrap());
    // 前缀包含 → 并入「维尔」
    assert!(vault
        .append_entity_fact(
            "测试书",
            "角色",
            "维尔老师",
            "- [关系] 维尔老师 教 魔法 #角色"
        )
        .unwrap());
    // 两个字差一个字：保守不合并（可能是两个人），另开一份
    assert!(vault
        .append_entity_fact("测试书", "角色", "维乐", "- [身份] 维乐 是 商贩 #角色")
        .unwrap());
    let mut names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec!["维乐.md".to_string(), "维尔.md".to_string()],
        "两字名不合并: {names:?}"
    );
    let text = fs::read_to_string(dir.join("维尔.md")).unwrap();
    assert!(text.contains("维尔老师 教 魔法"));

    // 完全不同的名字照旧新开
    assert!(vault
        .append_entity_fact("测试书", "角色", "苏菲", "- [身份] 苏菲 是 学生 #角色")
        .unwrap());
    assert!(dir.join("苏菲.md").is_file());

    let _ = fs::remove_dir_all(&p);
}

#[test]
fn edit_distance_is_char_based() {
    assert_eq!(edit_distance("维尔", "维乐"), 1);
    assert_eq!(edit_distance("冬堡", "冬堡城"), 1);
    assert_eq!(edit_distance("苏菲", "苏菲儿"), 1);
    assert_eq!(edit_distance("苏菲", "维尔"), 2);
}

#[test]
fn entity_facts_append_once_per_file() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_entity_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(p.join("vault"));
    vault.ensure().unwrap();

    assert!(vault
        .append_entity_fact("测试书", "角色", "苏菲", "苏菲 是 冬堡学院的学生")
        .unwrap());
    // 同一句不重复写
    assert!(!vault
        .append_entity_fact("测试书", "角色", "苏菲", "苏菲 是 冬堡学院的学生")
        .unwrap());
    assert!(vault
        .append_entity_fact("测试书", "角色", "苏菲", "苏菲 住在 冬堡")
        .unwrap());

    let path = vault.book_dir("测试书").join("角色").join("苏菲.md");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("type: entity"));
    assert!(text.contains("category: \"角色\""));
    assert_eq!(text.matches("冬堡学院的学生").count(), 1);
    assert!(text.contains("苏菲 住在 冬堡"));
    // 实体笔记不是世界书条目，不该被当成设定读回来
    assert!(vault.read_book("测试书").unwrap().is_empty());

    let _ = fs::remove_dir_all(&p);
}

/// 模型把同一条事实换个类型再报一遍时，不应再落一行。
/// 实测里 `苏菲 效力于 主角` 被依次标成 关系 / 身份 / 立场，整行去重全拦不住。
#[test]
fn entity_fact_dedupes_across_type_labels() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_entity_type_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(p.join("vault"));
    vault.ensure().unwrap();

    assert!(vault
        .append_entity_fact("测试书", "角色", "苏菲", "[关系] 苏菲 效力于 主角 #角色")
        .unwrap());
    // 同一句话换个类型：跳过
    assert!(!vault
        .append_entity_fact("测试书", "角色", "苏菲", "[身份] 苏菲 效力于 主角 #角色")
        .unwrap());
    assert!(!vault
        .append_entity_fact("测试书", "角色", "苏菲", "[立场] 苏菲 效力于 主角 #角色")
        .unwrap());
    // 正文不同就该写
    assert!(vault
        .append_entity_fact(
            "测试书",
            "角色",
            "苏菲",
            "[身份] 苏菲 效力于 星辉之环 #角色"
        )
        .unwrap());
    // 双链行和事实行不算重复
    assert!(vault
        .append_entity_fact("测试书", "角色", "苏菲", "效力于 [[主角]]")
        .unwrap());

    let path = vault.book_dir("测试书").join("角色").join("苏菲.md");
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(text.matches("苏菲 效力于 主角").count(), 1, "{text}");
    assert!(text.contains("效力于 [[主角]]"));

    let _ = fs::remove_dir_all(&p);
}

/// 待确认事实要落在独立区块里，不能混进「记忆」，也不能跨区重复。
#[test]
fn pending_fact_goes_into_its_own_section() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_pending_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(p.join("vault"));
    vault.ensure().unwrap();

    assert!(vault
        .append_entity_fact("测试书", "角色", "苏菲", "[关系] 苏菲 效力于 主角 #角色")
        .unwrap());
    assert!(vault
        .append_entity_pending("测试书", "角色", "苏菲", "[身份] 苏菲 担任 恋人 #角色")
        .unwrap());
    // 再报一次同样的待确认事实：不写第二行
    assert!(!vault
        .append_entity_pending("测试书", "角色", "苏菲", "[立场] 苏菲 担任 恋人 #角色")
        .unwrap());
    // 已确认句不能再进待确认区
    assert!(!vault
        .append_entity_pending("测试书", "角色", "苏菲", "[身份] 苏菲 效力于 主角 #角色")
        .unwrap());

    let path = vault.book_dir("测试书").join("角色").join("苏菲.md");
    let text = fs::read_to_string(&path).unwrap();
    let (memory, pending) = text.split_once("## 待确认").expect("应当新建待确认区块");
    assert!(
        !memory.contains("苏菲 担任 恋人"),
        "待确认的不许进记忆区：{memory}"
    );
    assert!(
        pending.contains("- [身份] 苏菲 担任 恋人 #角色"),
        "{pending}"
    );
    assert_eq!(text.matches("苏菲 担任 恋人").count(), 1, "{text}");
    // 记忆区仍是原来的高置信事实
    assert!(memory.contains("- [关系] 苏菲 效力于 主角 #角色"));

    let _ = fs::remove_dir_all(&p);
}

/// 待确认的行在后来拿到原文证据时要升级进记忆区，不能永远卡在待确认。
#[test]
fn pending_fact_promotes_into_memory_once_confirmed() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_promote_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(p.join("vault"));
    vault.ensure().unwrap();

    assert!(vault
        .append_entity_pending("测试书", "角色", "苏菲", "[身份] 苏菲 担任 恋人 #角色")
        .unwrap());
    assert!(vault
        .append_entity_pending("测试书", "角色", "苏菲", "[喜好] 苏菲 喜爱 甜食 #角色")
        .unwrap());

    // 同一句话这次抄到了原文，类型改成关系也要认出来
    assert!(vault
        .append_entity_fact("测试书", "角色", "苏菲", "[关系] 苏菲 担任 恋人 #角色")
        .unwrap());

    let path = vault.book_dir("测试书").join("角色").join("苏菲.md");
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(text.matches("苏菲 担任 恋人").count(), 1, "{text}");
    let (memory, pending) = text.split_once("## 待确认").expect("甜食那条还待确认");
    assert!(
        memory.contains("- [关系] 苏菲 担任 恋人 #角色"),
        "确认后应进记忆区：{memory}"
    );
    assert!(!pending.contains("苏菲 担任 恋人"), "{pending}");
    assert!(pending.contains("苏菲 喜爱 甜食"), "{pending}");

    // 待确认区被搬空时整个标题要消失
    assert!(vault
        .append_entity_fact("测试书", "角色", "苏菲", "[喜好] 苏菲 喜爱 甜食 #角色")
        .unwrap());
    let text = fs::read_to_string(&path).unwrap();
    assert!(
        !text.contains("## 待确认"),
        "待确认区空了不该留空标题：{text}"
    );

    let _ = fs::remove_dir_all(&p);
}

/// 真机验证（第二阶段）发现的：同一段对话重复整理，模型每轮换个说法，
/// 「苏菲 是 学生」/「苏菲 是 住在宿舍楼顶的学生」会并排堆进待确认区。
#[test]
fn near_same_pending_fact_is_not_written_twice() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_nearfact_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(p.join("vault"));
    vault.ensure().unwrap();

    assert!(vault
        .append_entity_pending("测试书", "角色", "苏菲", "[身份] 苏菲 是 学生 #角色")
        .unwrap());
    // 换了说法、多了一层定语：同一件事，不写第二行
    assert!(!vault
        .append_entity_pending(
            "测试书",
            "角色",
            "苏菲",
            "[身份] 苏菲 是 住在宿舍楼顶的学生 #角色"
        )
        .unwrap());
    // 真正不同的事实照常落盘
    assert!(vault
        .append_entity_pending("测试书", "角色", "苏菲", "[事件] 苏菲 描述 昨晚 #角色")
        .unwrap());
    assert!(vault
        .append_entity_pending(
            "测试书",
            "角色",
            "苏菲",
            "[身份] 苏菲 担任 串冰糖葫芦的人 #角色"
        )
        .unwrap());

    let path = vault.book_dir("测试书").join("角色").join("苏菲.md");
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(text.matches("苏菲 是").count(), 1, "{text}");
    assert!(text.contains("苏菲 描述 昨晚"), "{text}");
    assert!(text.contains("苏菲 担任 串冰糖葫芦的人"), "{text}");

    // 待确认的近义句，后来被抄到原文确认：升级进记忆区，而不是留下两条
    assert!(vault
        .append_entity_fact(
            "测试书",
            "角色",
            "苏菲",
            "[身份] 苏菲 是 住在宿舍楼顶的学生 #角色"
        )
        .unwrap());
    let text = fs::read_to_string(&path).unwrap();
    let (memory, pending) = text.split_once("## 待确认").expect("还有两条待确认放着");
    assert_eq!(memory.matches("苏菲 是").count(), 1, "{memory}");
    assert!(
        !pending.contains("苏菲 是"),
        "近义升级后待确认区不该留着：{pending}"
    );

    let _ = fs::remove_dir_all(&p);
}

/// 前端「记忆」面板要能读到实体笔记里的事实，且已确认/待确认分开。
#[test]
fn list_entity_notes_returns_both_sections() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_listnotes_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(p.join("vault"));
    vault.ensure().unwrap();

    vault
        .append_entity_fact("测试书", "角色", "苏菲", "[关系] 苏菲 效力于 主角 #角色")
        .unwrap();
    vault
        .append_entity_pending("测试书", "角色", "苏菲", "[身份] 苏菲 担任 恋人 #角色")
        .unwrap();
    vault
        .append_entity_fact("测试书", "地点", "冬堡", "[设定] 冬堡 在 北境 #地点")
        .unwrap();

    let notes = vault.list_entity_notes("测试书");
    assert_eq!(notes.len(), 2, "两篇笔记：{notes:?}");
    let sufei = notes.iter().find(|n| n.name == "苏菲").unwrap();
    assert_eq!(sufei.category, "角色");
    assert_eq!(sufei.memory, vec!["[关系] 苏菲 效力于 主角 #角色"]);
    assert_eq!(sufei.pending, vec!["[身份] 苏菲 担任 恋人 #角色"]);
    let dongbao = notes.iter().find(|n| n.name == "冬堡").unwrap();
    assert_eq!(dongbao.pending.len(), 0);

    let _ = fs::remove_dir_all(&p);
}

#[test]
fn split_note_facts_skips_backlink_lines() {
    let text = "# 苏菲\n\n## 记忆\n- [关系] 苏菲 效力于 主角 #角色\n- 效力于 [[主角]]\n\n## 待确认\n- [身份] 苏菲 担任 恋人 #角色\n";
    let (memory, pending) = split_note_facts(text);
    assert_eq!(memory, vec!["[关系] 苏菲 效力于 主角 #角色"]);
    assert_eq!(pending, vec!["[身份] 苏菲 担任 恋人 #角色"]);
}

#[test]
fn reclassify_moves_file_and_keeps_links() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_reclass_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(p.join("vault"));
    vault.ensure().unwrap();

    let entry = BookEntry {
        title: "灵根".into(),
        category: "设定".into(),
        keys: vec!["灵根".into()],
        secondary_keys: vec![],
        content: "灵根分五行，见 [[修真境界]]。".into(),
        constant: true,
        selective: true,
        order: 0,
        depth: None,
        enabled: true,
    };
    vault.write_book("测试书", &[entry]).unwrap();
    let text = fs::read_to_string(vault.book_dir("测试书").join("设定").join("灵根.md")).unwrap();
    assert!(
        text.contains("tags: [\"lore\", \"设定\", \"灵根\"]"),
        "{text}"
    );

    assert!(vault.move_to_category("测试书", "灵根", "道具").unwrap());
    let moved = vault.book_dir("测试书").join("道具").join("灵根.md");
    assert!(moved.is_file());
    assert!(!vault
        .book_dir("测试书")
        .join("设定")
        .join("灵根.md")
        .exists());
    let text = fs::read_to_string(&moved).unwrap();
    assert!(text.contains("category: \"道具\""));
    assert!(text.contains("tags: [\"lore\", \"道具\", \"灵根\"]"));
    assert!(text.contains("[[修真境界]]"), "双链不能丢");
    // 读回来还是同一条，只是类目变了
    let back = vault.read_book("测试书").unwrap();
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].category, "道具");
    // 类目不在五类里就不动
    assert!(!vault
        .move_to_category("测试书", "灵根", "乱七八糟")
        .unwrap());

    let _ = fs::remove_dir_all(&p);
}

#[test]
fn unsafe_names_stay_on_disk_safely() {
    assert!(!safe_name("../etc/passwd", 40).contains('/'));
    assert_ne!(safe_name("", 10), "");
    assert_eq!(safe_name("苏菲18", 10), "苏菲18");
}

#[test]
fn trash_dir_is_not_scanned_as_entity_notes() {
    // 回归：把笔记挪进 `_回收站` 之后，sync 又把它当成新笔记收编了，
    // 于是 state.notes 里多出 `_回收站/你` 这种键 —— 等于「删除」没删掉。
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_trash_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(p.join("vault"));
    vault.ensure().unwrap();

    let book = "测试书";
    assert!(vault
        .append_entity_fact(book, "角色", "苏菲", "[身份] 苏菲 是 学生")
        .unwrap());
    // 用户把笔记挪进回收站（Obsidian 里删除就是这个效果）
    let trash = vault.book_dir(book).join("_回收站");
    fs::create_dir_all(&trash).unwrap();
    fs::rename(
        vault.book_dir(book).join("角色").join("苏菲.md"),
        trash.join("苏菲.md"),
    )
    .unwrap();

    let sync = vault.sync_note_state(book).unwrap();
    assert_eq!(sync.deleted, vec!["角色/苏菲".to_string()]);
    assert_eq!(sync.adopted, 0, "回收站里的笔记不该被收编");
    let keys = vault.note_titles(book);
    assert!(
        keys.iter().all(|k| !k.starts_with("_回收站")),
        "回收站不该出现在笔记清单里: {keys:?}"
    );
}

#[test]
fn deleted_entity_note_is_not_resurrected() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_tomb_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(p.join("vault"));
    vault.ensure().unwrap();

    assert!(vault
        .append_entity_fact("测试书", "角色", "维尔", "[关系] 维尔 是 苏菲的导师")
        .unwrap());
    let path = vault.book_dir("测试书").join("角色").join("维尔.md");
    assert!(path.is_file());

    // 用户在 Obsidian 里删掉这份档案
    fs::remove_file(&path).unwrap();
    let sync = vault.sync_note_state("测试书").unwrap();
    assert_eq!(sync.deleted, vec!["角色/维尔".to_string()]);
    assert!(sync.restored.is_empty());

    // 下一轮提取又提到维尔：不再重建，等于删除生效
    assert!(!vault
        .append_entity_fact("测试书", "角色", "维尔", "[关系] 维尔 是 苏菲的导师")
        .unwrap());
    assert!(!path.exists(), "删掉的笔记不该被复活");

    // 换一条内容也不行，墓碑是按实体而不是按句子记的
    assert!(!vault
        .append_entity_fact("测试书", "角色", "维尔", "[事件] 维尔 离开了北境")
        .unwrap());
    assert!(!path.exists());

    let _ = fs::remove_dir_all(&p);
}

#[test]
fn restored_entity_note_clears_tombstone() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_restore_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(p.join("vault"));
    vault.ensure().unwrap();

    vault
        .append_entity_fact("测试书", "地点", "冬堡", "[设定] 冬堡 在 北境")
        .unwrap();
    let path = vault.book_dir("测试书").join("地点").join("冬堡.md");
    let original = fs::read_to_string(&path).unwrap();
    fs::remove_file(&path).unwrap();
    assert_eq!(
        vault.sync_note_state("测试书").unwrap().deleted,
        vec!["地点/冬堡".to_string()]
    );

    // 用户自己把笔记放回来（内容照旧）
    fs::write(&path, &original).unwrap();
    let sync = vault.sync_note_state("测试书").unwrap();
    assert_eq!(sync.restored, vec!["地点/冬堡".to_string()]);
    assert!(sync.deleted.is_empty());

    // 恢复之后又能正常追加
    assert!(vault
        .append_entity_fact("测试书", "地点", "冬堡", "[设定] 冬堡 有座法师学院")
        .unwrap());
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("法师学院"), "{text}");

    let _ = fs::remove_dir_all(&p);
}

#[test]
fn user_written_entity_notes_are_adopted_once() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_adopt_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(p.join("vault"));
    vault.ensure().unwrap();

    let dir = vault.book_dir("测试书").join("事件");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("雪夜.md"),
        "---\ntype: entity\ncategory: \"事件\"\n---\n\n# 雪夜\n\n## 记忆\n\n- 维尔的剑断在雪里\n",
    )
    .unwrap();

    let first = vault.sync_note_state("测试书").unwrap();
    assert_eq!(first.adopted, 1);
    assert!(first.deleted.is_empty());
    // 收编过的笔记，用户删掉也能被记账
    fs::remove_file(dir.join("雪夜.md")).unwrap();
    assert_eq!(
        vault.sync_note_state("测试书").unwrap().deleted,
        vec!["事件/雪夜".to_string()]
    );

    let _ = fs::remove_dir_all(&p);
}

#[test]
fn entity_names_skips_settings_bucket_and_keeps_ordinary_categories() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_entity_names_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(p.join("vault"));
    vault.ensure().unwrap();

    let book = "测试书";
    let dir = vault.book_dir(book);
    for (cat, names) in [
        ("角色", vec!["苏菲", "维尔"]),
        ("地点", vec!["冬堡"]),
        ("道具", vec!["青玉戒指"]),
        ("事件", vec!["雪夜"]),
        // 设定是兜底桶：真实的设定条目和卡片元信息都堆在这里
        ("设定", vec!["修真境界", "第二人称", "NPC状态栏"]),
    ] {
        let d = dir.join(cat);
        fs::create_dir_all(&d).unwrap();
        for n in names {
            fs::write(d.join(format!("{n}.md")), "# x\n").unwrap();
        }
    }

    let names = vault.entity_names(book);
    // 字典序（Unicode 码点）：冬 51AC < 维 7EF4 < 苏 82CF < 雪 96EA < 青 9752
    assert_eq!(names, vec!["冬堡", "维尔", "苏菲", "雪夜", "青玉戒指"]);
    // 兜底桶里的元信息绝不能进名单
    assert!(!names.iter().any(|n| n == "第二人称"));
    assert!(!names.iter().any(|n| n == "NPC状态栏"));
    assert!(!names.iter().any(|n| n == "修真境界"));

    let _ = fs::remove_dir_all(&p);
}

/// 同一批行重放不该在正文里留重复块：一次失败重试就多一份剧情，
/// 反向导入还会把它当成新消息写回库，越同步越脏。
#[test]
fn appending_the_same_rows_twice_leaves_one_copy() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_vault_dup_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();

    let batch = vec![row(1, "user", "第一句"), row(2, "assistant", "第二句")];
    let path = vault
        .append_rows("苏菲", "sophie", "chat-1", "苏菲18", &batch)
        .unwrap();

    // 原样再追加一遍（模拟失败后重放）
    vault
        .append_rows("苏菲", "sophie", "chat-1", "苏菲18", &batch)
        .unwrap();
    let parsed = Vault::parse_file(&path).unwrap();
    assert_eq!(parsed.len(), 2, "同一个 id 只能有一份正文");
    assert_eq!(parsed[0].content, "第一句");
    assert_eq!(parsed[1].content, "第二句");

    let text = fs::read_to_string(&path).unwrap();
    let (front, _) = split_front(&text);
    assert_eq!(
        front_field(front, "messages"),
        Some("2"),
        "统计字段不能跟着重放翻倍"
    );

    // 夹着新消息一起重放：只补新的那条
    let mixed = vec![row(2, "assistant", "第二句"), row(3, "user", "第三句")];
    vault
        .append_rows("苏菲", "sophie", "chat-1", "苏菲18", &mixed)
        .unwrap();
    let parsed = Vault::parse_file(&path).unwrap();
    assert_eq!(parsed.len(), 3);
    assert_eq!(parsed[2].content, "第三句");

    let _ = fs::remove_dir_all(&p);
}

// ---------- 书名冲突：同名会话各自成书 ----------

/// 临时库目录（每个用例一个自己的，避免并行跑时互相踩）。
fn temp_vault(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_vaultkey_{tag}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    p
}

/// 同名会话（用户重开了一个同名对话）必须落在不同的书目录里。
///
/// 旧结构目录名只有标题，两条同名会话挤在一本书里，后写的直接盖掉先写的——
/// 剧情凭空消失。现在目录键带会话 id，各写各的。
#[test]
fn same_title_sessions_get_separate_books() {
    let p = temp_vault("same_title");
    let vault = Vault::new(&p);
    vault.ensure().unwrap();

    let a = vault
        .write_chat(
            "苏菲",
            "sophie",
            "chat-a",
            "苏菲18",
            &[row(1, "user", "甲的台词")],
        )
        .unwrap();
    let b = vault
        .write_chat(
            "苏菲",
            "sophie",
            "chat-b",
            "苏菲18",
            &[row(1, "user", "乙的台词")],
        )
        .unwrap();

    assert_ne!(a, b, "同名会话必须落在不同的书目录里");
    assert!(
        a.starts_with(p.join("苏菲18_chat-a")),
        "目录键要带会话 id：{}",
        a.display()
    );
    assert!(
        b.starts_with(p.join("苏菲18_chat-b")),
        "目录键要带会话 id：{}",
        b.display()
    );
    assert_eq!(Vault::parse_file(&a).unwrap()[0].content, "甲的台词");
    assert_eq!(Vault::parse_file(&b).unwrap()[0].content, "乙的台词");

    let _ = fs::remove_dir_all(&p);
}

/// 跨会话的消息 id 可以重号，两条都得留着。
///
/// 去重只在**自己那本书**里做：不同会话的消息 id 重号不是重复，是两条剧情。
#[test]
fn identical_message_ids_in_two_sessions_both_survive() {
    let p = temp_vault("same_id");
    let vault = Vault::new(&p);
    vault.ensure().unwrap();

    vault
        .append_rows(
            "苏菲",
            "sophie",
            "chat-a",
            "苏菲18",
            &[row(1, "user", "甲")],
        )
        .unwrap();
    let b = vault
        .append_rows(
            "苏菲",
            "sophie",
            "chat-b",
            "苏菲18",
            &[row(1, "user", "乙")],
        )
        .unwrap();

    // 各自的去重只看自己那本
    let a = vault
        .append_rows(
            "苏菲",
            "sophie",
            "chat-a",
            "苏菲18",
            &[row(1, "user", "甲"), row(2, "user", "甲的第二句")],
        )
        .unwrap();
    assert_eq!(Vault::parse_file(&a).unwrap().len(), 2);
    let parsed_b = Vault::parse_file(&b).unwrap();
    assert_eq!(parsed_b.len(), 1, "另一条会话的消息不能被当成重复删掉");
    assert_eq!(parsed_b[0].content, "乙");

    let _ = fs::remove_dir_all(&p);
}

/// 别人的书不写：frontmatter 里的会话 id 对不上就报错，正文一个字不动。
#[test]
fn append_refuses_to_write_into_another_sessions_book() {
    let p = temp_vault("foreign");
    let vault = Vault::new(&p);
    vault.ensure().unwrap();

    let path = vault
        .write_chat(
            "苏菲",
            "sophie",
            "chat-a",
            "苏菲18",
            &[row(1, "user", "甲")],
        )
        .unwrap();
    // 把文件里的会话标记改成别的会话（模拟文件被挪走、手工改过）
    let text = fs::read_to_string(&path).unwrap();
    let text = text.replace("chat: \"chat-a\"", "chat: \"chat-b\"");
    fs::write(&path, text).unwrap();

    let err = vault
        .append_rows(
            "苏菲",
            "sophie",
            "chat-a",
            "苏菲18",
            &[row(2, "user", "乙")],
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("chat-b"),
        "错误要说明这本书是谁的：{err}"
    );
    assert_eq!(
        Vault::parse_file(&path).unwrap().len(),
        1,
        "被拒绝的写入不能改动别人的正文"
    );

    let _ = fs::remove_dir_all(&p);
}

// ---------- 目录迁移 ----------

/// 造一个旧结构的目录：目录名是纯标题，正文 frontmatter 里有会话 id。
fn make_legacy_book(root: &Path, name: &str, chat: Option<&str>) {
    let dir = root.join(name).join(BODY_DIR);
    fs::create_dir_all(&dir).unwrap();
    let chat_line = chat.map(|c| format!("chat: \"{c}\"\n")).unwrap_or_default();
    fs::write(
        dir.join("卷1.md"),
        format!(
            "---\ntype: chat\nbook: \"{name}\"\n{chat_line}title: \"{name}\"\n---\n\n# {name}\n"
        ),
    )
    .unwrap();
}

/// 旧目录（纯标题）迁到新键（标题_会话id），文件里的 book 字段也跟着改。
#[test]
fn legacy_book_dir_migrates_to_session_key() {
    let p = temp_vault("migrate");
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    make_legacy_book(&p, "苏菲18", Some("chat-a"));

    let report = vault
        .migrate_book_dirs(&[("chat-a".to_string(), "苏菲18".to_string())])
        .unwrap();
    assert_eq!(
        report.migrated,
        vec![("苏菲18".to_string(), "苏菲18_chat-a".to_string())]
    );
    assert!(report.kept.is_empty());

    let moved = p.join("苏菲18_chat-a").join(BODY_DIR).join("卷1.md");
    assert!(moved.is_file(), "旧目录要搬到新键上");
    assert!(!p.join("苏菲18").exists(), "旧目录名不该留在原地");

    let text = fs::read_to_string(&moved).unwrap();
    let (front, _) = split_front(&text);
    assert_eq!(
        front_field(front, "book"),
        Some("苏菲18_chat-a"),
        "book 字段写的是目录键"
    );
    assert_eq!(front_field(front, "chat"), Some("chat-a"), "会话 id 不能变");

    let _ = fs::remove_dir_all(&p);
}

/// 老文件没有会话标记，但这条标题下只有一条会话 → 认领。
#[test]
fn legacy_dir_without_owner_is_claimed_when_unambiguous() {
    let p = temp_vault("migrate_ownerless");
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    make_legacy_book(&p, "苏菲18", None);

    let report = vault
        .migrate_book_dirs(&[("chat-a".to_string(), "苏菲18".to_string())])
        .unwrap();
    assert_eq!(report.migrated.len(), 1);
    assert!(p.join("苏菲18_chat-a").join(BODY_DIR).is_dir());

    let _ = fs::remove_dir_all(&p);
}

/// 归属不明就不认领：目录没有会话标记，又有两条同名会话 → 留在原处并报告。
#[test]
fn ambiguous_legacy_dir_is_left_alone() {
    let p = temp_vault("migrate_ambiguous");
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    make_legacy_book(&p, "苏菲18", None);

    let chats = vec![
        ("chat-a".to_string(), "苏菲18".to_string()),
        ("chat-b".to_string(), "苏菲18".to_string()),
    ];
    let report = vault.migrate_book_dirs(&chats).unwrap();
    assert!(report.migrated.is_empty(), "认不准就不能搬");
    assert_eq!(report.kept, vec!["苏菲18".to_string()]);
    assert!(p.join("苏菲18").is_dir(), "认不准的目录要留在原处");
    assert!(!p.join("苏菲18_chat-a").exists());
    assert!(!p.join("苏菲18_chat-b").exists());

    let _ = fs::remove_dir_all(&p);
}

/// 目录里混着两条会话的正文 → 拆不开，留在原处。
#[test]
fn legacy_dir_with_two_owners_is_left_alone() {
    let p = temp_vault("migrate_two_owners");
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    make_legacy_book(&p, "苏菲18", Some("chat-a"));
    let other = p.join("苏菲18").join(BODY_DIR).join("卷2.md");
    fs::write(
        &other,
        "---\ntype: chat\nbook: \"苏菲18\"\nchat: \"chat-b\"\ntitle: \"苏菲18\"\n---\n\n# 苏菲18\n",
    )
    .unwrap();

    let chats = vec![
        ("chat-a".to_string(), "苏菲18".to_string()),
        ("chat-b".to_string(), "苏菲18".to_string()),
    ];
    let report = vault.migrate_book_dirs(&chats).unwrap();
    assert!(report.migrated.is_empty(), "混着两个会话的目录不能乱搬");
    assert_eq!(report.kept, vec!["苏菲18".to_string()]);
    assert!(p.join("苏菲18").is_dir());

    let _ = fs::remove_dir_all(&p);
}

/// frontmatter 的会话 id 指向别的会话 → 不认领（那是别人的书）。
#[test]
fn legacy_dir_owned_by_another_session_is_left_alone() {
    let p = temp_vault("migrate_other_owner");
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    make_legacy_book(&p, "苏菲18", Some("chat-z"));

    let report = vault
        .migrate_book_dirs(&[("chat-a".to_string(), "苏菲18".to_string())])
        .unwrap();
    assert!(report.migrated.is_empty());
    assert_eq!(report.kept, vec!["苏菲18".to_string()]);
    assert!(p.join("苏菲18").is_dir());

    let _ = fs::remove_dir_all(&p);
}

/// 书键必须就是目录名：目录名会再过一遍文件名清洗，两边对不上就会认错书。
#[test]
fn book_key_is_a_stable_directory_name() {
    let vault = Vault::new(".");
    for (title, chat) in [
        ("苏菲18", "chat-1794867732162-1"),
        ("苏菲18", "chat-abc-"),
        ("带/斜杠的标题", "chat-1"),
        ("   ", "chat-1"),
        (
            "很长很长很长很长很长很长很长很长很长很长很长很长很长很长很长很长很长很长很长很长很长很长很长很长很长的标题",
            "chat-1794867732162-1",
        ),
    ] {
        let key = Vault::book_key(title, chat);
        assert!(
            key.chars().count() <= 120,
            "键不能超过 120 字：{}",
            key.chars().count()
        );
        let dir_name = vault
            .book_dir(&key)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        assert_eq!(dir_name, key, "键必须就是目录名：{title} / {chat}");
    }
}

#[test]
fn one_entity_keeps_one_page_across_categories() {
    // 同一个人的事实会分属不同类目（喜好归角色、住处归设定）。
    // 类别只是文件夹，人只有一位：第二类事实必须回到第一页，不能再开一张。
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_one_page_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();

    vault
        .append_entity_fact("冬堡的雪", "角色", "苏菲", "[喜好] 苏菲 喜欢 糖葫芦 #角色")
        .unwrap();
    let second = vault
        .append_entity_fact("冬堡的雪", "设定", "苏菲", "[设定] 苏菲 住在 冬堡 #设定")
        .unwrap();
    assert!(second, "第二条事实应当写进已有的那一页");

    let first_page = p.join("冬堡的雪").join("角色").join("苏菲.md");
    let text = fs::read_to_string(&first_page).unwrap();
    assert!(
        text.contains("喜欢 糖葫芦"),
        "第一页要留着原来的事实：{text}"
    );
    assert!(text.contains("住在 冬堡"), "第二条事实要并进来：{text}");
    assert!(
        !p.join("冬堡的雪").join("设定").join("苏菲.md").exists(),
        "不允许为同一个人再开一份设定页"
    );
    assert_eq!(
        vault.note_category("冬堡的雪", "苏菲").as_deref(),
        Some("角色")
    );

    // 待确认的行也不能另开页：中置信事实要落回同一张笔记的待确认区
    let pending_second = vault
        .append_entity_pending("冬堡的雪", "地点", "苏菲", "[地点] 苏菲 守着 旧钟楼")
        .unwrap();
    assert!(pending_second, "待确认事实也应写进已有那一页");
    let text = fs::read_to_string(&first_page).unwrap();
    assert!(text.contains("守着 旧钟楼"), "{text}");
    assert!(!p.join("冬堡的雪").join("地点").join("苏菲.md").exists());

    let _ = fs::remove_dir_all(&p);
}

/// 自进化：同一件事的两种说法合成一条，动作写进 `## 演化`。
#[test]
fn evolve_merges_near_duplicate_facts() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_evolve_merge_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    let book = "翁法书";
    let path = vault.book_dir(book).join("角色").join("苏菲.md");
    let text = "---\ntype: entity\n---\n\n# 苏菲\n\n## 记忆\n\n- [喜好] 苏菲 喜欢 冬堡的糖葫芦 #角色\n- [喜好] 苏菲 爱 冬堡的糖葫芦 #角色\n";
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();

    let out = vault.evolve_book(book).unwrap();
    assert_eq!(out.len(), 1, "一篇笔记应当发生动作");
    assert!(!out[0].actions.is_empty());

    let next = fs::read_to_string(&path).unwrap();
    let section = next.split("## 演化").next().unwrap();
    let facts: Vec<&str> = section
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("- ["))
        .collect();
    assert_eq!(facts.len(), 1, "近义两句要合成一条：{next}");
    assert!(
        facts[0].contains("喜欢 冬堡的糖葫芦"),
        "留下信息更全的那条：{next}"
    );
    assert!(next.contains("## 演化"), "动作要落进演化区：{next}");
    assert!(next.contains("合并："), "{next}");

    // 再跑一遍什么都不该做：幂等
    let again = vault.evolve_book(book).unwrap();
    assert!(again.is_empty(), "第二次整理不应再产生动作：{again:?}");
    let _ = fs::remove_dir_all(&p);
}

/// 自进化：同一槽位的旧状态被新状态顶掉，旧值不再算有效事实。
#[test]
fn evolve_corrects_stale_state_facts() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_evolve_slot_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    let book = "翁法书";
    let path = vault.book_dir(book).join("角色").join("苏菲.md");
    let text = "---\ntype: entity\n---\n\n# 苏菲\n\n## 记忆\n\n- [状态] 苏菲 住在 冬堡 @于2026-12-01 #角色\n- [状态] 苏菲 住在 白塔 @于2026-12-05 #角色\n";
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();

    vault.evolve_book(book).unwrap();
    let next = fs::read_to_string(&path).unwrap();
    assert!(next.contains("白塔"), "新状态要留下：{next}");
    assert!(
        !next.contains("- [状态] 苏菲 住在 冬堡"),
        "旧状态要从记忆区移走：{next}"
    );
    assert!(next.contains("纠错："), "要记下这次纠错：{next}");
    let _ = fs::remove_dir_all(&p);
}

/// 自进化：待确认的句子已经能和记忆区对上，自动晋升，不再让读者手点。
#[test]
fn evolve_promotes_pending_that_matches_confirmed() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_evolve_promote_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    let book = "翁法书";
    let path = vault.book_dir(book).join("角色").join("苏菲.md");
    let text = "---\ntype: entity\n---\n\n# 苏菲\n\n## 记忆\n\n- [身份] 苏菲 是 剑修 #角色\n\n## 待确认\n\n- [身份] 苏菲 是 剑修 #角色\n";
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();

    vault.evolve_book(book).unwrap();
    let next = fs::read_to_string(&path).unwrap();
    assert!(
        !next.contains("## 待确认"),
        "待确认区被搬空后不该留空标题：{next}"
    );
    assert!(next.contains("晋升："), "{next}");
    let notes = vault.list_entity_notes(book);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].pending.is_empty());
    assert_eq!(notes[0].memory.len(), 1);
    assert!(!notes[0].evolution.is_empty(), "演化轨迹要能被列表接口读到");
    let _ = fs::remove_dir_all(&p);
}

/// B1：话中只进 `## 话中`，绝不进 `## 记忆`；重复写幂等。
#[test]
fn claims_stay_in_claim_section_and_never_touch_memory() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_claims_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    let book = "钟表匠";
    assert!(vault
        .append_entity_fact(book, "角色", "苏菲", "[身份] 苏菲 是 钟表店学徒 #角色")
        .unwrap());
    assert!(vault
        .append_entity_claim(book, "角色", "苏菲", "[话] 苏菲 说 会回来 #角色")
        .unwrap());
    // 再写一次同一句应被去重拦下
    assert!(!vault
        .append_entity_claim(book, "角色", "苏菲", "[话] 苏菲 说 会回来 #角色")
        .unwrap());
    let notes = vault.list_entity_notes(book);
    let sufei = notes.iter().find(|n| n.name == "苏菲").unwrap();
    assert_eq!(
        sufei.memory.len(),
        1,
        "话中不能混进记忆区：{:?}",
        sufei.memory
    );
    assert!(!sufei.memory.iter().any(|l| l.contains("会回来")));
    assert_eq!(sufei.claims.len(), 1);
    assert!(sufei.claims[0].contains("[话] 苏菲 说 会回来"));
    let path = vault.book_dir(book).join("角色").join("苏菲.md");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("## 话中"), "{text}");
    assert_eq!(split_claims(&text).len(), 1);
    let _ = fs::remove_dir_all(&p);
}
// ---------- B3 线索账本（事件/线索.md） ----------

#[test]
fn thread_open_then_close_folds_in_markdown() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_threads_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    let book = "承诺线";

    assert_eq!(
        vault
            .append_thread(book, "承诺", "苏菲", "答应", "会回来", "open", 12)
            .unwrap(),
        crate::types::ThreadWrite::Opened
    );
    let path = vault.threads_path(book);
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("## 未了"), "{text}");
    assert!(
        text.contains("- [承诺] 苏菲 答应 会回来 @开:第12轮"),
        "{text}"
    );

    // 同一线索还开着时重复 open：不重复写
    assert_eq!(
        vault
            .append_thread(book, "承诺", "苏菲", "答应", "会回来", "open", 13)
            .unwrap(),
        crate::types::ThreadWrite::Duplicate
    );

    // 兑现：只在 ## 已了 追加一行，不删 ## 未了 的原行
    assert_eq!(
        vault
            .append_thread(book, "承诺", "苏菲", "答应", "会回来", "close", 30)
            .unwrap(),
        crate::types::ThreadWrite::Closed
    );
    let text = fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("- [承诺] 苏菲 答应 会回来 @开:第12轮"),
        "未了原行不能删：{text}"
    );
    assert!(text.contains("## 已了"), "{text}");
    assert!(
        text.contains("- [承诺] 苏菲 答应 会回来 @结:第30轮"),
        "{text}"
    );

    // 读取看最新状态：已了
    let rows = vault.read_threads(book);
    assert_eq!(rows.len(), 1, "同一线索折叠成一条：{rows:?}");
    assert_eq!(rows[0].status, "closed");
    assert_eq!(rows[0].open_round, 12);
    assert_eq!(rows[0].close_round, 30);

    // 已经了结的再关一次：孤立的关闭指令，丢弃
    assert_eq!(
        vault
            .append_thread(book, "承诺", "苏菲", "答应", "会回来", "close", 31)
            .unwrap(),
        crate::types::ThreadWrite::NoOpen
    );
    let _ = fs::remove_dir_all(&p);
}

#[test]
fn orphan_close_and_spec_sample_parse() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_threads_orphan_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    assert_eq!(
        vault
            .append_thread("书", "承诺", "苏菲", "答应", "会回来", "close", 30)
            .unwrap(),
        crate::types::ThreadWrite::NoOpen
    );
    assert!(
        !vault.threads_path("书").exists(),
        "孤立关闭指令不该创建文件"
    );

    // V2 文档 §3.2 的样例原样可读
    let sample = "\
## 未了
- [承诺] 苏菲 答应 会回来 @开:第12轮
- [疑问] 陆山君 想知道 师父的死因 @开:第9轮

## 已了
- [疑问] 陆山君 想知道 师父的死因 @结:第30轮（已查明）
";
    let rows = parse_threads(sample, "书");
    assert_eq!(rows.len(), 2, "{rows:?}");
    let promise = rows.iter().find(|t| t.kind == "承诺").unwrap();
    assert_eq!(
        (
            promise.status.as_str(),
            promise.open_round,
            promise.close_round
        ),
        ("open", 12, 0)
    );
    assert_eq!(promise.relation, "答应");
    assert_eq!(promise.object, "会回来");
    let question = rows.iter().find(|t| t.kind == "疑问").unwrap();
    assert_eq!(
        (
            question.status.as_str(),
            question.open_round,
            question.close_round
        ),
        ("closed", 9, 30)
    );
    assert_eq!(question.object, "师父的死因");
    let _ = fs::remove_dir_all(&p);
}

// ---------- B4 关系账本（事件/关系.md） ----------

#[test]
fn relation_append_folds_caps_six_and_ignores_non_whitelist() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_relations_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    let book = "关系线";

    // 白名单过滤 + 超 6 个丢最低档：8 个词里「怜悯(低)」「恐惧(低)」最低，应被丢掉
    let words: Vec<(String, String)> = vec![
        ("信任".into(), "高".into()),
        ("依赖".into(), "中".into()),
        ("愧疚".into(), "低".into()),
        ("亲近".into(), "高".into()),
        ("敬畏".into(), "中".into()),
        ("戒备".into(), "中".into()),
        ("怜悯".into(), "低".into()),
        ("恐惧".into(), "低".into()),
    ];
    assert_eq!(
        vault
            .append_relation(book, "苏菲", "陆山君", &words, "2026-12-17")
            .unwrap(),
        crate::types::RelationWrite::Updated
    );
    let text = fs::read_to_string(vault.relations_path(book)).unwrap();
    assert!(text.contains("苏菲 ↔ 陆山君："), "{text}");
    assert!(text.contains("@于2026-12-17"), "{text}");
    assert_eq!(text.matches("(").count(), 6, "一对最多 6 个词：{text}");
    assert!(
        !text.contains("怜悯") && !text.contains("恐惧"),
        "最低档先丢：{text}"
    );
    assert!(
        text.find("信任(高)").unwrap() < text.find("依赖(中)").unwrap(),
        "高层次在前：{text}"
    );

    let rows = vault.read_relations(book);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].descriptors.len(), 6);
    assert_eq!(rows[0].updated_at, "2026-12-17");

    // 一模一样再写：不重复追加
    assert_eq!(
        vault
            .append_relation(book, "苏菲", "陆山君", &words, "2026-12-18")
            .unwrap(),
        crate::types::RelationWrite::Duplicate
    );
    // 关系变化：追加新行，读取取最新一行（旧行保留在文件里）
    assert_eq!(
        vault
            .append_relation(
                book,
                "苏菲",
                "陆山君",
                &[("戒备".into(), "高".into())],
                "2026-12-19"
            )
            .unwrap(),
        crate::types::RelationWrite::Updated
    );
    let text = fs::read_to_string(vault.relations_path(book)).unwrap();
    assert!(text.contains("信任(高)"), "旧行不删：{text}");
    let rows = vault.read_relations(book);
    assert_eq!(rows.len(), 1, "同一对折叠成一条：{rows:?}");
    assert_eq!(rows[0].updated_at, "2026-12-19");
    assert_eq!(rows[0].descriptors.len(), 1);
    assert_eq!(rows[0].descriptors[0].word, "戒备");

    // 非白名单词一律丢弃
    let before = text;
    assert!(vault
        .append_relation(
            book,
            "苏菲",
            "陆山君",
            &[("仇恨世界".into(), "高".into())],
            "2026-12-20"
        )
        .is_err());
    assert_eq!(
        fs::read_to_string(vault.relations_path(book)).unwrap(),
        before
    );
    let _ = fs::remove_dir_all(&p);
}

#[test]
fn relation_spec_sample_parses_and_pair_key_is_order_free() {
    let sample = "\
# 关系

- 苏菲 ↔ 陆山君：信任(高)、依赖(中)、愧疚(低) @于2026-12-17
- 苏菲 ↔ 师父：敬畏(高)、疏远(中) @于2026-12-10
";
    let rows = parse_relations(sample, "书");
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].a, "苏菲");
    assert_eq!(rows[0].b, "陆山君");
    assert_eq!(rows[0].descriptors.len(), 3);
    assert_eq!(rows[0].descriptors[0].word, "信任");
    assert_eq!(rows[0].descriptors[0].level, "高");
    assert_eq!(rows[1].a, "苏菲");
    assert_eq!(rows[1].b, "师父");
    assert_eq!(
        crate::types::relation_pair_key("陆山君", "苏菲"),
        crate::types::relation_pair_key("苏菲", "陆山君")
    );
}

#[test]
fn world_state_appends_folds_undoes_and_read_is_zero_write() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_b6_world_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    let book = "钟表店";

    // 只读模式：没有文件时不创建、不改任何东西
    assert!(vault.read_world_state(book).is_empty());
    assert!(
        !vault.world_state_path(book).exists(),
        "read_world_state 不能建文件"
    );

    assert!(vault
        .append_world_delta(book, 11, "苏菲", "位置", "冬堡")
        .unwrap());
    assert!(
        !vault
            .append_world_delta(book, 12, "苏菲", "位置", "冬堡")
            .unwrap(),
        "同值不重复写"
    );
    assert!(vault
        .append_world_delta(book, 13, "苏菲", "位置", "雪原")
        .unwrap());
    assert!(vault
        .append_world_delta(book, 14, "苏菲", "位置", "王都")
        .unwrap());
    assert_eq!(vault.read_world_state(book)[0].value, "王都");

    // 第14轮被重写：第14轮的行打 @废，并追加撤销行
    let marked = vault
        .void_world_from_round(book, 14, 15, "第14轮重写")
        .unwrap();
    assert_eq!(marked, 1);
    let text = fs::read_to_string(vault.world_state_path(book)).unwrap();
    assert!(
        text.contains("- @第14轮 苏菲.位置 = 王都 @废:第14轮重写"),
        "{text}"
    );
    assert!(
        text.contains("- @第15轮 苏菲.位置 ← 撤销（第14轮重写）"),
        "{text}"
    );
    let state = vault.read_world_state(book);
    assert_eq!(state.len(), 1);
    assert_eq!(state[0].value, "雪原", "应退回第14轮之前的值");
    assert_eq!(state[0].round, 13);

    // 读取前后文件逐字节不变（只读零写回）
    let before = fs::read_to_string(vault.world_state_path(book)).unwrap();
    let _ = vault.read_world_state(book);
    let _ = vault.read_world_state("不存在的书");
    assert_eq!(
        fs::read_to_string(vault.world_state_path(book)).unwrap(),
        before
    );
    let _ = fs::remove_dir_all(&p);
}

#[test]
fn void_entity_notes_marks_proof_lines_and_read_paths_skip_them() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_b6_voidnote_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    let book = "钟表店";
    vault
        .append_entity_fact(
            book,
            "角色",
            "苏菲",
            "[身份] 苏菲 是 学徒 #角色 @证:卷1#7「我是学徒」",
        )
        .unwrap();
    let marked = vault
        .void_entity_notes_for(book, "第7轮重写", 7, &[])
        .unwrap();
    assert_eq!(marked, 1);
    let path = vault.book_dir(book).join("角色").join("苏菲.md");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("@废:第7轮重写"), "{text}");
    assert!(
        crate::freshness::is_voided(text.lines().find(|l| l.contains("苏菲 是 学徒")).unwrap()),
        "作废标记应落在原行行尾且不删原行"
    );
    let _ = fs::remove_dir_all(&p);
}

#[test]
fn doctor_is_read_only_and_finds_five_kinds_of_problems() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_b7_doctor_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    let book = "钟表店";
    let root = vault.book_dir(book);
    fs::create_dir_all(root.join("角色")).unwrap();
    fs::create_dir_all(root.join("正文")).unwrap();
    fs::create_dir_all(root.join("事件")).unwrap();
    let note_path = root.join("角色").join("苏菲.md");
    fs::write(
        &note_path,
        "---\ntype: entity\nai-first: true\nbook: \"钟表店\"\ncategory: \"角色\"\ntags: [\"entity\"]\nname: \"苏菲\"\n---\n\n# 苏菲\n\n## 记忆\n\n- [身份] 苏菲 是 学徒 #角色\n- [身份] 苏菲 是 叛徒 #角色\n- [状态] 苏菲 在 雪原 #角色\n",
    )
    .unwrap();
    let world_path = vault.world_state_path(book);
    fs::write(
        &world_path,
        "# 世界状态\n\n- @第1轮 苏菲.位置 = 冬堡\n- @第2轮 苏菲.位置 = 雪原 @废:第2轮重写\n- @第3轮 苏菲.位置 ← 撤销（第2轮重写）\n- @第4轮 苏菲.位置 = 雪原\n",
    )
    .unwrap();
    let threads_path = vault.threads_path(book);
    fs::write(
        &threads_path,
        "# 线索\n\n## 未了\n\n- [疑问] 陆山君 想知道 答案 @开:第2轮\n\n## 已了\n",
    )
    .unwrap();
    fs::write(
        root.join("正文").join("卷1.md"),
        "# 卷1\n\n陆山君找到了答案。\n",
    )
    .unwrap();

    let before_note = fs::read(&note_path).unwrap();
    let before_world = fs::read(&world_path).unwrap();
    let before_threads = fs::read(&threads_path).unwrap();

    let report = vault.doctor(Some(book));
    assert!(!report.ok);
    assert!(report.files >= 1);
    let kinds: Vec<String> = report.findings.iter().map(|f| f.check.clone()).collect();
    assert!(
        kinds.iter().any(|k| k == "frontmatter"),
        "缺 date 应报：{report:?}"
    );
    assert!(
        kinds.iter().any(|k| k == "state_no_date"),
        "状态缺 @于 应报：{report:?}"
    );
    assert!(
        kinds.iter().any(|k| k == "duplicate_slot"),
        "同槽位多条应报：{report:?}"
    );
    assert!(
        kinds.iter().any(|k| k == "thread_resolved"),
        "线索已了正文有结果应报：{report:?}"
    );
    assert!(
        kinds.iter().any(|k| k == "world_revived"),
        "撤销又复活应报：{report:?}"
    );

    assert_eq!(fs::read(&note_path).unwrap(), before_note);
    assert_eq!(fs::read(&world_path).unwrap(), before_world);
    assert_eq!(fs::read(&threads_path).unwrap(), before_threads);
    let _ = fs::remove_dir_all(&p);
}

/// C7/C8：图从正文 frontmatter 的关系块和关系账本收边，落 json + 卷报告；
/// 章数不变不重建（卷账），章数变了重建。
#[test]
fn graph_rebuilds_from_body_and_relations_and_only_when_stale() {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_graph_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    let vault = Vault::new(&p);
    vault.ensure().unwrap();
    let book = "翁法书";
    // 实体节点
    vault
        .append_entity_fact(book, "角色", "苏菲", "[身份] 苏菲 是 学徒 #角色")
        .unwrap();
    vault
        .append_entity_fact(book, "角色", "陆山君", "[身份] 陆山君 是 剑修 #角色")
        .unwrap();
    vault
        .append_entity_fact(book, "地点", "冬堡", "[设定] 冬堡 是 北境要塞 #地点")
        .unwrap();
    // 关系账本：一对
    vault
        .append_relation(
            book,
            "苏菲",
            "陆山君",
            &[("信任".into(), "高".into())],
            "2026-12-29",
        )
        .unwrap();
    // 正文一卷：frontmatter relations 块（边从正文抽，不靠双链）
    let body_dir = vault.book_dir(book).join("正文");
    fs::create_dir_all(&body_dir).unwrap();
    let body = "---\ntype: chat\nbook: \"翁法书\"\ncard: \"苏菲\"\nrelations:\n  relates_to: [\"[[冬堡]]\"]\n---\n\n# 第一卷\n\n对话正文……\n";
    fs::write(body_dir.join("卷1.md"), body).unwrap();

    // 首次重建：有节点、有边、卷报告文件落盘
    let report = vault.rebuild_graph(book).unwrap();
    assert!(report.nodes >= 3, "{report:?}");
    assert!(report.edges >= 2, "{report:?}");
    assert!(vault.graph_path(book).exists(), "缺 .zhuo-graph.json");
    assert!(vault.volume_report_path(book).exists(), "缺 卷报告.md");
    let text = fs::read_to_string(vault.volume_report_path(book)).unwrap();
    assert!(text.contains("要点（findings）"), "{text}");
    assert!(text.contains("苏菲"), "{text}");

    // 卷账：章数没变不重建，章数变了重建
    assert!(
        !vault.rebuild_graph_if_stale(book).unwrap(),
        "章数没变不该重建"
    );
    fs::write(body_dir.join("卷2.md"), body).unwrap();
    assert!(
        vault.rebuild_graph_if_stale(book).unwrap(),
        "章数变了要重建"
    );

    // 没有边的书：清掉旧快照，不留过期索引
    let empty = vault.book_dir("空书");
    fs::create_dir_all(&empty).unwrap();
    fs::write(vault.graph_path("空书"), "{}").unwrap();
    vault.rebuild_graph("空书").unwrap();
    assert!(!vault.graph_path("空书").exists());

    let _ = fs::remove_dir_all(&p);
}
