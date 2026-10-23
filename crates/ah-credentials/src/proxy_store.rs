// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **proxy store** marker: which credential store a remote LLM proxy
//! serves (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § How a login reaches the proxy host).
//!
//! `llm-api-proxy serve-remote` serves the registry its
//! `--credentials-config` / `--credentials-dir` name. At start, when that
//! directory belongs to an enrolled vault device (`vault/this-device.json`),
//! it writes [`PROXY_STORE_FILE`] into it, naming that device. A store whose
//! marker names this host's own vault device is a proxy store: `ah
//! credentials add` and `import` of a Codex ChatGPT or Grok OIDC login take
//! custody there instead of sealing the login for sync, and `pull` takes
//! custody of a handover addressed to the device.
//!
//! No existing configuration on the `ah` side says that a store serves a
//! proxy (`serve-remote` is configured by its own flags only), and asking the
//! server from every `add` and `import` would put a network round trip into
//! commands that work offline, so the proxy records it in the store itself.
//! A marker that names another device (a copied credentials directory) is
//! ignored.
//!
//! The same module computes the vault fingerprint the proxy reports in its
//! registration (`vault_fingerprint`): the SHA-256 of the vault's identity
//! Ed25519 public key, which every device of one vault shares.

use std::path::{Path, PathBuf};

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::config::CredentialsConfig;
use crate::held::this_host_device_id;

/// The marker's file name in the credentials storage directory.
pub const PROXY_STORE_FILE: &str = "llm-proxy-store.json";
/// The marker's `format` tag.
pub const PROXY_STORE_FORMAT: &str = "ah-llm-proxy-store/v1";
/// The wrapped vault file holding the vault's public identity keys, relative
/// to the credentials storage directory (`ah_vault::paths`, `vault/umk.json`).
const UMK_FILE: &str = "vault/umk.json";

/// The content of [`PROXY_STORE_FILE`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyStoreMarker {
    /// Always [`PROXY_STORE_FORMAT`].
    pub format: String,
    /// The vault device id of the host whose proxy serves this store.
    pub vault_device: String,
    /// When the proxy first marked the store.
    pub since: String,
}

/// The marker path of the store `credentials_dir`.
pub fn marker_path(credentials_dir: &Path) -> PathBuf {
    credentials_dir.join(PROXY_STORE_FILE)
}

/// Read the marker of `credentials_dir`, if there is a well-formed one.
pub fn read_marker(credentials_dir: &Path) -> Option<ProxyStoreMarker> {
    let bytes = std::fs::read(marker_path(credentials_dir)).ok()?;
    let marker: ProxyStoreMarker = serde_json::from_slice(&bytes).ok()?;
    (marker.format == PROXY_STORE_FORMAT && !marker.vault_device.trim().is_empty())
        .then_some(marker)
}

/// Mark `credentials_dir` as served by the proxy of vault device
/// `vault_device` (mode `0600`, atomic). An existing marker for the same
/// device is kept, so `since` records when the store was first marked.
/// Called by `serve-remote` at start.
pub async fn mark(credentials_dir: &Path, vault_device: &str) -> crate::Result<ProxyStoreMarker> {
    if let Some(existing) = read_marker(credentials_dir) {
        if existing.vault_device == vault_device {
            return Ok(existing);
        }
    }
    let marker = ProxyStoreMarker {
        format: PROXY_STORE_FORMAT.to_string(),
        vault_device: vault_device.to_string(),
        since: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
    };
    crate::storage::atomic_write_private_file(
        &marker_path(credentials_dir),
        &serde_json::to_vec_pretty(&marker)?,
    )
    .await?;
    Ok(marker)
}

/// Whether `config`'s store is a proxy store: its marker names this host's
/// own vault device.
pub fn is_proxy_store(config: &CredentialsConfig) -> bool {
    proxy_store_device(config).is_some()
}

/// This host's vault device id when `config`'s store is a proxy store.
pub fn proxy_store_device(config: &CredentialsConfig) -> Option<String> {
    let dir = config.storage_dir().ok()?;
    let marker = read_marker(&dir)?;
    let this_device = this_host_device_id(config)?;
    (marker.vault_device == this_device).then_some(this_device)
}

/// When the marker of `config`'s store was written.
pub fn marked_since(config: &CredentialsConfig) -> Option<DateTime<Utc>> {
    let marker = read_marker(&config.storage_dir().ok()?)?;
    DateTime::parse_from_rfc3339(&marker.since)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

/// The vault fingerprint of the store `credentials_dir`: lowercase hex
/// SHA-256 of the identity Ed25519 public key in `vault/umk.json`, or `None`
/// when there is no vault. Only the public key is read.
pub fn vault_fingerprint_in(credentials_dir: &Path) -> Option<String> {
    let bytes = std::fs::read(credentials_dir.join(UMK_FILE)).ok()?;
    let document: Value = serde_json::from_slice(&bytes).ok()?;
    let public_hex = document.get("ed25519_public")?.as_str()?;
    let public = hex::decode(public_hex.trim()).ok()?;
    (public.len() == 32).then(|| hex::encode(Sha256::digest(&public)))
}

/// [`vault_fingerprint_in`] for `config`'s store.
pub fn vault_fingerprint(config: &CredentialsConfig) -> Option<String> {
    vault_fingerprint_in(&config.storage_dir().ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(dir: &Path) -> CredentialsConfig {
        CredentialsConfig {
            storage_path: Some(dir.to_path_buf()),
            ..Default::default()
        }
    }

    fn write_device(dir: &Path, id: &str) {
        std::fs::create_dir_all(dir.join("vault")).unwrap();
        std::fs::write(
            dir.join("vault/this-device.json"),
            serde_json::json!({ "version": 1, "id": id }).to_string(),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn a_store_is_a_proxy_store_only_when_the_marker_names_this_device() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        assert!(!is_proxy_store(&config), "no marker, no device");
        write_device(dir.path(), "aa11");
        assert!(!is_proxy_store(&config), "no marker");
        let marker = mark(dir.path(), "bb22").await.unwrap();
        assert_eq!(marker.vault_device, "bb22");
        assert!(!is_proxy_store(&config), "a marker naming another device");
        mark(dir.path(), "aa11").await.unwrap();
        assert!(is_proxy_store(&config));
        assert_eq!(proxy_store_device(&config).as_deref(), Some("aa11"));
        let since = read_marker(dir.path()).unwrap().since;
        let again = mark(dir.path(), "aa11").await.unwrap();
        assert_eq!(again.since, since, "an existing marker keeps its time");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(marker_path(dir.path())).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn vault_fingerprint_hashes_the_identity_public_key() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(vault_fingerprint_in(dir.path()), None);
        std::fs::create_dir_all(dir.path().join("vault")).unwrap();
        let public = [7u8; 32];
        std::fs::write(
            dir.path().join("vault/umk.json"),
            serde_json::json!({ "ed25519_public": hex::encode(public) }).to_string(),
        )
        .unwrap();
        assert_eq!(
            vault_fingerprint_in(dir.path()).as_deref(),
            Some(hex::encode(Sha256::digest(public)).as_str())
        );
    }
}
