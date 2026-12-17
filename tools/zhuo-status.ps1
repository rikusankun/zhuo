<#
.SYNOPSIS
    酌 · 项目状态快照（只读）

.DESCRIPTION
    把这个项目的「现在到底进行到哪」一次打印出来，不修改任何文件、不启动任何进程。
    六个部分：
      1. 代码基线      —— git 分支与提交（本机没装 git 时提示）
      2. 方案文档      —— 文档存在与否、多大、最后修改时间
      3. 批次落地      —— V2 的每个开关在代码里出现几次（0 = 还没开始写）
      4. 门禁与夹具    —— 黄金快照、注入块快照、评测集是否就位
      5. 数据规模      —— 书 / 笔记 / 会话有多少
      6. 本机服务      —— 1120（酌）/ 8000（EverOS）/ 10100（Magnitude）是否在听

.EXAMPLE
    pwsh tools/zhuo-status.ps1
    pwsh tools/zhuo-status.ps1 -Root "D:\整理电脑\陆山君\开发项目\酌"
#>
[CmdletBinding()]
param(
    [string]$Root = (Split-Path -Parent $PSScriptRoot)
)

$ErrorActionPreference = 'Continue'
function Line($k, $v) { "{0,-14} {1}" -f $k, $v }

Write-Output ''
Write-Output '=== 1. 代码基线 ==='
$gitDir = Join-Path $Root '.git'
if (Test-Path -LiteralPath $gitDir) {
    $head = Get-Content -LiteralPath (Join-Path $gitDir 'HEAD') -ErrorAction SilentlyContinue
    $branch = ($head -replace '^ref:\s*refs/heads/', '').Trim()
    $sha = ''
    if ($head -match '^ref:') {
        $refFile = Join-Path $gitDir ("refs/heads/" + $branch)
        if (Test-Path -LiteralPath $refFile) { $sha = (Get-Content -LiteralPath $refFile -Raw).Trim() }
    } else { $sha = $head.Trim() }
    Line '分支' $branch
    Line '提交' $(if ($sha) { $sha.Substring(0, [Math]::Min(12, $sha.Length)) } else { '（读不到）' })
} else {
    Line 'git' '这个目录不是 git 仓库'
}
Line '本机 git' $(if (Get-Command git -ErrorAction SilentlyContinue) { '有' } else { '没有（提交要在装了 git 的机器上做）' })

Write-Output ''
Write-Output '=== 2. 方案与文档 ==='
$docs = @(
    @{ n = '架构总览.md';   d = '现状架构（代码为准）' },
    @{ n = '记忆架构V2.md'; d = '记忆架构 V2 目标态' },
    @{ n = '进度.md';       d = '唯一维护的进度' },
    @{ n = '检索契约.md';   d = '检索可判定条款' },
    @{ n = 'everos-接入.md'; d = 'EverOS 旁挂说明' },
    @{ n = '书童.md';       d = '开发工作流契约' }
)
foreach ($x in $docs) {
    $f = Join-Path $Root ("docs/" + $x.n)
    if (Test-Path -LiteralPath $f) {
        $i = Get-Item -LiteralPath $f
        Line $x.n ("{0,7:N0} B   {1:yyyy-MM-dd HH:mm}   {2}" -f $i.Length, $i.LastWriteTime, $x.d)
    } else {
        Line $x.n '缺失'
    }
}

Write-Output ''
Write-Output '=== 3. V2 批次落地（开关在代码里出现的次数，0 = 还没写）==='
$rs = Get-ChildItem -LiteralPath (Join-Path $Root 'crates') -Recurse -Include *.rs -File -ErrorAction SilentlyContinue
$switches = [ordered]@{
    'B1 话中话分离'   = 'ZHUO_CLAIM_SPLIT'
    'B1 话中注入'     = 'ZHUO_INJECT_CLAIMS'
    'B2 出处标记'     = 'ZHUO_MEMORY_PROOF'
    'B2 注入台账'     = 'ZHUO_INJECT_LOG'
    'B3 线索'         = 'ZHUO_THREADS'
    'B4 关系'         = 'ZHUO_RELATIONS'
    'B5 视角与秘密'   = 'ZHUO_PERSPECTIVE'
    'B6 世界状态'     = 'ZHUO_WORLD_DELTA'
    'B8 约束解码'     = 'ZHUO_JSON_SCHEMA'
    '旁挂 EverOS'     = 'ZHUO_EVEROS_URL'
}
foreach ($k in $switches.Keys) {
    $name = $switches[$k]
    $hits = @($rs | Select-String -Pattern $name -SimpleMatch -ErrorAction SilentlyContinue).Count
    $mark = if ($hits -gt 0) { '已落地' } else { '未开始' }
    Line $k ("{0,-22} {1,-8} 命中 {2}" -f $name, $mark, $hits)
}

Write-Output ''
Write-Output '=== 4. 门禁与夹具 ==='
$fx = @(
    'crates/zhuo-server/tests/fixtures/assembly_off_golden.json',
    'crates/zhuo-server/tests/fixtures/injection_blocks.json',
    'crates/zhuo-server/tests/fixtures/memory_eval'
)
foreach ($x in $fx) {
    $f = Join-Path $Root $x
    Line (Split-Path $x -Leaf) $(if (Test-Path -LiteralPath $f) { '就位' } else { '缺（该批次还没做）' })
}
$cargo = Get-Command cargo -ErrorAction SilentlyContinue
Line 'cargo' $(if ($cargo) { $cargo.Source } else { '本机 PATH 没有，测试跑不了' })

Write-Output ''
Write-Output '=== 5. 数据规模 ==='
$vault = Join-Path $Root 'data/vault'
$chats = Join-Path $Root 'data/chats'
Line '书'     $(if (Test-Path $vault) { @(Get-ChildItem -LiteralPath $vault -Directory -ErrorAction SilentlyContinue).Count } else { 0 })
Line '笔记'   $(if (Test-Path $vault) { @(Get-ChildItem -LiteralPath $vault -Recurse -Filter *.md -File -ErrorAction SilentlyContinue).Count } else { 0 })
Line '会话'   $(if (Test-Path $chats) { @(Get-ChildItem -LiteralPath $chats -Directory -ErrorAction SilentlyContinue).Count } else { 0 })

Write-Output ''
Write-Output '=== 6. 本机服务 ==='
$ports = @(
    @{ p = 1120;  n = '酌 后端' },
    @{ p = 8000;  n = 'EverOS' },
    @{ p = 10100; n = 'Magnitude 推理' }
)
foreach ($x in $ports) {
    $ok = $false
    try {
        $c = New-Object System.Net.Sockets.TcpClient
        $ok = $c.ConnectAsync('127.0.0.1', $x.p).Wait(400)
        $c.Close()
    } catch { $ok = $false }
    Line $x.n $(if ($ok) { "端口 $($x.p) 在听" } else { "端口 $($x.p) 没开" })
}

Write-Output ''
Write-Output '（以上全部为只读检查，没有修改任何文件。）'
Write-Output ''