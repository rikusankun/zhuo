# 启动 EverOS 旁挂记忆服务（前台运行，Ctrl+C 停）。
#
# 前提：scripts\setup-everos.ps1 已经装过，且 ~/.everos/everos.toml 的 [llm]
# 已经指向本机 Ollama。
#
# 用法：
#     powershell -File scripts\start-everos.ps1
#
# 另开一个窗口验证：Invoke-RestMethod http://127.0.0.1:8000/health

param(
    [string]$Runtime = ''
)

$ErrorActionPreference = 'Stop'

if (-not $Runtime) {
    $Runtime = Join-Path (Split-Path (Split-Path $PSScriptRoot -Parent) -Parent) 'everos-runtime'
}
$everos = Join-Path $Runtime '.venv\Scripts\everos.exe'

if (-not (Test-Path $everos)) {
    throw "还没装：$everos 不存在。先跑 scripts\setup-everos.ps1"
}

Write-Host "[everos] 启动中（默认 http://127.0.0.1:8000，端口在 ~/.everos/everos.toml 里改）"
& $everos server start
