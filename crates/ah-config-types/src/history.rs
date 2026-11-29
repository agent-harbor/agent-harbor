// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[history]` configuration section: how the encrypted chat and session
//! history keeps its master key (`specs/Encrypted-Chat-History-Database.md`
//! § "Key storage").
//!
//! ```toml
//! [history]
//! key-storage = "file"   # "os-store" (default) or "file"
//! index-features = ["words", "identifier-parts", "full-trigrams"]
//! ```
//!
//! - `"os-store"`: the key lives only in the OS credential store (macOS login
//!   Keychain, Windows Credential Manager, Secret Service on Linux). A Linux
//!   host with no Secret Service falls back to a `0600` key file and warns.
//! - `"file"`: Linux keeps the key in a `0600` key file (still consulting the
//!   OS store first). macOS and Windows ignore it with a warning: any process
//!   running as the user can read such a file.
//!
//! The loader that enforces this is `ah_local_db::ChatHistoryMasterKeyLoader`;
//! this crate only carries the value so the schema can validate it.
//!
//! `index-features` lists the indexing and search features the history
//! store builds (`words`, always on; `identifier-parts`,
//! `vocabulary-trigrams`, `full-trigrams`; `specs/Encrypted-Chat-History-Database.md`,
//! "Index features are configurable"). Absent, the store keeps what it has
//! (a new store builds words and full trigrams). Changing it rebuilds the
//! affected index tables the next time a server opens the store.

use serde::{Deserialize, Serialize};

/// `[history] index-features`; shared with the stores that build them.
pub use ah_domain_types::history_index_features::{HistoryIndexFeature, HistoryIndexFeatures};
/// `[history] key-storage`; shared with the key loader that enforces it.
pub use ah_domain_types::history_key_storage::HistoryKeyStorage;

/// The `[history]` configuration section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct HistoryConfig {
    /// Where the history master key may be kept; default `"os-store"`.
    pub key_storage: Option<HistoryKeyStorage>,
    /// The index features the history store builds; absent, the store keeps
    /// the features it was built with.
    pub index_features: Option<Vec<HistoryIndexFeature>>,
}

impl HistoryConfig {
    /// Read `[history]` from a resolved configuration document.
    ///
    /// # Errors
    ///
    /// When the section is present but malformed (for example an unknown
    /// `key-storage` value). A missing section is the default.
    pub fn from_resolved(resolved: &serde_json::Value) -> Result<Self, String> {
        match resolved.get("history") {
            None | Some(serde_json::Value::Null) => Ok(Self::default()),
            Some(section) => serde_json::from_value(section.clone())
                .map_err(|e| format!("invalid [history] section: {e}")),
        }
    }

    /// The effective key storage.
    pub fn key_storage(&self) -> HistoryKeyStorage {
        self.key_storage.unwrap_or_default()
    }

    /// The configured index features, or `None` when the section names
    /// none (the store then keeps its own).
    pub fn index_features(&self) -> Option<HistoryIndexFeatures> {
        self.index_features.as_deref().map(HistoryIndexFeatures::from_features)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_both_spellings_and_defaults_to_the_os_store() {
        assert_eq!(
            HistoryConfig::from_resolved(&json!({})).unwrap().key_storage(),
            HistoryKeyStorage::OsStore
        );
        let file =
            HistoryConfig::from_resolved(&json!({"history": {"key-storage": "file"}})).unwrap();
        assert_eq!(file.key_storage(), HistoryKeyStorage::File);
        let os =
            HistoryConfig::from_resolved(&json!({"history": {"key-storage": "os-store"}})).unwrap();
        assert_eq!(os.key_storage(), HistoryKeyStorage::OsStore);
    }

    #[test]
    fn index_features_parse_and_imply_words() {
        assert_eq!(
            HistoryConfig::from_resolved(&json!({})).unwrap().index_features(),
            None
        );
        let section = HistoryConfig::from_resolved(
            &json!({"history": {"index-features": ["identifier-parts", "vocabulary-trigrams"]}}),
        )
        .unwrap();
        let features = section.index_features().expect("configured");
        assert!(features.identifier_parts && features.vocabulary_trigrams);
        assert!(!features.full_trigrams);
        let words =
            HistoryConfig::from_resolved(&json!({"history": {"index-features": ["words"]}}))
                .unwrap();
        assert_eq!(
            words.index_features(),
            Some(HistoryIndexFeatures::WORDS_ONLY)
        );
        assert!(
            HistoryConfig::from_resolved(&json!({"history": {"index-features": ["typos"]}}))
                .is_err()
        );
    }

    #[test]
    fn rejects_unknown_values_and_keys() {
        assert!(
            HistoryConfig::from_resolved(&json!({"history": {"key-storage": "keychain"}})).is_err()
        );
        assert!(HistoryConfig::from_resolved(&json!({"history": {"key-file": "/k"}})).is_err());
    }
}
