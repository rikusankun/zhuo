# 架构整改方案（对标 LibreChat / Open WebUI / SillyTavern）

## 0. 基线（本次实测）

- 结构：`zhuo-llm`（传输）、`zhuo-card`（卡/世界书）、`zhuo-memory`（存储/vault）、`zhuo-server`（axum），前端 Vite + React。
- 规模：Rust + TS 共约 18,300 行，最大单文件 `crates/zhuo-memory/src/vault/mod.rs` 1,224 行。
- 测试：`cargo test --workspace` 全绿，182 个用例（20 + 26 + 10 + 63 + 63）。
- 本文只列「改完有验收标准」的问题，不做纯风格建议。

## 1. 对标要点（只取对 zhuo 有用的三条）

1. **共享契约独立成包**。LibreChat 把前后端共用的端点、类型、data-service 放进 `packages/data-provider`，新后端逻辑只写 `packages/api`，旧 Express 目录只留薄封装。价值在于「接口变更有单一改动点」。
2. **一次请求 = 一条显式流水线**。Open WebUI 的 chat 中间件按固定顺序推进：装载模型预设 → 合并 system prompt 与记忆 → 走 RAG 组装上下文 → 派发上游 → 处理 tool call → 落库。价值在于每一步可单测、可插拔。
3. **可扩展性分两档**。Open WebUI 的 Function 跑在主进程内（改行为），Pipeline 是独立容器（重编排）；SillyTavern 的 server plugin 默认关闭、需显式启用。价值在于「危险能力默认不开」。

zhuo 现在的差距不在功能，而在**这些边界都没有物理隔离**。

## 2. 五个问题与整改

### P1 `chat` handler 是一个 490 行的单函数

**现状**：`routes/chat.rs:26-520` 一个 `async fn chat` 里塞了会话解析、设定回读、世界书合并、lore 重写、检索、prompt 预算、流式生成、落库、触发提取、触发提要重压。文件 727 行。

**对标**：Open WebUI 的 middlewares 分段；LibreChat 的 controller 只做参数校验，业务在 service。

**改法**：拆 `crates/zhuo-server/src/services/context/`：

- `view.rs`：只读地取「会话 + 设定 + 提要 + 实体档案」，返回纯结构体 `ChatContext`（不持锁返回）。
- `assembly.rs`：`ChatContext` + 用户消息 → `Vec<Msg>`，纯函数，可单测。
- `persist.rs`：`commit_chat_turn` + 提取触发 + 提要重压的编排。

**验收**：`chat.rs` 降到 150 行以内；`assembly.rs` 有覆盖「有/无 recap、有/无实体、超预算截断」三类用例的测试；182 个既有测试保持全绿。

**落地**（2026-12-07）：`chat.rs` 727 → **77 行**；新增 `services/context/{view,assembly,generate,persist}.rs`。顺带把会话增删改查与 warmup 搬到 `routes/chats.rs`，`chat.rs` 只剩生成入口。`assembly.rs` 新增 5 个用例（提要+档案合并、无提要无档案、超预算丢历史、超预算报错、检索块排序），原有 3 个 few-shot 用例随之迁入。测试 183 → 188，clippy 干净。

需要说明的一处**非纯搬运**：`view::load` 返回 `ChatView` 后即释放全局库锁，prompt 组装不再持锁。原代码是持锁组装（即 P2 描述的问题），这次拆分自然消除了它；P2 剩下的部分是 `replace_lore_entries` / `search_prompt_context` 仍在同一把锁内。

### P2 全局 `memory` 锁被跨业务持有

**现状**：`routes/chat.rs:115` 取的全局库锁一直持有到 `:241`，中间覆盖 `replace_lore_entries`（写）、`search_prompt_context`（读）、`get_state`（读）和整段 prompt 组装。同文件 `:81-82` 用注释约束「持锁不能调 `hub.vault()`」，因为 `std::sync::Mutex` 不可重入——这是靠注释维持的正确性，不是靠类型维持。

**对标**：LibreChat 每个请求走独立 service，不在请求间共享一个全局互斥；Open WebUI 用 ORM 连接池 + 短会话。

**改法**：二选一，先做便宜的。

- 方案 A（推荐，改动小）：按需取锁。`view.rs` 里每次读只持有到读完即释放，写操作走单独的短事务；prompt 组装阶段完全不持锁。
- 方案 B（彻底）：`MemoryStore` 换成 `r2d2_sqlite` 连接池，去掉 `Arc<Mutex<>>`；同时能自然消除「持锁调 `hub.vault()` 自锁」这类坑。

**验收**：并发两路会话时，第二路首 token 延迟不超过单路的 1.5 倍（当前是严格串行，会叠加）；`chat.rs` 中不再出现「锁作用域跨越 `hub.*` 调用」的写法。

**落地**（2026-12-07，方案 A）：全局库锁收口到 `services/context/view.rs::with_memory()` 一个入口，只能包住一次读写，出闭包即释放。`view::load` 里 5 处取锁（角色补充设定 / 世界书 / lore 重写 / 检索 / 角色状态）各自独立，中间不再跨 `hub.*`；prompt 组装已在 P1 挪出锁外。

**重入从「卡死」变「报错」**：`with_memory` 用线程局部计数器在 debug 下探测重入，直接 panic 并给出「全局库锁重入」的说明。原先这个坑只能靠注释约束，真踩上表现为整个 worker 静默挂起。

**实测**（本机，debug 构建，`POST /api/chat` 到第一帧 SSE 的耗时，每档 5 轮）：

| 场景 | 中位数 | 最大 |
|---|---|---|
| 单路 | 1124 ms | 2029 ms（首轮含冷启动） |
| 两路并发 | 1126 ms | 1286 ms |

两路并发中位数是单路的 **1.00 倍**，远低于 1.5 倍门槛。首帧之前正是「读上下文 + 拼 prompt」这一段，也就是本次改动影响的全部范围（上游 401，生成阶段没有执行）。

顺带普查了全仓 22 处 `st.memory.lock()`：其余调用点均已用 `{ }` 作用域包住且内部无 `hub.*` 调用，`routes/vault.rs`、`routes/cards.rs` 那几处是「取设置 → 释放 → 再调 hub」的正确写法。

### P3 配置有两个来源，且互相矛盾

**现状**（这条是可以立刻确认的事实冲突，不是猜测）：

- `main.rs:1-12` 的模块文档写明 `ZHUO_API_BASE` / `ZHUO_API_KEY` / `ZHUO_MODEL` 生效。
- `config.rs:85-136` 的 `connection_settings()` 从头构建 `cfg`，**从不读这三个环境变量**；只有设置面板存的 `connection` 生效。
- `.env` 里确实有 `ZHUO_API_BASE` / `ZHUO_API_KEY` / `ZHUO_OLLAMA_NATIVE`，其中前两个实际无效。
- 因此 `ServerState.base_url / api_key / model` 三个字段没有任何读取点（全仓 grep 命中 0），`main.rs:115` 的 `connection.model == "qwen2.5-coder:3b"` 判断恒为假。

**对标**：LibreChat 明确 `.env`（密钥）→ `librechat.yaml`（功能）→ 管理面板（运行时）三层优先级。

**改法**：在 `config.rs` 定义一个函数说清优先级，并让文档与之对齐：`设置面板 > 环境变量 > 内置默认`。注意 `model` 建议保持「环境变量没设就留空」，否则前端「未配置模型」的引导态会消失。

**验收**：新增断言测试覆盖「只有 env」「只有设置」「两者都有（设置赢）」三种情形；`main.rs` 头部文档与代码一致；无读取点的字段要么删除，要么明确标注为默认值来源。

**落地**（2026-12-07）：`config.rs` 拆成三层——`env_defaults_from()`（环境变量 + 内置默认，闭包入参便于单测）→ `saved_connection()` → `apply_saved()`（面板非空才覆盖），`connection_settings()` 只做编排，仍然是唯一出口。连带处理：

- 环境变量层真正接上 `ZHUO_API_BASE` / `ZHUO_API_KEY` / `ZHUO_MODEL` / `ZHUO_SUMMARY_MODEL` / `ZHUO_MAIN_NUM_GPU`；空白值与非数字视为未设置。`ZHUO_MODEL` 未设仍留空，前端「未配置模型」引导态保留。
- 面板与环境变量同字段冲突时面板赢；面板里没填的字段不会把环境变量抹成空（此前 `num_gpu`、`summary_*` 会被整份覆盖）。
- 掩码 key（`••••••••`）不算真 key，不会盖掉环境变量。
- `ServerState.summary_model` 字段删除（它是第二份来源）；`summary_enabled()` 改为读 `connection_settings().summary_model`，不再自己解析一遍 settings 表。
- 新增 `config_source()`，启动日志多打一行 `配置来源：面板 / 环境变量 / 内置默认`。
- `.env.example` 修正两处错误值：`ZHUO_MAIN_NUM_GPU=13` → `12`（实测 12 层最佳，13 层挤爆显存，且现在这个值真的会生效）、`ZHUO_SUMMARY_ROUNDS` 注释值 `8` → `20`。

**验证**：`config::tests` 新增 6 个用例（只有 env / 只有面板 / 冲突面板赢 / 面板留空不抹掉 env / 掩码不算 key / 空白与非法值忽略），测试 190 → **196**，clippy 干净。真机两跑：① 已有面板设置 + 故意传入冲突的 `ZHUO_MODEL=env-should-lose`，启动日志与 `/api/connection` 仍是面板值，`配置来源: 面板`；② 独立 `ZHUO_DATA_DIR` 空库 + 只有环境变量，解析出 `model=env-only-model`、`num_gpu=9`、`api_key_source=env`、`配置来源: 环境变量`。

### P4 传输层分成两套

**现状**：`zhuo-llm` 统一处理 OpenAI SSE 与 Ollama NDJSON，但 `providers/anthropic.rs`、`providers/google.rs` 各自实现一套 HTTP + 流解析（`providers/mod.rs:34-65` 的 trait 把 `chat_url` / `build_headers` / `build_request_body` / `stream_chat` 四件事都交给 provider）。结果是「修了一边漏一边」，`routes/chat.rs:307` 注释里也承认过这个风险。

**对标**：Open WebUI 对上游统一走 OpenAI 兼容代理，特殊 provider 用一个 Pipe 换协议；不在主链路上分叉。

**改法**：把「线格式差异」收敛成 `zhuo-llm` 里的 `EventDecoder`（输入字节流 → `LlmEvent`），`server/providers/*` 只保留请求体映射，不再自带 HTTP 客户端与流状态机。

**验收**：`providers/*.rs` 中不再出现 `reqwest` 与 `Stream` 解析；三种上游的流事件各有固定输入样例的测试。

**落地**（2026-12-07）：

- `zhuo-llm` 新增 `wire.rs`：`Wire`（OpenAi / Ollama / Anthropic / Gemini）+ `VendorParser`。它按行缓冲、聚合 `data:` 帧、并**用大括号深度切分裸 JSON 对象**——Gemini 不开 `alt=sse` 时返回的就是一串裸对象，旧代码只认 `data: ` 前缀，真实 Google 端点其实读不出字。
- `stream.rs` 收敛成**唯一一段传输循环** `run()`：建连、状态码、首字超时、中断、dump、空正文判定全在这里。两个公开入口共用它：`stream_chat_ex_with_first_token_timeout`（OpenAI SSE / Ollama NDJSON，经 `ChatFrame`）与新增的 `stream_wire(WireRequest, on_token)`（厂商线格式，经 `VendorFrame`）。帧解析抽成 `trait Frame: Send`（`Send` 是硬要求，axum handler 的 future 要跨线程）。
- `providers/` 只剩请求映射：`vendor_request(...) -> Option<VendorRequest{url, headers, body, wire}>`，`ChatProvider` trait、`EventCallback`、`LlmEvent`、`async-trait` 依赖全部删除。`generate.rs` 的厂商分支从 40 行压到 20 行，且与统一路径共享同一套 token/usage/中断处理。
- Anthropic 的用量做了合并：`input_tokens` 在 `message_start`、`output_tokens` 在 `message_delta`，以前会互相覆盖，现在合成一条 `Usage{prompt, completion, total}`。
- 结束原因统一归一（`end_turn`/`STOP`/`stop` → `stop`，`max_tokens`/`MAX_TOKENS` → `length`），否则「思考吃满预算」的诊断拿不到 `length`。
- Gemini 的 URL 补了 `alt=sse`（SSE 更好流式读），但解析器同时兼容裸 JSON 数组，两种都行。

**验证**：`zhuo-llm` 新增 6 个用例（Anthropic 固定样例的正文/用量/结束原因合并、逐字节分包不丢中文、错误帧；Gemini SSE 与裸 JSON 数组两种形状；`stream_wire` 走真实 mock HTTP 校验路径/厂商头/请求体），测试 196 → **202**，clippy 干净。真机端到端：临时数据目录 + 本地 mock Anthropic 端点，`PUT /api/connection` 切到 `provider=anthropic`，`POST /api/chat` 收到 `token:"你好"` → `token:"，我是 mock"` → `processed` → `usage{12,5,17}` → `[DONE]`；mock 侧记录到 `POST /v1/messages`、`x-api-key: test-key`、`anthropic-version: 2023-06-01`、无 `Authorization`、`system` 在顶层、`messages` 里只有 `assistant,user`。

### P5 前后端契约手写两份

**现状**：后端 DTO 散在 `routes.rs:42-136`；前端 `src/api/client.ts` 9.7KB 手写类型与调用。

**对标**：LibreChat 的 `data-provider` 是唯一真相源，前端后端都从它取类型。

**改法**：对 Rust 侧 DTO 加 `ts-rs`（或 `schemars` 出 JSON Schema 再生成 TS），CI 里跑一次生成并 diff，防止手改漂移。

**验收**：前端不再手写接口字段；CI 中生成结果与仓库内文件一致。

**落地**（2026-12-07，做了取舍，明确说明边界）：

- **没有上 `ts-rs` 全量生成**。原因不是偷懒：后端响应绝大多数是即席 `serde_json::json!`（`/api/vault*`、`/api/memory`、`/api/compatibility` 全是），没有 DTO 就没有可导出的类型；要真做到「前端不手写字段」，得先补二十多个响应结构体、改遍全部 handler，那是独立一轮的活，混在这里只会把一次低风险改动变成大手术。
- 退一步做**可验证的契约检查**：新增 `crates/zhuo-server/src/contract_tests.rs`，`cargo test` 里跑四个用例——
  1. `every_client_path_exists_on_the_server`：`client.ts` 里出现的每个 `/api/...`（模板串 `${...}` 归一并展开）都必须能在 `main.rs` 的路由表里找到，否则报「前端调了后端没有的路径」。
  2. `every_server_path_is_used_or_declared_server_only`：后端每条路由要么被前端用到，要么写进 `SERVER_ONLY` 白名单并注明理由（`/api/ollama/tags`、`/api/reset`、`/api/vault/reclassify|retag|entity-probe`）。
  3. `server_only_list_does_not_rot`：白名单里的路径如果后端已经删了，测试也失败，白名单不许腐烂。
  4. `request_dto_fields_match_frontend_types`：`ChatRequest`↔`ChatInput`、`ChatImage`↔`ChatImage`、`ConnectionSettings`↔`Connection` 三对做字段双向比对；后端多出的字段（`world_info`，旧前端遗留，保留兼容）走 `RUST_ONLY_FIELDS` 登记。
- 检查器读源码不读编译产物，所以它盯的是「人手写的那份 TS」与「后端真在跑的那张路由表」是否一致——正是 P5 描述的漂移点。

**验证**：测试 202 → **206**（4 个新用例），clippy 干净，`npm run typecheck` 干净。做了一个**负向验证**：临时往 `client.ts` 塞 `const fakeProbe = '/api/does-not-exist';`，`every_client_path_exists_on_the_server` 立刻失败并打印该路径；删掉后复跑全绿（`client.ts` 已按原文还原，`git diff` 只剩此前删掉的那一行）。

## 3. 落地顺序

| 批次 | 内容 | 风险 | 预期 | 状态 |
|---|---|---|---|---|
| 0 | P3 配置单一来源 | 低 | 半天 | **已完成**（2026-12-07，测试 196 全绿） |
| 1 | P1 chat 拆分 | 中（主链路，但有 182 测试兜底） | 1–2 天 | **已完成**（2026-12-07，测试 188 全绿） |
| 2 | P2 锁模型（先 A 后 B） | 中高（并发正确性） | 2 天 | **方案 A 已完成**（2026-12-07）；方案 B 连接池未做 |
| 3 | P4 传输收敛 | 中 | 1–2 天 | **已完成**（2026-12-07，测试 202 全绿） |
| 4 | P5 契约生成 | 低 | 半天 | **已完成（改为契约检查）**（2026-12-07，测试 206 全绿；`ts-rs` 全量生成待响应 DTO 补齐后再做） |

批次 0 和 1 之间不要合并提交：P1 是纯搬运，P3 改语义，混在一起出问题不好二分。

## 4. 明确不做

- **插件系统**（SillyTavern 式 server plugin / Open WebUI 式 Function）：当前是单人自用，扩展点收益低于安全与维护成本。等真有第三方要接再谈。
- **多用户鉴权、Mongo/Postgres 多库支持**：与「一本对话一本书、落 Obsidian」的定位冲突，属于另一条产品线。

## 5. 待确认

P2 的方案 B（连接池）会改动 `StoreHub` 的公开签名，波及 `routes/*` 全部调用点。是否值得为本机单用户场景付这个代价，需要你拍板——如果只是「多标签页别卡」，方案 A 就够。