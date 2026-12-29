//! 前后端契约检查（整改方案 P5）。
//!
//! 为什么不是 `ts-rs` 全量生成：后端响应大多是即席 `serde_json::json!`，没有 DTO，
//! 真要做到「前端不手写字段」得先把二十多个响应结构体补出来、改遍全部 handler，
//! 那是独立一轮的活。这里先锁住最容易漂移的两件事，让 `cargo test` 替我们发现：
//!
//! 1. **路由表 ↔ `src/api/client.ts`**：前端调了一个后端没有的路径（或反过来新增了
//!    路径却没接前端）立即失败。
//! 2. **请求 DTO 字段 ↔ TS 类型字段**：`ChatRequest` / `ChatImage` / `ConnectionSettings`
//!    的字段名与前端类型逐一对齐，防止后端改名、前端还在发旧字段。
//!
//! 只读源码、不起服务、不依赖网络。

use std::collections::BTreeSet;
use std::path::PathBuf;

fn repo_file(relative: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("读不到 {}（{}）：{e}", relative, path.display()))
}

/// `main.rs` 里 `.route("...")` 的路径集合。
fn routes_in_main() -> BTreeSet<String> {
    let src = repo_file("crates/zhuo-server/src/main.rs");
    let mut out = BTreeSet::new();
    let mut rest = src.as_str();
    while let Some(idx) = rest.find(".route(") {
        rest = &rest[idx + ".route(".len()..];
        if let Some(start) = rest.find('"') {
            let after = &rest[start + 1..];
            if let Some(end) = after.find('"') {
                out.insert(after[..end].to_string());
            }
        }
    }
    out
}

/// `client.ts` 里出现过的 `/api/...` 路径（query 去掉，`${...}` 归一成 `:x`）。
fn paths_in_client() -> BTreeSet<String> {
    let src = repo_file("src/api/client.ts");
    let mut out = BTreeSet::new();
    let mut rest = src.as_str();
    while let Some(idx) = rest.find("/api/") {
        rest = &rest[idx..];
        let mut end = rest.len();
        let mut depth = 0i32;
        let chars: Vec<char> = rest.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let ch = chars[i];
            if ch == '$' && chars.get(i + 1) == Some(&'{') {
                depth += 1;
                i += 2;
                continue;
            }
            if depth > 0 {
                match ch {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    _ => {}
                }
                i += 1;
                continue;
            }
            if ch == '\'' || ch == '"' || ch == '`' || ch.is_whitespace() || ch == ')' || ch == ','
            {
                end = rest
                    .char_indices()
                    .nth(i)
                    .map(|(b, _)| b)
                    .unwrap_or(rest.len());
                break;
            }
            i += 1;
        }
        let mut path = rest[..end].to_string();
        if let Some(q) = path.find('?') {
            path.truncate(q);
        }
        // `/api/cards/${encodeURIComponent(id)}` / `/api/compatibility/${kind}`
        while let (Some(open), Some(close)) = (path.find("${"), path.find('}')) {
            path.replace_range(open..=close, ":x");
        }
        out.insert(path);
        rest = &rest[end.max(1)..];
    }
    out
}

/// 把路径里的参数名统一成 `:`，这样 `:id` 与 `:x` 视为同一形状。
fn shape(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut in_param = false;
    for ch in path.chars() {
        if ch == ':' {
            in_param = true;
            out.push(':');
        } else if in_param && (ch == '/' || ch == '?') {
            in_param = false;
            out.push(ch);
        } else if !in_param {
            out.push(ch);
        }
    }
    out
}

/// 后端有、前端暂时不调（运维/调试用），每条都要写明理由。
const SERVER_ONLY: &[(&str, &str)] = &[
    ("/api/health", "探活，给部署脚本和启动自检用，界面不调"),
    (
        "/api/ollama/tags",
        "Ollama 模型清单，前端改走 /api/connection/models",
    ),
    ("/api/reset", "清库调试入口，界面不暴露"),
    ("/api/vault/reclassify", "笔记重分类维护入口"),
    ("/api/vault/retag", "笔记重打标维护入口"),
    ("/api/vault/entity-probe", "实体探测调试入口"),
    (
        "/api/vault/checkpoint",
        "WAL 落盘入口，给备份脚本（tools/shutong.ps1）在拷库前调用，界面不调",
    ),
    (
        "/api/vault/janitor",
        "清道夫手动触发（C9），运维看这次裁了多少条，界面不调",
    ),
    (
        "/api/connection/book",
        "书级采样覆盖（E4），给脚本和调试用，界面不调",
    ),
    (
        "/metrics",
        "进程指标（G2），给监控脚本和 Grafana 刮取，界面不调",
    ),
    (
        "/api/ps",
        "模型驻留代理（G3），运维看谁占着显存，界面不调",
    ),
];

/// 前端用动态段拼出来的路径，展开成实际路由后比对。
const CLIENT_EXPANSIONS: &[(&str, &[&str])] = &[(
    "/api/compatibility/:x",
    &[
        "/api/compatibility/worldbook",
        "/api/compatibility/preset",
        "/api/compatibility/regex",
    ],
)];

#[test]
fn every_client_path_exists_on_the_server() {
    let server: BTreeSet<String> = routes_in_main().iter().map(|p| shape(p)).collect();
    let mut client: BTreeSet<String> = paths_in_client().iter().map(|p| shape(p)).collect();
    for (pattern, expanded) in CLIENT_EXPANSIONS {
        if client.remove(&shape(pattern)) {
            client.extend(expanded.iter().map(|p| shape(p)));
        }
    }
    let missing: Vec<&String> = client.difference(&server).collect();
    assert!(
        missing.is_empty(),
        "前端调用了后端没有的路径（会造成 404）：{missing:?}\n后端现有：{server:?}"
    );
}

#[test]
fn every_server_path_is_used_or_declared_server_only() {
    let server: BTreeSet<String> = routes_in_main().iter().map(|p| shape(p)).collect();
    let mut client: BTreeSet<String> = paths_in_client().iter().map(|p| shape(p)).collect();
    for (pattern, expanded) in CLIENT_EXPANSIONS {
        if client.remove(&shape(pattern)) {
            client.extend(expanded.iter().map(|p| shape(p)));
        }
    }
    let server_only: BTreeSet<String> = SERVER_ONLY.iter().map(|(p, _)| shape(p)).collect();
    let unused: Vec<&String> = server
        .difference(&client)
        .filter(|p| !server_only.contains(*p))
        .collect();
    assert!(
        unused.is_empty(),
        "后端有路由但前端没接，也没进 SERVER_ONLY 白名单：{unused:?}"
    );
}

#[test]
fn server_only_list_does_not_rot() {
    let server: BTreeSet<String> = routes_in_main().iter().map(|p| shape(p)).collect();
    let stale: Vec<&str> = SERVER_ONLY
        .iter()
        .map(|(p, _)| *p)
        .filter(|p| !server.contains(&shape(p)))
        .collect();
    assert!(
        stale.is_empty(),
        "SERVER_ONLY 里这些路径后端已经没有了，白名单要跟着删：{stale:?}"
    );
}

/// 取出 Rust 侧 `pub struct NAME { pub field: ... }` 的字段名。
fn rust_fields(file: &str, name: &str) -> BTreeSet<String> {
    let src = repo_file(file);
    let header = format!("pub struct {name} {{");
    let start = src
        .find(&header)
        .unwrap_or_else(|| panic!("{file} 里找不到 {header}"));
    let body = &src[start + header.len()..];
    let end = body.find("\n}").expect("struct 没有收尾大括号");
    body[..end]
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let rest = line.strip_prefix("pub ")?;
            let (field, _) = rest.split_once(':')?;
            Some(field.trim().to_string())
        })
        .collect()
}

/// 取出 TS 侧 `export type NAME = { field: T }` 的字段名。
fn ts_fields(name: &str) -> BTreeSet<String> {
    let src = repo_file("src/api/client.ts");
    let header = format!("export type {name} = {{");
    let start = src
        .find(&header)
        .unwrap_or_else(|| panic!("client.ts 里找不到 {header}"));
    let body = &src[start + header.len()..];
    let end = body.find("\n};").expect("TS 类型没有收尾");
    body[..end]
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.starts_with("//") || line.starts_with("/*") || line.starts_with('*') {
                return None;
            }
            let (field, _) = line.split_once(':')?;
            let field = field.trim().trim_end_matches('?');
            if field.is_empty() || field.contains(' ') || field.contains('(') {
                return None;
            }
            Some(field.to_string())
        })
        .collect()
}

/// 前端类型里允许多出来的展示用字段（后端不返回，前端自己算）。目前没有，留口子给后续。
const TS_ONLY_FIELDS: &[(&str, &str)] = &[];

/// 后端还认、但前端已经不发的旧字段（保留兼容，不算漂移）。
const RUST_ONLY_FIELDS: &[(&str, &str)] = &[(
    "ChatRequest",
    "world_info",
    // 旧版前端把 World Info 条目放在这里；现在统一走 lore_entries，
    // 后端留着它是为了老版本页面还能用，新前端不填。
)];

#[test]
fn request_dto_fields_match_frontend_types() {
    let pairs = [
        (
            "crates/zhuo-server/src/routes.rs",
            "ChatRequest",
            "ChatInput",
        ),
        ("crates/zhuo-server/src/routes.rs", "ChatImage", "ChatImage"),
        (
            "crates/zhuo-server/src/config.rs",
            "ConnectionSettings",
            "Connection",
        ),
    ];
    for (file, rust_name, ts_name) in pairs {
        let rust = rust_fields(file, rust_name);
        let ts = ts_fields(ts_name);
        let mut missing_in_ts: Vec<&String> = rust.difference(&ts).collect();
        missing_in_ts.retain(|f| {
            !RUST_ONLY_FIELDS
                .iter()
                .any(|(ty, field)| *ty == rust_name && *field == f.as_str())
        });
        assert!(
            missing_in_ts.is_empty(),
            "{rust_name} 的字段 {missing_in_ts:?} 在前端 {ts_name} 里没有，前端会漏发"
        );
        let mut ts_only: Vec<&String> = ts.difference(&rust).collect();
        ts_only.retain(|f| {
            !TS_ONLY_FIELDS
                .iter()
                .any(|(ty, field)| *ty == ts_name && *field == f.as_str())
        });
        assert!(
            ts_only.is_empty(),
            "前端 {ts_name} 里的 {ts_only:?} 后端 {rust_name} 并不接收，属于无效字段"
        );
    }
}

/// 备份脚本必须把装着长期记忆的全局库带上。
///
/// 长期记忆只存在 `data/global/zhuo-global.db` 里（Markdown 只存原文与实体笔记），
/// 备份漏了这个目录 = 备份出来的数据恢复不出记忆。以前脚本只拷源码，
/// 数据一删就真没了，所以在这里钉住。
#[test]
fn backup_script_covers_the_memory_database() {
    let src = repo_file("tools/shutong.ps1");
    assert!(
        src.contains("data/global"),
        "备份脚本要包含 data/global（长期记忆 + 会话索引所在的全局库）"
    );
    assert!(
        src.contains("data/chats"),
        "备份脚本要包含 data/chats（每个会话的独立库）"
    );
}

/// 备份脚本必须**先**把 WAL 落回主库，再拷库。
/// 库里开着 WAL，最近写的数据还躺在 `zhuo-global.db-wal` 里。
/// 只拷 `.db` 文件 = 备份里少掉这些数据，回滚之后记忆缺一截。
/// 顺序也不能反：先拷后 checkpoint 等于白 checkpoint。
#[test]
fn backup_script_checkpoints_before_copying_the_database() {
    let src = repo_file("tools/shutong.ps1");
    let checkpoint = src.find("/api/vault/checkpoint").unwrap_or_else(|| {
        panic!(
            "备份脚本要在拷库前调 /api/vault/checkpoint，把 WAL 里的数据落回主库\
             （检索层的长期记忆与世界书条目都写在全局库里，漏了就丢）"
        )
    });
    let copy = src
        .find("Copy-Item")
        .unwrap_or_else(|| panic!("备份脚本要有拷贝动作，否则断言的先后没意义"));
    assert!(
        checkpoint < copy,
        "要先 checkpoint 再拷库：checkpoint 在第 {checkpoint} 字节，拷贝在第 {copy} 字节"
    );
}

/// 全局库删了以后，记忆能从 Markdown 重建：重建入口必须挂在路由上。
#[test]
fn memory_rebuild_entry_point_is_exposed() {
    let src = repo_file("crates/zhuo-server/src/main.rs");
    assert!(
        src.contains("/api/vault/rebuild"),
        "要有从 Markdown 重建索引与记忆的接口，否则删库就恢复不了"
    );
    let src = repo_file("crates/zhuo-server/src/routes/memory.rs");
    assert!(
        src.contains("export_memories"),
        "要有导出长期记忆的入口，这是记忆唯一的第二条路"
    );
}

/// 备份范围里必须有 `data/vault`：它是 Markdown 真相源（正文与设定笔记）。
///
/// 漏了这个目录 = 备份出来的数据里没有原文，只有索引，删库后恢复不出东西。
#[test]
fn backup_scope_includes_the_vault() {
    let src = repo_file("tools/shutong.ps1");
    assert!(
        src.contains("'data/vault'"),
        "备份范围要包含 data/vault（Markdown 真相源）"
    );
}

/// 备份必须按 mtime 做增量，不能每次全量复制。
///
/// 全量复制会把盘写满：源码 + 三个数据目录每轮全拷，几份就撑爆。
#[test]
fn backup_is_incremental_by_mtime() {
    let src = repo_file("tools/shutong.ps1");
    assert!(
        src.contains("$KeepSnapshots"),
        "脚本里要有「只留最近几份」的开关"
    );
    assert!(
        src.contains("LastWriteTimeUtc") || src.contains("MTime"),
        "增量判断要靠文件的 mtime"
    );
    assert!(
        src.contains("Test-NeedsCopy"),
        "要有「这个文件要不要拷」的判断，别每轮全量复制"
    );
}

/// 只留最近 7 份快照：再多就把盘写满了。
#[test]
fn backup_keeps_at_most_seven_snapshots() {
    let src = repo_file("tools/shutong.ps1");
    assert!(
        src.contains("$KeepSnapshots = 7"),
        "快照保留数要钉在 7 份，脚本里改了这里也要跟着改断言"
    );
}

/// 快照要能自己恢复：每份带清单，删老快照时把子快照提升成完整快照。
///
/// 只留一堆散文件不算备份——没有清单就不知道哪份新哪份旧，
/// 基座被删了就恢复不出来。
#[test]
fn snapshots_carry_a_manifest_and_a_restore_path() {
    let src = repo_file("tools/shutong.ps1");
    assert!(
        src.contains("manifest.json"),
        "每份快照要带 manifest.json（哪些文件、mtime、是不是拷过来的）"
    );
    assert!(
        src.contains("Promote-ToFull"),
        "删掉基座之前要把依赖它的子快照提升成完整快照，链不能断"
    );
    assert!(
        src.contains("Show-Restore"),
        "要有恢复入口，能顺着清单的 base 链把快照还原出来"
    );
}

/// 脚本必须是 **UTF-8 带 BOM**。
///
/// Windows PowerShell 5.1 读没有 BOM 的 .ps1 时按系统 ANSI 代码页（这台机器是
/// GBK）解码：UTF-8 的中文字节会被拆成乱码，个别字节还会把源码里的 `{` `}`
/// 吃掉，直接变成 ParserError。带 BOM 就按 UTF-8 读，中文也不会花。
#[test]
fn backup_script_is_utf8_with_bom() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("tools/shutong.ps1");
    let bytes = std::fs::read(&path).expect("读得到备份脚本");
    assert!(
        bytes.starts_with(&[0xEF, 0xBB, 0xBF]),
        "tools/shutong.ps1 开头要有 UTF-8 BOM，否则 PowerShell 5.1 会按 GBK 解码并解析失败"
    );
}

/// 备份根要和源根分开：`-BackupRoot` 传了写那儿，不传还是 `<源根>\.backups`。
///
/// 演练时必须能把备份写到别处：否则备份快照会落在源仓库里，
/// 一轮备份就把源目录搅了，谈不上「源一寸不动」。
#[test]
fn backup_script_has_a_separate_backup_root() {
    let src = repo_file("tools/shutong.ps1");
    assert!(
        src.contains("[string]$BackupRoot"),
        "脚本要有 -BackupRoot 参数"
    );
    assert!(
        src.contains("Join-Path $Root '.backups'"),
        "不传 -BackupRoot 时的默认位置必须还是 <源根>\\.backups"
    );
    assert!(
        src.contains("$BackupRootPath"),
        "备份根要算成一个变量，源根和备份根分开用"
    );
}

/// 备份范围：迁移期留下的旧目录要留，`_vault_snapshots` 明确排除。
///
/// `_vault_snapshots` 是 vault 自己的快照，备份套备份会指数级膨胀。
#[test]
fn backup_scope_covers_legacy_dirs_and_excludes_vault_snapshots() {
    let src = repo_file("tools/shutong.ps1");
    for dir in ["data/_legacy", "data/_link_backup", "data/_review"] {
        assert!(
            src.contains(dir),
            "备份范围要包含 {dir}（迁移期留下的旧数据，丢了回不来）"
        );
    }
    assert!(
        src.contains("$BackupExclude"),
        "要有一份明确的排除表，别只靠「没写进范围」这种隐式排除"
    );
    assert!(
        src.contains("data/_vault_snapshots"),
        "排除表里要写明 _vault_snapshots（备份套备份会膨胀）"
    );
}

/// 清单要记目录项，空目录才能恢复回来。
///
/// 只记文件的话，恢复出来会缺一堆空目录骨架（vault 的分类目录、用户手工建的空文件夹）。
#[test]
fn manifest_records_directories() {
    let src = repo_file("tools/shutong.ps1");
    assert!(src.contains("Get-ScopeDirs"), "要有收集目录项的函数");
    assert!(src.contains("dirs"), "清单里要有 dirs 字段记目录项");
}

/// restore 只能在**目标目录**里清 `-wal`/`-shm`，源目录永远不碰。
///
/// 伴生文件是运行时残留：带着旧副本去开库不如让 SQLite 自己重建。
/// 但源目录（仓库、快照）删了就真丢数据了。
#[test]
fn restore_cleans_sidecars_only_in_the_target() {
    let src = repo_file("tools/shutong.ps1");
    assert!(
        src.contains("*-wal") && src.contains("*-shm"),
        "要认得 SQLite 的伴生文件"
    );
    assert!(
        src.contains("Get-ChildItem -LiteralPath $target -Recurse -File -Force -Filter $pattern"),
        "伴生文件的搜索范围必须限定在目标目录 $target 里"
    );
    assert!(
        src.contains("Remove-Item -LiteralPath $f.FullName"),
        "只删搜出来的那几份"
    );
}
