# 用 Dataview 查 Markdown 库

zhuo 写进 `vault/` 的每个正文文件都带固定 frontmatter：

```yaml
---
type: chat
book: "苏菲18"        # 哪本书（= 哪条对话）
chat: "chat-1794867732162-1"
title: "苏菲18"
card: "苏菲"
volume: 1
start: "2026-11-17T06:22:12"
end: "2026-12-03T07:59:42"
messages: 167
characters: ["苏菲"]
---
```

`type: lore` 的设定文件带 `book` / `category` / `keys` / `constant` / `order` 等字段。

在 Obsidian 里装社区插件 **Dataview**，打开「Enable JavaScript Queries」不需要，下面都是普通 DQL，粘进任意笔记的 ` ```dataview ` 代码块即可。

## 1. 书架：所有书和它们的篇幅

````
```dataview
TABLE WITHOUT ID book AS "书", sum(rows.messages) AS "总条数", min(rows.start) AS "开始", max(rows.end) AS "最近"
FROM "."
WHERE type = "chat"
GROUP BY book
SORT max(rows.end) DESC
```
````

## 2. 最近在写的三本

````
```dataview
TABLE WITHOUT ID book AS "书", length(rows) AS "卷数", sum(rows.messages) AS "条数", max(rows.end) AS "最后一句"
FROM "."
WHERE type = "chat"
GROUP BY book
SORT max(rows.end) DESC
LIMIT 3
```
````

## 3. 某本书的目录

````
```dataview
TABLE WITHOUT ID volume AS "卷", messages AS "条数", start AS "起", end AS "止", file.link AS "打开"
FROM "苏菲18"
WHERE type = "chat"
SORT volume ASC
```
````

## 4. 角色出场：谁在哪本书里出现

````
```dataview
TABLE WITHOUT ID book AS "书", length(rows) AS "出场卷数"
FROM "."
WHERE type = "chat"
FLATTEN characters AS 角色
GROUP BY book
SORT length(rows) DESC
```
````

## 5. 设定条目清单（按分类）

````
```dataview
TABLE WITHOUT ID book AS "书", category AS "分类", keys AS "关键词", order AS "注入顺序"
FROM "."
WHERE type = "lore"
SORT book ASC, order ASC
```
````

## 6. 很久没碰的书

````
```dataview
TABLE WITHOUT ID book AS "书", max(rows.end) AS "最后一条"
FROM "."
WHERE type = "chat"
GROUP BY book
WHERE date(today) - date(max(rows.end)) > dur(30 days)
```
````

注意：`messages` 和 `end` 是每轮对话结束后由 zhuo 刷新的；如果你手动在 Obsidian 里改了正文，这两个数字不会跟着变，回设置面板点一次「导出全部对话」即可校正。

反方向同理：在 Obsidian 里改写台词、手写补一段，点「从 Markdown 补回」，zhuo 会把改动并进聊天记录（只增不删，认不出归属的书会跳过）。
