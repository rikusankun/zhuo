//! PNG 内嵌卡：chunk 扫描、base64/zlib/JSON 容错解码与 V2 写回。

use anyhow::{anyhow, Context, Result};
use base64::Engine;
use flate2::read::ZlibDecoder;
use serde_json::Value;
use std::io::Read;

pub fn write_v2_png(source: &[u8], card_json: &Value) -> Result<Vec<u8>> {
    if !source.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(anyhow!("source is not PNG"));
    }
    let json = serde_json::to_vec(card_json)?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(json);
    let mut payload = b"chara\0".to_vec();
    payload.extend_from_slice(encoded.as_bytes());
    let mut out = source[..8].to_vec();
    let mut pos = 8;
    let mut inserted = false;
    while pos + 12 <= source.len() {
        // 长度由上面的边界检查保证，切片转数组不会失败；用 let-else 而不是 unwrap。
        let Ok(raw) = source[pos..pos + 4].try_into() else {
            return Err(anyhow!("broken PNG chunk"));
        };
        let len = u32::from_be_bytes(raw) as usize;
        let end = pos + 12 + len;
        if end > source.len() {
            return Err(anyhow!("broken PNG chunk"));
        }
        let kind = &source[pos + 4..pos + 8];
        let data = &source[pos + 8..pos + 8 + len];
        let keyword = data.split(|b| *b == 0).next().unwrap_or_default();
        let is_card = matches!(kind, b"tEXt" | b"zTXt" | b"iTXt")
            && (keyword.eq_ignore_ascii_case(b"chara") || keyword.eq_ignore_ascii_case(b"ccv3"));
        if !inserted && kind == b"IDAT" {
            push_png_chunk(&mut out, b"tEXt", &payload);
            inserted = true
        }
        if !is_card {
            out.extend_from_slice(&source[pos..end])
        }
        pos = end;
        if kind == b"IEND" {
            break;
        }
    }
    if !inserted {
        return Err(anyhow!("PNG has no IDAT chunk"));
    }
    Ok(out)
}

fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut h = crc32fast::Hasher::new();
    h.update(kind);
    h.update(data);
    out.extend_from_slice(&h.finalize().to_be_bytes())
}

pub(crate) fn parse_png_card(bytes: &[u8]) -> Result<Value> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(anyhow!("not a PNG file"));
    }
    if bytes.len() < 8 {
        return Err(anyhow!("PNG file too short"));
    }

    // 手动遍历整个 PNG 的所有 chunk，不依赖 read_info（它只读到第一个 IDAT 就停止）。
    // tEXt/zTXt/iTXt 可以出现在 IDAT 之前或之后，因此必须扫描到 IEND。
    let mut chunks: Vec<(String, Vec<u8>)> = Vec::new();
    let mut pos = 8usize;
    while pos + 12 <= bytes.len() {
        let Ok(raw) = bytes[pos..pos + 4].try_into() else {
            return Err(anyhow!("broken PNG chunk"));
        };
        let len = u32::from_be_bytes(raw) as usize;
        let end = pos + 12 + len;
        if end > bytes.len() {
            break; // 非法长度，停止避免死循环
        }
        let kind = &bytes[pos + 4..pos + 8];
        let data = &bytes[pos + 8..pos + 8 + len];

        match kind {
            b"tEXt" => {
                let sep = data.iter().position(|&b| b == 0).unwrap_or(len);
                let keyword = String::from_utf8_lossy(&data[..sep]).to_string();
                let text = data.get(sep + 1..).unwrap_or(&[]).to_vec();
                chunks.push((keyword, text));
            }
            b"zTXt" => {
                let sep = data.iter().position(|&b| b == 0).unwrap_or(len);
                let keyword = String::from_utf8_lossy(&data[..sep]).to_string();
                if sep + 2 <= len {
                    if let Ok(decompressed) = decompress_zlib(&data[sep + 2..]) {
                        chunks.push((keyword, decompressed.into_bytes()));
                    }
                }
            }
            b"iTXt" => {
                let mut off = 0;
                let sep = data[off..]
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(len - off);
                let keyword = String::from_utf8_lossy(&data[off..off + sep]).to_string();
                off += sep + 1;
                if off + 2 > len {
                    break;
                }
                let compression_flag = data[off];
                off += 2; // skip compression_flag + compression_method
                let lang_sep = data[off..]
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(len - off);
                off += lang_sep + 1; // skip language tag
                let tk_sep = data[off..]
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(len - off);
                off += tk_sep + 1; // skip translated keyword
                let text = if off <= len {
                    if compression_flag == 1 {
                        decompress_zlib(&data[off..]).unwrap_or_default()
                    } else {
                        String::from_utf8_lossy(&data[off..]).to_string()
                    }
                } else {
                    String::new()
                };
                chunks.push((keyword, text.into_bytes()));
            }
            _ => {}
        }

        if kind == b"IEND" {
            break;
        }
        pos = end;
    }

    // 优先 chara(V1/V2) / ccv3(V3)，其次任意能解出 JSON 的 chunk
    let ordered: Vec<&(String, Vec<u8>)> =
        chunks
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("chara") || k.eq_ignore_ascii_case("ccv3"))
            .chain(chunks.iter().filter(|(k, _)| {
                !k.eq_ignore_ascii_case("chara") && !k.eq_ignore_ascii_case("ccv3")
            }))
            .collect();

    let mut tried: Vec<String> = Vec::new();
    for (keyword, _) in &ordered {
        tried.push(keyword.clone());
    }

    for (_, text_bytes) in &ordered {
        if let Some(v) = decode_chara_payload(text_bytes) {
            return Ok(v);
        }
    }

    if tried.is_empty() {
        Err(anyhow!("no `chara` chunk with valid card JSON in PNG"))
    } else {
        Err(anyhow!(
            "PNG 中找到文本 chunk {:?}，但均无法解出卡 JSON",
            tried
        ))
    }
}

fn decompress_zlib(data: &[u8]) -> Result<String> {
    let mut d = ZlibDecoder::new(data);
    let mut buf = Vec::new();
    d.read_to_end(&mut buf)
        .context("zlib decompress text chunk")?;
    String::from_utf8(buf).context("decompressed text is not valid UTF-8")
}

/// tEXt value 通常是 base64(JSON)，少数卡直接放 JSON。
/// 容错：STANDARD / URL_SAFE / URL_SAFE_NO_PAD base64，剔除空白与 BOM，
/// 直接 JSON，Latin-1 兜底。
fn decode_chara_payload(raw: &[u8]) -> Option<Value> {
    // 先按 UTF-8 解读，失败则按 Latin-1 兜底
    let text = std::str::from_utf8(raw)
        .map(|s| s.to_string())
        .unwrap_or_else(|_| raw.iter().map(|&b| b as char).collect::<String>());

    decode_payload_str(&text)
}

fn decode_payload_str(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    let no_bom = trimmed.strip_prefix('\u{FEFF}').unwrap_or(trimmed);

    // a) STANDARD base64
    if let Some(v) = try_base64_json(no_bom, &base64::engine::general_purpose::STANDARD) {
        return Some(v);
    }
    // b) URL_SAFE / URL_SAFE_NO_PAD base64
    if let Some(v) = try_base64_json(no_bom, &base64::engine::general_purpose::URL_SAFE) {
        return Some(v);
    }
    if let Some(v) = try_base64_json(no_bom, &base64::engine::general_purpose::URL_SAFE_NO_PAD) {
        return Some(v);
    }
    // c) 剔除所有空白与 BOM 后再尝试 base64
    let stripped: String = no_bom
        .chars()
        .filter(|c| !matches!(c, '\r' | '\n' | '\t' | ' '))
        .collect();
    if stripped != no_bom && !stripped.is_empty() {
        if let Some(v) = try_base64_json(&stripped, &base64::engine::general_purpose::STANDARD) {
            return Some(v);
        }
        if let Some(v) = try_base64_json(&stripped, &base64::engine::general_purpose::URL_SAFE) {
            return Some(v);
        }
        if let Some(v) =
            try_base64_json(&stripped, &base64::engine::general_purpose::URL_SAFE_NO_PAD)
        {
            return Some(v);
        }
    }
    // d) 直接把文本当 JSON 解析
    serde_json::from_str::<Value>(no_bom).ok()
}

fn try_base64_json<E: base64::Engine>(input: &str, engine: &E) -> Option<Value> {
    let raw = engine.decode(input).ok()?;
    try_json_from_bytes(&raw)
}

fn try_json_from_bytes(raw: &[u8]) -> Option<Value> {
    // 先尝试 UTF-8
    if let Ok(v) = serde_json::from_slice::<Value>(raw) {
        return Some(v);
    }
    // Latin-1 -> UTF-8 兜底
    let latin1: String = raw.iter().map(|&b| b as char).collect();
    serde_json::from_str::<Value>(&latin1).ok()
}
