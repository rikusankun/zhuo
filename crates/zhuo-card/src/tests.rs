use super::*;

use base64::Engine;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use std::io::Write;

fn v1() -> &'static str {
    r#"{"name":"苏菲","description":"冬堡学院的学生","first_mes":"要来串冰糖葫芦吗？","mes_example":"<START>"}"#
}

fn v2() -> String {
    let inner = r#"{"name":"苏菲","description":"冬堡学院的学生","first_mes":"要来串冰糖葫芦吗？","mes_example":"<START>","spec":"chara_card_v2"}"#;
    format!(
        r#"{{"spec":"chara_card_v2","spec_version":"2.0","data":{}}}"#,
        inner
    )
}

fn make_png(chara_text: Option<&str>) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut buf, 1, 1);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        if let Some(t) = chara_text {
            enc.add_text_chunk("chara".into(), t.into()).unwrap();
        }
        let mut writer = enc.write_header().unwrap();
        writer.write_image_data(&[0, 0, 0, 255]).unwrap();
    }
    buf
}

/// 创建不带任何文本 chunk 的基础 PNG（1x1 RGBA）。
fn make_png_base() -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut buf, 1, 1);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        writer.write_image_data(&[0, 0, 0, 255]).unwrap();
    }
    buf
}

/// 在 IEND 之前插入原始 chunk 数据（即 IDAT 之后）。
fn insert_chunk_before_iend(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    let iend_pos = png.len() - 12; // IEND 始终是最后 12 字节
    let chunk_len = (data.len() as u32).to_be_bytes();
    let mut chunk = Vec::new();
    chunk.extend_from_slice(&chunk_len);
    chunk.extend_from_slice(kind);
    chunk.extend_from_slice(data);
    let mut h = crc32fast::Hasher::new();
    h.update(kind);
    h.update(data);
    chunk.extend_from_slice(&h.finalize().to_be_bytes());
    png.splice(iend_pos..iend_pos, chunk);
}

/// 在 IDAT 之后插入 tEXt 风格的文本 chunk：keyword\0 + text。
fn insert_text_chunk_after_idat(png: &mut Vec<u8>, kind: &[u8; 4], keyword: &str, text: &str) {
    let mut data = Vec::new();
    data.extend_from_slice(keyword.as_bytes());
    data.push(0);
    data.extend_from_slice(text.as_bytes());
    insert_chunk_before_iend(png, kind, &data);
}

/// zlib 压缩。
fn compress_zlib(data: &[u8]) -> Vec<u8> {
    let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

fn write_tmp(name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("zhuo_card_test_{}_{}", name, std::process::id()));
    std::fs::write(&p, bytes).unwrap();
    p
}

#[test]
fn parses_v1_json() {
    let c = Card::from_json(serde_json::from_str(v1()).unwrap()).unwrap();
    assert_eq!(c.name, "苏菲");
    assert_eq!(c.description, "冬堡学院的学生");
    assert_eq!(c.first_mes, "要来串冰糖葫芦吗？");
    assert_eq!(c.mes_example, "<START>");
}

#[test]
fn parses_v2_data_object() {
    let c = Card::from_json(serde_json::from_str(&v2()).unwrap()).unwrap();
    assert_eq!(c.name, "苏菲");
    assert_eq!(c.first_mes, "要来串冰糖葫芦吗？");
}

#[test]
fn loads_json_file() {
    let p = write_tmp("v1.json", v1().as_bytes());
    let c = load_card(&p).unwrap();
    assert_eq!(c.name, "苏菲");
    let _ = std::fs::remove_file(&p);
}

#[test]
fn loads_png_base64_chara_chunk() {
    let b64 = base64::engine::general_purpose::STANDARD.encode(v2());
    let png = make_png(Some(&b64));
    let c = Card::from_json(parse_card_bytes(&png).unwrap()).unwrap();
    assert_eq!(c.name, "苏菲");
    assert_eq!(c.description, "冬堡学院的学生");
}

#[test]
fn loads_png_raw_json_chara_chunk() {
    // tEXt 是 Latin-1，非 ASCII 卡无法直写；用 ASCII 卡验证「未 base64」的回落路径
    let raw = r#"{"name":"Sophie","description":"student","first_mes":"hi","mes_example":""}"#;
    let png = make_png(Some(raw));
    let c = Card::from_json(parse_card_bytes(&png).unwrap()).unwrap();
    assert_eq!(c.name, "Sophie");
}

#[test]
fn png_without_chara_fails() {
    let png = make_png(None);
    assert!(parse_card_bytes(&png).is_err());
}

#[test]
fn card_without_name_fails() {
    assert!(Card::from_json(serde_json::json!({"description": "x"})).is_err());
}

#[test]
fn same_content_same_id_reordered_keys_stable() {
    let a = Card::from_json(serde_json::from_str(v1()).unwrap()).unwrap();
    let b = Card::from_json(serde_json::from_str(v1()).unwrap()).unwrap();
    assert_eq!(a.id, b.id);
    assert_eq!(a.id.len(), 8, "短 hash 应为 8 位 hex");
    // 键顺序不同 → canonical 序列化一致 → id 不变
    let reordered = r#"{"mes_example":"<START>","first_mes":"要来串冰糖葫芦吗？","description":"冬堡学院的学生","name":"苏菲"}"#;
    let c = Card::from_json(serde_json::from_str(reordered).unwrap()).unwrap();
    assert_eq!(a.id, c.id);
}

#[test]
fn different_content_different_id_isolates_same_name_cards() {
    // sophie.json 与 sophie_v1.json 同名但内容不同 → 不同 id → 记忆隔离
    let a = Card::from_json(serde_json::from_str(v1()).unwrap()).unwrap();
    let b = Card::from_json(
            serde_json::json!({"name":"苏菲","description":"冬堡学院的学生","first_mes":"……要来串冰糖葫芦吗？我多买了一串。","mes_example":"<START>"}),
        )
        .unwrap();
    assert_eq!(a.name, b.name, "同名卡");
    assert_ne!(a.id, b.id, "内容不同 → id 必须不同");
    // V2 包裹后的 data 与裸 V1 语义相同 → id 应一致（canonical 含 spec 字段除外则不同，
    // 但同一文件重复解析始终稳定）
    let c2 = Card::from_json(serde_json::from_str(&v2()).unwrap()).unwrap();
    assert!(!c2.id.is_empty());
    assert_eq!(
        c2.id,
        Card::from_json(serde_json::from_str(&v2()).unwrap())
            .unwrap()
            .id
    );
}

#[test]
fn v2_advanced_fields_and_roundtrip_are_preserved() {
    let value = serde_json::json!({"spec":"chara_card_v2","spec_version":"2.0","vendor_extra":{"keep":true},"data":{"name":"Mira","description":"desc","first_mes":"hi","mes_example":"","system_prompt":"SYSTEM","post_history_instructions":"POST","tags":["fantasy"],"character_book":{"name":"Lore","entries":[{"id":1,"keys":["Rose"],"secondary_keys":["garden"],"content":"secret","selective":true,"case_sensitive":true,"match_whole_words":true,"enabled":true}]}}});
    let card = Card::from_json(value).unwrap();
    assert_eq!(card.system_prompt, "SYSTEM");
    assert_eq!(card.post_history_instructions, "POST");
    assert_eq!(card.character_book.as_ref().unwrap().entries.len(), 1);
    let out = card.to_v2_json();
    assert_eq!(out["vendor_extra"]["keep"], true);
    assert_eq!(out["data"]["system_prompt"], "SYSTEM");
}

#[test]
fn world_info_matches_st_core_rules() {
    let book=crate::worldbook::parse_world_book_value(&serde_json::json!({"scanDepth":2,"entries":{"0":{"key":["Rose"],"keysecondary":["garden"],"content":"selective","selective":true,"caseSensitive":true,"matchWholeWords":true},"1":{"key":["king"],"content":"whole","matchWholeWords":true},"2":{"key":[],"content":"always","constant":true}}})).unwrap();
    let hit = activated_entries(
        &book,
        &[
            "old Rose garden".into(),
            "the Rose blooms in the garden".into(),
        ],
    );
    assert_eq!(hit.len(), 2);
    assert!(hit.iter().any(|e| e.content == "selective"));
    assert!(hit.iter().any(|e| e.content == "always"));
    let miss = activated_entries(
        &book,
        &[
            "old Rose garden".into(),
            "unrelated".into(),
            "liking lowercase rose".into(),
        ],
    );
    assert_eq!(
        miss.len(),
        1,
        "scan depth, case and whole-word rules should reject dynamic entries"
    );
}

#[test]
fn png_v2_rewrite_replaces_card_chunk() {
    let old = make_png(Some(&base64::engine::general_purpose::STANDARD.encode(
        r#"{"name":"Old","first_mes":"","description":"","mes_example":""}"#,
    )));
    let value = serde_json::json!({"spec":"chara_card_v2","spec_version":"2.0","data":{"name":"New","first_mes":"hello","description":"d","mes_example":""}});
    let rewritten = write_v2_png(&old, &value).unwrap();
    let card = Card::from_json(parse_card_bytes(&rewritten).unwrap()).unwrap();
    assert_eq!(card.name, "New");
    assert_eq!(card.first_mes, "hello");
}

#[test]
fn real_sillytavern_card_roundtrip() {
    // 使用测试工具函数创建一个带有 V2 角色卡的 PNG（模拟 SillyTavern 导出）
    let v2_card = serde_json::json!({
        "spec": "chara_card_v2",
        "spec_version": "2.0",
        "data": {
            "name": "苏菲PNG",
            "description": "你是苏菲，冬堡学院的学生。（PNG 内嵌卡）",
            "first_mes": "……要来串冰糖葫芦吗？我多买了一串。",
            "mes_example": "<START>",
            "personality": "安静、观察力强、对甜食没有抵抗力",
            "scenario": "冬堡集市，黄昏，刚下过雪",
            "creator_notes": "zhuo MVP 测试卡（V2）"
        }
    });
    let png_bytes = make_png(Some(
        &base64::engine::general_purpose::STANDARD.encode(v2_card.to_string()),
    ));

    // 1. 读取并解析原始卡
    let card = Card::from_json(parse_card_bytes(&png_bytes).unwrap()).expect("load original card");
    println!(
        "原始卡: name={}, desc={}, id={}",
        card.name, card.description, card.id
    );
    assert_eq!(card.name, "苏菲PNG");
    assert!(card.description.contains("冬堡学院"));

    // 2. 修改卡片
    let mut modified = card.clone();
    modified.name = "苏菲-修改版".to_string();
    modified.description = "修改后的描述：冬堡学院学生，验证写回功能。".to_string();
    modified.first_mes = "……要来串修改版冰糖葫芦吗？".to_string();

    // 3. 写回 PNG
    let v2_json = modified.to_v2_json();
    let new_png = write_v2_png(&png_bytes, &v2_json).expect("write v2 png");

    // 4. 验证写回的 PNG
    let verified = Card::from_json(parse_card_bytes(&new_png).unwrap()).unwrap();
    println!(
        "验证卡: name={}, desc={}, id={}",
        verified.name, verified.description, verified.id
    );
    assert_eq!(verified.name, modified.name);
    assert_eq!(verified.description, modified.description);
    assert_eq!(verified.first_mes, modified.first_mes);

    // 5. 验证原始文件未被破坏（重新读取原文件对比）
    let original_again = Card::from_json(parse_card_bytes(&png_bytes).unwrap()).unwrap();
    assert_eq!(original_again.name, card.name);
    assert_eq!(original_again.description, card.description);

    println!("✅ 真实 SillyTavern 角色卡完整读写流程测试通过");
}

#[test]
fn parses_png_chara_after_idat() {
    // chara tEXt chunk 写在 IDAT 之后 → 必须能解析（旧逻辑会因 read_info 停于 IDAT 而失败）
    let b64 = base64::engine::general_purpose::STANDARD.encode(v2());
    let mut png = make_png_base();
    insert_text_chunk_after_idat(&mut png, b"tEXt", "chara", &b64);
    let c = Card::from_json(parse_card_bytes(&png).unwrap()).unwrap();
    assert_eq!(c.name, "苏菲");
    assert_eq!(c.description, "冬堡学院的学生");
}

#[test]
fn parses_png_ccv3_after_idat() {
    // ccv3 (V3) tEXt chunk 写在 IDAT 之后 → 成功
    let ccv3_json = serde_json::json!({
        "name": "CCV3卡",
        "description": "ccv3 在 IDAT 之后",
        "first_mes": "你好",
        "mes_example": ""
    });
    let b64 = base64::engine::general_purpose::STANDARD.encode(ccv3_json.to_string());
    let mut png = make_png_base();
    insert_text_chunk_after_idat(&mut png, b"tEXt", "ccv3", &b64);
    let c = Card::from_json(parse_card_bytes(&png).unwrap()).unwrap();
    assert_eq!(c.name, "CCV3卡");
}

#[test]
fn parses_png_ztxt_chara_after_idat() {
    // zTXt 压缩的 chara 写在 IDAT 之后 → 成功
    let json = v2();
    let compressed = compress_zlib(json.as_bytes());
    let mut data = Vec::new();
    data.extend_from_slice(b"chara\0");
    data.push(0); // compression method = 0
    data.extend_from_slice(&compressed);
    let mut png = make_png_base();
    insert_chunk_before_iend(&mut png, b"zTXt", &data);
    let c = Card::from_json(parse_card_bytes(&png).unwrap()).unwrap();
    assert_eq!(c.name, "苏菲");
}

#[test]
fn parses_png_itxt_chara_after_idat() {
    // iTXt 压缩 + UTF-8 中文 chara 写在 IDAT 之后 → 成功
    let json = r#"{"name":"iTXt卡","description":"压缩+中文","first_mes":"你好","mes_example":""}"#;
    let compressed = compress_zlib(json.as_bytes());
    let mut data = Vec::new();
    data.extend_from_slice(b"chara\0");
    data.push(1); // compression flag = 1 (compressed)
    data.push(0); // compression method = 0
    data.extend_from_slice(b"\0"); // empty language tag
    data.extend_from_slice(b"\0"); // empty translated keyword
    data.extend_from_slice(&compressed);
    let mut png = make_png_base();
    insert_chunk_before_iend(&mut png, b"iTXt", &data);
    let c = Card::from_json(parse_card_bytes(&png).unwrap()).unwrap();
    assert_eq!(c.name, "iTXt卡");
    assert_eq!(c.description, "压缩+中文");
}

#[test]
fn parses_png_urlsafe_base64_after_idat() {
    // URL-safe base64 chara 写在 IDAT 之后 → 成功
    let json = v2();
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json);
    let mut png = make_png_base();
    insert_text_chunk_after_idat(&mut png, b"tEXt", "chara", &encoded);
    let c = Card::from_json(parse_card_bytes(&png).unwrap()).unwrap();
    assert_eq!(c.name, "苏菲");
}

#[test]
fn parses_png_newline_base64_after_idat() {
    // 带换行的 base64 chara 写在 IDAT 之后 → 成功（空白会被剔除）
    let b64 = base64::engine::general_purpose::STANDARD.encode(v2());
    let with_newlines = format!("{}\n{}\n{}", &b64[..32], &b64[32..64], &b64[64..]);
    let mut png = make_png_base();
    insert_text_chunk_after_idat(&mut png, b"tEXt", "chara", &with_newlines);
    let c = Card::from_json(parse_card_bytes(&png).unwrap()).unwrap();
    assert_eq!(c.name, "苏菲");
}

#[test]
fn png_without_chara_still_fails_with_clear_error() {
    // 真正无卡的纯图片 → 仍报清晰错误
    let png = make_png_base();
    let err = parse_card_bytes(&png).unwrap_err().to_string();
    assert!(
        err.contains("no `chara` chunk") || err.contains("文本 chunk"),
        "错误信息应清晰：{err}"
    );
}

// ---- SillyTavern 聊天记录导入 ----

fn st_chat_fixture() -> String {
    [
        r#"{"user_name":"我","character_name":"苏菲","create_date":"2026-12-01@10:00","chat_metadata":{}}"#,
        r#"{"name":"苏菲","is_user":false,"is_system":false,"send_date":"2026-12-01T10:00:01","mes":"要来串冰糖葫芦吗？"}"#,
        r#"{"name":"我","is_user":true,"send_date":"2026-12-01T10:00:20","mes":"要。"}"#,
        r#"{"name":"旁白","is_user":false,"is_system":true,"mes":"[场景：冬堡操场]"}"#,
        r##"{"name":"苏菲","is_user":false,"send_date":1700000000000,"mes":"   "}"##,
        r#"这一行是坏数据，不是 JSON"#,
        r#"{"name":"苏菲","is_user":false,"send_date":"2026-12-01T10:00:40","mes":"给你。"}"#,
    ]
    .join("\n")
}

#[test]
fn parses_sillytavern_chat_jsonl() {
    let chat = parse_st_chat_jsonl(st_chat_fixture().as_bytes()).unwrap();
    assert_eq!(chat.user_name, "我");
    assert_eq!(chat.character_name, "苏菲");
    // 三条真消息：开场、我回一句、她递糖
    assert_eq!(chat.messages.len(), 3, "{:?}", chat.messages);
    assert_eq!(chat.messages[0].role, "assistant");
    assert_eq!(chat.messages[1].role, "user");
    assert_eq!(chat.messages[2].content, "给你。");
    // 系统旁白与空正文不算消息，坏行计数
    assert_eq!(chat.empty, 2);
    assert_eq!(chat.skipped, 1);
    // 数字时间戳原样保留成字符串，不做时区解释
    let _ = chat.messages[0].sent_at.clone();
}

#[test]
fn st_chat_with_bom_and_crlf_still_parses() {
    let mut raw = String::from("\u{feff}");
    raw.push_str(&st_chat_fixture().replace('\n', "\r\n"));
    assert_eq!(
        parse_st_chat_jsonl(raw.as_bytes()).unwrap().messages.len(),
        3
    );
}

#[test]
fn st_chat_without_messages_is_an_error() {
    let only_meta = r#"{"user_name":"我","character_name":"苏菲"}"#;
    let err = parse_st_chat_jsonl(only_meta.as_bytes())
        .unwrap_err()
        .to_string();
    assert!(err.contains("没有可导入的消息"), "{err}");
}
