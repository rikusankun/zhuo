# 书童 · Zhuo 开发工作流体检脚本
# 只读为主；唯一会写盘的是 -Mode backup（复制到 .backups）和基线计数。
# 用法：pwsh tools/shutong.ps1 -Mode start|done|audit|backup

[CmdletBinding()]
param(
    [ValidateSet('start', 'done', 'audit', 'backup')]
    [string]$Mode = 'start',
    [switch]$SkipTest,
    [switch]$Clippy
)

$ErrorActionPreference = 'Continue'
$Root = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $Root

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
    Write-Host "`n=== 书童 · 备份源码 ===" -ForegroundColor Cyan
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $dest = Join-Path $Root ".backups\$stamp"
    New-Item -ItemType Directory -Force -Path $dest | Out-Null

    # 数据也要备份：全局库（zhuo-global.db）装着长期记忆和会话索引，
    # 删了只能从 Markdown 重建，但重建会丢掉库里那些没写进 md 的细节。
    # per-chat 库（data\chats\<会话>\chat.db）装着每段对话的原文，同样要留。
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
    $items = @('crates', 'docs', 'tools', 'Cargo.toml', 'Cargo.lock', 'README.md', 'data/global', 'data/chats')
    foreach ($i in $items) {
        $src = Join-Path $Root $i
        if (Test-Path -LiteralPath $src) {
            Copy-Item -LiteralPath $src -Destination $dest -Recurse -Force
        }
    }
    $size = (Get-ChildItem -LiteralPath $dest -Recurse -File | Measure-Object Length -Sum).Sum / 1MB
    Write-Host ("已备份到 {0}（{1:N1} MB）" -f $dest, $size) -ForegroundColor Green
    Write-Host "data\vault 是 md 文件，属于你自己的内容，不在这里；需要时单独拷。"
    Write-Host "data\global（长期记忆 + 会话索引）和 data\chats（对话原文）已包含在备份里。"

    $all = Get-ChildItem -LiteralPath (Join-Path $Root '.backups') -Directory | Sort-Object Name -Descending
    if ($all.Count -gt 10) {
        Write-Host ("`n注意：已有 {0} 份备份，建议删掉最老的几份。" -f $all.Count) -ForegroundColor Yellow
    }
    Write-Host ""
}

switch ($Mode) {
    'start' { Show-Start }
    'done' { Show-Done }
    'audit' { Show-Audit }
    'backup' { Show-Backup }
}
