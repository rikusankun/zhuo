# 酌（Zhuo）

[![CI](https://github.com/rikusankun/zhuo/actions/workflows/ci.yml/badge.svg)](https://github.com/rikusankun/zhuo/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-7c5cff?style=flat-square)](./LICENSE)
[![Rust](https://img.shields.io/badge/Rust-Axum-1f1f24?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![React](https://img.shields.io/badge/React-18-61dafb?style=flat-square&logo=react&logoColor=black)](https://react.dev/)
[![Last commit](https://img.shields.io/github/last-commit/rikusankun/zhuo?style=flat-square&color=7c5cff)](https://github.com/rikusankun/zhuo/commits/main)

酌是一个本地优先的角色扮演工作台：前端是浏览器里的 React 页面，后端是本机 Rust 服务，模型通过 Ollama 或任意 OpenAI 兼容接口调用。

角色卡、对话、世界设定和长期记忆保存在本机 SQLite。每条对话同时写成一份 Markdown 文件夹（正文、角色、地点、提要），可以直接用 Obsidian 打开、搜索、双链；索引删了也能从 Markdown 重建。

不需要云端账号，不需要 Docker，也没有桌面壳。装好 Rust 和 Ollama，`cargo run -p zhuo-server` 一条命令把服务开起来，浏览器打开 `http://127.0.0.1:1120` 就是完整界面——前端产物由后端直接托管，**运行时不需要 Node**。只有改前端源码时才需要 Node 工具链。

> 文档入口：[`docs/README.md`](docs/README.md)。想先看整个项目现在长什么样，读 [`docs/架构总览.md`](docs/架构总览.md)；要知道做到哪了，读 [`docs/进度.md`](docs/进度.md)。

## 当前状态

一句话：**MVP 闭环已跑通，底层设计收口中。** 下表只写实际验证过的，没验证的不写。

| 环节 | 状态 | 说明 |
| --- | --- | --- |
| 本地聊天 | ✅ | 角色卡、流式、上下文预算、重新生成；本地 30B 热态首字约 2 秒 |
| 记忆提取 | ✅ | 默认每 20 条未处理消息自动跑一轮（`ZHUO_SUMMARY_ROUNDS` 可调），模型只负责生成，边界由程序校验 |
| 五类目落盘 | ✅ | 角色 / 地点 / 道具 / 事件 / 设定，写进同一本书的对应目录 |
| 实体档案回读 | ✅ | 下一轮点名就能命中，实测注入日志：`实体档案注入 <书>: 苏菲(角色)` |
| Obsidian 直读 | ✅ | 改 Markdown 下一句生效，不用手动导入 |
| 统一传输层 | ✅ | Ollama 原生与 OpenAI 兼容走同一套解析，思考/结束原因/截断判定只写一处 |
| 聊天优先调度 | ✅ | 后台搬运等场上没有聊天、且你安静 6 秒才动，最长饿死保护 120 秒 |
| 反向同步的删除语义 | ✅ | 正文只增不删；实体笔记删掉即失效，记进 `.zhuo-state.json` 的墓碑，下一轮提取不再复活，新建同名笔记即恢复 |
| 记忆新鲜度（OKM） | ✅ | 状态类事实自动盖日期（`@于2026-12-09`），同槽位新说法顶替旧的、旧行留档；检索与注入只取当前值；启动体检报告「会变但没日期」的断言，只报不改 |
| Obsidian 笔记合规 | ✅ | 新笔记带 `date` / `ai-first` / `## For future agent` 前置摘要；正文里的 `[[链接]]` 收进 frontmatter `relations`；老笔记启动时自动补齐，只加不改、幂等 |
| 向量召回 | — | 暂时不打算做：jieba + FTS5 的词面检索在当前语料规模够用 |

最后验证：2026-12-10，`cargo test --workspace` 全量通过、`clippy -D warnings` 干净；2026-12-18 新增「上下文填充条」（前端 `tsc --noEmit` 与 `vite build` 通过，Rust 侧改动待有 cargo 的机器复跑测试）；待办与门禁现状见 `docs/进度.md`。

## 目录

| | |
| --- | --- |
| [当前状态](#当前状态) | [核心理念](#核心理念) |
| [功能一览](#功能一览) | [新手快速启动](#新手快速启动) |
| [连接、模型与显存](#连接模型与显存设置) | [提示词与上下文](#提示词检索与长度验证) |
| [环境变量](#环境变量) | [数据与隐私](#数据与隐私) |
| [开发与测试](#开发与测试) | [项目结构](#项目结构) |
| [前端架构](#前端架构) | [后端架构](#后端架构) |
| [UI/UX 设计](#uiux-设计) | [常见问题](#常见问题) |
| [许可证](#许可证) | |

## 核心理念

### 纯本地，数据由你掌握

- 前端是浏览器中的 Web 应用，后端是本机 Rust 服务，不需要云端账号。
- 默认连接本机 Ollama；对话、角色卡、设置和记忆保存在本机。
- 数据默认落在项目根目录的 `data/`：`global/` 放全局数据，`chats/<会话>/chat.db` 每条剧情一个独立 SQLite 文件。
- 也可以在设置中连接其他 OpenAI 兼容服务；使用远程服务时，请自行确认服务商的数据处理方式。

### 存储分层

```
data/
├─ global/
│  ├─ zhuo-global.db        # 设置、会话索引、长期记忆、世界书、角色状态
│  ├─ characters/           # 角色卡（ST V2/V3 JSON 或 PNG）
│  └─ lorebooks/            # 全局世界书
├─ chats/
│  ├─ chat_1730000000000-1/
│  │  └─ chat.db            # 这条剧情的原始消息 + 会话元数据 + 衍生记忆
│  └─ chat_1730000000010-1/
│     └─ chat.db
└─ vault/                   # Markdown 库：一本书 = 一条对话，可直接用 Obsidian 打开
   ├─ 苏菲18/
   │  ├─ 正文/卷1.md
   │  ├─ 角色/  道具/  地点/  事件/  设定/  摘要/
   ├─ 新对话 05-18/
   └─ _回收站/               # 删掉的对话连书一起移到这里
```

- 会话之间物理隔离：删掉一个 `chat.db` 只影响那一条剧情，导出剧情直接复制这个文件。
- `chat.db` 内有 `messages`（原始对话）、`chat_meta`（场景/关系/摘要/参数覆盖）、`extracted_facts`（后台提取模型产出的候选事实，三态）、`memory_summaries`（分段摘要版本链）。
- 原始消息永远优先落库；提取失败不影响聊天与回看。

### 双轨记忆

- **对话记忆**：保存每个角色的会话和消息，切换会话后仍可继续。
- **长期记忆**：可选后台提取模型把较早的对话整理成可检索的记忆，为后续聊天补充重要信息。
- 后台提取按会话进行：只读当前 `chat.db` 的未处理消息，产出记忆写回全局库，幂等键是「角色 + 会话 + 消息 id」，跨会话不会互相顶掉。
- **设定检索**：角色卡长背景、角色世界书、导入世界书和自定义 World Info 会按条目写入 SQLite `lore_entries`，并使用 jieba 分词建立 FTS5 索引；聊天历史和长期记忆也保存在 SQLite。
- 长期记忆提取模型可在设置面板单独选择，也可以关闭。提取可以填自己的 `summary_num_gpu` 上显卡，也可以留 0 强制走 CPU；**主聊天和提取填同一个模型名、同一个层数时，Ollama 只加载一份权重**，在 6 GB 显存上这是最省内存的配法。
- SQLite 使用 WAL 日志模式和 5 秒 busy timeout，减少读取历史与写入记忆同时发生时的数据库锁冲突。
- **原文层**：同一份对话还会落成 Markdown（见下文「Markdown 库」），SQLite 只做索引与检索，删掉也能从 Markdown 读到剧情文本。

### Markdown 库：一本书 = 一条对话

SQLite 是可重建的索引，Markdown 才是能拿走的原文。每条会话自动对应库里的一本书：

```
vault/
└─ 苏菲18/                 # 一条对话 = 一本书 = 一个世界
   ├─ 正文/卷1.md           # 剧情原文，每轮自动追加；单卷满 2MB 自动开卷2
   ├─ 角色/苏菲.md          # 这个世界里的人
   ├─ 道具/那本书.md         # 武器、道具同层，分类目录名可以自己改
   ├─ 地点/  事件/
   ├─ 设定/                 # 导入的世界书条目落这里
   └─ 摘要/提要.md          # 前情提要：滚动压缩后的「之前发生了什么」
```

- 新建会话时自动建好这七个目录，空着也先摆好。往哪个目录放什么由你决定；程序自动写的只有 `正文/`（每轮原文）、`设定/`（导入的世界书条目）和 `摘要/提要.md`（前情提要）。
- 设定条目的 frontmatter 保留 SillyTavern 世界书的触发字段（`keys` / `secondary_keys` / `constant` / `selective` / `order` / `depth` / `enabled`），导出时能原样读回世界书 JSON。
- 消息块用 HTML 注释标 id，Obsidian 阅读视图里不显示，程序解析时按块读取；你手改正文不会破坏结构。
- 前情提要每次重建后写进 `摘要/提要.md`（frontmatter 带 `up_to_message`），在 Obsidian 里打开一本书就能先看提要再看正文。
- 删对话时书不会直接消失，而是整本移进 `vault/_回收站/<书名> <时间戳>/`；被 Obsidian 占用目录时退化为逐文件搬移，搬不动的留在原处，不会为了看起来干净而删掉剧情。
- 库目录可以在设置面板里改成任意绝对路径（比如 `D:\我的库\zhuo`），不必放在项目里。改完点一次「导出全部对话」把现有内容铺过去。
- 用 Obsidian 打开这个文件夹即可阅读、搜索、双链；`.obsidian/` 配置也留在这里，换机器拷走即可。
- **双向的**：在 Obsidian 里改写正文、手写补一段、复制一条旧的块，回设置面板点「从 Markdown 补回」就会合并进索引（启动时也会自动补一次）。正文只增不删——库里多出来的消息不会因为文件里没有就被抹掉；认不出属于哪条对话的书会跳过并列出来，不猜。
- **删掉一个笔记 = 这条记忆不再参与对话**：`角色/苏菲.md` 这类实体笔记删掉后，下一轮提取即使又提到苏菲也不会重建文件（程序在书目录的 `.zhuo-state.json` 里记了一条墓碑）。设定笔记和实体笔记都是每轮直接读文件的，所以删完下一句就失效，不用等同步。想恢复就在书里新建一份同名笔记，下次「从 Markdown 补回」会撤销墓碑——数据没有真删，Obsidian 的回收站里还在。

每个正文文件的 frontmatter 是固定的，装了 Dataview 就能直接当数据库查：

```yaml
---
type: chat
book: "苏菲18"                 # 哪本书（= 哪条对话）
chat: "chat-1794867732162-1"
title: "苏菲18"
card: "苏菲"
volume: 1
start: "2026-11-17T06:22:12"   # 本卷第一条
end: "2026-12-03T07:59:42"     # 本卷最后一条
messages: 167
characters: ["苏菲"]
---
```

`messages` / `end` 每轮对话结束后由程序刷新，所以「最近在写哪本」「哪本三十天没动」这类统计不用额外维护；正文文件的 frontmatter 自带 `type / book / chat / volume / start / end / messages / characters`，在 Obsidian 里装上 Dataview 就能直接查。

### 旧库迁移

- 启动时若发现旧的单库 `zhuo.db`（可用 `ZHUO_DB` 指定路径），且 `data/global/zhuo-global.db` 还不存在，会自动迁移。
- 迁移做法是整体复制 + 按 `chat_id` 切分：设置、世界书、长期记忆与 FTS 索引原样进全局库；消息按会话写进 `data/chats/<会话>/chat.db`，并保留原 message id，记忆溯源不失效。
- 迁移完成后写 `data/.legacy-migrated` 标记，重复启动不会重复导入；旧 `zhuo.db` 文件保持原样，可随时回退。
- 迁移前会对旧库执行 `wal_checkpoint(TRUNCATE)`，避免 WAL 里最近的对话被漏掉。

### 极致轻量

- 浏览器 + Rust/Axum + SQLite；不需要桌面壳、容器或独立数据库服务。
- Ollama 与 Web、后端可通过一个命令启动。
- 不安装或启用额外模块也能完成基本角色聊天；更复杂的上下文和记忆功能按需使用。
- 每次请求最多检索 3 条设定和 3 条长期记忆，另加至多 3 条 `constant` 常驻设定；检索内容合计不超过 500 字。
- 基础 System Prompt 上限 900 字；历史保留条数与 Prompt 预算按模型的上下文长度换算（见下文「提示词检索与长度验证」），不写死固定值。
- 首字超时按通道区分：云端等 30 秒，本地 Ollama 等 240 秒——本地大模型冷加载要读十几 GB 权重，30 秒会被误判成死流。推理模型先吐的思考 token 也算「上游活着」，不会因为想得久而中断。

## 功能一览

| | |
| --- | --- |
| **角色与对话** | 导入 PNG / JSON 角色卡（V2 常见字段、首条消息、内嵌世界书）；同一角色可开多个会话，流式回复、回看历史、重新生成最后一条 |
| **Persona 与世界信息** | Persona 独立注入 System Prompt；World Info 关键词触发，支持常驻条目、主/次关键词、大小写、全词匹配与扫描深度 |
| **长期记忆** | 后台模型把旧对话压成可检索的记忆，新对话自动带上；角色状态随时保存 |
| **Markdown 库** | 每条对话自动落成一份书：正文按卷分片，角色 / 道具 / 地点 / 事件 / 设定 / 摘要各居一室，Obsidian 直接打开 |
| **双向同步** | 库里改过的正文、手补的段落能回灌索引，只增不删，启动时自动跑一次 |
| **SillyTavern 兼容** | 角色卡（JSON / PNG，支持一次批量导入）、独立世界书、Chat Completion / API Preset、Regex JSON、聊天记录 `.jsonl` 全部能导入；角色卡导出为 JSON 或写回 PNG |
| **模型** | Ollama 本地与任意 OpenAI 兼容端点走同一套传输层；主聊天与后台提取分别选择，GPU 层数各调；推理模型的思考过程单独识别，不会被当成正文 |
| **数据** | 全局库 + 每会话独立 `chat.db`；库目录可改到任意路径；删对话进 `_回收站`，不直接抹除 |

---

## 新手快速启动

以下步骤以 Windows 为例；macOS 和 Linux 用户可安装相同工具，命令换成对应平台的写法。

### 1. 安装 Rust

从 [Rust 官方安装页](https://rustup.rs/) 安装 Rust stable 工具链。Windows 用户按提示安装 Rust，并在安装器要求时安装 Visual Studio C++ Build Tools。安装完成后重新打开终端，确认：

```powershell
rustc --version
cargo --version
```

### 2. 安装 Node.js（可选，只有改前端才需要）

运行本身不需要 Node：前端产物（`dist/`）由 Rust 后端直接托管。只有你要修改 `src/` 下的 React 源码时才需要装 [Node.js LTS](https://nodejs.org/)（20 或更新）来构建：

```powershell
node --version
npm --version
```

从 Git 克隆仓库（`dist/` 不在版本库里）时，先构建一次前端：

```powershell
npm install
npm run build
```

之后就可以完全不碰 Node，直接用后端启动。

### 3. 安装 Ollama 和模型

从 [Ollama 下载页](https://ollama.com/download) 安装 Ollama，并确认终端可以运行：

```powershell
ollama --version
```

先下载至少一个本地模型。可以从较小的模型开始，根据显存和使用语言选择适合自己的模型：

```powershell
ollama pull qwen2.5:3b
ollama list
```

六GB 显卡上验证过的两档搭配（主聊天 + 后台提取，两个模型可以同时常驻）：

```powershell
# 省显存版：小而快，够聊天
ollama pull qwen2.5:3b
ollama pull qwen2.5:1.5b

# 完整版：主模型讲故事，小模型记事实
ollama pull huihui_ai/qwen3-abliterated:30b-a3b-instruct-2507-q4_K_M
ollama pull huihui_ai/qwen2.5-abliterate:7b-instruct-q4_K_M
```

角色扮演需要成人向内容时，主模型和提取模型都选 abliterated 版本：对齐过的模型在露骨输入上会拒答或把内容漂白，抽出来的记忆会是一片空白。

六 GB 显存上更省的一种配法：**主聊天和后台提取填同一个模型**（名字与 GPU 层数都一致），Ollama 只加载一份权重，不会出现两个大模型互相挤内存；代价是抽取那一轮会占住模型几十秒，程序会让你的聊天优先。

模型下载和首次加载需要时间。Ollama 默认监听 `127.0.0.1:11434`。启动脚本发现该端口没有服务时，会尝试运行本机的 `ollama serve`；如果 Ollama 已经在运行，脚本会直接使用现有服务。

### 4. 启动

在项目根目录执行：

```powershell
cargo run -p zhuo-server
```

首次运行会下载依赖并编译，耗时会比之后启动更长。看到 `前端 : dist（已内置托管，无需 Node）` 和 `监听 : http://127.0.0.1:1120` 后，浏览器打开：

- 界面（前端 + API 同一端口）：<http://127.0.0.1:1120>

退出时在终端按 `Ctrl+C`。

想改前端源码时，用开发模式（这时才需要 Node）：

```powershell
npm install
npm run start
```

`npm run start` 会同时启动 Rust 后端和 Vite（`3020`），并检查本机 Ollama；`/api` 请求由 Vite 代理到 `1120`，改样式或组件会自动热更新。开发时就打开 <http://localhost:3020>。

后端找不到 `dist/` 时不会报错，只提供 API 并在启动日志里提示；`ZHUO_DIST` 可以指定产物目录，例如把 exe 和 `dist/` 打包发到别处时用。

### 5. 选择模型并开始聊天

1. 在页面中选择一个角色；没有角色时，使用左侧角色栏的“+”导入 PNG 或 JSON 角色卡。
2. 点击左下角 Persona 菜单中的省略号，再选择“设置”。
3. 确认 Ollama Base URL 为 `http://127.0.0.1:11434`，点击“刷新本地模型列表”。
4. 在“主聊天模型”中选择刚刚下载的模型。若要启用长期记忆提取，再选择“后台记忆提取模型”；留空即关闭自动提取。
5. 调整显存分配层数并开始聊天。模型、连接设置和显存层数会保存到本地 SQLite，后续请求立即使用，不需要重启应用。

## 连接、模型与显存设置

- Ollama 本地 Base URL 默认是 `http://127.0.0.1:11434`。模型列表通过后端代理 Ollama 的 `/api/tags` 获取。
- 主聊天模型在设置面板中选择；未从模型列表选择前，可先运行 `ollama pull <模型名>`。
- 主模型 `num_gpu` **没有内置默认值**：设置面板里留空时，层数交给 Ollama 自己决定；填入数字后才由本应用下发 `options.num_gpu`，且只对 Ollama 原生通道有效。实际可用层数取决于模型大小、上下文长度和系统显存，出现显存不足时应调低。
- 后台记忆提取模型默认走 CPU（`summary_num_gpu` 留空或 0），也可以填层数让它上显卡。选 7B 级别的模型比 1.5B 抽得准；只走 CPU 时速度慢一些（约 8 t/s）。
- 两个模型可以同时常驻：Ollama 默认允许加载 2 个，主模型上显卡、提取模型进内存由 CPU 计算，互不驱逐。**如果主模型和提取模型是同一个模型名、同一个层数，只会加载一份。**

### 6GB 显卡实测：30B-A3B + 7B 双模型

在 RTX 3050 6GB / 32GB 内存上，主模型 `qwen3-abliterated:30b-a3b`（Q4_K_M，19GB）、提取模型 `qwen2.5-abliterate:7b`（5.1GB，纯 CPU）同时常驻，逐档调整主模型 GPU 层数测得：

| num_gpu | 显存占用 | 预填速度 | 生成速度 | 单轮总耗时 |
| --- | --- | --- | --- | --- |
| 8 | 3996 MB | 31.5 t/s | 17.9 t/s | 36.3 s |
| 10 | 4687 MB | 29.2 t/s | 18.6 t/s | 34.7 s |
| 11 | 5095 MB | 33.3 t/s | 18.0 t/s | 33.8 s |
| **12** | **5408 MB** | **34.2 t/s** | **19.0 t/s** | **33.1 s** |
| 13 | 5764 MB | 33.1 t/s | 18.8 t/s | 32.9 s |
| 14 | 5812 MB | 10.5 t/s | 19.0 t/s | 36.6 s |
| 15 | 5904 MB | 10.3 t/s | 18.1 t/s | 37.2 s |

- **12 层是该配置的推荐值**：比 13 层只慢 0.2 秒，但多留 700MB 显存给浏览器和 Obsidian。
- **14 层是断崖**：预填速度从 33 t/s 掉到 10 t/s，说明层数已超出可用显存，多余部分在 CPU 与显存之间反复搬运。看到首 token 变慢而不是变快，就该往回降。
- **生成速度几乎不随层数变化**：MoE 模型每轮只激活约 3B 参数，瓶颈在内存带宽而非算力，多上两层不会让出字更快。
- 提取模型 7B 在 CPU 上约 8 t/s，抽 6 行对话约 6 秒；一次喂太多条会明显变慢，建议每次触发时控制在 20 条以内。
- 连接配置只有一个来源：`config::connection_settings()`。优先级是 **网页设置面板 > 环境变量 > 内置默认**，即某个字段在面板里存过非空值就以面板为准，没存过才回退读环境变量（`ZHUO_API_BASE` / `ZHUO_API_KEY` / `ZHUO_MODEL` / `ZHUO_SUMMARY_MODEL` / `ZHUO_MAIN_NUM_GPU`）。启动日志里的「配置来源」会告诉你当前生效的是哪一层。
- 也可在设置面板连接其他 OpenAI 兼容服务。远程服务的 Base URL、密钥和模型要求以服务商文档为准。

---

## 提示词检索与长度验证

每次发消息时，后端会先把当前角色卡字段、角色卡内嵌世界书、已导入世界书和前端自定义 World Info 同步到 SQLite 的 `lore_entries` / `lore_entries_fts`。jieba 对用户最新输入分词后，与长期记忆的 FTS5 索引分别做 BM25 检索，各取最多 3 条；`constant` 常驻设定另取至多 3 条。命中内容合计不超过 500 字，超出时先压缩检索片段。

发送给模型的消息由「基础 System Prompt（≤900 字）+ 检索块 + 角色状态 + 最近历史 + 最新输入」组成，其中：

- **Prompt 预算**＝模型上下文长度 × 62%，最低 1200 字。4096 上下文约 2539 字，8192 上下文约 5079 字。
- **历史条数**按上下文分档：≤3072 取 10 条，≤6144 取 16 条，≤12288 取 24 条，更长取 32 条。
- 超预算时按「先删最旧历史 → 再压缩角色状态 → 再压缩检索片段 → 最后裁剪输入」的顺序收缩。长度限制只作用于本次请求，不会裁剪已保存的历史记录。
- 检索块固定拼在最后一条 user 消息里，system 与历史在多轮之间保持不变，Ollama 才能复用前缀 KV 缓存。

验证长度上限：

1. 启动 `npm run start`，打开浏览器开发者工具的 Network 面板。
2. 在页面中发送一条消息，选中 `/api/chat` 的 EventStream 响应。
3. 首个 SSE 数据事件包含 `prompt_chars` 和 `estimated_tokens`，页面输入框上方同时显示 `提示词 N/<预算> 字`。
4. 后端终端同时打印 `[prompt] ... chars=N ...`。N 应始终不超过当前预算；超过时后端会在请求 Ollama 前返回错误。

首 token 超时也可在同一 EventStream 响应中验证：超时时会收到 `生成超时，请检查上下文或降低显存层数` 错误事件。云端等 30 秒、本地 Ollama 等 240 秒；该计时只覆盖首个 token（推理模型的思考 token 也算数），收到第一个 token 后不限制后续生成时长。

## 环境变量

项目根目录的 `.env` 是本机配置，不会被 Git 跟踪。可以从示例复制：

```powershell
Copy-Item .env.example .env
```

连接和模型优先在网页设置面板里配，`.env` 只作为「面板没填过」时的兜底默认（优先级：**面板 > 环境变量 > 内置默认**）。某字段只要在面板里存过非空值，环境变量就被忽略；面板留空，环境变量才接手。`.env.example` 仅包含可公开的示例值，不要把自己的 API Key、令牌或其他凭据写入示例文件或提交到版本库。

常用变量如下，「生效」指本次运行真的会读到并影响行为：

| 变量 | 是否生效 | 说明 |
| --- | --- | --- |
| `ZHUO_API_BASE` | ✅ 兜底 | 推理服务地址；面板没填时用它（本地 Ollama 用 `http://127.0.0.1:11434`） |
| `ZHUO_API_KEY` | ✅ 兜底 | API 密钥；面板没填时用它。面板里存过真 key 就以面板为准，不会被 env 覆盖 |
| `ZHUO_MODEL` | ✅ 兜底 | 主模型；env 与面板都为空时视为「未配置模型」，前端显示引导态 |
| `ZHUO_SUMMARY_MODEL` | ✅ 兜底 | 提取模型；面板与 env 都为空 = 关闭自动提取 |
| `ZHUO_MAIN_NUM_GPU` | ✅ 兜底 | 主模型 GPU 层数；面板没设时用它，都没有则交给 Ollama 决定 |
| `ZHUO_OLLAMA_NATIVE` | ✅ | 是否使用 Ollama 原生接口（`/api/chat`），默认 `1`；设为 `0` 改走 OpenAI 兼容接口，此时 `num_gpu` 不生效 |
| `ZHUO_SUMMARY_ROUNDS` | ✅ | 触发一次记忆提取所需的未处理消息数量，默认 `20` |
| `ZHUO_DATA_DIR` | ✅ | 数据根目录，默认项目根目录的 `data`；下面分 `global/` 与 `chats/` |
| `ZHUO_DB` | ✅ | 旧版单库路径，默认 `zhuo.db`；只作为迁移来源 |
| `ZHUO_CARDS_DIR` | ✅ | 角色卡目录，默认 `data/global/characters`；旧 `examples/` 里还有卡时自动沿用 |
| `ZHUO_WORLD` | ✅ | 初始世界设定 JSON 路径，默认 `examples/world.json` |
| `ZHUO_PORT` | ✅ | Rust 后端监听端口，默认 `1120`；前端托管也用这个端口 |
| `ZHUO_DIST` | ✅ | 前端产物目录；不设时依次找 `./dist`、exe 同级的 `dist/`，都找不到就只提供 API |
| `ZHUO_NO_USAGE` | ✅ | 只要设置了这个变量（任意值，含空）就关闭流式响应中的 usage 统计请求 |
| `ZHUO_LOG` | ✅ | 日志级别，语法同 `RUST_LOG`（如 `debug`、`zhuo_server=debug,zhuo_memory=warn`），默认 `info` |
| `OLLAMA_CONTEXT_LENGTH` | ✅ | Ollama 服务启动时使用的上下文长度；示例默认 `4096` |
| `OLLAMA_FLASH_ATTENTION` | ✅ | Ollama 服务启动时是否启用 Flash Attention |
| `OLLAMA_KV_CACHE_TYPE` | ✅ | Ollama 服务启动时的 KV 缓存类型 |

Ollama 专用变量只会在启动脚本负责启动 Ollama 时传入。若 Ollama 已由其他程序启动，需要重启 Ollama 服务后这些变量才会生效。

## 数据与隐私

- 运行数据都在 `data/`：`data/global/zhuo-global.db` 存全局设置与记忆，`data/chats/<会话>/chat.db` 存单条剧情的消息，`data/vault/` 存 Markdown 原文。这些文件和 `-wal`、`-shm` 都属于运行数据，不要提交到 Git。
- 角色卡文件保留在配置的角色卡目录中；默认目录为 `data/global/characters`，仍有卡在 `examples/` 时继续沿用旧目录。
- 备份单条剧情复制对应的 `chat.db`；只想留文本就复制 `data/vault/` 整份——它是纯 Markdown，不依赖本应用也能读。整库备份复制整个 `data/`。
- Markdown 是原文的完整副本：SQLite 索引损坏或误删时，剧情文本仍能从 `vault/` 里读到；反过来从 Markdown 恢复索引不在当前版本支持范围内。
- 删除或移动数据库前请先关闭应用，并自行备份需要保留的对话与记忆。
- 连接远程推理服务时，发送给该服务的提示词和消息会离开本机；请按自己的隐私要求选择服务。
- `.env` 不会由应用界面回显 API Key 明文。不要把本机 `.env` 上传到公共仓库。

## 开发与测试

```powershell
npm run typecheck
npm run build
cargo fmt --all -- --check
cargo test --workspace
```

本地只运行前端时可使用 `npm run dev`；单独运行后端可使用 `cargo run -p zhuo-server`（会自动托管 `dist/`）或 `npm run backend`。开发服务器默认在 `3020` 端口，后端默认在 `1120` 端口，前端会把 `/api` 请求代理给后端。Vite 会忽略 SQLite 数据库及 WAL/SHM 文件，避免数据库写入触发页面热更新。

前端产物由 `crates/zhuo-server/src/static_files.rs` 托管：带 hash 的 `/assets/*` 打长缓存，`index.html` 走 `no-cache`，没有扩展名的路径回退到 `index.html` 交给前端路由，`/api` 下的未知路径仍是 404。这段是手写的，没有引入 `tower-http`。

全局库（`st.memory`）那把锁只允许从 `services/context/view.rs::with_memory()` 进：闭包里只放一次读写，出来就释放。它不能跨 `hub.*` 调用（`hub` 内部会再取同一把锁，`std::sync::Mutex` 不可重入），也不能跨 prompt 组装（会让两路对话在 CPU 上串行）。重入在 debug 构建下会直接 panic 并在消息里说明原因。

前端 HTTP 请求集中在 `src/api/client.ts`，React 组件只消费 API 方法和结果。后端 HTTP handler 留在 `routes` 模块；领域工作流逐步抽入 `services`，service 不依赖 Axum 的请求/响应类型，并返回可独立测试的结果。只在实际抽取领域逻辑时新增 service，避免纯转发包装层。

前后端契约由 `crates/zhuo-server/src/contract_tests.rs` 守着：`cargo test` 会比对「后端路由表 ↔ client.ts 里出现的路径」和「请求 DTO 字段 ↔ TS 类型字段」，两边对不上直接红。响应类型目前是即席 `json!`，所以还没到「全量生成 TS」那一步，只锁住了最容易漂移的两处。

架构现状（四个 crate、一轮对话链路、数据落点、上下文填充条）写在 [`docs/架构总览.md`](docs/架构总览.md)；下一步的目标态与执行批次写在 [`docs/记忆架构V2.md`](docs/记忆架构V2.md)，改之前先看那两份。

## 项目结构

```text
src/                         React 前端
src/api/                     前端 HTTP API 客户端与 SSE 解析
docs/                        文档（入口 docs/README.md；现状 docs/架构总览.md；进度 docs/进度.md）
docs/design/                 单文件设计稿与架构图快照（记忆架构、体验流程、UI 概念、运行时架构）
docs/archive/                只读归档（质量阶段报告、旧版知识总览）
tools/                       运维与校准脚本（书童备份、状态快照、token 校准）
scripts/                     本地开发启动脚本（后端、EverOS、llama-server）
tests/                       前端纯逻辑单测
crates/zhuo-server/          Axum HTTP 服务和 API 路由
crates/zhuo-server/src/routes/ 按领域组织的 HTTP handlers（connection/cards/chat/chats/history/state/memory/vault/compatibility）
crates/zhuo-server/src/services/ 领域 service（记忆提取、提要重建、世界书、EverOS 旁挂）
crates/zhuo-server/src/services/context/ 一轮对话的读/拼/写三段（view/assembly/generate/persist）
crates/zhuo-server/src/services/summarize/ 后台提取：runner 编排、prompts 提示词、card 事实卡片解析、recap 前情提要
crates/zhuo-server/src/providers/ 厂商请求映射（Anthropic / Google）：只拼 URL/头/体，不碰 HTTP
crates/zhuo-server/src/system_prompt.rs 系统提示词生成
crates/zhuo-server/src/static_files.rs 前端产物托管（dist/ 直出、SPA 回退、Content-Type）
crates/zhuo-server/src/lore_injector.rs 世界书注入、检索块与状态渲染
crates/zhuo-server/src/history_formatter.rs RAG 消息组装与长度预算控制
crates/zhuo-llm/              模型服务请求与流式响应（唯一传输层）
crates/zhuo-memory/           SQLite 会话、记忆与设置存储
crates/zhuo-memory/src/vault/ Markdown 库：mod.rs 书目/正文/设定/笔记账本，format.rs 纯文本工具，tests.rs 用例
crates/zhuo-memory/src/lib.rs 仅保留 mod + pub use
crates/zhuo-memory/src/config.rs 数据库常量、建表 SQL、迁移语句、停用词表
crates/zhuo-memory/src/types.rs MemoryHit / PromptHit / LoreEntry / ChatRecord
crates/zhuo-memory/src/jieba.rs jieba 中文分词、去噪、FTS5 MATCH 语法
crates/zhuo-memory/src/lore_engine.rs SillyTavern 兼容世界书触发逻辑
crates/zhuo-memory/src/repositories/ 按表拆分的仓储层（message/chat/memory/lore/state/settings）
crates/zhuo-memory/src/store/ 连接与事务协调（mod/chats/lore/memories/messages/settings_state/transactions），委派给 repositories
crates/zhuo-memory/src/hub.rs 全局库 + 每会话库的连接池，落盘与 vault 同步的编排入口
crates/zhuo-memory/src/chat_store.rs 单会话库的读写（消息、会话元数据、衍生记忆）
crates/zhuo-memory/src/layout.rs 目录布局：global/ 与 chats/<会话>/ 的落盘规则
crates/zhuo-memory/src/migrate.rs 旧单库 zhuo.db 的切分迁移
crates/zhuo-card/             角色卡解析与导入导出
examples/                    示例角色卡和世界设定
```

## 前端架构

前端使用 React + Vite + Tailwind CSS，采用统一的 Hook 接口标准：

### 统一 Hook 返回结构

所有业务 Hook 统一返回 `HookReturn<TData, TActions>`：

```ts
interface HookStatus {
  isLoading: boolean;
  error: string | null;
  success: string | null;
}

interface HookReturn<TData, TActions> {
  data: TData;
  actions: TActions;
  status: HookStatus;
}
```

- `data`：只读数据集合
- `actions`：可调用的动作集合
- `status`：统一的加载/错误/成功状态，UI 层可直接监听并渲染 Toast

### 已重构的 Hook

| Hook | 职责 |
|------|------|
| `useConnectionConfig` | 连接设置、模型列表刷新、GPU 层数 |
| `useModelManager` | 模型加载、连接测试、版本锁竞争控制 |
| `useCharacter` | 角色卡增删改查、导入、新建角色表单 |
| `useContext` | Persona、Lore 世界设定、关键词命中检索 |
| `useMemory` | 长期记忆、角色状态保存与加载 |
| `useConversation` | 会话、消息流式发送/重生成、abort 控制 |
| `useAssetManager` | 世界书/预设/Regex 导入导出、卡片导出 |

`useToast` 和 `useConnectionContext` 为 Context Provider 模式，不适用 HookReturn。

### 目录 barrel 文件

- `src/hooks/index.ts`：所有 Hook 的统一导出入口
- `src/components/panels/index.ts`：SettingsPanel、ContextPanel、MemoryPanel 统一导出

### App.tsx

根组件 `App.tsx` 只保留状态聚合、数据流编排和布局渲染；具体业务逻辑下沉至各 Hook，UI 呈现下沉至 `components/` 与 `components/panels/`。

## UI/UX 设计

### SAO 赛博风格

- 背景：`bg-[#0a101f]/80 backdrop-blur-md`
- 边框：`border-cyan-500/20`
- 输入框：`bg-black/40 border-b border-cyan-500/50 focus:border-cyan-400`
- 按钮：悬停发光 `hover:shadow-[0_0_15px_rgba(34,211,238,0.4)]`
- 字体：`tracking-wider` / `tracking-widest`
- 主题：`:root` / `.dark` CSS 变量（`--bg`、`--panel`、`--text`、`--accent` 等），定义在 `src/index.css`

### 三栏布局

- 左侧边栏（`w-72 hidden lg:flex`）：角色卡列表、搜索、新建对话、导入
- 中间主区（`flex-1`）：`ChatView` 消息列表 + 空状态 + 自动滚到底部
- 右侧面板（`w-[340px]`）：SettingsPanel（连接与生成）、ContextPanel（上下文工作台）、MemoryPanel（记忆与状态）

### 核心组件

| 组件 | 文件 | 职责 |
|------|------|------|
| `ChatView` | `src/components/ChatView.tsx` | 消息列表、空状态、滚动到底部 |
| `ChatComposer` | `src/components/ChatComposer.tsx` | 输入框、发送/中止、上下文填充条（token 预算占比与分块明细） |
| `Sidebar` | `src/components/Sidebar.tsx` | 左侧边栏容器，组合子组件 |
| `CharacterList` | `src/components/CharacterList.tsx` | 角色卡搜索、列表、导入、删除 |
| `ChatList` | `src/components/ChatList.tsx` | 对话会话列表、新建、重命名、删除 |
| `UserMenu` | `src/components/UserMenu.tsx` | 用户头像、设置、上下文、记忆面板入口 |
| `SettingsPanel` | `src/components/panels/SettingsPanel.tsx` | 连接设置、模型列表、连接测试 |
| `ContextPanel` | `src/components/panels/ContextPanel.tsx` | Persona 与 Lore 世界设定编辑 |
| `MemoryPanel` | `src/components/panels/MemoryPanel.tsx` | 长期记忆、角色状态 JSON 编辑 |

所有面板通过 Props 与 `App.tsx` 通信，业务状态由 Hook 统一管理。

## 后端架构

后端使用 Rust + Axum + SQLite，按领域拆分：

| 模块 | 文件 | 职责 |
|------|------|------|
| `config` | `crates/zhuo-server/src/config.rs` | `ConnectionSettings`、`ChatLoreEntry`、`RegexScript`、配置读写 |
| `routes` | `crates/zhuo-server/src/routes.rs` | 路由声明、SSE 流类型、Ollama/OpenAI 模型列表获取 |
| `routes/connection` | `crates/zhuo-server/src/routes/connection.rs` | 连接 GET/SET、Ollama tags、模型列表代理 |
| `routes/cards` | `crates/zhuo-server/src/routes/cards.rs` | 角色卡 CRUD、世界书/预设/Regex 导入导出 |
| `routes/chat` | `crates/zhuo-server/src/routes/chat.rs` | SSE 对话入口：只做参数校验与接线，实活在 `services/context` |
| `routes/chats` | `crates/zhuo-server/src/routes/chats.rs` | 会话列表、创建、重命名、删除，以及显存预热 |
| `routes/history` | `crates/zhuo-server/src/routes/history.rs` | 历史记录读取、重置、清空 |
| `routes/state` | `crates/zhuo-server/src/routes/state.rs` | 角色状态 GET/PUT |
| `routes/compatibility` | `crates/zhuo-server/src/routes/compatibility.rs` | 世界书与 Regex 兼容性查询 |
| `routes/memory` | `crates/zhuo-server/src/routes/memory.rs` | 记忆的增删查、`/api/summarize` 手动整理 |
| `routes/vault` | `crates/zhuo-server/src/routes/vault.rs` | Markdown 库查询、导出、回灌、实体笔记提升、孤儿书清理 |
| `services` | `crates/zhuo-server/src/services/` | 记忆提取、世界书、记忆查询的业务编排 |
| `services/context` | `crates/zhuo-server/src/services/context/` | 一轮对话的三段：`view` 读上下文、`assembly` 拼 prompt（纯函数）、`generate` 流式生成、`persist` 落库与后台搬运 |
| `services/lore` | `crates/zhuo-server/src/services/lore.rs` | 世界书条目合并、vault 设定转条目、输出正则清洗 |
| `services/summarize` | `crates/zhuo-server/src/services/summarize/` | 提取流水线：`runner` 编排、`prompts` 提示词、`card` 事实卡片、`recap` 前情提要 |
| `providers` | `crates/zhuo-server/src/providers/` | 厂商请求映射（Anthropic / Google）：只拼 URL、头、请求体，传输与流解析统一在 `zhuo-llm` |
| `hub` | `crates/zhuo-memory/src/hub.rs` | 全局库 + 每会话库的连接池、落盘与 vault 同步的编排入口 |
| `prompt` | `crates/zhuo-server/src/prompt.rs` | 提示词组装、检索、状态、历史（模块重出口） |
| `system_prompt` | `crates/zhuo-server/src/system_prompt.rs` | 系统提示词生成、写作规则 |
| `lore_injector` | `crates/zhuo-server/src/lore_injector.rs` | 世界书注入、检索块、角色状态渲染 |
| `history_formatter` | `crates/zhuo-server/src/history_formatter.rs` | RAG 消息组装、长度预算控制 |
| `state` | `crates/zhuo-server/src/state.rs` | `ServerState`、按卡防并发的提取通道、聊天优先调度（在跑计数 + 安静时间）、角色卡解析 |
| `zhuo-memory` | `crates/zhuo-memory/` | SQLite + FTS5 + jieba，纯本地零显存记忆系统 |

---

## 常见问题

### 模型列表为空或无法刷新

确认 Ollama 正在运行，并在浏览器打开 <http://127.0.0.1:11434/api/tags>。如果 Ollama 安装在其他端口或地址，请在设置面板修改 Base URL，再刷新列表。确认模型已通过 `ollama pull <模型名>` 下载。

### 页面提示后端连接失败

确认 `npm run start` 的终端中 Rust 后端已启动并监听 `1120` 端口。停止旧的开发进程后重新运行 `npm run start`；Vite 的配置变更需要重启开发服务器后生效。

### 显存不足或模型加载失败

先降低设置面板中的 `num_gpu`，或选择较小的主聊天模型。模型大小、上下文长度、KV 缓存以及显卡上其他程序都会影响显存占用。记忆提取模型默认走 CPU，填了 `summary_num_gpu` 才会占显卡——和主模型填同一个模型时要保证两边层数一致，否则会被加载成两份。

判断是不是超了：把层数降一两层再发同一条消息，如果首 token 反而更快，说明上一层已经溢出到内存里了。6GB 显卡跑 30B-A3B 时这个临界点在 13~14 层之间。

### 自动记忆提取没有运行

打开“连接与生成”设置，确认“后台记忆提取模型”已选择且本地可用。留空表示关闭自动提取；提取也会在达到未处理消息数量阈值后触发。

### Markdown 库里没有内容 / 和对话对不上

`vault/` 平时每轮自动追加，但首次使用、切换库目录、或者你手工大改过之后，需要在设置面板点一次「导出全部对话」重新铺。反过来，在 Obsidian 里改了正文却想让 zhuo 也认，点「从 Markdown 补回」。

### 删了对话，Obsidian 里还看得见

Obsidian 打开库时会短暂占用文件句柄，导致整个目录改名被系统拒绝。程序会退化为逐文件搬进 `vault/_回收站/`；仍有残留时，重启后端或再导出一次会自动收尾。

## 许可证

本项目采用 MIT License，详见根目录的 [LICENSE](./LICENSE)。
