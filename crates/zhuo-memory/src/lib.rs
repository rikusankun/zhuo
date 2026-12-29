//! 低配轨记忆系统：SQLite + FTS5 + jieba-rs，零显存占用。

pub mod chat_store;
pub mod config;
pub mod freshness;
pub mod graph;
pub mod hub;
pub mod jieba;
pub mod layout;
pub mod lore_engine;
pub mod migrate;
pub mod repositories;
pub mod retrieval;
pub mod store;
pub mod tokens;
pub mod types;
pub mod vault;

pub use chat_store::{ChatMeta, ChatStore, ExtractedFact};
pub use config::{
    CHAT_DB, CHAT_SCHEMA_SQL, DEFAULT_DATA_DIR, DEFAULT_DB, GLOBAL_DB, INDEX_MIGRATIONS,
    MIGRATIONS, SCHEMA_SQL, STOPWORDS,
};
pub use freshness::{decorate, is_violation, parse as parse_fact, Freshness, ParsedFact};
pub use hub::{
    ImportReport, IndexRebuildReport, MemoryRebuildReport, OkmLintReport, PruneReport,
    RebuildReport, StoreHub, VaultIndexReport,
};
pub use jieba::{fts5_query, seg};
pub use layout::{chat_dir_name, Layout};
pub use lore_engine::activated_entries_internal;
pub use repositories::{
    chat_repo::ChatRepo,
    extraction_job_repo::{ExtractionJob, ExtractionJobRepo, JobStatus},
    injection_repo::InjectionRepo,
    lore_repo::LoreRepo,
    memory_repo::MemoryRepo,
    message_repo::MessageRepo,
    settings_repo::SettingsRepo,
    state_repo::StateRepo,
    vault_repo::VaultRepo,
};
pub use retrieval::{fuse_lanes, search_prompt_context, LANE_TOP_K, MAX_HITS, RRF_K};
pub use store::MemoryStore;
pub use types::{
    normalized_key, relation_level, relation_pair_key, relation_word, sanitize_relation_words,
    thread_key, ChatRecord,
    InjectionEntry, InjectionLogRow, LoreEntry, MemoryHit, MemoryRow, PromptHit, RelationRow,
    RelationWord, RelationWrite, ThreadRow, ThreadWrite, UNCERTAIN_TAG,
};
pub use vault::{strip_wikilinks, Vault, VaultChunk};
