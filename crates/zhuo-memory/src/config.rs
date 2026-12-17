//! 记忆系统常量：数据库路径、建表 SQL、迁移语句、停用词表。

/// 旧版单库文件名（迁移源，可用 ZHUO_DB 覆盖）
pub const DEFAULT_DB: &str = "zhuo.db";

/// 数据根目录：全局数据 + 每会话独立库（可用 ZHUO_DATA_DIR 覆盖）
pub const DEFAULT_DATA_DIR: &str = "data";

/// 全局库文件名（settings / chats 索引 / 长期记忆 / 世界书 / 角色状态）
pub const GLOBAL_DB: &str = "zhuo-global.db";

/// 每个会话目录下的库文件名
pub const CHAT_DB: &str = "chat.db";

/// 建表 SQL：Message、Memory、Lore、角色状态和会话表及其 FTS5 虚拟表。
pub const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS messages (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    card_name  TEXT    NOT NULL,
    role       TEXT    NOT NULL CHECK (role IN ('user','assistant','system')),
    content    TEXT    NOT NULL,
    processed  INTEGER NOT NULL DEFAULT 0,
    created_at TEXT    NOT NULL DEFAULT (datetime('now','localtime'))
);
CREATE INDEX IF NOT EXISTS idx_messages_card ON messages(card_name, id);

CREATE TABLE IF NOT EXISTS memories (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    card_name    TEXT    NOT NULL,
    summary      TEXT    NOT NULL,
    keywords     TEXT    NOT NULL DEFAULT '',
    source_round INTEGER NOT NULL DEFAULT 0,
    source_message_id INTEGER,
    source_chat_id TEXT NOT NULL DEFAULT '',
    -- 一条记忆只放一条事实（kind='fact'）或一条批次提要（kind='summary'）。
    -- 旧版一行装整张卡片（多行事实 + 提要），命中就把整批塞进提示词。
    kind         TEXT    NOT NULL DEFAULT 'summary',
    -- 0 = 模型没抄到原文证据（原文里带〔待确认〕），只留在笔记里，不进提示词
    confirmed    INTEGER NOT NULL DEFAULT 1,
    -- 归一化后的事实正文，用于同批次 / 重放去重
    fact_key     TEXT    NOT NULL DEFAULT '',
    -- OKM 新鲜度三态：timeless 永恒 / dated 带时间戳 / pointer 指向真相源。
    -- 会变的事实（位置、状态、持有物）不写时间戳就是「一写就过期的裸断言」。
    freshness    TEXT    NOT NULL DEFAULT 'timeless',
    -- dated 事实的「截至何时」（2026-12-09 / 第12轮）
    valid_from   TEXT    NOT NULL DEFAULT '',
    -- pointer 事实指向的真相源（正文片段、世界书条目）
    pointer      TEXT    NOT NULL DEFAULT '',
    -- 同槽位唯一：主语+谓语相同的会变事实，旧的那条被新的顶掉。
    -- 永恒事实留空，不参与顶替（两道菜可以同时成立）。
    fact_slot    TEXT    NOT NULL DEFAULT '',
    -- stable 生效 / superseded 被更新的事实顶掉（保留可追溯，不删）
    status       TEXT    NOT NULL DEFAULT 'stable',
    -- 顶掉本行的那条记忆 id
    superseded_by INTEGER,
    -- 抽取时模型引用的原文一句（q 字段），空 = 当时没引证
    evidence     TEXT    NOT NULL DEFAULT '',
    -- 引证在书里的位置（卷1#12：第 1 卷、第 12 条消息），空 = 没定位到
    evidence_ref TEXT    NOT NULL DEFAULT '',
    created_at   TEXT    NOT NULL DEFAULT (datetime('now','localtime'))
);
CREATE INDEX IF NOT EXISTS idx_memories_card ON memories(card_name, id);

CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
    mem_id    UNINDEXED,
    card_name UNINDEXED,
    body,
    tokenize = 'unicode61'
);

CREATE TABLE IF NOT EXISTS lore_entries (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    card_name  TEXT    NOT NULL,
    source_key TEXT    NOT NULL,
    title      TEXT    NOT NULL,
    triggers   TEXT    NOT NULL DEFAULT '',
    secondary_triggers TEXT    NOT NULL DEFAULT '',
    content    TEXT    NOT NULL,
    constant   INTEGER NOT NULL DEFAULT 0,
    enabled    INTEGER NOT NULL DEFAULT 1,
    selective  INTEGER NOT NULL DEFAULT 0,
    case_sensitive INTEGER NOT NULL DEFAULT 0,
    match_whole_words INTEGER NOT NULL DEFAULT 1,
    order_val  INTEGER NOT NULL DEFAULT 0,
    scan_depth INTEGER,
    UNIQUE(card_name, source_key)
);
CREATE INDEX IF NOT EXISTS idx_lore_entries_card ON lore_entries(card_name);

CREATE VIRTUAL TABLE IF NOT EXISTS lore_entries_fts USING fts5(
    lore_id   UNINDEXED,
    card_name UNINDEXED,
    body,
    tokenize = 'unicode61'
);

CREATE TABLE IF NOT EXISTS character_state (
    card_name  TEXT PRIMARY KEY,
    state_json TEXT NOT NULL DEFAULT '{}',
    updated_at TEXT NOT NULL DEFAULT (datetime('now','localtime'))
);

CREATE TABLE IF NOT EXISTS chats (
    id          TEXT PRIMARY KEY,
    card_name   TEXT NOT NULL,
    title       TEXT    NOT NULL,
    created_at  TEXT    NOT NULL DEFAULT (datetime('now','localtime')),
    updated_at  TEXT    NOT NULL DEFAULT (datetime('now','localtime'))
);
CREATE INDEX IF NOT EXISTS idx_chats_card ON chats(card_name, updated_at DESC);

CREATE TABLE IF NOT EXISTS app_settings (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    updated_at TEXT NOT NULL DEFAULT (datetime('now','localtime'))
);

-- 正文分块索引：Markdown 正文（type: chat）切块后进这张表。
-- 设定与实体笔记不进这里：设定已经在 lore_entries 表里，实体事实已经是长期
-- 记忆，再索引一遍就是同一个东西算两次分（RRF 会把这个偏差当成相关性）。
CREATE TABLE IF NOT EXISTS vault_chunks (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    card_name  TEXT    NOT NULL,
    book       TEXT    NOT NULL DEFAULT '',
    path       TEXT    NOT NULL DEFAULT '',
    heading    TEXT    NOT NULL DEFAULT '',
    chunk_key  TEXT    NOT NULL DEFAULT '',
    content    TEXT    NOT NULL,
    updated_at TEXT    NOT NULL DEFAULT (datetime('now','localtime'))
);
CREATE INDEX IF NOT EXISTS idx_vault_chunks_card ON vault_chunks(card_name, book);

CREATE VIRTUAL TABLE IF NOT EXISTS vault_chunks_fts USING fts5(
    chunk_id   UNINDEXED,
    card_name  UNINDEXED,
    body,
    tokenize = 'unicode61'
);

-- 记忆提取任务队列：持久化后台提取作业，避免重启丢失。
-- status: pending/running/completed/failed
-- priority: 数字越大越优先（手动触发=10，自动触发=1）
CREATE TABLE IF NOT EXISTS extraction_jobs (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    card_name       TEXT    NOT NULL,
    chat_id         TEXT    NOT NULL,
    force           INTEGER NOT NULL DEFAULT 0,
    status          TEXT    NOT NULL DEFAULT 'pending' CHECK (status IN ('pending','running','completed','failed')),
    priority        INTEGER NOT NULL DEFAULT 1,
    error_message   TEXT    NOT NULL DEFAULT '',
    created_at      TEXT    NOT NULL DEFAULT (datetime('now','localtime')),
    started_at      TEXT,
    completed_at    TEXT
);
CREATE INDEX IF NOT EXISTS idx_extraction_jobs_status ON extraction_jobs(status, priority DESC, created_at);
CREATE INDEX IF NOT EXISTS idx_extraction_jobs_card_chat ON extraction_jobs(card_name, chat_id, status);

-- 注入台账（B2）：每轮喂给模型的每个条目一行。只记「喂了什么、多少字」，
-- 不改提示词本身。只写日志，按会话保留最近 200 轮。
CREATE TABLE IF NOT EXISTS injection_log (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    chat_id    TEXT    NOT NULL,
    round      INTEGER NOT NULL,
    channel    TEXT    NOT NULL,
    hit_key    TEXT    NOT NULL DEFAULT '',
    title      TEXT    NOT NULL DEFAULT '',
    chars      INTEGER NOT NULL DEFAULT 0,
    created_at TEXT    NOT NULL DEFAULT (datetime('now','localtime'))
);
CREATE INDEX IF NOT EXISTS idx_injection_log_chat_round ON injection_log(chat_id, round);

-- 线索索引（B3）：悬而未决的承诺 / 疑问 / 目标。真相在 `事件/线索.md`，
-- 表只是可随时重建的目录（`vault rebuild` 从 Markdown 全量重灌）。
CREATE TABLE IF NOT EXISTS threads (
    key         TEXT NOT NULL,
    kind        TEXT NOT NULL,
    subject     TEXT NOT NULL,
    relation    TEXT NOT NULL DEFAULT '',
    object      TEXT NOT NULL,
    status      TEXT NOT NULL DEFAULT 'open',
    open_round  INTEGER NOT NULL DEFAULT 0,
    close_round INTEGER NOT NULL DEFAULT 0,
    book        TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (book, key)
);
CREATE INDEX IF NOT EXISTS idx_threads_book_status ON threads(book, status, open_round);

-- 关系账本索引（B4）：一对人的情感状态词。真相在 `事件/关系.md`，表可随时重建。
CREATE TABLE IF NOT EXISTS relation_state (
    pair_key         TEXT NOT NULL,
    book             TEXT NOT NULL DEFAULT '',
    descriptors_json TEXT NOT NULL DEFAULT '[]',
    updated_at       TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (book, pair_key)
);
"#;

/// 单会话库 schema：一条剧情一个文件，删除/损坏互不影响。
/// 只放原始对话与衍生记忆，不重复存全局数据。
pub const CHAT_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS messages (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    card_name  TEXT    NOT NULL,
    role       TEXT    NOT NULL CHECK (role IN ('user','assistant','system')),
    content    TEXT    NOT NULL,
    processed  INTEGER NOT NULL DEFAULT 0,
    chat_id    TEXT    NOT NULL DEFAULT '',
    source_fact_id INTEGER,
    is_deleted INTEGER NOT NULL DEFAULT 0,
    created_at TEXT    NOT NULL DEFAULT (datetime('now','localtime'))
);
CREATE INDEX IF NOT EXISTS idx_chat_messages_id ON messages(id);
CREATE INDEX IF NOT EXISTS idx_chat_messages_processed ON messages(processed, id);

CREATE TABLE IF NOT EXISTS chat_meta (
    id                   INTEGER PRIMARY KEY CHECK (id = 1),
    chat_id              TEXT NOT NULL,
    character_id         TEXT NOT NULL,
    chat_title           TEXT NOT NULL,
    scene                TEXT NOT NULL DEFAULT '',
    relationship         TEXT NOT NULL DEFAULT '',
    summary              TEXT NOT NULL DEFAULT '',
    preset_prompt_override TEXT,
    gen_params_override  TEXT,
    created_at           TEXT NOT NULL DEFAULT (datetime('now','localtime')),
    updated_at           TEXT NOT NULL DEFAULT (datetime('now','localtime'))
);

CREATE TABLE IF NOT EXISTS extracted_facts (
    fact_id           INTEGER PRIMARY KEY AUTOINCREMENT,
    source_message_id INTEGER,
    category          TEXT NOT NULL,
    content           TEXT NOT NULL,
    status            TEXT NOT NULL DEFAULT 'candidate'
                      CHECK (status IN ('candidate','accepted','ignored')),
    created_at        TEXT NOT NULL DEFAULT (datetime('now','localtime'))
);
CREATE INDEX IF NOT EXISTS idx_facts_status ON extracted_facts(status, fact_id);

CREATE TABLE IF NOT EXISTS memory_summaries (
    summary_id  INTEGER PRIMARY KEY AUTOINCREMENT,
    range_start INTEGER NOT NULL DEFAULT 0,
    range_end   INTEGER NOT NULL DEFAULT 0,
    content     TEXT    NOT NULL,
    replaced_by INTEGER,
    created_at  TEXT NOT NULL DEFAULT (datetime('now','localtime'))
);
"#;

/// 旧库迁移：给已存在的 messages 表补 processed 列（幂等）。
pub const MIGRATIONS: &[&str] = &[
    "ALTER TABLE messages ADD COLUMN processed INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE messages ADD COLUMN chat_id TEXT NOT NULL DEFAULT ''",
    "ALTER TABLE memories ADD COLUMN source_message_id INTEGER",
    "ALTER TABLE lore_entries ADD COLUMN enabled INTEGER NOT NULL DEFAULT 1",
    "ALTER TABLE lore_entries ADD COLUMN selective INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE lore_entries ADD COLUMN case_sensitive INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE lore_entries ADD COLUMN match_whole_words INTEGER NOT NULL DEFAULT 1",
    "ALTER TABLE lore_entries ADD COLUMN order_val INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE lore_entries ADD COLUMN scan_depth INTEGER",
    "ALTER TABLE lore_entries ADD COLUMN secondary_triggers TEXT NOT NULL DEFAULT ''",
    "ALTER TABLE memories ADD COLUMN source_chat_id TEXT NOT NULL DEFAULT ''",
    "ALTER TABLE memories ADD COLUMN kind TEXT NOT NULL DEFAULT 'summary'",
    "ALTER TABLE memories ADD COLUMN confirmed INTEGER NOT NULL DEFAULT 1",
    "ALTER TABLE memories ADD COLUMN fact_key TEXT NOT NULL DEFAULT ''",
    "ALTER TABLE memories ADD COLUMN freshness TEXT NOT NULL DEFAULT 'timeless'",
    "ALTER TABLE memories ADD COLUMN valid_from TEXT NOT NULL DEFAULT ''",
    "ALTER TABLE memories ADD COLUMN pointer TEXT NOT NULL DEFAULT ''",
    "ALTER TABLE memories ADD COLUMN fact_slot TEXT NOT NULL DEFAULT ''",
    "ALTER TABLE memories ADD COLUMN status TEXT NOT NULL DEFAULT 'stable'",
    "ALTER TABLE memories ADD COLUMN superseded_by INTEGER",
    "ALTER TABLE memories ADD COLUMN evidence TEXT NOT NULL DEFAULT ''",
    "ALTER TABLE memories ADD COLUMN evidence_ref TEXT NOT NULL DEFAULT ''",
];

pub const INDEX_MIGRATIONS: &str = r#"
CREATE INDEX IF NOT EXISTS idx_messages_chat_id ON messages(chat_id, id);
CREATE INDEX IF NOT EXISTS idx_messages_unprocessed ON messages(card_name, processed, id);
DROP INDEX IF EXISTS idx_memories_card_source_message;
-- 旧唯一键是 (card, chat, message)：一条记忆装整批，靠它防重放。
-- 改成逐条事实后这个键会把同批第 2 条起全部吞掉（ON CONFLICT DO NOTHING），必须换掉。
DROP INDEX IF EXISTS idx_memories_card_chat_source;
CREATE UNIQUE INDEX IF NOT EXISTS idx_memories_card_chat_source_fact
    ON memories(card_name, source_chat_id, source_message_id, fact_key)
    WHERE source_message_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_memories_confirmed ON memories(card_name, confirmed, id);
-- 槽位覆盖：新状态进来时按 (卡, 槽位, stable) 找旧的那条顶掉，必须走索引
CREATE INDEX IF NOT EXISTS idx_memories_slot ON memories(card_name, fact_slot, status);
"#;

/// 中文/无意义虚词停用表：分词后过滤，避免 FTS5 查询被噪音 token 稀释。
pub const STOPWORDS: &[&str] = &[
    "的",
    "了",
    "吗",
    "呢",
    "吧",
    "啊",
    "呀",
    "哦",
    "嗯",
    "是",
    "在",
    "和",
    "与",
    "就",
    "都",
    "也",
    "很",
    "要",
    "有",
    "不",
    "这",
    "那",
    "我",
    "你",
    "他",
    "她",
    "它",
    "什么",
    "怎么",
    "怎么样",
    "如何",
    "请问",
    "一下",
    "些",
    "个",
];
