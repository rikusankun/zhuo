//! 备份脚本的**实跑**测试：真的调 `powershell.exe`，在临时目录里跑备份与恢复。
//!
//! 为什么要有这个：备份脚本的逻辑（mtime 增量、只留 7 份、恢复链）写在
//! PowerShell 里，光读脚本源码看不出它跑得对不对。这里在临时目录里造一个
//! 假仓库，真的跑几遍脚本，再核对产物。
//!
//! 这台机器上没有 PowerShell 时**跳过**（会打印说明，不假装跑过）。
//! 只在 Windows 上跑。

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::Command;

fn script_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("tools/shutong.ps1")
}

/// 找 PowerShell。找不到就返回 None（测试会跳过并说明）。
fn powershell() -> Option<PathBuf> {
    let candidates = [
        PathBuf::from("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"),
        PathBuf::from("C:\\Windows\\SysWOW64\\WindowsPowerShell\\v1.0\\powershell.exe"),
    ];
    candidates.into_iter().find(|p| p.exists())
}

/// 跑脚本。返回 (成功?, 输出)。输出是控制台代码页的字节，这里只作失败时的线索。
fn run_script(root: &Path, args: &[&str]) -> (bool, String) {
    let ps = powershell().expect("找不到 powershell.exe");
    let mut cmd = Command::new(ps);
    cmd.arg("-NoProfile")
        .arg("-ExecutionPolicy")
        .arg("Bypass")
        .arg("-File")
        .arg(script_path());
    for a in args {
        cmd.arg(a);
    }
    cmd.arg("-Root").arg(root);
    cmd.current_dir(root);
    let out = cmd.output().expect("跑 powershell 失败");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("建目录");
    }
    std::fs::write(path, content).expect("写文件");
}

fn read_file(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("读不到 {}：{e}", path.display()))
}

/// 清单里「被拷过来了」的文件路径。
fn copied_paths(manifest: &serde_json::Value) -> Vec<String> {
    manifest["files"]
        .as_array()
        .expect("清单里要有 files")
        .iter()
        .filter(|f| f["copied"] == serde_json::Value::Bool(true))
        .map(|f| f["path"].as_str().unwrap_or_default().to_string())
        .collect()
}

fn snapshot_dirs(root: &Path) -> Vec<String> {
    let dir = root.join(".backups");
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// 备份脚本要真的能跑：增量、只留 7 份、恢复链、data/vault 进范围。
#[test]
fn backup_script_is_incremental_keeps_seven_and_restores() {
    if powershell().is_none() {
        eprintln!("这台机器上没有 PowerShell，跳过备份脚本实跑测试（不是假装跑过）");
        return;
    }

    let tmp = std::env::temp_dir().join(format!("zhuo_backup_e2e_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    write_file(&tmp.join("crates/main.rs"), "fn main() {}\n");
    write_file(&tmp.join("Cargo.toml"), "[package]\nname = \"x\"\n");
    write_file(&tmp.join("data/global/zhuo-global.db"), "global-db");
    write_file(&tmp.join("data/chats/chat-1/chat.db"), "chat-db");
    write_file(
        &tmp.join("data/vault/苏菲18/正文/卷1.md"),
        "# 卷1\n第一段。\n",
    );

    // 1) 第一份：完整快照
    let (ok, out) = run_script(&tmp, &["-Mode", "backup", "-Stamp", "20260101-000001"]);
    assert!(ok, "第一次备份应成功：{out}");
    let snap1 = tmp.join(".backups").join("20260101-000001");
    let m1: serde_json::Value =
        serde_json::from_str(&read_file(&snap1.join("manifest.json"))).expect("清单应能解析");
    assert_eq!(m1["kind"], "full", "第一份必须是完整快照");
    assert!(
        snap1.join("data/vault/苏菲18/正文/卷1.md").exists(),
        "data/vault 必须进备份范围"
    );
    assert!(
        snap1.join("data/global/zhuo-global.db").exists(),
        "data/global 必须进备份范围"
    );
    assert!(
        snap1.join("data/chats/chat-1/chat.db").exists(),
        "data/chats 必须进备份范围"
    );

    // 2) 第二份：什么都没改 → 全是「跳过」，不拷文件
    let (ok, out) = run_script(&tmp, &["-Mode", "backup", "-Stamp", "20260101-000002"]);
    assert!(ok, "第二次备份应成功：{out}");
    let snap2 = tmp.join(".backups").join("20260101-000002");
    let m2: serde_json::Value =
        serde_json::from_str(&read_file(&snap2.join("manifest.json"))).expect("清单应能解析");
    assert_eq!(m2["kind"], "delta", "第二份必须是增量快照");
    assert_eq!(m2["base"], "20260101-000001", "基座应该是上一份");
    assert!(
        copied_paths(&m2).is_empty(),
        "文件没动就不该拷，实际拷了：{:?}",
        copied_paths(&m2)
    );

    // 3) 改一个文件 → 只拷这一个
    write_file(
        &tmp.join("crates/main.rs"),
        "fn main() { println!(\"改过了\"); }\n",
    );
    let (ok, out) = run_script(&tmp, &["-Mode", "backup", "-Stamp", "20260101-000003"]);
    assert!(ok, "第三次备份应成功：{out}");
    let snap3 = tmp.join(".backups").join("20260101-000003");
    let m3: serde_json::Value =
        serde_json::from_str(&read_file(&snap3.join("manifest.json"))).expect("清单应能解析");
    assert_eq!(
        copied_paths(&m3),
        vec!["crates/main.rs".to_string()],
        "只该拷改过的那个文件"
    );
    assert!(
        snap3.join("crates/main.rs").exists(),
        "改过的文件要在快照里"
    );

    // 4) 恢复：顺着链恢复出一份完整的
    let restored = tmp.join("restored");
    let (ok, out) = run_script(
        &tmp,
        &[
            "-Mode",
            "restore",
            "-Stamp",
            "20260101-000003",
            "-Target",
            restored.to_str().unwrap_or_default(),
        ],
    );
    assert!(ok, "恢复应成功：{out}");
    assert_eq!(
        read_file(&restored.join("crates/main.rs")),
        "fn main() { println!(\"改过了\"); }\n",
        "恢复出来的应该是最新那一版"
    );
    assert_eq!(
        read_file(&restored.join("data/vault/苏菲18/正文/卷1.md")),
        "# 卷1\n第一段。\n",
        "恢复要带上 data/vault"
    );
    assert_eq!(
        read_file(&restored.join("data/global/zhuo-global.db")),
        "global-db",
        "恢复要带上全局库"
    );

    // 5) 只留最近 7 份
    for i in 4..=10 {
        let (ok, out) = run_script(
            &tmp,
            &["-Mode", "backup", "-Stamp", &format!("20260101-0000{i:02}")],
        );
        assert!(ok, "第 {i} 次备份应成功：{out}");
    }
    let snaps = snapshot_dirs(&tmp);
    assert_eq!(snaps.len(), 7, "只该留最近 7 份，实际 {snaps:?}");
    // 留下的最老那一份必须是完整快照：链断了他就恢复不出来
    let oldest = tmp.join(".backups").join(&snaps[0]);
    let mo: serde_json::Value =
        serde_json::from_str(&read_file(&oldest.join("manifest.json"))).expect("清单应能解析");
    assert_eq!(
        mo["kind"], "full",
        "最老留下的那份必须是完整快照（基座被删了，链不能断）"
    );
    // 剩下每一份的基座都得还在（或者它自己已经是完整快照）
    for name in &snaps {
        let dir = tmp.join(".backups").join(name);
        let m: serde_json::Value =
            serde_json::from_str(&read_file(&dir.join("manifest.json"))).expect("清单应能解析");
        if m["kind"] == "delta" {
            let base = m["base"].as_str().unwrap_or_default();
            assert!(
                snaps.iter().any(|s| s == base),
                "[{name}] 的基座 {base} 已经被删了，链断了"
            );
        }
    }

    // 6) 链断之前的那份也要能恢复（用的是最新的完整快照 + 增量）
    let restored2 = tmp.join("restored2");
    let (ok, out) = run_script(
        &tmp,
        &[
            "-Mode",
            "restore",
            "-Stamp",
            &snaps[snaps.len() - 1],
            "-Target",
            restored2.to_str().unwrap_or_default(),
        ],
    );
    assert!(ok, "恢复应成功：{out}");
    assert_eq!(
        read_file(&restored2.join("crates/main.rs")),
        "fn main() { println!(\"改过了\"); }\n",
        "清掉老快照之后，最新的那份仍要能恢复出正确内容"
    );
    assert!(
        restored2.join("data/vault/苏菲18/正文/卷1.md").exists(),
        "清掉老快照之后，恢复仍要带上 data/vault"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

/// 造一个带空目录、带 WAL/SHM、带新旧数据目录的假仓库。
fn fake_repo(tmp: &Path) {
    write_file(&tmp.join("crates/main.rs"), "fn main() {}\n");
    write_file(&tmp.join("Cargo.toml"), "[package]\nname = \"x\"\n");
    write_file(&tmp.join("data/global/zhuo-global.db"), "global-db");
    write_file(&tmp.join("data/global/zhuo-global.db-wal"), "wal-bytes");
    write_file(&tmp.join("data/global/zhuo-global.db-shm"), "shm-bytes");
    write_file(&tmp.join("data/chats/chat-1/chat.db"), "chat-db");
    write_file(
        &tmp.join("data/vault/苏菲18/正文/卷1.md"),
        "# 卷1\n第一段。\n",
    );
    // 空目录：只有清单里的一行，不建出来恢复就丢了骨架
    std::fs::create_dir_all(tmp.join("data/vault/空书/正文")).expect("建空目录");
    // 迁移期留下的旧目录（要进备份）
    write_file(&tmp.join("data/_legacy/旧库.db"), "legacy");
    write_file(&tmp.join("data/_link_backup/链备份.md"), "link-backup");
    write_file(&tmp.join("data/_review/待审.md"), "review");
    // vault 自己的快照：备份套备份，不进备份
    write_file(
        &tmp.join("data/_vault_snapshots/100/卷1.md"),
        "vault-snapshot",
    );
}

/// 快照清单里有没有某个相对路径。
fn manifest_has(manifest: &serde_json::Value, path: &str) -> bool {
    manifest["files"]
        .as_array()
        .expect("清单里要有 files")
        .iter()
        .any(|f| f["path"].as_str().unwrap_or_default() == path)
}

/// 清单里记的目录项。
fn manifest_dirs(manifest: &serde_json::Value) -> Vec<String> {
    manifest["dirs"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|d| d.as_str().unwrap_or_default().to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// `-BackupRoot` 传了就把快照写到那儿，源仓库里一个 `.backups` 都不该冒出来。
///
/// 源根和备份根分开是演练的前提：备份写到别处，源仓库一寸不动。
#[test]
fn backup_root_keeps_snapshots_out_of_the_source_repo() {
    if powershell().is_none() {
        eprintln!("这台机器上没有 PowerShell，跳过备份脚本实跑测试（不是假装跑过）");
        return;
    }
    let tmp = std::env::temp_dir().join(format!("zhuo_backup_root_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    fake_repo(&tmp);
    let backup_root = tmp.join("elsewhere").join("backups");

    let (ok, out) = run_script(
        &tmp,
        &[
            "-Mode",
            "backup",
            "-Stamp",
            "20260101-000001",
            "-BackupRoot",
            backup_root.to_str().unwrap_or_default(),
        ],
    );
    assert!(ok, "带 -BackupRoot 的备份应成功：{out}");
    assert!(
        backup_root.join("20260101-000001/manifest.json").exists(),
        "快照要落在 -BackupRoot 指的目录里"
    );
    assert!(
        !tmp.join(".backups").exists(),
        "传了 -BackupRoot 就不该在源仓库里建 .backups"
    );

    // 不传 -BackupRoot：老行为不变，还是 <源根>\.backups
    let (ok, out) = run_script(&tmp, &["-Mode", "backup", "-Stamp", "20260101-000002"]);
    assert!(ok, "默认备份应成功：{out}");
    assert!(
        tmp.join(".backups/20260101-000002/manifest.json").exists(),
        "不传 -BackupRoot 时快照要照旧落在 <源根>\\.backups"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

/// restore 只在**目标目录**里清 `-wal`/`-shm`，源目录和快照目录一个字节都不碰。
#[test]
fn restore_removes_wal_and_shm_only_inside_the_target() {
    if powershell().is_none() {
        eprintln!("这台机器上没有 PowerShell，跳过备份脚本实跑测试（不是假装跑过）");
        return;
    }
    let tmp = std::env::temp_dir().join(format!("zhuo_backup_sidecar_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    fake_repo(&tmp);

    let (ok, out) = run_script(&tmp, &["-Mode", "backup", "-Stamp", "20260101-000001"]);
    assert!(ok, "备份应成功：{out}");
    let snap = tmp.join(".backups/20260101-000001");
    assert!(
        snap.join("data/global/zhuo-global.db-wal").exists(),
        "快照里要带着 -wal（备份时不擅自丢）"
    );

    let target = tmp.join("restored");
    let (ok, out) = run_script(
        &tmp,
        &[
            "-Mode",
            "restore",
            "-Stamp",
            "20260101-000001",
            "-Target",
            target.to_str().unwrap_or_default(),
        ],
    );
    assert!(ok, "恢复应成功：{out}");

    // 目标目录里：伴生文件被清掉，主库还在
    assert!(
        !target.join("data/global/zhuo-global.db-wal").exists(),
        "目标目录里的 -wal 要被清掉"
    );
    assert!(
        !target.join("data/global/zhuo-global.db-shm").exists(),
        "目标目录里的 -shm 要被清掉"
    );
    assert!(
        target.join("data/global/zhuo-global.db").exists(),
        "主库必须留下"
    );
    assert_eq!(
        read_file(&target.join("data/global/zhuo-global.db")),
        "global-db",
        "主库内容不能被改"
    );

    // 源目录和快照目录：一个字节都不许动
    assert!(
        tmp.join("data/global/zhuo-global.db-wal").exists(),
        "源目录里的 -wal 不能被删"
    );
    assert!(
        tmp.join("data/global/zhuo-global.db-shm").exists(),
        "源目录里的 -shm 不能被删"
    );
    assert!(
        snap.join("data/global/zhuo-global.db-wal").exists(),
        "快照目录里的 -wal 不能被删"
    );
    assert!(
        snap.join("data/global/zhuo-global.db-shm").exists(),
        "快照目录里的 -shm 不能被删"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

/// 空目录要跟着清单一起恢复回来。
#[test]
fn restore_brings_back_empty_directories() {
    if powershell().is_none() {
        eprintln!("这台机器上没有 PowerShell，跳过备份脚本实跑测试（不是假装跑过）");
        return;
    }
    let tmp = std::env::temp_dir().join(format!("zhuo_backup_dirs_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    fake_repo(&tmp);

    let (ok, out) = run_script(&tmp, &["-Mode", "backup", "-Stamp", "20260101-000001"]);
    assert!(ok, "备份应成功：{out}");
    let snap = tmp.join(".backups/20260101-000001");
    let m: serde_json::Value =
        serde_json::from_str(&read_file(&snap.join("manifest.json"))).expect("清单应能解析");
    assert!(
        manifest_dirs(&m).contains(&"data/vault/空书/正文".to_string()),
        "清单里要记下空目录，实际记了：{:?}",
        manifest_dirs(&m)
    );

    let target = tmp.join("restored");
    let (ok, out) = run_script(
        &tmp,
        &[
            "-Mode",
            "restore",
            "-Stamp",
            "20260101-000001",
            "-Target",
            target.to_str().unwrap_or_default(),
        ],
    );
    assert!(ok, "恢复应成功：{out}");
    assert!(
        target.join("data/vault/空书/正文").is_dir(),
        "空目录要恢复出来"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

/// 范围：`_legacy` / `_link_backup` / `_review` 要进备份；`_vault_snapshots` 不进。
#[test]
fn scope_covers_legacy_dirs_and_skips_vault_snapshots() {
    if powershell().is_none() {
        eprintln!("这台机器上没有 PowerShell，跳过备份脚本实跑测试（不是假装跑过）");
        return;
    }
    let tmp = std::env::temp_dir().join(format!("zhuo_backup_scope_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    fake_repo(&tmp);

    let (ok, out) = run_script(&tmp, &["-Mode", "backup", "-Stamp", "20260101-000001"]);
    assert!(ok, "备份应成功：{out}");
    let snap = tmp.join(".backups/20260101-000001");
    let m: serde_json::Value =
        serde_json::from_str(&read_file(&snap.join("manifest.json"))).expect("清单应能解析");

    for path in [
        "data/_legacy/旧库.db",
        "data/_link_backup/链备份.md",
        "data/_review/待审.md",
    ] {
        assert!(manifest_has(&m, path), "{path} 要进备份范围");
        assert!(snap.join(path).exists(), "{path} 要真的被拷进快照");
    }
    assert!(
        !manifest_has(&m, "data/_vault_snapshots/100/卷1.md"),
        "_vault_snapshots 是备份套备份，不该进备份"
    );
    assert!(
        !snap.join("data/_vault_snapshots").exists(),
        "_vault_snapshots 不该出现在快照里"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

/// 造 8 次备份：只留最近 7 份，最旧的被轮转掉，剩下的链还能恢复。
#[test]
fn eight_backups_keep_seven_and_the_chain_still_restores() {
    if powershell().is_none() {
        eprintln!("这台机器上没有 PowerShell，跳过备份脚本实跑测试（不是假装跑过）");
        return;
    }
    let tmp = std::env::temp_dir().join(format!("zhuo_backup_rotate_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    fake_repo(&tmp);

    for i in 1..=8 {
        let (ok, out) = run_script(
            &tmp,
            &["-Mode", "backup", "-Stamp", &format!("20260101-00000{i}")],
        );
        assert!(ok, "第 {i} 次备份应成功：{out}");
    }
    let snaps = snapshot_dirs(&tmp);
    assert_eq!(snaps.len(), 7, "只该留最近 7 份，实际 {snaps:?}");
    assert!(
        !snaps.contains(&"20260101-000001".to_string()),
        "最老那一份该被轮转掉：{snaps:?}"
    );
    // 留下的最老那份必须是完整快照（基座被删了，链不能断）
    let oldest = tmp.join(".backups").join(&snaps[0]);
    let mo: serde_json::Value =
        serde_json::from_str(&read_file(&oldest.join("manifest.json"))).expect("清单应能解析");
    assert_eq!(mo["kind"], "full", "留下的最老那份必须是完整快照");
    // 每一份增量快照的基座都得还在
    for name in &snaps {
        let m: serde_json::Value = serde_json::from_str(&read_file(
            &tmp.join(".backups").join(name).join("manifest.json"),
        ))
        .expect("清单应能解析");
        if m["kind"] == "delta" {
            let base = m["base"].as_str().unwrap_or_default();
            assert!(
                snaps.iter().any(|s| s == base),
                "[{name}] 的基座 {base} 已经被删了，链断了"
            );
        }
    }
    // 轮转之后最新的那份仍要能恢复出正确内容
    let target = tmp.join("restored");
    let (ok, out) = run_script(
        &tmp,
        &[
            "-Mode",
            "restore",
            "-Stamp",
            &snaps[snaps.len() - 1],
            "-Target",
            target.to_str().unwrap_or_default(),
        ],
    );
    assert!(ok, "恢复应成功：{out}");
    assert_eq!(
        read_file(&target.join("data/vault/苏菲18/正文/卷1.md")),
        "# 卷1\n第一段。\n",
        "轮转之后恢复出来的内容仍要正确"
    );
    assert!(
        target.join("data/vault/空书/正文").is_dir(),
        "轮转之后空目录也要恢复出来"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}
