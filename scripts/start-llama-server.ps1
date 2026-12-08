<#
.SYNOPSIS
    启动本地 llama-server（CUDA 版），供 zhuo 以 llamacpp 服务类型连接。

.DESCRIPTION
    为什么要这个脚本：Ollama 的前缀缓存只认「完全相同的 prompt」，多一个字就整段重算；
    llama-server 是 token 级缓存，prompt 追加几十个字只算几十个 token。
    zhuo 的锚点窗口（assembly::anchor_history）把每轮 prompt 变成纯追加之后，
    只有在 llama-server 上才能真正吃到这个红利：首字 5.8-8.9s → 1.4-2.0s。

    脚本做四件事：
      1. 端口已通就直接返回（幂等，可以反复执行）
      2. 卸掉 Ollama 里加载的模型 —— 32GB 内存装不下两份 18GB 权重，会互相挤死
      3. 启动 llama-server：-c 3072 -ngl 12（6G 显存取 12 层是实测最优，13 层会 OOM）
      4. 轮询 /health 等到真正 ready 再退出（日志缓冲严重，不能信 "listening on" 那一行）

    启动后到 zhuo 面板把连接类型改成 llamacpp、地址 http://127.0.0.1:8080，
    模型名随便填（llama-server 只有一份权重，不看 model 字段）。

    后台提取也必须走同一个进程：summary_model 留空即跟随主模型，
    地址和 num_gpu 不要单独指，否则每次提取都会重载权重。

.EXAMPLE
    pwsh -File scripts/start-llama-server.ps1

.EXAMPLE
    # 显式指定权重（默认自动挑 Ollama blobs 里最大的那个）
    pwsh -File scripts/start-llama-server.ps1 -Model 'D:\models\glm.gguf' -Context 4096
#>
[CmdletBinding()]
param(
    [string]$Model,
    [string]$LlamaDir = 'D:\tools\llama.cpp\cuda',
    [int]$Port = 8080,
    [int]$Context = 3072,
    [int]$NGpu = 12,
    # 面板模型列表里显示的名字。不给 alias 的话 llama-server 会返回一长串 blob 路径，
    # 拉模型列表时会看见 C:\Users\...\sha256-dc4923... 这种没法读的东西。
    [string]$Alias = 'glm-4.7-flash',
    [int]$TimeoutSec = 240
)

$ErrorActionPreference = 'Stop'
$exe = Join-Path $LlamaDir 'llama-server.exe'
$base = "http://127.0.0.1:$Port"

function Test-ServerUp {
    try {
        $r = Invoke-WebRequest "$base/health" -TimeoutSec 3 -SkipHttpErrorCheck
        return $r.StatusCode -eq 200
    } catch {
        return $false
    }
}

if (Test-ServerUp) {
    Write-Host "llama-server 已在 $base 运行，不重复启动。" -ForegroundColor Green
    exit 0
}

if (-not (Test-Path -LiteralPath $exe)) {
    throw "找不到 $exe。llama.cpp 的 Vulkan 版在本机 prefill 慢 15 倍（87ms/token），必须用 CUDA 版。"
}

# 1) 权重：默认取 Ollama blobs 里体积最大的文件（18GB 级的 Q4_K_M）
if (-not $Model) {
    $blobs = Get-ChildItem "$env:USERPROFILE\.ollama\models\blobs" -Filter 'sha256-*' -File -ErrorAction SilentlyContinue |
        Where-Object { $_.Length -gt 10GB } | Sort-Object Length -Descending
    if (-not $blobs) {
        throw "没找到 10GB 以上的 Ollama 权重文件，请用 -Model 参数显式指定 .gguf 路径。"
    }
    $Model = $blobs[0].FullName
}
if (-not (Test-Path -LiteralPath $Model)) { throw "权重文件不存在：$Model" }
Write-Host ("权重：{0}（{1:N1} GB）" -f $Model, ((Get-Item -LiteralPath $Model).Length / 1GB))

# 2) 卸载 Ollama 已加载的模型，腾内存
try {
    $ps = Invoke-RestMethod 'http://127.0.0.1:11434/api/ps' -TimeoutSec 5
    foreach ($m in @($ps.models)) {
        if (-not $m.name) { continue }
        $body = @{ model = $m.name; keep_alive = 0 } | ConvertTo-Json
        Invoke-RestMethod 'http://127.0.0.1:11434/api/generate' -Method Post -Body $body -ContentType 'application/json' -TimeoutSec 30 | Out-Null
        Write-Host "已卸载 Ollama 模型：$($m.name)"
    }
} catch {
    Write-Host "Ollama 未运行或没有已加载模型，跳过卸载。" -ForegroundColor DarkGray
}

# 3) 启动
$log = Join-Path $env:TEMP 'zhuo-llama-server.log'
$argList = @(
    '-m', $Model,
    '-c', "$Context",
    '-ngl', "$NGpu",
    '--host', '127.0.0.1',
    '--port', "$Port",
    '-np', '1',
    '--jinja',
    '-a', $Alias,
    '--no-webui'
)
Write-Host ("启动：llama-server {0}" -f ($argList -join ' '))
$proc = Start-Process -FilePath $exe -ArgumentList $argList -PassThru -WindowStyle Hidden `
    -RedirectStandardOutput $log -RedirectStandardError "$log.err"
Write-Host "进程 PID $($proc.Id)，日志 $log"

# 4) 等就绪：只认 /health，不信日志（日志缓冲几十秒才刷出来）
$deadline = (Get-Date).AddSeconds($TimeoutSec)
while ((Get-Date) -lt $deadline) {
    if ($proc.HasExited) {
        $tail = Get-Content $log -Tail 20 -ErrorAction SilentlyContinue
        $errTail = Get-Content "$log.err" -Tail 20 -ErrorAction SilentlyContinue
        throw ("llama-server 启动后退出（exit {0}）。日志末尾：`n{1}`n{2}" -f $proc.ExitCode, ($tail -join "`n"), ($errTail -join "`n"))
    }
    if (Test-ServerUp) {
        Write-Host "llama-server 就绪：$base" -ForegroundColor Green
        Write-Host "面板里把连接类型设为 llamacpp、地址填 $base。" -ForegroundColor Cyan
        exit 0
    }
    Start-Sleep -Seconds 2
}
throw "等了 $TimeoutSec 秒仍未就绪，看日志：$log"