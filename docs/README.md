# 酌 · 文档地图

> 最后一次整理：2026-12-29。**设计方案稿只保留一份：`架构方案.md`。** 被取代的旧稿全部删除，git 历史就是归档。

## 先看哪份

- **设计方案，看这一份就够** → [`架构方案.md`](架构方案.md)：骨架 + 四十九处 + 落地账 + 下一步
- **要知道做到哪了、还有什么坑** → [`进度.md`](进度.md)：唯一维护的进度 / 待办 / 契约 / 变更日志
- **改检索或注入前** → [`检索契约.md`](检索契约.md)：R1–R13 可判定条款（R9 是空号）

## 常读（会更新）

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [`架构方案.md`](架构方案.md) | **唯一设计方案稿**。四个 crate、四段链路、数据三层；49 处 / 八层清单；四条冻结线；落地账 49 已 / 0 半 / 0 未（2026-12-29 全数落地） | 每改一处翻一格 |
| [`进度.md`](进度.md) | 现在能做什么、待办、已废弃、契约、文档地图、变更日志 | **唯一需要维护** |
| [`检索契约.md`](检索契约.md) | 检索层 R1–R13：召回、扩窗、份额、顺序、降级 | 稳定，改动要升版 |
| [`书童.md`](书童.md) | 开发工作流：四个名词、三个仪式、四条禁令、验收线 | 稳定，少改 |

## 专题（按需查）

| 文档 | 讲什么 |
|---|---|
| [`everos-接入.md`](everos-接入.md) | EverOS 旁挂记忆通道：接在哪、怎么开、本机 Magnitude 配置 |
| [`首字链.md`](首字链.md) | 首字 7.5 秒 → 1.5 秒的测量与结论；为什么 400ms 到不了 |
| [`发布.md`](发布.md) | 门禁清单、版本号规则、打 tag 流程、产物结构 |

## 已删除的旧稿（需要时从 git 取）

2026-12-29 按作者意愿删除，全部在 `2d8f1b1` 都还在，一个提交取完：

```bash
# 设计稿快照
git show 2d8f1b1:docs/design/arch.html                     > arch.html
git show 2d8f1b1:docs/design/架构图-动态版.html             > 架构图-动态版.html
git show 2d8f1b1:docs/design/zhuo-memory-architecture.html > zhuo-memory-architecture.html
git show 2d8f1b1:docs/design/zhuo-ui-concept.html          > zhuo-ui-concept.html
git show 2d8f1b1:docs/design/zhuo-experience-flow.html     > zhuo-experience-flow.html
git show 2d8f1b1:docs/design/README.md                     > design-README.md
# 旧方案与旧总览
git show 2d8f1b1:docs/架构总览.md                            > 架构总览-20261218.md
git show 2d8f1b1:docs/记忆架构V2.md                          > 记忆架构V2-B0B8已落地.md
git show 2d8f1b1:docs/架构四十九处.md                        > 架构四十九处.md
git show 2d8f1b1:docs/archive/酌-知识总览.md                 > 酌-知识总览.md
git show 2d8f1b1:docs/archive/质量阶段报告-20261207.md       > 质量阶段报告-20261207.md
```

不确定某个文件在哪个提交，用 `git log --diff-filter=D --name-only -- docs/` 能列出来。

## 维护规则

1. 行为变化、待办、契约版本只改 `进度.md`；架构变了改 `架构方案.md`，并把对应处的状态翻一格。
2. **方案文档只留一份。** 被取代的直接删，不设 archive/——git 历史就是归档。删除用 `git rm`，不要靠「文件从工作区消失」来删，否则删除会混进别的提交。
3. 改名或移动文档后，先用全仓搜索把引用一起改掉（`进度.md`、`tools/zhuo-status.ps1`、README、源码注释）。

## 2026-12-29 整理记录

- **设计方案稿收敛成一份**：`架构方案.md`（骨架 + 49 处 + 落地账 + 下一步）。旧的《架构总览》《记忆架构V2》（B0–B8 已全部落地）《架构四十九处》《酌-知识总览》与 `design/` 全部 html 快照（含 experience-flow）、体检报告全部删除。
- **状态账重算：27 已 / 5 半 / 17 未 → 30 已 / 5 半 / 14 未。** 槽位归一（代码里叫「新鲜度 `freshness.rs`」）、取代留痕（行尾 `@废:第N轮重写`）、分章提要（`memory_summaries` 表 + `runner.rs:318`）三处**早已实现**，早版按关键词搜索误判成未做。
- **结构修正**：`进度.md` 的「7 附：世界书清单」原本插在「6 变更日志」前面，已移到文末，章节序号归位 1→7；`检索契约.md` 补 `R9（空号，从未启用）` 说明。
- 复查：全目录内部链接 0 条失效。

## 2026-12-18 整理记录

- 新增 `架构总览.md`（现状）与本文档地图。
- `架构优化方案.md` 更名为 `记忆架构V2.md`（文件名与内容标题对齐）。
- `design/` 并入 `docs/design/`；根目录 `zhuo架构.html` 移入 `docs/design/架构图-动态版.html`；`docs/arch.html` 移入 `docs/design/arch.html`。
- `质量阶段报告-20261207.md`、`酌-知识总览.md` 移入 `docs/archive/`。
- 根目录运行日志 `p4.log` 删除；失效引用（README、代码注释中的已删文档）已改指当前文档。
