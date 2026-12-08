# 书童 · Zhuo 开发工作流体检脚本
# 只读为主；唯一会写盘的是 -Mode backup（复制到 .backups）和基线计数。
# 用法：pwsh tools/shutong.ps1 -Mode start|done|audit|backup|restore

[CmdletBinding()]
param(
    [ValidateSet('start', 'done', 'audit', 'backup', 'restore')]
    [string]$Mode = 'start',
    [switch]$SkipTest,
    [switch]$Clippy,
    # 仓库根目录（默认是脚本所在的仓库）。备份到别处、或跑测试时用。
    [string]$Root = '',
    # 快照目录名（默认按时间戳）。要固定名字时用。
    [string]$Stamp = '',
    # restore 的目标目录（默认 .backups\restore\<快照名>）
    [string]$Target = '',
    # 备份根目录：快照写在哪儿。不传就是 <仓库根>\.backups（老行为不变）。
    # 传了就写到该目录，源根（-Root）和备份根彻底分开——
    # 演练时可以把备份丢到别的盘，源仓库一个字节都不动。
    [string]$BackupRoot = ''
)

$ErrorActionPreference = 'Continue'
if ($Root) {
    $Root = (Resolve-Path -LiteralPath $Root).Path
} else {
    $Root = Split-Path -Parent $PSScriptRoot
}
$Root = $Root.TrimEnd('\')
Set-Location -LiteralPath $Root

# 备份根：传了 -BackupRoot 就写到那儿，没传还是 <仓库根>\.backups（老行为一字不变）。
# 快照目录直接放在这个根下面：<备份根>\<时间戳>\
if ($BackupRoot) {
    $BackupRootPath = [System.IO.Path]::GetFullPath($BackupRoot).TrimEnd('\')
}
else {
    $BackupRootPath = Join-Path $Root '.backups'
}

$Cargo = (Get-Command cargo -ErrorAction SilentlyContinue).Source
if (-not $Cargo) {
    $guess = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    if (Test-Path -LiteralPath $guess) { $Cargo = $guess }
}

function Get-RsFiles {
    Get-ChildItem -LiteralPath $Root -Recurse -File -Filter *.rs -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -notmatch '\\target\\' -and $_.FullName -notmatch '\\node_modules\\' -and $_.FullName -notmatch '\\\.backups\\' }
}

# 测试文件不算生产代码：吞错和重复在测试里是正常的，混进来只会制造噪音。
function Test-IsTestFile([string]$path) {
    $path -match '\\tests?\.rs$' -or $path -match '\\tests\\'
}

function Get-Metric {
    $files = Get-RsFiles
    $todo = 0; $silent = 0; $lines = 0
    $dupInFile = @()
    $nameAcross = @{}
    foreach ($f in $files) {
        $text = Get-Content -LiteralPath $f.FullName -Raw -ErrorAction SilentlyContinue
        if ($null -eq $text) { continue }
        $lines += ($text -split "`n").Count
        if (Test-IsTestFile $f.FullName) { continue }

        $todo += ([regex]::Matches($text, 'TODO|FIXME')).Count
        $silent += ([regex]::Matches($text, 'unwrap_or_default\(\)')).Count
        $silent += ([regex]::Matches($text, 'let _ = ')).Count

        $local = @{}
        foreach ($m in [regex]::Matches($text, '(?m)^\s*(?:pub\s+)?(?:async\s+)?fn\s+([A-Za-z0-9_]+)')) {
            $name = $m.Groups[1].Value
            if ($name -in @('new', 'default', 'main', 'fmt', 'from', 'drop', 'len', 'is_empty')) { continue }
            if ($local.ContainsKey($name)) { $local[$name]++ } else { $local[$name] = 1 }
        }
        foreach ($k in $local.Keys) {
            if ($local[$k] -ge 2) {
                $dupInFile += [pscustomobject]@{ Name = $k; Count = $local[$k]; File = $f.FullName.Replace("$Root\", '') }
            }
        }
    }
    [pscustomobject]@{
        Files     = $files.Count
        Lines     = $lines
        Todo      = $todo
        Silent    = $silent
        DupInFile = $dupInFile
    }
}

function Show-Start {
    Write-Host "`n=== 书童 · 开工 ===" -ForegroundColor Cyan
    $recent = Get-RsFiles | Sort-Object LastWriteTime -Descending | Select-Object -First 8
    Write-Host "`n最近动过的文件："
    $recent | ForEach-Object { "  {0:MM-dd HH:mm}  {1}" -f $_.LastWriteTime, $_.FullName.Replace("$Root\", '') }

    $m = Get-Metric
    Write-Host ("`n体检：{0} 个 .rs / {1} 行 / TODO {2} / 静默吞错 {3}" -f $m.Files, $m.Lines, $m.Todo, $m.Silent)

    $state = Join-Path $Root 'docs\进度.md'
    if (Test-Path -LiteralPath $state) {
        Write-Host "`n进度文档里还没勾掉的待办：" -ForegroundColor DarkGray
        Select-String -LiteralPath $state -Pattern '^\s*-\s*\[ \]' -ErrorAction SilentlyContinue |
            Select-Object -First 8 | ForEach-Object { "  " + $_.Line.Trim() }
    } else {
        Write-Host "`n还没有 docs\进度.md —— 这次收工时建一个。" -ForegroundColor Yellow
    }

    Write-Host "`n开工三问（让 AI 先答，答不出别动手）：" -ForegroundColor Green
    Write-Host "  1. 这次改哪几个文件？"
    Write-Host "  2. 会不会动数据结构 / 会不会删东西？"
    Write-Host "  3. 改完我怎么验证？给我一条我自己能试的操作。`n"
}

function Show-Done {
    Write-Host "`n=== 书童 · 收工 ===" -ForegroundColor Cyan
    $m = Get-Metric

    if (-not $SkipTest) {
        if (-not $Cargo) {
            Write-Host "找不到 cargo，跳过测试（检查 ~/.cargo/bin 是否在 PATH）" -ForegroundColor Yellow
        } else {
            Write-Host "`n跑测试：cargo test" -ForegroundColor DarkGray
            $out = & $Cargo test --quiet 2>&1
            $code = $LASTEXITCODE
            $tail = ($out | Select-Object -Last 25) -join "`n"
            Write-Host $tail
            if ($code -eq 0) { Write-Host "`n测试：通过" -ForegroundColor Green }
            else { Write-Host "`n测试：失败（$code）—— 不修完不算收工" -ForegroundColor Red }
        }
    }

    $basePath = Join-Path $Root '.shutong\baseline.json'
    $prev = $null
    if (Test-Path -LiteralPath $basePath) {
        try { $prev = Get-Content -LiteralPath $basePath -Raw | ConvertFrom-Json } catch { $prev = $null }
    }
    if ($prev) {
        Write-Host ("`n相对上次：TODO {0}{1} / 静默吞错 {2}{3}" -f $prev.Todo, (Delta $prev.Todo $m.Todo), $prev.Silent, (Delta $prev.Silent $m.Silent))
    }

    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $basePath) | Out-Null
    @{ Todo = $m.Todo; Silent = $m.Silent; Lines = $m.Lines; At = (Get-Date).ToString('s') } |
        ConvertTo-Json | Set-Content -LiteralPath $basePath -Encoding utf8

    Write-Host "`n收工三件：" -ForegroundColor Green
    Write-Host "  1. 测试过了吗？"
    Write-Host "  2. 故意弄坏一次了吗（改错路径 / 字段名，看它报不报错）？"
    Write-Host "  3. docs\进度.md 改了吗（做完的删行、新坑补上）？"
    Write-Host "`n有静默吞错就现在修，别攒。" -ForegroundColor Yellow
}

function Delta($old, $new) {
    $d = [int]$new - [int]$old
    if ($d -gt 0) { return " (+$d)" }
    if ($d -lt 0) { return " ($d)" }
    return " (=)"
}

function Show-Audit {
    Write-Host "`n=== 书童 · 每周一扫（只做减法）===" -ForegroundColor Cyan
    $files = Get-RsFiles
    $m = Get-Metric

    Write-Host "`n[1] 最长的 8 个文件（超 2000 行该拆）："
    $files | ForEach-Object {
            [pscustomobject]@{
                Lines = (Get-Content -LiteralPath $_.FullName -ErrorAction SilentlyContinue).Count
                Path  = $_.FullName.Replace("$Root\", '')
            }
        } | Sort-Object Lines -Descending | Select-Object -First 8 |
        ForEach-Object { "  {0,6} 行  {1}" -f $_.Lines, $_.Path }

    Write-Host "`n[2] 同一文件里重复定义的函数（≥2 次）："
    if ($m.DupInFile) { $m.DupInFile | ForEach-Object { "  {0}  x{1}  {2}" -f $_.Name, $_.Count, $_.File } }
    else { "  无" }

    Write-Host "`n[3] 静默吞错：$($m.Silent) 处（不含测试文件；unwrap_or_default / let _ =）"
    $files | Where-Object { -not (Test-IsTestFile $_.FullName) } | ForEach-Object {
            $hit = Select-String -LiteralPath $_.FullName -Pattern 'unwrap_or_default\(\)|let _ = ' -ErrorAction SilentlyContinue
            if ($hit) { "  {0} 处  {1}" -f $hit.Count, $_.FullName.Replace("$Root\", '') }
        }

    Write-Host "`n[4] TODO / FIXME：$($m.Todo) 条"
    $files | ForEach-Object {
            Select-String -LiteralPath $_.FullName -Pattern 'TODO|FIXME' -ErrorAction SilentlyContinue |
                ForEach-Object { "  {0}:{1}  {2}" -f $_.Path.Replace("$Root\", ''), $_.LineNumber, $_.Line.Trim() }
        } | Select-Object -First 30

    if ($Clippy -and $Cargo) {
        Write-Host "`n[5] clippy（只报 warning 数）：" -ForegroundColor DarkGray
        $out = & $Cargo clippy --quiet --all-targets 2>&1
        $warn = ($out | Select-String -Pattern '^warning' -ErrorAction SilentlyContinue).Count
        "  warning: $warn"
    }

    Write-Host "`n本周动作：删一个重复函数 / 合并一处复制逻辑 / 删一个没人用的配置项。" -ForegroundColor Green
    Write-Host "这个窗口不许加新功能。`n"
}

function Show-Backup {
    Write-Host "`n=== 书童 · 备份 ===" -ForegroundColor Cyan
    $stamp = if ($Stamp) { $Stamp } else { Get-Date -Format 'yyyyMMdd-HHmmss' }

    # 数据也要备份：全局库（zhuo-global.db）装着长期记忆和会话索引，
    # per-chat 库（data\chats\<会话>\chat.db）装着每段对话的原文，
    # data\vault 是 Markdown 真相源（正文与设定笔记）——三样都要留。
    #
    # 拷贝前先让服务把 WAL 落回主库（checkpoint）：库里开着 WAL，最近写的数据
    # 还躺在 zhuo-global.db-wal 里，只拷 .db 文件会漏掉这些数据。
    # 服务没开就跳过——备份脚本不该依赖服务在跑。
    $port = if ($env:ZHUO_PORT) { $env:ZHUO_PORT } else { '1120' }
    try {
        Invoke-RestMethod -Uri "http://127.0.0.1:$port/api/vault/checkpoint" -Method Post -TimeoutSec 5 | Out-Null
        Write-Host "已让服务把 WAL 落回主库（checkpoint）。" -ForegroundColor DarkGray
    } catch {
        Write-Host "服务没在跑，跳过 WAL checkpoint（备份会把 -wal 文件一起拷走）。" -ForegroundColor DarkGray
    }

    $snap = New-Snapshot $Root $BackupRootPath $stamp $BackupItems $BackupExclude
    $size = (Get-ChildItem -LiteralPath $snap.Dest -Recurse -File | Measure-Object Length -Sum).Sum / 1MB
    Write-Host ("已备份到 {0}（{1:N1} MB，{2} 快照）" -f $snap.Dest, $size, $snap.Kind) -ForegroundColor Green
    Write-Host ("本次拷了 {0} 个文件，跳过 {1} 个没变过的（按 mtime 增量）。" -f $snap.Copied, $snap.Skipped)
    if ($snap.Kind -eq 'delta') {
        Write-Host "这一份是增量快照，基座是 $($snap.Base)。要单独恢复用 -Mode restore。" -ForegroundColor DarkGray
    }
    $removed = Remove-OldSnapshots $BackupRootPath $KeepSnapshots
    if ($removed.Count -gt 0) {
        Write-Host ("按只留最近 {0} 份的规矩，清掉了：{1}" -f $KeepSnapshots, ($removed -join ', ')) -ForegroundColor DarkGray
    }
    Write-Host "data\global（长期记忆 + 会话索引）和 data\chats（对话原文）已包含在备份里。"
    Write-Host "data\vault（Markdown 真相源）这轮也进备份了。"
    Write-Host "恢复：pwsh tools/shutong.ps1 -Mode restore -Stamp <快照名> -Target <目录>"
    Write-Host ""
}

# ---------- 备份的零件 ----------
#
# 快照长这样：
#   .backups\<时间戳>\manifest.json   这一份的清单（哪些文件、mtime、是不是拷过来的）
#   .backups\<时间戳>\<相对路径>       真正拷过来的文件
#
# 第一份是完整快照，之后每一份都是**增量**：只拷「和上一份相比变了」的文件
# （按 mtime + 大小比），没变的靠恢复链从基座里取。
# 删掉太老的快照时，会先把依赖它的子快照提升成完整快照，链不会断。

# 备份范围：源码 + 数据。data\vault 是 Markdown 真相源，也在里面。
# 迁移期留下的旧目录（_legacy / _link_backup / _review）同样要留：
# 它们不是垃圾，是还没清掉的历史数据，丢了就再也回不来。
$BackupItems = @('crates', 'docs', 'tools', 'Cargo.toml', 'Cargo.lock', 'README.md',
    'data/global', 'data/chats', 'data/vault',
    'data/_legacy', 'data/_link_backup', 'data/_review')

# 明确排除的目录（相对仓库根）。_vault_snapshots 是 vault 自己的快照，
# 备份套备份会指数级膨胀，所以不进备份。
$BackupExclude = @('data/_vault_snapshots')

# 只留最近几份快照：全量留着会把盘写满。
$KeepSnapshots = 7

function Get-SnapshotDirs($backupRoot) {
    if (-not (Test-Path -LiteralPath $backupRoot)) { return @() }
    @(Get-ChildItem -LiteralPath $backupRoot -Directory -ErrorAction SilentlyContinue | Sort-Object Name)
}

function Read-Manifest($dir) {
    $path = Join-Path $dir 'manifest.json'
    if (-not (Test-Path -LiteralPath $path)) { return $null }
    try {
        return (Get-Content -LiteralPath $path -Raw -Encoding UTF8 | ConvertFrom-Json)
    } catch {
        return $null
    }
}

function Write-Json($path, $obj) {
    $json = $obj | ConvertTo-Json -Depth 6
    [System.IO.File]::WriteAllText($path, $json, (New-Object System.Text.UTF8Encoding($false)))
}

# 清单变成「路径 → 条目」的表：比一个文件一个文件地扫快得多。
function Get-ManifestMap($manifest) {
    $map = @{}
    if (-not $manifest) { return $map }
    foreach ($f in $manifest.files) { $map[$f.path] = $f }
    return $map
}

# 这个路径要不要排除（命中排除表前缀就算）。
function Test-Excluded($rel, $excludes) {
    if (-not $excludes) { return $false }
    foreach ($e in $excludes) {
        $prefix = $e.Replace('\', '/').TrimEnd('/')
        if (-not $prefix) { continue }
        if ($rel -eq $prefix -or $rel.StartsWith($prefix + '/')) { return $true }
    }
    return $false
}

# 备份范围里的所有文件（相对路径 + mtime + 大小）。
function Get-ScopeFiles($root, $items, $excludes) {
    $out = @()
    foreach ($i in $items) {
        $src = Join-Path $root $i
        if (-not (Test-Path -LiteralPath $src)) { continue }
        if (Test-Excluded $i.Replace('\', '/') $excludes) { continue }
        if (Test-Path -LiteralPath $src -PathType Container) {
            foreach ($f in (Get-ChildItem -LiteralPath $src -Recurse -File -Force -ErrorAction SilentlyContinue)) {
                $rel = $f.FullName.Substring($root.Length).TrimStart('\').Replace('\', '/')
                if (Test-Excluded $rel $excludes) { continue }
                $out += [pscustomobject]@{
                    Rel   = $rel
                    Full  = $f.FullName
                    MTime = $f.LastWriteTimeUtc
                    Size  = $f.Length
                }
            }
        } else {
            $f = Get-Item -LiteralPath $src -Force
            $out += [pscustomobject]@{
                Rel   = $i.Replace('\', '/')
                Full  = $f.FullName
                MTime = $f.LastWriteTimeUtc
                Size  = $f.Length
            }
        }
    }
    return $out
}

# 备份范围里的所有目录（相对路径）。空目录也记下来：只有文件的话，
# 恢复出来会缺一堆空目录骨架（vault 的分类目录、用户手工建的空文件夹）。
function Get-ScopeDirs($root, $items, $excludes) {
    $out = @()
    foreach ($i in $items) {
        $src = Join-Path $root $i
        if (-not (Test-Path -LiteralPath $src)) { continue }
        if (Test-Excluded $i.Replace('\', '/') $excludes) { continue }
        if (-not (Test-Path -LiteralPath $src -PathType Container)) { continue }
        $out += $i.Replace('\', '/')
        foreach ($d in (Get-ChildItem -LiteralPath $src -Recurse -Directory -Force -ErrorAction SilentlyContinue)) {
            $rel = $d.FullName.Substring($root.Length).TrimStart('\').Replace('\', '/')
            if (Test-Excluded $rel $excludes) { continue }
            $out += $rel
        }
    }
    return @($out | Sort-Object -Unique)
}

# 这个文件要不要拷：基座的清单里没有、mtime 更新、或者大小变了才拷。
#
# 比的是**基座的清单**而不是基座目录：增量快照目录里只有变过的文件，
# 拿目录比会把没变的文件误判成「要拷」。
function Test-NeedsCopy($baseMap, $file) {
    if (-not $baseMap -or $baseMap.Count -eq 0) { return $true }
    if (-not $baseMap.ContainsKey($file.Rel)) { return $true }
    $entry = $baseMap[$file.Rel]
    if ([int64]$entry.size -ne [int64]$file.Size) { return $true }
    if ([datetime]$entry.mtime -lt $file.MTime) { return $true }
    return $false
}

function New-Snapshot($root, $backupRoot, $stamp, $items, $excludes) {
    New-Item -ItemType Directory -Force -Path $backupRoot | Out-Null
    $snaps = Get-SnapshotDirs $backupRoot
    $base = $null
    if ($snaps.Count -gt 0) { $base = $snaps[-1].FullName }
    $baseManifest = if ($base) { Read-Manifest $base } else { $null }
    $baseMap = Get-ManifestMap $baseManifest

    $dest = Join-Path $backupRoot $stamp
    if (Test-Path -LiteralPath $dest) { Remove-Item -LiteralPath $dest -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $dest | Out-Null

    $files = Get-ScopeFiles $root $items $excludes
    $dirs = Get-ScopeDirs $root $items $excludes
    $manifestFiles = @()
    $copied = 0
    $skipped = 0
    foreach ($f in $files) {
        $need = Test-NeedsCopy $baseMap $f
        if ($need) {
            $dst = Join-Path $dest ($f.Rel.Replace('/', '\'))
            New-Item -ItemType Directory -Force -Path (Split-Path -Parent $dst) | Out-Null
            Copy-Item -LiteralPath $f.Full -Destination $dst -Force
            $copied++
        } else {
            $skipped++
        }
        $manifestFiles += [pscustomobject]@{
            path   = $f.Rel
            mtime  = $f.MTime.ToString('o')
            size   = $f.Size
            copied = $need
        }
    }
    $manifest = [ordered]@{
        stamp   = $stamp
        kind    = $(if ($base) { 'delta' } else { 'full' })
        base    = $(if ($base) { Split-Path -Leaf $base } else { $null })
        created = (Get-Date).ToUniversalTime().ToString('o')
        scope   = $items
        exclude = $excludes
        dirs    = @($dirs)
        files   = $manifestFiles
    }
    Write-Json (Join-Path $dest 'manifest.json') $manifest
    return [pscustomobject]@{
        Dest    = $dest
        Kind    = $manifest.kind
        Base    = $manifest.base
        Copied  = $copied
        Skipped = $skipped
    }
}

# 把子快照提升成完整快照：基座要删了，先把基座里「没变过」的文件搬过来。
function Promote-ToFull($childDir, $baseDir) {
    $m = Read-Manifest $childDir
    if (-not $m) { return }
    foreach ($f in $m.files) {
        if ($f.copied) { continue }
        $src = Join-Path $baseDir ($f.path.Replace('/', '\'))
        if (-not (Test-Path -LiteralPath $src -PathType Leaf)) { continue }
        $dst = Join-Path $childDir ($f.path.Replace('/', '\'))
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $dst) | Out-Null
        Copy-Item -LiteralPath $src -Destination $dst -Force
        $f.copied = $true
    }
    $m.kind = 'full'
    $m.base = $null
    Write-Json (Join-Path $childDir 'manifest.json') $m
}

# 只留最近 $keep 份：删之前先把依赖它的子快照提升成完整快照，链不能断。
function Remove-OldSnapshots($backupRoot, $keep) {
    $removed = @()
    $snaps = Get-SnapshotDirs $backupRoot
    while ($snaps.Count -gt $keep) {
        $oldest = $snaps[0]
        $name = $oldest.Name
        foreach ($child in $snaps) {
            if ($child.Name -eq $name) { continue }
            $m = Read-Manifest $child.FullName
            if ($m -and $m.base -eq $name) { Promote-ToFull $child.FullName $oldest.FullName }
        }
        Remove-Item -LiteralPath $oldest.FullName -Recurse -Force
        $removed += $name
        $snaps = Get-SnapshotDirs $backupRoot
    }
    return $removed
}

# 恢复：顺着清单的 base 往上找，排出「最早 → 最晚」的链，一份一份套上去。
function Show-Restore($backupRoot, $stamp, $target) {
    if (-not (Test-Path -LiteralPath $backupRoot)) { throw '没有备份目录，没什么可恢复的。' }
    if (-not $stamp) {
        $snaps = Get-SnapshotDirs $backupRoot
        if ($snaps.Count -eq 0) { throw '没有快照。' }
        $stamp = $snaps[-1].Name
    }
    if (-not $target) { $target = Join-Path $backupRoot "restore\$stamp" }
    $target = [System.IO.Path]::GetFullPath($target).TrimEnd('\')

    $chain = @()
    $cur = $stamp
    while ($cur) {
        $dir = Join-Path $backupRoot $cur
        $m = Read-Manifest $dir
        if (-not $m) { throw "快照 $cur 缺 manifest.json，恢复不了。" }
        $chain += [pscustomobject]@{ Dir = $dir; Manifest = $m }
        $cur = $m.base
    }
    $ordered = @()
    for ($i = $chain.Count - 1; $i -ge 0; $i--) { $ordered += $chain[$i] }

    New-Item -ItemType Directory -Force -Path $target | Out-Null
    $copied = 0
    foreach ($snap in $ordered) {
        # 目录项先建：空目录在快照里只有清单里的一行，不建出来就丢了骨架
        if ($snap.Manifest.dirs) {
            foreach ($d in $snap.Manifest.dirs) {
                $dirPath = Join-Path $target ($d.Replace('/', '\'))
                if (-not (Test-Path -LiteralPath $dirPath)) {
                    New-Item -ItemType Directory -Force -Path $dirPath | Out-Null
                }
            }
        }
        foreach ($f in $snap.Manifest.files) {
            if (-not $f.copied) { continue }
            $src = Join-Path $snap.Dir ($f.path.Replace('/', '\'))
            if (-not (Test-Path -LiteralPath $src -PathType Leaf)) { continue }
            $dst = Join-Path $target ($f.path.Replace('/', '\'))
            New-Item -ItemType Directory -Force -Path (Split-Path -Parent $dst) | Out-Null
            Copy-Item -LiteralPath $src -Destination $dst -Force
            $copied++
        }
    }
    # 最新一份清单决定最终文件集：源端已经删掉的文件不要跟着回来
    $keep = @{}
    foreach ($f in $ordered[-1].Manifest.files) { $keep[$f.path] = $true }
    $dropped = 0
    foreach ($f in (Get-ChildItem -LiteralPath $target -Recurse -File -Force -ErrorAction SilentlyContinue)) {
        $rel = $f.FullName.Substring($target.Length).TrimStart('\').Replace('\', '/')
        if (-not $keep.ContainsKey($rel)) { Remove-Item -LiteralPath $f.FullName -Force; $dropped++ }
    }

    # SQLite 的伴生文件（-wal / -shm）只在**目标目录**里清掉：
    # 它们是运行时残留，带着旧副本去开库不如让 SQLite 自己重建。
    # 源目录（仓库、快照）一个字节都不碰。
    $sidecars = @()
    foreach ($pattern in @('*-wal', '*-shm')) {
        $sidecars += Get-ChildItem -LiteralPath $target -Recurse -File -Force -Filter $pattern -ErrorAction SilentlyContinue
    }
    foreach ($f in $sidecars) { Remove-Item -LiteralPath $f.FullName -Force }

    $chainNames = ($ordered | ForEach-Object { $_.Manifest.stamp }) -join ' → '
    Write-Host ("已恢复 {0}（{1} 个文件，快照链 {2}）" -f $target, $copied, $chainNames) -ForegroundColor Green
    if ($dropped -gt 0) { Write-Host ("清理了 {0} 个源端已删除的文件。" -f $dropped) -ForegroundColor DarkGray }
    if ($sidecars.Count -gt 0) {
        Write-Host ("已清理目标目录里的 {0} 个 -wal/-shm 文件（只清目标目录，源目录没动）。" -f $sidecars.Count) -ForegroundColor DarkGray
    }
}

switch ($Mode) {
    'start' { Show-Start }
    'done' { Show-Done }
    'audit' { Show-Audit }
    'backup' { Show-Backup }
    'restore' { Show-Restore $BackupRootPath $Stamp $Target }
}
