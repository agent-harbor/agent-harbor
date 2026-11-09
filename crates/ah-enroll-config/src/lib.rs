// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Enrollment registry persisted at
//! `$STATE/agent-harbor/enrollment-daemon/enrollments.toml`.
//!
//! This is the canonical on-disk representation of the enrollments the
//! enrollment-daemon should connect to. The CLI (`ah login …`) writes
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

/// Identity provider kinds accepted by the unattended `ah login`.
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

/// Who created an enrollment row (Executor-Enrollment.md §2.4.4).
///
/// The distinction is load-bearing in exactly three places:
///
/// * **Reconciliation** — the daemon may add, disconnect and wipe [`Auto`]
///   rows on its own authority, but MUST never touch an [`Operator`] row: a
///   human asserted that host is part of the fleet.
/// * **Presence semantics** — an [`Auto`] executor going `Lost` is the
///   expected outcome of closing a laptop and MUST NOT raise the operator
///   alert an [`Operator`] executor's disappearance raises.
/// * **Display** — `ah login list` tags the row so it is obvious which
///   enrollments the user manages and which the daemon manages for them.
///
/// [`Operator`]: EnrollmentSource::Operator
/// [`Auto`]: EnrollmentSource::Auto
///
/// `Operator` is the default so an `enrollments.toml` written before this
/// field existed loads unchanged — every such row was, by construction,
/// written by the unattended `ah login`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum EnrollmentSource {
    /// Written by a human through the unattended `ah login` (§2.3).
    #[default]
    Operator,
    /// Written by the per-user daemon on the signed-in user's behalf (§2.4).
    Auto,
}

impl EnrollmentSource {
    /// Lowercase wire/display spelling, matching the TOML representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            EnrollmentSource::Operator => "operator",
            EnrollmentSource::Auto => "auto",
        }
    }

    /// True when the row is daemon-owned and therefore fair game for
    /// reconciliation (§2.4.4).
    pub fn is_daemon_owned(&self) -> bool {
        matches!(self, EnrollmentSource::Auto)
    }
}

impl std::fmt::Display for EnrollmentSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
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

    /// Provenance of this row (Executor-Enrollment.md §2.4.4). Absent in
    /// files written before Fleet Connect M0, which
    /// [`EnrollmentSource::default`] reads back as
    /// [`EnrollmentSource::Operator`] — the only thing those files could have
    /// contained.
    #[serde(default)]
    pub source: EnrollmentSource,

    /// Fleet Connect M2: the last fleet-reconciliation failure recorded against
    /// this row, or `None` when the last pass succeeded.
    ///
    /// Executor-Enrollment.md §2.4.2 requires that a self-enrollment failure
    /// (offline, expired login, `executor.self_enroll` denied by tenant policy)
    /// "is recorded on the enrollment row and surfaced by `ah login status`,
    /// but it **never** fails the user's actual command". The row is the record
    /// because the daemon that observed the failure may well have exited by the
    /// time the user asks; an in-memory status would lose exactly the
    /// diagnostic that matters.
    ///
    /// Only reconciliation writes this field, and only on [`EnrollmentSource::Auto`]
    /// rows — an operator row's troubles are the operator's to narrate (§2.4.4).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "last-error"
    )]
    pub last_error: Option<String>,

    /// The TOML file whose `[operations.workflow-commands]` registers the
    /// workflow commands this executor runs for the enrollment's organization
    /// (`specs/Graph-Workflows.md`, "Operation executions on an
    /// organization's executor"), in the format of the server's own
    /// `[operations]` section. The executor advertises them, with their
    /// programs' digests, in its `operations.program` capability. `None`
    /// registers none: the executor still runs `script` operations.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "operations-config"
    )]
    pub operations_config: Option<PathBuf>,
}

impl EnrollmentEntry {
    /// New active operator enrollment with defaults (SPIFFE provider, no
    /// extra paths). Callers add the rest of the fields via the setter
    /// methods or by direct mutation.
    ///
    /// The row is [`EnrollmentSource::Operator`] because this is the shape
    /// the unattended `ah login` writes; the daemon's rows go through
    /// [`Self::with_source`].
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
            source: EnrollmentSource::Operator,
            last_error: None,
            operations_config: None,
        }
    }

    /// Builder form of [`Self::source`], for the daemon's `auto` rows.
    pub fn with_source(mut self, source: EnrollmentSource) -> Self {
        self.source = source;
        self
    }

    /// True when the daemon owns this row and may reconcile it (§2.4.4).
    pub fn is_daemon_owned(&self) -> bool {
        self.source.is_daemon_owned()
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

/// File name of the advisory lock that serializes whole read-modify-write
/// cycles over `enrollments.toml`.
///
/// Lives beside the registry rather than being the registry file itself:
/// [`EnrollmentRegistry::save_atomic`] replaces `enrollments.toml` by rename,
/// which would detach any lock held on the old inode and silently let a second
/// writer in.
pub const REGISTRY_LOCK_FILE: &str = "enrollments.lock";

/// Fleet Connect M2: an exclusive advisory lock over the enrollment registry.
///
/// [`EnrollmentRegistry::save_atomic`] already makes a single *write* atomic
/// (temp file + fsync + rename), so no reader ever sees a half-written file.
/// That is not the property the daemon needs. Reconciliation and the
/// unattended `ah login` each perform a **read-modify-write**: load the
/// registry, change one row, save the whole thing back. Two of those interleaving loses
/// whichever row was written second-to-last — a torn *registry*, assembled out
/// of two atomic writes. The Fleet Connect M2 deliverable ("a concurrent
/// `ah enroll install` cannot produce a torn row", a command since folded into
/// `ah login`) is about that window, so the lock spans the cycle, not the
/// write.
///
/// The lock is `flock`-style and advisory: it binds only processes that ask for
/// it, which is every writer in this workspace. It is released when the guard
/// drops, including on unwind, so a panicking writer cannot wedge the daemon.
#[derive(Debug)]
pub struct RegistryLock {
    file: fs::File,
    path: PathBuf,
}

impl RegistryLock {
    /// Path of the lock file guarding the registry at `registry_path`.
    pub fn path_for(registry_path: &Path) -> PathBuf {
        match registry_path.parent() {
            Some(parent) => parent.join(REGISTRY_LOCK_FILE),
            None => PathBuf::from(REGISTRY_LOCK_FILE),
        }
    }

    /// Block until the registry lock is held.
    ///
    /// Creates the lock file (and the registry's parent directory) when absent,
    /// so a first-run host does not have to have been enrolled before.
    pub fn acquire(registry_path: &Path) -> Result<Self, RegistryError> {
        use fs2::FileExt;

        let path = Self::path_for(registry_path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|source| RegistryError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Same 0640 shape `save_atomic` gives the registry: readable by the
            // `ah-enroll-admin` auditors, writable by nobody else.
            options.mode(0o640);
        }
        let file = options.open(&path).map_err(|source| RegistryError::Io {
            path: path.clone(),
            source,
        })?;
        file.lock_exclusive().map_err(|source| RegistryError::Io {
            path: path.clone(),
            source,
        })?;
        Ok(Self { file, path })
    }

    /// The lock file's path, for diagnostics.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for RegistryLock {
    fn drop(&mut self) {
        // Best-effort: the kernel releases the lock when the descriptor closes
        // anyway, so an error here cannot leak the lock — it is only worth a
        // trace line.
        if let Err(err) = fs2::FileExt::unlock(&self.file) {
            tracing::debug!(
                path = %self.path.display(),
                error = %err,
                "releasing the enrollment-registry lock failed; the descriptor close will release it"
            );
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
    // `use super::*` already brings the module's `std::io::Write` into scope,
    // which is what the `writeln!`s in `TestLog` need.
    use super::*;
    use tempfile::tempdir;

    /// Per-test log file (AGENTS.md test-output convention): the narrative
    /// goes to disk, the console stays quiet on success, and a failure prints
    /// the log's path and size.
    struct TestLog {
        path: PathBuf,
        file: fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos();
            let dir = PathBuf::from("target/test-logs/ah-enroll-config");
            fs::create_dir_all(&dir).expect("create enroll-config test log dir");
            let path = dir.join(format!("{name}-{}-{stamp}.log", std::process::id()));
            let mut file = fs::File::create(&path).expect("create enroll-config test log");
            writeln!(file, "test={name}").expect("write enroll-config test log header");
            Self { path, file }
        }

        fn record(&mut self, message: impl AsRef<str>) {
            writeln!(self.file, "{}", message.as_ref()).expect("write enroll-config test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let _ = self.file.flush();
                let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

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

    /// Fleet Connect M0 verification: "A registry containing both operator and
    /// auto rows round-trips through load/upsert/save with sources preserved
    /// and legacy rows defaulting to operator."
    ///
    /// @tag fleet-connect
    /// @spec specs/Executor-Enrollment.md#244-source--auto-rows-are-daemon-owned
    #[test]
    fn test_enrollment_registry_roundtrips_source_field() {
        let mut log = TestLog::new("test_enrollment_registry_roundtrips_source_field");
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("enrollments.toml");

        // A pre-M0 file: no `source` key anywhere. Every such row was written
        // by the unattended `ah login`, so it must load as `operator`.
        let legacy = r#"
version = 1
default = "legacy"

[[enrollment]]
name = "legacy"
remote-server = "https://legacy.example"
"#;
        fs::write(&path, legacy).expect("seed legacy registry");
        let mut registry = EnrollmentRegistry::load_or_default(&path).expect("load legacy");
        log.record(format!("legacy loaded: {registry:?}"));
        assert_eq!(
            registry.get("legacy").unwrap().source,
            EnrollmentSource::Operator,
            "a row written before the field existed must default to operator"
        );
        assert!(!registry.get("legacy").unwrap().is_daemon_owned());

        // The daemon adds one of its own rows through the same upsert path.
        registry.upsert(
            EnrollmentEntry::new("auto-row", "https://fleet.example")
                .with_source(EnrollmentSource::Auto),
        );
        // ...and an operator adds a second explicit one.
        registry.upsert(EnrollmentEntry::new("operator-row", "https://ops.example"));
        registry.save_atomic(&path).expect("save mixed registry");

        let serialized = fs::read_to_string(&path).expect("read back");
        log.record(format!("serialized:\n{serialized}"));
        assert!(
            serialized.contains(r#"source = "auto""#),
            "the auto row's provenance must be written out, got:\n{serialized}"
        );
        assert_eq!(
            serialized.matches(r#"source = "operator""#).count(),
            2,
            "both operator rows must carry an explicit provenance, got:\n{serialized}"
        );

        let reloaded = EnrollmentRegistry::load_or_default(&path).expect("reload");
        log.record(format!("reloaded: {reloaded:?}"));
        assert_eq!(reloaded, registry, "the registry must round-trip unchanged");
        assert_eq!(
            reloaded.get("auto-row").unwrap().source,
            EnrollmentSource::Auto
        );
        assert!(reloaded.get("auto-row").unwrap().is_daemon_owned());

        // Operator rows must be untouched by the daemon's write.
        for name in ["legacy", "operator-row"] {
            let entry = reloaded.get(name).unwrap();
            assert_eq!(
                entry.source,
                EnrollmentSource::Operator,
                "the daemon's upsert disturbed operator row '{name}'"
            );
            assert!(!entry.is_daemon_owned());
        }
        assert_eq!(
            reloaded.get("legacy").unwrap().remote_server,
            "https://legacy.example",
            "the pre-existing operator row must survive verbatim"
        );
        assert_eq!(reloaded.default.as_deref(), Some("legacy"));

        // Re-upserting the auto row (a daemon restart re-writing its own row)
        // keeps its provenance and still leaves the operator rows alone.
        let mut reloaded = reloaded;
        reloaded.upsert(
            EnrollmentEntry::new("auto-row", "https://fleet-2.example")
                .with_source(EnrollmentSource::Auto),
        );
        reloaded.save_atomic(&path).expect("save after re-upsert");
        let again = EnrollmentRegistry::load_or_default(&path).expect("reload after re-upsert");
        log.record(format!("after re-upsert: {again:?}"));
        assert_eq!(
            again.get("auto-row").unwrap().source,
            EnrollmentSource::Auto
        );
        assert_eq!(
            again.get("auto-row").unwrap().remote_server,
            "https://fleet-2.example"
        );
        assert_eq!(again.enrollments.len(), 3);
        for name in ["legacy", "operator-row"] {
            assert_eq!(again.get(name).unwrap().source, EnrollmentSource::Operator);
        }

        // §2.4.4's escape hatch: the unattended `ah login` over an auto row promotes
        // it to operator in place, and the promotion sticks across a save.
        let mut again = again;
        again.upsert(EnrollmentEntry::new("auto-row", "https://fleet-2.example"));
        again.save_atomic(&path).expect("save after promotion");
        let promoted = EnrollmentRegistry::load_or_default(&path).expect("reload after promotion");
        log.record(format!("after promotion: {promoted:?}"));
        assert_eq!(
            promoted.get("auto-row").unwrap().source,
            EnrollmentSource::Operator,
            "the unattended `ah login` over an auto row must promote it to operator"
        );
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
