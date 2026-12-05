//! Durable per-profile composer drafts.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::ErrorKind,
    path::{Path, PathBuf},
};
use vibeface_bridge::platform::privatefs;

const FILE_NAME: &str = "drafts.json";
const MAX_DRAFTS: usize = 200;
const MAX_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct DraftEntry {
    pub text: String,
    pub updated_ms: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct DraftStore {
    pub version: u8,
    pub drafts: BTreeMap<String, DraftEntry>,
    #[serde(default)]
    pub first_cooperation: BTreeMap<String, bool>,
}

impl Default for DraftStore {
    fn default() -> Self {
        Self {
            version: 1,
            drafts: BTreeMap::new(),
            first_cooperation: BTreeMap::new(),
        }
    }
}

impl DraftStore {
    pub(crate) fn load(directory: &Path) -> Result<Self> {
        let path = Self::path(directory);
        match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
        let store: Self = serde_json::from_slice(&privatefs::read_private_bounded(
            &path,
            MAX_BYTES,
            "桌面草稿",
        )?)
        .context("桌稿文件已损坏。")?;
        ensure!(store.version == 1, "桌面草稿版本不受支持。");
        ensure!(store.drafts.len() <= MAX_DRAFTS, "桌面草稿过多。");
        Ok(store)
    }

    pub(crate) fn path(directory: &Path) -> PathBuf {
        directory.join(FILE_NAME)
    }

    pub(crate) fn get(&self, key: &str) -> Option<&DraftEntry> {
        self.drafts.get(key)
    }

    pub(crate) fn first_cooperation_seen(&self, key: &str) -> bool {
        self.first_cooperation.get(key).copied().unwrap_or(false)
    }

    pub(crate) fn mark_first_cooperation_seen(&mut self, key: impl Into<String>) -> bool {
        let key = key.into();
        if self.first_cooperation_seen(&key) {
            return false;
        }
        self.first_cooperation.insert(key, true);
        true
    }

    /// Set a draft, or remove it when the text is empty. Returns whether the
    /// in-memory store changed.
    pub(crate) fn set(&mut self, key: impl Into<String>, text: String, updated_ms: i64) -> bool {
        let key = key.into();
        if text.is_empty() {
            return self.drafts.remove(&key).is_some();
        }
        let next = DraftEntry { text, updated_ms };
        if self.drafts.get(&key) == Some(&next) {
            return false;
        }
        self.drafts.insert(key, next);
        self.evict_oldest();
        true
    }

    pub(crate) fn save(&self, directory: &Path) -> Result<()> {
        ensure!(self.version == 1, "桌面草稿版本不受支持。");
        ensure!(self.drafts.len() <= MAX_DRAFTS, "桌面草稿过多。");
        privatefs::create_dir(directory)?;
        let bytes = serde_json::to_vec(self)?;
        ensure!(bytes.len() <= MAX_BYTES as usize, "桌面草稿超出范围。");
        privatefs::write_atomic(&Self::path(directory), &bytes)
    }

    fn evict_oldest(&mut self) {
        while self.drafts.len() > MAX_DRAFTS {
            let Some(key) = self
                .drafts
                .iter()
                .min_by_key(|(key, value)| (value.updated_ms, key.as_str()))
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            self.drafts.remove(&key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DraftStore, MAX_DRAFTS};
    use std::{fs, path::PathBuf};

    fn temp_dir(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("vibeface-desktop-{name}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("temp directory");
        path
    }

    #[test]
    fn roundtrip_preserves_entries() {
        let path = temp_dir("draft-roundtrip");
        let mut store = DraftStore::default();
        assert!(store.set("conversation", "hello".into(), 42));
        store.save(&path).expect("save drafts");
        assert_eq!(DraftStore::load(&path).expect("load drafts"), store);
        fs::remove_dir_all(path).expect("remove temp directory");
    }

    #[test]
    fn empty_text_removes_entry() {
        let mut store = DraftStore::default();
        store.set("conversation", "hello".into(), 42);
        assert!(store.set("conversation", String::new(), 43));
        assert!(store.drafts.is_empty());
    }

    #[test]
    fn evicts_oldest_updated_entry() {
        let mut store = DraftStore::default();
        for index in 0..=MAX_DRAFTS {
            store.set(
                format!("conversation-{index}"),
                format!("{index}"),
                index as i64,
            );
        }
        assert_eq!(store.drafts.len(), MAX_DRAFTS);
        assert!(store.get("conversation-0").is_none());
        assert!(store.get("conversation-1").is_some());
    }

    #[test]
    fn first_cooperation_gate_persists_once_per_scope() {
        let mut store = DraftStore::default();
        assert!(!store.first_cooperation_seen("first-cooperation.device.bot.network"));
        assert!(store.mark_first_cooperation_seen("first-cooperation.device.bot.network"));
        assert!(store.first_cooperation_seen("first-cooperation.device.bot.network"));
        assert!(!store.mark_first_cooperation_seen("first-cooperation.device.bot.network"));
    }
}
