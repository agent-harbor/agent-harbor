// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Enrollment registry persisted at
//! `$STATE/agent-harbor/enrollment-daemon/enrollments.toml`.
//!
//! This is the canonical on-disk representation of the enrollments the
//! enrollment-daemon should connect to. The CLI (`ah enroll …`) writes
//! into this file atomically; the daemon hot-reloads via the control
//! socket protocol defined in `ah-cli` (M9).
//!
//! # Schema versioning
//!
//! The TOML file includes a top-level `version` field so future
//! milestones can grow the schema without losing backwards compat.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Current schema version emitted by [`EnrollmentRegistry::save_atomic`].
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

/// Identity provider kinds accepted by `ah enroll install`.
///
/// Mirrors the CLI's `--identity-provider` enum. Stored as a lowercase
/// string in TOML so the file stays human-editable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum IdentityProviderKind {
    #[default]
    Spiffe,
    Files,
    Vault,
    Exec,
}

impl IdentityProviderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            IdentityProviderKind::Spiffe => "spiffe",
            IdentityProviderKind::Files => "files",
            IdentityProviderKind::Vault => "vault",
            IdentityProviderKind::Exec => "exec",
        }
    }
}

/// Per-enrollment lifecycle state. `Active` means the daemon should try
/// to maintain a connection; `Paused` means it should stay disconnected
/// without dropping the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum EnrollmentState {
    #[default]
    Active,
    Paused,
}

/// A single enrollment row inside [`EnrollmentRegistry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentEntry {
    /// Unique, operator-chosen name. Used as the key for hot-reload
    /// diffing and as the per-enrollment subdirectory under `$STATE`.
    pub name: String,

    /// REST access-point URL (e.g. `https://ap.example.com:4111`).
    /// Used for JWT redemption against
    /// `${remote_server}/api/v1/executors/enroll`. Pre-SC3 this URL
    /// was also reused for the QUIC channel; SC3 introduces
    /// [`Self::fleet_url`] so REST and QUIC can live on different
    /// host:port pairs in the consolidated `ah server start`
    /// topology.
    #[serde(rename = "remote-server")]
    pub remote_server: String,

    /// SC3: fleet QUIC URL (e.g. `https://ap.example.com:4433`).
    /// When `Some`, the in-VM enrollment-daemon dials THIS URL for
    /// the long-lived mTLS QUIC channel (after redeeming its SVID
    /// against `remote_server`). `None` keeps the legacy behavior
    /// of dialing `remote_server` for both REST and QUIC.
    ///
    /// Populated either directly via the `enrollments.toml` schema
    /// or, more commonly, by
    /// `ah server bootstrap-from-carrier`'s `seed_enrollment` when
    /// it copies `payload.enrollment.fleet_url` into the registry.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "fleet-url")]
    pub fleet_url: Option<String>,

    #[serde(default, rename = "identity-provider")]
    pub identity_provider: IdentityProviderKind,

    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "identity-spiffe-socket"
    )]
    pub identity_spiffe_socket: Option<PathBuf>,

    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "identity-cert"
    )]
    pub identity_cert: Option<PathBuf>,

    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "identity-key"
    )]
    pub identity_key: Option<PathBuf>,

    /// SC20: Vault server address used by `identity-provider = vault`.
    /// Example: `https://vault.example.com`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "identity-vault-addr"
    )]
    pub identity_vault_addr: Option<String>,

    /// SC20: Vault PKI mount path. Defaults to `pki` when unset.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "identity-vault-mount"
    )]
    pub identity_vault_mount: Option<String>,

    /// SC20: Vault PKI role name passed to `pki/issue/<role>`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "identity-vault-role"
    )]
    pub identity_vault_role: Option<String>,

    /// SC20: Vault token used to authenticate against the Vault API.
    /// For production deployments prefer AppRole or Kubernetes auth and
    /// write the resulting token into this field via a wrapping
    /// secret-store; storing a long-lived root token here is
    /// discouraged.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "identity-vault-token"
    )]
    pub identity_vault_token: Option<String>,

    /// SC20: shell-split command line used by `identity-provider = exec`.
    /// The command must emit PEM blocks in order on stdout (cert chain,
    /// private key, CA roots) per `ah_identity_provider::exec_provider`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "identity-exec-command"
    )]
    pub identity_exec_command: Option<String>,

    /// Path to a canonical bootstrap payload the daemon should redeem on
    /// the first SVID-fetch attempt. Set by BI2's
    /// `ah server bootstrap-from-carrier` to point at
    /// `/var/lib/ah/bootstrap.json`. The daemon clears this field after a
    /// successful redemption so that subsequent restarts skip the
    /// redemption path entirely (the SVID becomes the source of truth).
    /// See `Cloud-VM-Bootstrap-Wire.md §9` Phase 2.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "bootstrap-source"
    )]
    pub bootstrap_source: Option<PathBuf>,

    #[serde(default)]
    pub state: EnrollmentState,
}

impl EnrollmentEntry {
    /// New active enrollment with defaults (SPIFFE provider, no extra
    /// paths). Callers add the rest of the fields via the setter
    /// methods or by direct mutation.
    pub fn new(name: impl Into<String>, remote_server: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            remote_server: remote_server.into(),
            fleet_url: None,
            identity_provider: IdentityProviderKind::default(),
            identity_spiffe_socket: None,
            identity_cert: None,
            identity_key: None,
            identity_vault_addr: None,
            identity_vault_mount: None,
            identity_vault_role: None,
            identity_vault_token: None,
            identity_exec_command: None,
            bootstrap_source: None,
            state: EnrollmentState::Active,
        }
    }
}

/// On-disk schema for `enrollments.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentRegistry {
    /// Schema version. Bump alongside any breaking change so the
    /// loader can refuse files written by a newer binary instead of
    /// silently losing fields.
    pub version: u32,

    /// Name of the enrollment used by local sessions when no enrollment
    /// is explicitly selected. Always references an existing entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,

    #[serde(default, rename = "enrollment")]
    pub enrollments: Vec<EnrollmentEntry>,
}

impl Default for EnrollmentRegistry {
    fn default() -> Self {
        Self {
            version: CURRENT_SCHEMA_VERSION,
            default: None,
            enrollments: Vec::new(),
        }
    }
}

#[derive(Debug, Error)]
pub enum RegistryError {
    #[error("io error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse enrollments.toml: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("failed to serialize enrollments.toml: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("unsupported schema version {found}; this binary supports up to {supported}")]
    UnsupportedVersion { found: u32, supported: u32 },
    #[error("enrollment '{0}' not found")]
    NotFound(String),
    #[error("default '{0}' references unknown enrollment")]
    DefaultMissing(String),
}

impl EnrollmentRegistry {
    /// Load the registry, returning [`EnrollmentRegistry::default`] if
    /// the file does not exist (first-run case).
    pub fn load_or_default(path: &Path) -> Result<Self, RegistryError> {
        match fs::read_to_string(path) {
            Ok(contents) => {
                let registry: EnrollmentRegistry = toml::from_str(&contents)?;
                if registry.version > CURRENT_SCHEMA_VERSION {
                    return Err(RegistryError::UnsupportedVersion {
                        found: registry.version,
                        supported: CURRENT_SCHEMA_VERSION,
                    });
                }
                Ok(registry)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                Ok(EnrollmentRegistry::default())
            }
            Err(err) => Err(RegistryError::Io {
                path: path.to_path_buf(),
                source: err,
            }),
        }
    }

    /// Upsert an entry by `name`. Returns true if a previous entry was
    /// replaced (idempotent update path).
    pub fn upsert(&mut self, entry: EnrollmentEntry) -> bool {
        if let Some(slot) = self.enrollments.iter_mut().find(|e| e.name == entry.name) {
            *slot = entry;
            true
        } else {
            self.enrollments.push(entry);
            false
        }
    }

    /// Remove a named enrollment. Returns the entry if it existed.
    pub fn remove(&mut self, name: &str) -> Option<EnrollmentEntry> {
        if let Some(idx) = self.enrollments.iter().position(|e| e.name == name) {
            let removed = self.enrollments.remove(idx);
            if self.default.as_deref() == Some(name) {
                self.default = None;
            }
            Some(removed)
        } else {
            None
        }
    }

    pub fn get(&self, name: &str) -> Option<&EnrollmentEntry> {
        self.enrollments.iter().find(|e| e.name == name)
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut EnrollmentEntry> {
        self.enrollments.iter_mut().find(|e| e.name == name)
    }

    /// Mark a named entry as default. Errors if no such entry exists.
    pub fn set_default(&mut self, name: &str) -> Result<(), RegistryError> {
        if self.get(name).is_none() {
            return Err(RegistryError::NotFound(name.to_string()));
        }
        self.default = Some(name.to_string());
        Ok(())
    }

    /// Atomic write: serialize, write to `<path>.tmp`, fsync, rename.
    ///
    /// On Unix the resulting file is mode `0640` (group-readable so
    /// `ah-enroll-admin` members can audit, world-unreadable). M9
    /// keeps ownership as the calling user; M11's daemon code uses
    /// [`Self::save_atomic_with_group`] to also `chgrp` to
    /// `ah-enroll-admin`.
    pub fn save_atomic(&self, path: &Path) -> Result<(), RegistryError> {
        self.save_atomic_with_group(path, None)
    }

    /// Same as [`Self::save_atomic`] but additionally `chgrp`s the
    /// file to `group_gid` before the final rename. M11 calls this
    /// with the resolved `ah-enroll-admin` GID so audit-capable
    /// operators can read `enrollments.toml` without being able to
    /// rewrite it. `None` reproduces M9 behaviour.
    pub fn save_atomic_with_group(
        &self,
        path: &Path,
        group_gid: Option<u32>,
    ) -> Result<(), RegistryError> {
        if let Some(name) = &self.default {
            if self.get(name).is_none() {
                return Err(RegistryError::DefaultMissing(name.clone()));
            }
        }

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|source| RegistryError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }

        let serialized = toml::to_string_pretty(self)?;

        let mut tmp_path = path.as_os_str().to_owned();
        tmp_path.push(".tmp");
        let tmp_path = PathBuf::from(tmp_path);

        // Write + fsync + rename to make the swap atomic.
        {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&tmp_path)
                .map_err(|source| RegistryError::Io {
                    path: tmp_path.clone(),
                    source,
                })?;
            file.write_all(serialized.as_bytes()).map_err(|source| RegistryError::Io {
                path: tmp_path.clone(),
                source,
            })?;
            file.sync_all().map_err(|source| RegistryError::Io {
                path: tmp_path.clone(),
                source,
            })?;
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = fs::Permissions::from_mode(0o640);
            fs::set_permissions(&tmp_path, perms).map_err(|source| RegistryError::Io {
                path: tmp_path.clone(),
                source,
            })?;

            // Best-effort chgrp before the rename so the swap is
            // atomic w.r.t. both mode + group. We only fail loudly
            // when running with sufficient privilege; on non-Linux dev
            // hosts where the group lookup yielded a synthetic GID,
            // the chown call can EPERM and we still want the write to
            // land — callers that care about the group bits will
            // verify via a separate stat().
            if let Some(gid) = group_gid {
                use nix::unistd::{Gid, chown};
                if let Err(err) = chown(&tmp_path, None, Some(Gid::from_raw(gid))) {
                    tracing::warn!(
                        path = %tmp_path.display(),
                        gid,
                        error = %err,
                        "save_atomic_with_group: chgrp failed (continuing; mode bits already applied)"
                    );
                }
            }
        }
        #[cfg(not(unix))]
        let _ = group_gid;

        fs::rename(&tmp_path, path).map_err(|source| RegistryError::Io {
            path: path.to_path_buf(),
            source,
        })?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn round_trip_empty_registry() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("enrollments.toml");
        let registry = EnrollmentRegistry::default();
        registry.save_atomic(&path).expect("save");

        let loaded = EnrollmentRegistry::load_or_default(&path).expect("load");
        assert_eq!(loaded.version, CURRENT_SCHEMA_VERSION);
        assert!(loaded.enrollments.is_empty());
    }

    #[test]
    fn missing_file_yields_default() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("missing.toml");
        let loaded = EnrollmentRegistry::load_or_default(&path).expect("load");
        assert_eq!(loaded.version, CURRENT_SCHEMA_VERSION);
        assert!(loaded.enrollments.is_empty());
    }

    #[test]
    fn upsert_replaces_existing_entry() {
        let mut registry = EnrollmentRegistry::default();
        registry.upsert(EnrollmentEntry::new("prod", "https://a.example"));
        let replaced = registry.upsert(EnrollmentEntry::new("prod", "https://b.example"));
        assert!(replaced);
        assert_eq!(registry.enrollments.len(), 1);
        assert_eq!(
            registry.get("prod").unwrap().remote_server,
            "https://b.example"
        );
    }

    #[test]
    fn remove_clears_default_when_removing_default_entry() {
        let mut registry = EnrollmentRegistry::default();
        registry.upsert(EnrollmentEntry::new("prod", "https://a.example"));
        registry.set_default("prod").unwrap();
        assert_eq!(registry.default.as_deref(), Some("prod"));
        registry.remove("prod");
        assert!(registry.default.is_none());
    }

    #[test]
    fn set_default_rejects_unknown() {
        let mut registry = EnrollmentRegistry::default();
        let err = registry.set_default("ghost").unwrap_err();
        assert!(matches!(err, RegistryError::NotFound(_)));
    }

    #[cfg(unix)]
    #[test]
    fn save_writes_mode_0640() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("enrollments.toml");
        let mut registry = EnrollmentRegistry::default();
        registry.upsert(EnrollmentEntry::new("prod", "https://a.example"));
        registry.save_atomic(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);
    }
}
