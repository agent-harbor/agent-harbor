// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sealed custody record for a stored Codex (ChatGPT login) account (CXR M1).
//!
//! Specified in `specs/Codex-OAuth-Refresh.md` (§ Custody Record, § Single
//! Refresher, § Write-Ahead). This module is the storage half only: no network,
//! no token refresh, no scheduling. Those land in later milestones on top of the
//! compare-and-swap commit and the write-ahead pending record defined here.
//!
//! Three guarantees, each enforced under an exclusive per-account file lock:
//!
//! - **Generation CAS.** Every commit states the generation it read. A commit on
//!   a different generation is refused, so two writers can never both build on
//!   the same token set and silently discard one another's rotation.
//! - **Authorised refresher.** Only the host recorded as `authorised_refresher`
//!   may commit or stage a change. Other copies of the account are read-only.
//!   The rule exists because the refresh token rotates: a second live refresher
//!   spends the family's token and can revoke it (CRED-AREQ6).
//! - **Write-ahead.** A rotated token is first written as a sealed pending record
//!   that names the generation it was built on. Applying it is idempotent: a
//!   pending record whose expected generation no longer matches is discarded,
//!   because the crash happened after the commit already landed.
//!
//! Records are sealed at rest with [`RecordSeal`]. The production sealer is
//! [`PassphraseSeal`], which uses the crate's AES-256-GCM / Argon2id helpers.
//! Serialised token material never reaches a `Debug` or log line: [`CodexTokens`]
//! redacts its own `Debug`.
//!
//! Test header: no mocks. Tests use a real directory, real file locks, real
//! sealing and real concurrent threads. The only test-only value is a fixed
//! passphrase.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::crypto::{KdfParams, decrypt_credential_data, encrypt_credential_data};

/// Schema tag of the sealed account record, checked on every load.
pub const RECORD_SCHEMA: &str = "codex-account/v1";
/// Schema tag of the sealed write-ahead pending record.
pub const PENDING_SCHEMA: &str = "codex-account-pending/v1";

const RECORD_SUFFIX: &str = ".codex.sealed";
const PENDING_SUFFIX: &str = ".codex-pending.sealed";
const LOCK_SUFFIX: &str = ".codex.lock";

/// Health of the stored account as the refresh machinery sees it (spec
/// § Custody Record, `state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodexAccountState {
    /// Access token is valid and not near expiry.
    Healthy,
    /// Access token is inside the proactive-refresh lead window.
    Expiring,
    /// The refresh token was rejected; operator re-login is required.
    NeedsReauth,
    /// The family is in doubt (reuse detected or an unexpected response).
    Suspect,
}

/// The OAuth token set. Secret-bearing; its `Debug` output is redacted.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexTokens {
    pub id_token: String,
    pub access_token: String,
    pub refresh_token: String,
}

impl fmt::Debug for CodexTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodexTokens")
            .field("id_token", &"<redacted>")
            .field("access_token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .finish()
    }
}

/// The custody record for one Codex account (spec § Custody Record,
/// `codex-account/v1`). Stored only in sealed form.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexAccountRecord {
    /// Always [`RECORD_SCHEMA`]; validated on load.
    pub schema: String,
    /// Agent Harbor account name, e.g. `codex-work`.
    pub account: String,
    /// `chatgpt_account_id`. A refresh must never change it.
    pub account_id: String,
    /// `chatgpt_plan_type`, stored raw. `None` until an id_token has been read.
    pub plan: Option<String>,
    /// When the plan was last confirmed from an id_token.
    pub entitlement_checked_at: Option<DateTime<Utc>>,
    /// Compare-and-swap counter. Set by the store on every commit; callers
    /// supply the value they expect, never the value they want.
    pub generation: u64,
    /// Same meaning as the `last_refresh` field of Codex's `auth.json`.
    pub last_refresh: DateTime<Utc>,
    /// Expiry of `tokens.access_token`, when the JWT carries one.
    pub access_expires_at: Option<DateTime<Utc>>,
    pub tokens: CodexTokens,
    pub state: CodexAccountState,
    /// Opaque id of the token family. Carried across rotations, re-minted only
    /// by a fresh login.
    pub refresh_family: String,
    /// The one host allowed to commit or stage changes to this account.
    pub authorised_refresher: String,
}

/// A rotated record waiting to be applied (spec § Write-Ahead).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingCodexRecord {
    /// Always [`PENDING_SCHEMA`].
    pub schema: String,
    /// The generation the pending record was built on.
    pub expected_generation: u64,
    /// The record to apply; its `generation` is `expected_generation + 1`.
    pub record: CodexAccountRecord,
}

/// Result of [`CodexRecordStore::recover_pending`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingOutcome {
    /// No pending record existed.
    None,
    /// The pending record was applied; the new generation is returned.
    Applied(u64),
    /// The pending record was stale (its base generation is no longer current),
    /// so it was removed without being applied.
    Discarded,
}

#[derive(Debug, Error)]
pub enum CodexRecordError {
    #[error(
        "invalid Codex account name {0:?}: use 1-64 characters from [A-Za-z0-9._-], not starting with '.'"
    )]
    InvalidAccountName(String),
    #[error("Codex account {0:?} already exists")]
    AlreadyExists(String),
    #[error("Codex account {0:?} not found")]
    NotFound(String),
    #[error("generation conflict for {account:?}: expected {expected}, store has {found}")]
    GenerationConflict {
        account: String,
        expected: u64,
        found: u64,
    },
    #[error("host {host:?} is not the authorised refresher for {account:?}")]
    NotAuthorisedRefresher { account: String, host: String },
    #[error("a pending write-ahead record exists for {0:?}; apply it before staging another")]
    PendingExists(String),
    #[error("refusing to change account id of {account:?} from {from:?} to {to:?}")]
    AccountIdChanged {
        account: String,
        from: String,
        to: String,
    },
    #[error("record for {0:?} is incomplete: {1}")]
    InvalidRecord(String, &'static str),
    #[error("unsupported record schema {0:?}")]
    UnsupportedSchema(String),
    #[error("sealed record for {0:?} could not be opened")]
    Unseal(String),
    #[error("sealing failed: {0}")]
    Seal(String),
    #[error("record for {0:?} is corrupt")]
    Corrupt(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, CodexRecordError>;

/// Seals and opens record payloads at rest. Operates on plaintext JSON bytes so a
/// backend can hold the sealed form however it likes.
pub trait RecordSeal: Send + Sync {
    fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>>;
    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>>;
}

/// Seals with AES-256-GCM under an Argon2id key derived from a passphrase,
/// using the crate's existing envelope format.
pub struct PassphraseSeal {
    passphrase: String,
    kdf: Option<KdfParams>,
}

impl PassphraseSeal {
    pub fn new(passphrase: impl Into<String>, kdf: Option<KdfParams>) -> Self {
        Self {
            passphrase: passphrase.into(),
            kdf,
        }
    }
}

impl fmt::Debug for PassphraseSeal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PassphraseSeal").field("passphrase", &"<redacted>").finish()
    }
}

impl RecordSeal for PassphraseSeal {
    fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        let value: Value = serde_json::from_slice(plaintext)?;
        encrypt_credential_data(&value, &self.passphrase, self.kdf.clone())
            .map_err(|e| CodexRecordError::Seal(e.to_string()))
    }

    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        let value = decrypt_credential_data(sealed, &self.passphrase)
            .map_err(|_| CodexRecordError::Unseal(String::new()))?;
        Ok(serde_json::to_vec(&value)?)
    }
}

/// The two places a sealed record can sit for one account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// The committed custody record.
    Record,
    /// The write-ahead pending record (spec § Write-Ahead).
    Pending,
}

/// Storage for sealed record bytes. The store hands implementations plaintext
/// JSON; implementations seal it at rest and must never persist plaintext.
pub trait RecordSlots: Send + Sync {
    /// Returns the plaintext JSON of the slot, or `None` when it is empty.
    fn read(&self, account: &str, slot: Slot) -> Result<Option<Vec<u8>>>;
    fn write(&self, account: &str, slot: Slot, plaintext: &[u8]) -> Result<()>;
    fn remove(&self, account: &str, slot: Slot) -> Result<()>;
}

/// File-backed slots: one sealed file per slot in a directory, written atomically
/// with mode 0600.
pub struct FileSlots<S: RecordSeal> {
    dir: PathBuf,
    seal: S,
}

impl<S: RecordSeal> FileSlots<S> {
    pub fn new(dir: impl Into<PathBuf>, seal: S) -> Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        Ok(Self { dir, seal })
    }

    fn path(&self, account: &str, slot: Slot) -> PathBuf {
        match slot {
            Slot::Record => self.dir.join(format!("{account}{RECORD_SUFFIX}")),
            Slot::Pending => self.dir.join(format!("{account}{PENDING_SUFFIX}")),
        }
    }
}

impl<S: RecordSeal> RecordSlots for FileSlots<S> {
    fn read(&self, account: &str, slot: Slot) -> Result<Option<Vec<u8>>> {
        let Some(sealed) = read_optional(&self.path(account, slot))? else {
            return Ok(None);
        };
        self.seal
            .open(&sealed)
            .map(Some)
            .map_err(|_| CodexRecordError::Unseal(account.to_string()))
    }

    fn write(&self, account: &str, slot: Slot, plaintext: &[u8]) -> Result<()> {
        let sealed = self.seal.seal(plaintext)?;
        atomic_write_private(&self.path(account, slot), &sealed)
    }

    fn remove(&self, account: &str, slot: Slot) -> Result<()> {
        match fs::remove_file(self.path(account, slot)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

/// Reads and writes custody records through a [`RecordSlots`] backend.
///
/// `host` is this executor's identity, compared against each account's
/// `authorised_refresher` before any change is staged or committed. `lock_dir`
/// holds the per-account exclusive lock files that make each compare-and-swap
/// atomic across threads and processes sharing that directory.
pub struct CodexRecordStore {
    slots: Box<dyn RecordSlots>,
    lock_dir: PathBuf,
    host: String,
}

impl fmt::Debug for CodexRecordStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodexRecordStore")
            .field("lock_dir", &self.lock_dir)
            .field("host", &self.host)
            .finish()
    }
}

impl CodexRecordStore {
    /// Opens a store over any backend, creating the lock directory if needed.
    pub fn new(
        slots: Box<dyn RecordSlots>,
        lock_dir: impl Into<PathBuf>,
        host: impl Into<String>,
    ) -> Result<Self> {
        let lock_dir = lock_dir.into();
        fs::create_dir_all(&lock_dir)?;
        Ok(Self {
            slots,
            lock_dir,
            host: host.into(),
        })
    }

    /// Opens a file-backed store in `dir`, sealed with `seal`.
    pub fn open_files<S: RecordSeal + 'static>(
        dir: impl Into<PathBuf>,
        seal: S,
        host: impl Into<String>,
    ) -> Result<Self> {
        let dir = dir.into();
        let slots = FileSlots::new(dir.clone(), seal)?;
        Self::new(Box::new(slots), dir, host)
    }

    /// This executor's identity.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Whether this executor is the record's authorised refresher.
    pub fn is_authorised_refresher(&self, record: &CodexAccountRecord) -> bool {
        record.authorised_refresher == self.host
    }

    /// Reads the current record. Any host may read; this never mutates.
    pub fn load(&self, account: &str) -> Result<Option<CodexAccountRecord>> {
        validate_account_name(account)?;
        self.read_record(account)
    }

    /// Creates a new account at generation 1.
    ///
    /// The caller's `authorised_refresher` must be this store's host: the host
    /// that performs the first login is the refresher until the operator moves
    /// it. The record's `generation` field is overwritten with 1.
    pub fn create(&self, mut record: CodexAccountRecord) -> Result<CodexAccountRecord> {
        validate_account_name(&record.account)?;
        validate_record(&record)?;
        let _lock = self.lock(&record.account)?;
        if self.read_record(&record.account)?.is_some() {
            return Err(CodexRecordError::AlreadyExists(record.account.clone()));
        }
        if record.authorised_refresher != self.host {
            return Err(CodexRecordError::NotAuthorisedRefresher {
                account: record.account.clone(),
                host: self.host.clone(),
            });
        }
        record.generation = 1;
        record.schema = RECORD_SCHEMA.to_string();
        self.write_record(&record)?;
        Ok(record)
    }

    /// Commits `next` if the stored generation is still `expected`.
    ///
    /// On success the stored record is `next` with `generation = expected + 1`.
    /// `account`, `account_id`, `authorised_refresher` and `refresh_family` are
    /// carried over from the stored record, so a commit cannot switch the account,
    /// the refresher or the family.
    pub fn commit(
        &self,
        account: &str,
        expected: u64,
        next: CodexAccountRecord,
    ) -> Result<CodexAccountRecord> {
        validate_account_name(account)?;
        let _lock = self.lock(account)?;
        let current = self.require_current(account, expected)?;
        self.require_refresher(&current)?;
        self.commit_locked(current, expected, next, false)
    }

    /// Commits a new login in place of a dead token family (CXR M5). Unlike [`commit`],
    /// this takes `next.refresh_family` as given, so a device-code re-login mints a new
    /// family. The same generation check and refresher rule apply.
    pub fn commit_new_login(
        &self,
        account: &str,
        expected: u64,
        next: CodexAccountRecord,
    ) -> Result<CodexAccountRecord> {
        validate_account_name(account)?;
        let _lock = self.lock(account)?;
        let current = self.require_current(account, expected)?;
        self.require_refresher(&current)?;
        if next.refresh_family.trim().is_empty() {
            return Err(CodexRecordError::InvalidRecord(
                account.to_string(),
                "empty refresh family",
            ));
        }
        self.commit_locked(current, expected, next, true)
    }

    /// Stages `next` as the write-ahead pending record, built on `expected`.
    ///
    /// Refuses when a pending record already exists, so a rotated token is
    /// never overwritten before it is applied.
    pub fn stage_pending(
        &self,
        account: &str,
        expected: u64,
        next: CodexAccountRecord,
    ) -> Result<()> {
        validate_account_name(account)?;
        validate_record(&next)?;
        let _lock = self.lock(account)?;
        let current = self.require_current(account, expected)?;
        self.require_refresher(&current)?;
        if self.read_pending(account)?.is_some() {
            return Err(CodexRecordError::PendingExists(account.to_string()));
        }
        let mut record = next;
        record.account = account.to_string();
        record.account_id = current.account_id.clone();
        record.authorised_refresher = current.authorised_refresher.clone();
        record.refresh_family = current.refresh_family.clone();
        record.generation = expected + 1;
        record.schema = RECORD_SCHEMA.to_string();
        let pending = PendingCodexRecord {
            schema: PENDING_SCHEMA.to_string(),
            expected_generation: expected,
            record,
        };
        self.write_pending(account, &pending)
    }

    /// Applies a staged pending record, if there is one.
    ///
    /// Safe to call at any time and after any crash. A pending record whose base
    /// generation is still current is applied. One whose base is stale means the
    /// commit already landed before the crash, so it is removed unapplied.
    pub fn recover_pending(&self, account: &str) -> Result<PendingOutcome> {
        validate_account_name(account)?;
        let _lock = self.lock(account)?;
        let Some(pending) = self.read_pending(account)? else {
            return Ok(PendingOutcome::None);
        };
        let current = self
            .read_record(account)?
            .ok_or_else(|| CodexRecordError::NotFound(account.to_string()))?;
        if current.generation != pending.expected_generation {
            self.remove_pending(account)?;
            return Ok(PendingOutcome::Discarded);
        }
        self.require_refresher(&current)?;
        let committed =
            self.commit_locked(current, pending.expected_generation, pending.record, false)?;
        self.remove_pending(account)?;
        Ok(PendingOutcome::Applied(committed.generation))
    }

    fn commit_locked(
        &self,
        current: CodexAccountRecord,
        expected: u64,
        mut next: CodexAccountRecord,
        new_family: bool,
    ) -> Result<CodexAccountRecord> {
        validate_record(&next)?;
        if next.account_id != current.account_id {
            return Err(CodexRecordError::AccountIdChanged {
                account: current.account.clone(),
                from: current.account_id.clone(),
                to: next.account_id.clone(),
            });
        }
        next.account = current.account.clone();
        next.account_id = current.account_id.clone();
        next.authorised_refresher = current.authorised_refresher.clone();
        if !new_family {
            next.refresh_family = current.refresh_family.clone();
        }
        next.generation = expected + 1;
        next.schema = RECORD_SCHEMA.to_string();
        self.write_record(&next)?;
        Ok(next)
    }

    fn require_current(&self, account: &str, expected: u64) -> Result<CodexAccountRecord> {
        let current = self
            .read_record(account)?
            .ok_or_else(|| CodexRecordError::NotFound(account.to_string()))?;
        if current.generation != expected {
            return Err(CodexRecordError::GenerationConflict {
                account: account.to_string(),
                expected,
                found: current.generation,
            });
        }
        Ok(current)
    }

    fn require_refresher(&self, current: &CodexAccountRecord) -> Result<()> {
        if !self.is_authorised_refresher(current) {
            return Err(CodexRecordError::NotAuthorisedRefresher {
                account: current.account.clone(),
                host: self.host.clone(),
            });
        }
        Ok(())
    }

    fn lock(&self, account: &str) -> Result<File> {
        let path = self.lock_dir.join(format!("{account}{LOCK_SUFFIX}"));
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)?;
        file.lock_exclusive()?;
        Ok(file)
    }

    fn read_record(&self, account: &str) -> Result<Option<CodexAccountRecord>> {
        let Some(bytes) = self.slots.read(account, Slot::Record)? else {
            return Ok(None);
        };
        let record: CodexAccountRecord = serde_json::from_slice(&bytes)
            .map_err(|_| CodexRecordError::Corrupt(account.to_string()))?;
        if record.schema != RECORD_SCHEMA {
            return Err(CodexRecordError::UnsupportedSchema(record.schema));
        }
        Ok(Some(record))
    }

    fn write_record(&self, record: &CodexAccountRecord) -> Result<()> {
        let bytes = serde_json::to_vec(record)?;
        self.slots.write(&record.account, Slot::Record, &bytes)
    }

    fn read_pending(&self, account: &str) -> Result<Option<PendingCodexRecord>> {
        let Some(bytes) = self.slots.read(account, Slot::Pending)? else {
            return Ok(None);
        };
        let pending: PendingCodexRecord = serde_json::from_slice(&bytes)
            .map_err(|_| CodexRecordError::Corrupt(account.to_string()))?;
        if pending.schema != PENDING_SCHEMA {
            return Err(CodexRecordError::UnsupportedSchema(pending.schema));
        }
        Ok(Some(pending))
    }

    fn write_pending(&self, account: &str, pending: &PendingCodexRecord) -> Result<()> {
        let bytes = serde_json::to_vec(pending)?;
        self.slots.write(account, Slot::Pending, &bytes)
    }

    fn remove_pending(&self, account: &str) -> Result<()> {
        self.slots.remove(account, Slot::Pending)
    }
}

/// Rejects a record that cannot be a usable custody entry.
fn validate_record(record: &CodexAccountRecord) -> Result<()> {
    let name = record.account.as_str();
    if record.account_id.trim().is_empty() {
        return Err(CodexRecordError::InvalidRecord(
            name.into(),
            "empty account id",
        ));
    }
    if record.tokens.id_token.trim().is_empty()
        || record.tokens.access_token.trim().is_empty()
        || record.tokens.refresh_token.trim().is_empty()
    {
        return Err(CodexRecordError::InvalidRecord(name.into(), "empty token"));
    }
    if record.refresh_family.trim().is_empty() {
        return Err(CodexRecordError::InvalidRecord(
            name.into(),
            "empty refresh family",
        ));
    }
    if record.authorised_refresher.trim().is_empty() {
        return Err(CodexRecordError::InvalidRecord(
            name.into(),
            "empty refresher",
        ));
    }
    Ok(())
}

/// Account names become file names, so they are restricted to a safe alphabet.
pub fn validate_account_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(CodexRecordError::InvalidAccountName(name.to_string()))
    }
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Writes `bytes` to a temporary sibling with mode 0600, syncs it, renames it
/// over `path`, and syncs the directory, so a crash leaves either the old or
/// the new file, never a torn one.
fn atomic_write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::sync::{Arc, Barrier};

    const HOST: &str = "high-mem-server";
    const ACCOUNT: &str = "codex-work";

    fn seal() -> PassphraseSeal {
        // Cheap KDF so the suite stays fast; the envelope format is the production one.
        PassphraseSeal::new(
            "test-passphrase",
            Some(KdfParams {
                salt: vec![7u8; 16],
                memory_kib: 8,
                iterations: 1,
                parallelism: 1,
            }),
        )
    }

    fn store(dir: &Path, host: &str) -> CodexRecordStore {
        CodexRecordStore::open_files(dir, seal(), host).unwrap()
    }

    fn record(refresher: &str, access: &str, refresh: &str) -> CodexAccountRecord {
        CodexAccountRecord {
            schema: RECORD_SCHEMA.into(),
            account: ACCOUNT.into(),
            account_id: "acct-123".into(),
            plan: Some("plus".into()),
            entitlement_checked_at: None,
            generation: 0,
            last_refresh: Utc.with_ymd_and_hms(2026, 10, 26, 9, 0, 0).unwrap(),
            access_expires_at: None,
            tokens: CodexTokens {
                id_token: "id.jwt.v1".into(),
                access_token: access.into(),
                refresh_token: refresh.into(),
            },
            state: CodexAccountState::Healthy,
            refresh_family: "family-1".into(),
            authorised_refresher: refresher.into(),
        }
    }

    #[test]
    fn create_then_load_round_trips_at_generation_one() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path(), HOST);
        let created = s.create(record(HOST, "at-1", "rt-1")).unwrap();
        assert_eq!(created.generation, 1);
        let loaded = s.load(ACCOUNT).unwrap().expect("record present");
        assert_eq!(loaded, created);
        assert_eq!(loaded.tokens.refresh_token, "rt-1");
    }

    #[test]
    fn load_of_missing_account_is_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(store(dir.path(), HOST).load(ACCOUNT).unwrap().is_none());
    }

    #[test]
    fn create_refuses_existing_account() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path(), HOST);
        s.create(record(HOST, "at-1", "rt-1")).unwrap();
        let err = s.create(record(HOST, "at-2", "rt-2")).unwrap_err();
        assert!(matches!(err, CodexRecordError::AlreadyExists(_)), "{err}");
    }

    #[test]
    fn create_requires_this_host_as_refresher() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path(), "laptop");
        let err = s.create(record(HOST, "at-1", "rt-1")).unwrap_err();
        assert!(
            matches!(err, CodexRecordError::NotAuthorisedRefresher { .. }),
            "{err}"
        );
        assert!(s.load(ACCOUNT).unwrap().is_none());
    }

    #[test]
    fn commit_advances_generation_and_keeps_identity() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path(), HOST);
        s.create(record(HOST, "at-1", "rt-1")).unwrap();
        let mut next = record(HOST, "at-2", "rt-2");
        next.account_id = "acct-123".into();
        next.authorised_refresher = "someone-else".into();
        next.refresh_family = "family-hijack".into();
        let committed = s.commit(ACCOUNT, 1, next).unwrap();
        assert_eq!(committed.generation, 2);
        assert_eq!(committed.tokens.refresh_token, "rt-2");
        assert_eq!(committed.authorised_refresher, HOST);
        assert_eq!(committed.refresh_family, "family-1");
        assert_eq!(s.load(ACCOUNT).unwrap().unwrap(), committed);
    }

    #[test]
    fn commit_on_stale_generation_is_refused_and_leaves_record_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path(), HOST);
        let created = s.create(record(HOST, "at-1", "rt-1")).unwrap();
        s.commit(ACCOUNT, 1, record(HOST, "at-2", "rt-2")).unwrap();
        let err = s.commit(ACCOUNT, 1, record(HOST, "at-3", "rt-3")).unwrap_err();
        match err {
            CodexRecordError::GenerationConflict {
                expected, found, ..
            } => {
                assert_eq!((expected, found), (1, 2));
            }
            other => panic!("expected generation conflict, got {other}"),
        }
        assert_eq!(
            s.load(ACCOUNT).unwrap().unwrap().tokens.refresh_token,
            "rt-2"
        );
        assert_eq!(created.generation, 1);
    }

    #[test]
    fn commit_refuses_account_id_change() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path(), HOST);
        s.create(record(HOST, "at-1", "rt-1")).unwrap();
        let mut next = record(HOST, "at-2", "rt-2");
        next.account_id = "acct-other".into();
        let err = s.commit(ACCOUNT, 1, next).unwrap_err();
        assert!(
            matches!(err, CodexRecordError::AccountIdChanged { .. }),
            "{err}"
        );
        assert_eq!(s.load(ACCOUNT).unwrap().unwrap().generation, 1);
    }

    #[test]
    fn non_refresher_cannot_commit_or_stage() {
        let dir = tempfile::tempdir().unwrap();
        store(dir.path(), HOST).create(record(HOST, "at-1", "rt-1")).unwrap();
        let replica = store(dir.path(), "laptop");
        let err = replica.commit(ACCOUNT, 1, record("laptop", "at-2", "rt-2")).unwrap_err();
        assert!(
            matches!(err, CodexRecordError::NotAuthorisedRefresher { .. }),
            "{err}"
        );
        let err = replica.stage_pending(ACCOUNT, 1, record("laptop", "at-2", "rt-2")).unwrap_err();
        assert!(
            matches!(err, CodexRecordError::NotAuthorisedRefresher { .. }),
            "{err}"
        );
        assert_eq!(replica.load(ACCOUNT).unwrap().unwrap().generation, 1);
        assert_eq!(
            replica.recover_pending(ACCOUNT).unwrap(),
            PendingOutcome::None
        );
    }

    #[test]
    fn replica_reads_what_the_refresher_wrote() {
        let dir = tempfile::tempdir().unwrap();
        let refresher = store(dir.path(), HOST);
        refresher.create(record(HOST, "at-1", "rt-1")).unwrap();
        refresher.commit(ACCOUNT, 1, record(HOST, "at-2", "rt-2")).unwrap();
        let replica = store(dir.path(), "laptop");
        let seen = replica.load(ACCOUNT).unwrap().unwrap();
        assert_eq!(seen.generation, 2);
        assert_eq!(seen.tokens.access_token, "at-2");
    }

    #[test]
    fn stage_then_crash_then_recover_applies_exactly_once() {
        let dir = tempfile::tempdir().unwrap();
        {
            let s = store(dir.path(), HOST);
            s.create(record(HOST, "at-1", "rt-1")).unwrap();
            s.stage_pending(ACCOUNT, 1, record(HOST, "at-2", "rt-2")).unwrap();
            // Dropped here: the process "dies" before any commit.
        }
        let restarted = store(dir.path(), HOST);
        assert_eq!(restarted.load(ACCOUNT).unwrap().unwrap().generation, 1);
        assert_eq!(
            restarted.recover_pending(ACCOUNT).unwrap(),
            PendingOutcome::Applied(2)
        );
        let applied = restarted.load(ACCOUNT).unwrap().unwrap();
        assert_eq!(applied.generation, 2);
        assert_eq!(applied.tokens.refresh_token, "rt-2");
        assert_eq!(
            restarted.recover_pending(ACCOUNT).unwrap(),
            PendingOutcome::None
        );
    }

    #[test]
    fn crash_after_commit_but_before_pending_removal_discards_the_stale_pending() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path(), HOST);
        s.create(record(HOST, "at-1", "rt-1")).unwrap();
        s.stage_pending(ACCOUNT, 1, record(HOST, "at-2", "rt-2")).unwrap();
        // Simulate the commit landing while the pending record survived.
        s.commit(ACCOUNT, 1, record(HOST, "at-2", "rt-2")).unwrap();
        assert_eq!(
            s.recover_pending(ACCOUNT).unwrap(),
            PendingOutcome::Discarded
        );
        let current = s.load(ACCOUNT).unwrap().unwrap();
        assert_eq!(
            current.generation, 2,
            "stale pending must not bump the generation again"
        );
        assert_eq!(s.recover_pending(ACCOUNT).unwrap(), PendingOutcome::None);
    }

    #[test]
    fn stage_refuses_a_second_pending_record() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path(), HOST);
        s.create(record(HOST, "at-1", "rt-1")).unwrap();
        s.stage_pending(ACCOUNT, 1, record(HOST, "at-2", "rt-2")).unwrap();
        let err = s.stage_pending(ACCOUNT, 1, record(HOST, "at-3", "rt-3")).unwrap_err();
        assert!(matches!(err, CodexRecordError::PendingExists(_)), "{err}");
    }

    #[test]
    fn concurrent_commits_on_the_same_generation_admit_exactly_one() {
        let dir = tempfile::tempdir().unwrap();
        store(dir.path(), HOST).create(record(HOST, "at-1", "rt-1")).unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let handles: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|tag| {
                let path = dir.path().to_path_buf();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let s = store(&path, HOST);
                    barrier.wait();
                    s.commit(ACCOUNT, 1, record(HOST, tag, &format!("rt-{tag}")))
                })
            })
            .collect();
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let wins = results.iter().filter(|r| r.is_ok()).count();
        let losses = results
            .iter()
            .filter(|r| matches!(r, Err(CodexRecordError::GenerationConflict { .. })))
            .count();
        assert_eq!((wins, losses), (1, 1), "exactly one writer may win");
        assert_eq!(
            store(dir.path(), HOST).load(ACCOUNT).unwrap().unwrap().generation,
            2
        );
    }

    #[test]
    fn record_on_disk_holds_no_plaintext_token() {
        let dir = tempfile::tempdir().unwrap();
        store(dir.path(), HOST)
            .create(record(HOST, "SECRET-ACCESS-VALUE", "SECRET-REFRESH-VALUE"))
            .unwrap();
        let on_disk = fs::read(dir.path().join(format!("{ACCOUNT}{RECORD_SUFFIX}"))).unwrap();
        let text = String::from_utf8_lossy(&on_disk);
        assert!(!text.contains("SECRET-ACCESS-VALUE"));
        assert!(!text.contains("SECRET-REFRESH-VALUE"));
        assert!(!text.contains("acct-123"));
    }

    #[test]
    fn wrong_passphrase_cannot_open_the_record() {
        let dir = tempfile::tempdir().unwrap();
        store(dir.path(), HOST).create(record(HOST, "at-1", "rt-1")).unwrap();
        let other = CodexRecordStore::open_files(
            dir.path(),
            PassphraseSeal::new("not-the-passphrase", None),
            HOST,
        )
        .unwrap();
        assert!(matches!(
            other.load(ACCOUNT),
            Err(CodexRecordError::Unseal(_))
        ));
    }

    #[test]
    fn debug_output_redacts_tokens_and_passphrase() {
        let rec = record(HOST, "SECRET-ACCESS-VALUE", "SECRET-REFRESH-VALUE");
        let shown = format!("{rec:?} {:?}", seal());
        assert!(!shown.contains("SECRET-ACCESS-VALUE"));
        assert!(!shown.contains("SECRET-REFRESH-VALUE"));
        assert!(!shown.contains("test-passphrase"));
        assert!(shown.contains("<redacted>"));
    }

    #[test]
    fn invalid_account_names_are_rejected() {
        for bad in ["", ".hidden", "a/b", "a b", &"x".repeat(65)] {
            assert!(
                validate_account_name(bad).is_err(),
                "{bad:?} should be rejected"
            );
        }
        assert!(validate_account_name("codex-work.2").is_ok());
    }

    #[test]
    fn incomplete_records_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path(), HOST);
        let mut rec = record(HOST, "at-1", "rt-1");
        rec.tokens.refresh_token = "  ".into();
        assert!(matches!(
            s.create(rec),
            Err(CodexRecordError::InvalidRecord(_, "empty token"))
        ));
    }
}
