# 一次性安装 EverOS（酌 的旁挂记忆服务）。
#
# 装到 酌 隔壁的 everos-runtime 目录，不塞进仓库、不进 git：
#     D:\...\开发项目\everos-runtime\.venv
#
# 用法：
#     powershell -File scripts\setup-everos.ps1
#     powershell -File scripts\setup-everos.ps1 -IndexUrl https://mirrors.ustc.edu.cn/pypi/simple

param(
    [string]$Runtime = '',
    [string]$IndexUrl = 'https://pypi.org/simple'
)

$ErrorActionPreference = 'Stop'

if (-not $Runtime) {
    # scripts\ 的上两级就是「开发项目」，everos-runtime 与 酌 平级
    $Runtime = Join-Path (Split-Path (Split-Path $PSScriptRoot -Parent) -Parent) 'everos-runtime'
}
$venv = Join-Path $Runtime '.venv'
$py = Join-Path $venv 'Scripts\python.exe'

if (-not (Test-Path $py)) {
    Write-Host "[everos] 建虚拟环境：$venv"
    python -m venv $venv
    if (-not (Test-Path $py)) { throw "venv 没建成：$py 不存在" }
}

Write-Host "[everos] 安装依赖（首次约 300MB，慢就在这里）"
& $py -m pip install --disable-pip-version-check --progress-bar off `
    --timeout 60 --retries 3 --index-url $IndexUrl everos
if ($LASTEXITCODE -ne 0) { throw "pip 退出码 $LASTEXITCODE，装失败" }

$everos = Join-Path $venv 'Scripts\everos.exe'
if (-not (Test-Path $everos)) { throw "没找到 $everos，安装不完整" }

# init 只写 ~/.everos/everos.toml 与 ome.toml；已有的不会被覆盖
& $everos init

Write-Host ''
Write-Host '[everos] 装好了。还差一步：把模型指过去。'
Write-Host "    编辑 $env:USERPROFILE\.everos\everos.toml 的 [llm]："
Write-Host '    model    = "huihui_ai/qwen3-abliterated:30b-a3b-instruct-2507-q4_K_M"'
Write-Host '    api_key  = "ollama"'
Write-Host '    base_url = "http://127.0.0.1:11434/v1"'
Write-Host ''
Write-Host '    然后：powershell -File scripts\start-everos.ps1'
