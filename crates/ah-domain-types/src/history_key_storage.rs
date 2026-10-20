// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `[history] key-storage`: where the encrypted chat and session history may
//! keep its master key (`specs/Encrypted-Chat-History-Database.md`
//! § "Key storage").
//!
//! One type serves the configuration (`ah_config_types::history`, which
//! validates the value) and the key loader (`ah_local_db::chat_history_keys`,
//! which enforces it), so the two cannot drift apart.

use serde::{Deserialize, Serialize};

/// `[history] key-storage`.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum HistoryKeyStorage {
    /// The OS credential store only (a key file only on Linux without a Secret
    /// Service).
    #[default]
    OsStore,
    /// A `0600` key file (Linux only).
    File,
}

impl HistoryKeyStorage {
    /// The configuration spelling (`"os-store"`, `"file"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OsStore => "os-store",
            Self::File => "file",
        }
    }
}

impl std::str::FromStr for HistoryKeyStorage {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "os-store" => Ok(Self::OsStore),
            "file" => Ok(Self::File),
            other => Err(format!(
                "[history] key-storage must be \"os-store\" or \"file\", not {other:?}"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spelling_round_trips_through_from_str_and_serde() {
        for storage in [HistoryKeyStorage::OsStore, HistoryKeyStorage::File] {
            assert_eq!(storage.as_str().parse::<HistoryKeyStorage>(), Ok(storage));
            let json = serde_json::to_value(storage).expect("serialize");
            assert_eq!(
                json,
                serde_json::Value::String(storage.as_str().to_string())
            );
        }
        assert!("keychain".parse::<HistoryKeyStorage>().is_err());
        assert_eq!(HistoryKeyStorage::default(), HistoryKeyStorage::OsStore);
    }
}
