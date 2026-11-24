// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The latest binding of each account, as the remote LLM proxy leaves it in its
//! store for `ah credentials status` (`MAS-AREQ7`,
//! `specs/Credentials-Management.md` § Expiry-weighted ordering, the
//! requirement's "Observation": whether the weekly reset ordering decided a
//! binding).
//!
//! It is a file of the proxy host's store, like the account health file
//! ([`crate::account_health`]). The remote proxy uploads each account's record
//! to the hub with its limit batches until the hub acknowledges it (milestone
//! EWS10, `llm_api_proxy::account_limits::IngestBufferSink::with_binding_store`).
//! Only the decision reason (a closed vocabulary), the flag and the time are
//! recorded, keyed by `<agent>:<name>`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub use ah_account_limits::LatestBinding;

/// The file's name in the credentials store.
pub const ACCOUNT_BINDINGS_FILE: &str = "account-bindings.json";

/// The file's `format`.
pub const ACCOUNT_BINDINGS_FORMAT: &str = "ah-account-bindings-v1";

/// [`ACCOUNT_BINDINGS_FILE`]'s content.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AccountBindingsFile {
    /// [`ACCOUNT_BINDINGS_FORMAT`].
    pub format: String,
    /// The latest binding per `<agent>:<name>`.
    pub accounts: BTreeMap<String, LatestBinding>,
}

impl Default for AccountBindingsFile {
    fn default() -> Self {
        Self {
            format: ACCOUNT_BINDINGS_FORMAT.to_string(),
            accounts: BTreeMap::new(),
        }
    }
}

/// The file's path in the store `credentials_dir`.
pub fn account_bindings_path(credentials_dir: &Path) -> PathBuf {
    credentials_dir.join(ACCOUNT_BINDINGS_FILE)
}

/// Read the file of `credentials_dir`; a missing, unparsable or foreign-format
/// file is `None`.
pub fn read_account_bindings(credentials_dir: &Path) -> Option<AccountBindingsFile> {
    std::fs::read(account_bindings_path(credentials_dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<AccountBindingsFile>(&bytes).ok())
        .filter(|file| file.format == ACCOUNT_BINDINGS_FORMAT)
}

/// Record `binding` as the latest of `account_id` in `credentials_dir` (mode
/// `0600`, replaced atomically), keeping the other accounts' records. A file
/// that cannot be read starts afresh.
pub async fn record_account_binding(
    credentials_dir: &Path,
    account_id: &str,
    binding: LatestBinding,
) -> crate::Result<()> {
    let mut file = read_account_bindings(credentials_dir).unwrap_or_default();
    file.accounts.insert(account_id.to_string(), binding);
    crate::storage::atomic_write_private_file(
        &account_bindings_path(credentials_dir),
        &serde_json::to_vec_pretty(&file)?,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record round-trips, keeps the other accounts, replaces the same
    /// account's and a foreign-format file reads as none.
    #[tokio::test]
    async fn t_bindings_round_trip_and_replace_per_account() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(read_account_bindings(dir.path()), None);
        let binding = |reason: &str, decided: bool, at_ms: i64| LatestBinding {
            reason: reason.to_string(),
            reset_ordering_decided: decided,
            at_ms,
        };
        record_account_binding(dir.path(), "claude:a", binding("policy", true, 10))
            .await
            .expect("write");
        record_account_binding(dir.path(), "codex:b", binding("load_fallback", false, 20))
            .await
            .expect("write");
        record_account_binding(dir.path(), "claude:a", binding("policy", false, 30))
            .await
            .expect("replace");
        let file = read_account_bindings(dir.path()).expect("file");
        assert_eq!(file.accounts["claude:a"], binding("policy", false, 30));
        assert_eq!(
            file.accounts["codex:b"],
            binding("load_fallback", false, 20)
        );
        std::fs::write(
            account_bindings_path(dir.path()),
            br#"{"format":"other","accounts":{}}"#,
        )
        .expect("write foreign");
        assert_eq!(read_account_bindings(dir.path()), None);
    }
}
