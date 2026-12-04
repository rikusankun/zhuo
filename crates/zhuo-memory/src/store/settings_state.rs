//! settings 与 character_state 表读写：委派给对应仓储。

use anyhow::Result;
use serde_json::Value;

use super::MemoryStore;
use crate::repositories::{settings_repo::SettingsRepo, state_repo::StateRepo};

impl MemoryStore {
    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        SettingsRepo::get_setting(&self.conn, key)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        SettingsRepo::set_setting(&self.conn, key, value)
    }

    pub fn get_state(&self, card_key: &str) -> Result<Option<Value>> {
        StateRepo::get_state(&self.conn, card_key)
    }

    pub fn set_state(&self, card_key: &str, state: &Value) -> Result<()> {
        StateRepo::set_state(&self.conn, card_key, state)
    }
}
