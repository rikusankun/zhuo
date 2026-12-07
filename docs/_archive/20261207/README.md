# 归档 · 2026-12-07

这里只读。内容没有删，只是从 `docs/` 里移出来了，避免和 `docs/进度.md` 说两套话。

| 文件 | 原用途 | 现在怎么看它 |
|---|---|---|
| `architecture-remediation.md` | P1–P5 五项整改的过程记录 | 当历史读。里面的测试数、行数已过时，别再引用 |
| `memory-sop.md` | 记忆搬运 SOP（v3），**仍在生效的契约** | 契约条款已摘进 `进度.md` 第 4 节；要改契约以这份原文为准 |
| `obsidian-dataview.md` | vault 的 Dataview 查询示例 | 仍然可用。要恢复成常用文档就移回 `docs/` |
| `状态.md` | 第一次写的状态页 | 已被 `进度.md` 取代 |

要真正删除：`Remove-Item docs\_archive -Recurse`。删之前想清楚，`memory-sop.md` 是唯一一份完整契约原文。
