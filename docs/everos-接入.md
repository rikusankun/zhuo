# EverOS 接入（旁挂记忆通道，默认关）

**一句话**：给 酌 多接了一条记忆通道——对话照旧存在自己的 SQLite 和 Markdown 里，
同时把每一轮再抄一份给本机的 [EverOS](https://github.com/EverMind-AI/EverOS)；
它自己抽情节、自己建索引，需要时把几十轮前的旧事捞回来并进提示词。
**没设 `ZHUO_EVEROS_URL` 就一行都不走，提示词与接入前逐字节一致。**

---

## 1. 它站在一轮对话的哪个位置

```
玩家点发送
  │
  ├─ view::load            读卡、历史、Markdown 设定、提要、实体档案（一如既往）
  │
  ├─ everos::recall_block  ★新增：拿这句话问 EverOS 一次（硬超时 1.2 秒）
  │                         命中就变成一段【久远旧事】，并进背景块
  │
  ├─ assembly::build       背景块 + 历史 → prompt（节奏没变）
  │
  ├─ 模型生成 → SSE 推给前端
  │
  ├─ persist::commit       落自己的库（一如既往）
  │
  ├─ everos::spawn_push    ★新增：这一问一答塞进 EverOS 缓冲区（只写缓冲，不调模型）
  │
  └─ 后台搬运（落库之后，不挡下一句）
       ├─ 自己的记忆提取 + 提要重压（一如既往）
       └─ everos::flush_when_quiet  ★新增：等场上安静 6 秒，让 EverOS 抽成记忆
```

读的那一步只在「这一轮本来就要带背景块」时才走：开场前两轮、每 6 条历史一次、
或者本轮是指代句/极短句。不注入的轮次去问它等于白多一次往返——那些轮次要的正是
纯追加、接上前缀缓存。

## 2. 为什么是这么接的

- **不复制它的算法**。EverOS 抽什么、怎么切情节，是它自己的事；酌 只负责在门口
  递话和在需要时取件。算法更新换版本，这边一行不用改。
- **写只落缓冲**（`defer_extraction=true`）。若每轮都触发抽取，等于每轮多一次大
  模型调用，首字直接翻倍。缓冲是 SQLite，毫秒级；抽取留到空闲时做。
- **抽取等安静再动**。一次抽取就是一整次大模型推理，和聊天抢同一份权重。让路规
  矩与后台提取完全一致：场上无在途聊天、且安静够 6 秒才发车，最多饿 120 秒。
  触发饿死保护会留一条 warn 日志，事后能查出「这轮为什么慢」。
- **读失败不拖累聊天**。没开机、超时、422、返回体不是 JSON——全部只留一条日志，
  这一轮当它不存在。记忆是加分项，不是链路依赖。
- **记忆仍然可读可 diff**。EverOS 的落地物是 `~/.everos/<app>/<project>/users/<id>/
  episodes/*.md`，纯 Markdown；挂掉也不影响你翻。

## 3. 怎么开

**第一步，起 EverOS**（一次性安装见 `scripts/setup-everos.ps1`）：

```powershell
# 先把 ~/.everos/everos.toml 的 [llm] 指向本机 Ollama（见第 4 节）
powershell -File scripts\start-everos.ps1
# 另开一个窗口确认它还活着
Invoke-RestMethod http://127.0.0.1:8000/health
```

**第二步，告诉 酌 它在哪**——在项目根的 `.env` 里加一行（`scripts/run-backend.mjs`
会加载这个文件）：

```dotenv
ZHUO_EVEROS_URL=http://127.0.0.1:8000
```

**第三步，重启后端。** 之后聊几轮，日志里会出现：

```
[everos] 本轮已进缓冲            # 写入（debug 级）
everos 检索命中 ms=… chars=…     # 检索（info 级）
[everos] 抽取完成 status={"data":{"status":"extracted"}}   # 抽取（info 级）
```

想暂时只观察不写入：`ZHUO_EVEROS_WRITE=0`；只想写不用它检索：`ZHUO_EVEROS_READ=0`。

## 4. 配置

### 4.1 酌 这一侧（环境变量）

| 变量 | 默认 | 说明 |
| --- | --- | --- |
| `ZHUO_EVEROS_URL` | 空 | **总开关**。空 = 整条通道关闭；末尾斜杠会被削掉 |
| `ZHUO_EVEROS_APP` | `zhuo` | 记忆作用域，换一个等于另开一本账 |
| `ZHUO_EVEROS_PROJECT` | `zhuo` | 同上，第二级 |
| `ZHUO_EVEROS_METHOD` | `keyword` | 检索方式：`keyword` / `vector` / `hybrid` / `agentic` |
| `ZHUO_EVEROS_TOP_K` | `3` | 每次最多要回几条 |
| `ZHUO_EVEROS_READ` | 开 | `0/off/false/no` 关掉「用它检索」 |
| `ZHUO_EVEROS_WRITE` | 开 | `0/off/false/no` 关掉「往它写」 |

### 4.2 EverOS 那一侧（`~/.everos/everos.toml`）

只配 `[llm]` 就够跑（关键词检索不需要向量模型）。按你现在跑模型的方式三选一：

```toml
# A. 走本机 Magnitude 服务（10100，当前用的这套，2026-12-16 实测跑通）
[llm]
model      = "hf:Sakura721/DeepSeek-V4-Pro-Qwen3.5-4B-UNCENSORED-heretic-GGUF/DeepSeek-V4-Pro-Qwen3.5-4B-UNCENSORED-heretic-Q4_K_M.gguf"
api_key    = "local"
base_url   = "http://127.0.0.1:10100/inference/v1"
max_tokens = 4096
# 这个端点上模型默认 thinking 开，思考会吃满 max_tokens 让正文变空。
# 非标准字段必须塞进 extra_body，放外面会 TypeError。
extra = { extra_body = { reasoning_effort = "none" } }

# B. 走 Ollama（11434）
[llm]
model    = "huihui_ai/qwen3-abliterated:30b-a3b-instruct-2507-q4_K_M"
api_key  = "ollama"
base_url = "http://127.0.0.1:11434/v1"

# C. 走 scripts/start-llama-server.ps1 起的 llama-server（默认 8080）
#    llama.cpp 不看你填的 model 名，认的只有端口
[llm]
model    = "glm-4.7-flash"
api_key  = "local"
base_url = "http://127.0.0.1:8080/v1"
```

另外几项已经在文件里设好了，别改回去：

- `response_format_mode` —— 10100 这个端点声明支持 `response_format` /
  `structured_outputs`，用 `json_schema`；换成 Ollama 那种不认 strict schema 的
  端点时改 `prompt_only`。写错不会静默失败，第一次调用就会报出来。
- `timeout_seconds = 300.0` —— 4B 在本机预填 400~700 tok/s、生成约 44 tok/s，
  一次抽取（含重试）留足三倍余量。
- `extra_body.reasoning_effort = "none"` —— **这条最关键**。10100 上多数模型
  `reasoning.default_enabled=true`，实测不关思考时 64 个 token 全被思考吃掉、
  `content` 返回 `null`；关掉之后同一句话 0.5 秒返回正常正文。

**一份权重，两套抽取**：模型名与 酌 设置面板保持一致，`num_ctx` 也别分叉，
否则「聊天 ↔ 抽取」之间会反复重载十几 GB，每轮都像卡住。

## 5. 已知边界（都是真会遇到的）

1. **`method` 只能是 `keyword`**，除非你在 `everos.toml` 里另配了 `[embedding]`。
   没配向量模型时，`hybrid`（API 默认值）会直接 422。这边默认就是 `keyword`。
2. **两套抽取共用一份显存**。EverOS 的抽取和 酌 自己的提取都会调模型；已经用
   「等安静 6 秒」把它们错开，但如果你连点两条消息，日志里可能看到两边都在排队。
   6G 显存的机器上，这是硬约束，不是参数问题。
3. **检索超时 1.2 秒就放弃**。首次检索可能赶上它建索引，宁可这一轮不注入。
4. **刚 flush 完搜不到，要等索引合并**。关键词检索走的是 LanceDB 的 BM25 索引，
   新写入的行落在「尾部」段，后台合并进主索引之前搜不到（实测约 40~45 秒；
   期间 `/health` 的 `index_rows` 还是 0，别拿它当「没抽出来」的证据）。
   对 酌 没影响：它 recall 的是久远旧事，不是上一句。
5. **会话即作用域**：`user_id` 和 `session_id` 都用会话 id，一本书的记忆不会串到
   另一本书。代价是同一角色开新会话等于从零开始记——这一点和 酌 自己的「一本书
   一个目录」是同一个约定。注意 episode 是按 `role=user` 那条消息的 `sender_id`
   落到 `users/<sender_id>/` 的，所以 `sender_id` 必须等于会话 id，否则抽取
   写进去、检索永远查不到（实测过：换成别的 sender_id，search 一律 0 条）。
6. **regenerate 不推**。同一句话重新生成一遍，推进去就是两条一样的记忆。

## 6. 怎么验它真在工作

```powershell
# 1) 服务活着，且能力矩阵里 vector/hybrid 是关的（只配了 llm 的正常状态）
Invoke-RestMethod http://127.0.0.1:8000/health

# 2) 手动塞一轮，看它收不收（不花模型）
$ts = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
$body = @{
  session_id = 'smoke-1'; app_id = 'zhuo'; project_id = 'zhuo'; defer_extraction = $true
  messages = @(
    @{ sender_id='smoke-1'; role='user'; timestamp=$ts; content='她叫苏菲，在钟表店学徒。' },
    @{ sender_id='card-1';  role='assistant'; timestamp=$ts; content='记住了。' }
  )
} | ConvertTo-Json -Depth 6
Invoke-RestMethod -Method Post -Uri http://127.0.0.1:8000/api/v2/memory/add -ContentType 'application/json' -Body $body

# 3) 抽一次，等 40 秒让索引合并，再检索（立刻搜是空的，见第 5 节第 4 条）
Invoke-RestMethod -Method Post -Uri http://127.0.0.1:8000/api/v2/memory/flush -ContentType 'application/json' -Body '{"session_id":"smoke-1","app_id":"zhuo","project_id":"zhuo"}'
Invoke-RestMethod -Method Post -Uri http://127.0.0.1:8000/api/v2/memory/search -ContentType 'application/json' -Body '{"user_id":"smoke-1","app_id":"zhuo","project_id":"zhuo","query":"苏菲是谁","method":"keyword","top_k":3}'
```

## 7. 验到什么程度

| 项 | 状态 | 证据 |
| --- | --- | --- |
| 开关关着时行为不变 | **已验** | `cargo test --workspace` 377 条全绿；`assembly_replay` 的 30 条正例/10 条反例逐字未变 |
| 请求体契约（add / search 字段名） | **已验** | 单测逐字断言 + 真实服务冒烟：`/add` 回 `{"status":"accumulated","message_count":2}`，`/search` 回 200 且带 `unprocessed_messages` |
| 客户端 → HTTP → 解析整条路 | **已验** | 单测用 axum 假服务跑真实 HTTP；另有 `#[ignore]` 冒烟在本机服务上实测 21ms 返回 |
| 服务没开机时不拖累聊天 | **已验** | `recall_block_swallows_connection_errors` |
| **抽取（flush）真的抽出记忆** | **已验**（2026-12-16） | 本机 Magnitude 端点（`10100`）+ `DeepSeek-V4-Pro-Qwen3.5-4B-UNCENSORED-heretic`：8 轮对话 `flush` 8.4 秒回 `{"status":"extracted"}`，落盘 `users/<会话>/episodes/episode-2026-12-15.md`（1 条 episode）、`.atomic_facts/` 11 条事实、`user.md` 4 条显式档案；主题与摘要都在「落地钟停三点十七分 / 师父去世一年零三天 / 七岁被弃 / 怕打雷」上，无杜撰 |
| 抽取后能被 酌 自己的代码捞回来 | **已验**（2026-12-16） | `ZHUO_EVEROS_URL=http://127.0.0.1:8000 cargo test -p zhuo-server -- --ignored everos_live --nocapture` → `live 检索 33ms -> Some("【久远旧事】...")`，1.2 秒预算内 |
| 模型选型 | **已验** | 同一段对话三档对比：`9B RP Q3_K_M` 装不进 6G 卡（Magnitude 报需要 6.5GB，可用 5.5GB）；`Qwen3.8-4B-Distill` 把 8 轮切成 2 条 episode，且把「钟停在 3:17」误说成「师父的离世时间」；`DeepSeek-V4-Pro-4B-UNCENSORED-heretic` 1 条 episode、事实与档案全对，`add` 2 秒 / `flush` 8.4 秒。**结论：用后者** |

## 8. 代码在哪

| 位置 | 干什么 |
| --- | --- |
| `crates/zhuo-server/src/services/everos.rs` | 全部接入逻辑：开关、检索、渲染、写入、等安静后 flush + 单测 |
| `crates/zhuo-server/src/routes/chat.rs` | 装配之前问它一次（只在会带背景块的那一轮） |
| `crates/zhuo-server/src/services/context/assembly.rs` | `merge_context` 多接一段【久远旧事】，跟背景块同一节奏 |
| `crates/zhuo-server/src/services/context/generate.rs` | 落库成功后把这轮塞进缓冲（regenerate 不推） |
| `crates/zhuo-server/src/services/context/persist.rs` | 后台搬运末尾 flush；即使没配提取模型也照跑 |

## 9. 不接它的代码，也抄了它三个设计点（2026-12-29）

上面第 1–8 节是「把 EverOS 当旁挂服务接进来」。除此之外，EverOS 作为同路线的高星开源项目，
有三个设计点值得直接融进 酌 自己的 Rust 架构——**不依赖 EverOS 服务在不在跑**：

1. **沉淀「叙事规则与文风偏好」（已落地，`ZHUO_STYLE`，默认关）**
   EverOS 不只记事实，还会从历史里提炼可复用的偏好写成 SKILL.md。酌 的做法：整理时让模型
   多吐一个 `style` 数组，把玩家反复纠正的写作要求（「别用翻译腔」「多写环境氛围」「少替主角
   做决定」）提炼成 ≤20 字的偏好陈述，去重、拦掉身体过程词与 prompt 回声后，只增不删追加进
   书库 `设定/偏好.md`（`vault::append_preferences`）。D5 偏好块每轮读它注进提示词，于是这些
   要求被持续记住，且随时能在 Obsidian 里改一行就开关。载体见《架构方案.md》§3.4 增1。

2. **渐进式披露省 token（已落地，`ZHUO_DISCLOSURE`，默认关）**
   EverOS 召回时很克制，先给目录/摘要索引，需要细节再按需读段落。酌 的做法：实体档案按命中
   分强弱——问句直接点名的（score≥6）照旧给 ≤8 行全文，只是擦边命中的（score<6）只给一句话
   定位 + 标题标「略」，弱命中不展开话中，块尾附「追问这个名字可展开详情」。模型下一轮真问到
   这个名字时命中变强、自然展开全文。既保住前缀缓存命中，又撑得起超长篇 RP。载体见 §3.4 增2。

3. **双向目录互通（零代码，纯文件层面）**
   因为大家都是纯 Markdown + Obsidian 友好，**不需要写一行 API 对接代码**。本机若同时用着
   EverOS 和 酌，只需在 Obsidian 里把两者指向同一个 Vault 下的不同子目录，或用双链互相引用，
   两套系统就在文件系统层面天然共享知识，各自管好自己的索引。酌 的书库目录（A2：角色/地点/
   道具/事件/设定/摘要）本来就能被 Obsidian 直接打开，EverOS 的落地物
   （`~/.everos/<app>/<project>/users/<id>/…`）也是 Markdown，互引即可。

前两点是默认关的新开关，关着时提示词、解析、注入与基线逐字节不变；第三点连开关都不需要。
