// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The proposal ledger: the server-owned, authoritative record of every held
//! write-gated call.
//!
//! One JSON file per proposal, `<dir>/<id>.json`, in a directory the server
//! owns (outside any workspace, so the requesting agent cannot edit what will
//! run: see the module docs of [`super`]). Writes are atomic (a temporary file
//! renamed into place, then the directory itself synced, so a renamed entry is
//! durable before the caller acts on it) and every read-modify-write runs under
//! an exclusive advisory lock on `<dir>/<id>.lock`, so two approvals of one
//! proposal serialize: the second reads the first's decision. The lock is the
//! [`fs2`] one the extension store already uses, held only for the length of
//! the closure the caller passes ([`ProposalLedger::update`]).
//!
//! # Who creates the directory
//!
//! Only its owner, before any sandboxed session can exist:
//! [`ProposalLedger::initialize`] (the daemon at startup, and every launcher
//! before it builds any sandbox, with or without a connector:
//! `ah_cli::sandbox::create_sandbox`) creates the directory owner-only and the
//! approver credential inside it. A sandbox hides Agent Harbor state by
//! covering the paths that **exist** when it starts, so a ledger created
//! later, by a request the agent itself made or by a workload that could
//! write the state root, would be visible to that agent together with the
//! credential in it. As a backstop, the Linux sandbox itself creates the
//! empty directory before it forks
//! (`ah_domain_types::agent_harbor_state::ensure_connector_proposals_dir`).
//!
//! [`ProposalLedger::initialize`] adopts a credential it finds: a daemon
//! restart must keep the credential it wrote, and on disk that one cannot be
//! told from one another process of the same user wrote. Creating the ledger
//! before any sandbox starts is what keeps a workload from being that process.
//! [`ProposalLedger::open`], which request handling uses, therefore never
//! creates anything, and refuses a directory that is a symbolic link, is not
//! owned by this process's user, or is accessible to other users.
//!
//! # The approver credential
//!
//! `approver.token` ([`APPROVER_TOKEN_FILE`]) holds 244 random bits. Deciding a
//! proposal as the unauthenticated local owner needs it
//! (`specs/Department-SaaS-Connectors.md` §"Approval Proposals", "Who may
//! decide"): the requesting agent reaches the same API unauthenticated, so the
//! credential, readable only by the owner's own processes outside a sandbox, is
//! what tells the two apart. [`ProposalLedger::initialize`] alone creates it
//! (never overwriting one); [`ProposalLedger::approver_token`] only reads it.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use fs2::FileExt;

use super::{PROPOSAL_SCHEMA, ProposalRecord, is_proposal_id};

/// The file, in the ledger directory, holding the approver credential.
pub const APPROVER_TOKEN_FILE: &str = "approver.token";

/// Why a ledger operation failed.
#[derive(Debug, thiserror::Error)]
pub enum LedgerError {
    /// The id is not a proposal id.
    #[error("'{0}' is not a proposal id")]
    InvalidId(String),
    /// No such proposal.
    #[error("proposal {0} does not exist")]
    NotFound(String),
    /// A proposal with this id exists.
    #[error("proposal {0} already exists")]
    Exists(String),
    /// The record on disk is not a valid proposal record for its name.
    #[error("the ledger entry for {id} is not a valid proposal record: {reason}")]
    Corrupt {
        /// The entry.
        id: String,
        /// Why.
        reason: String,
    },
    /// The ledger directory does not exist: its owner never initialized it.
    #[error(
        "the proposal ledger {} does not exist; the daemon creates it when it starts, so \
         restart the daemon",
        .0.display()
    )]
    NotInitialized(PathBuf),
    /// The ledger directory (or the credential in it) is not private to this
    /// user, so what it holds cannot be trusted.
    #[error("refusing the proposal ledger at {}: {reason}", path.display())]
    Unsafe {
        /// The offending path.
        path: PathBuf,
        /// Why.
        reason: String,
    },
    /// The filesystem refused.
    #[error("the proposal ledger at {} failed: {source}", path.display())]
    Io {
        /// The ledger directory.
        path: PathBuf,
        /// The error.
        source: std::io::Error,
    },
}

/// The ledger directory.
#[derive(Clone, Debug)]
pub struct ProposalLedger {
    dir: PathBuf,
}

impl ProposalLedger {
    /// Create the ledger directory at `dir` (owner-only) when it does not
    /// exist, then open it as [`Self::open`] does. An existing directory this
    /// user owns that grants group or other permissions is narrowed to the
    /// owner first.
    ///
    /// For the ledger's owner only: request handling uses [`Self::open`],
    /// which never creates (the module docs say why).
    pub fn create(dir: impl Into<PathBuf>) -> Result<Self, LedgerError> {
        let dir = dir.into();
        let io = |source| LedgerError::Io {
            path: dir.clone(),
            source,
        };
        match fs::symlink_metadata(&dir) {
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if let Some(parent) = dir.parent() {
                    fs::create_dir_all(parent).map_err(io)?;
                }
                let mut builder = fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(0o700);
                }
                match builder.create(&dir) {
                    // Another process created it first: validated below.
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(err) => return Err(io(err)),
                }
            }
            Err(err) => return Err(io(err)),
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let metadata = fs::symlink_metadata(&dir).map_err(io)?;
            if metadata.is_dir() && metadata.uid() == current_uid() && metadata.mode() & 0o077 != 0
            {
                fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(io)?;
            }
        }
        Self::open(dir)
    }

    /// Create the ledger and its approver credential when either is missing,
    /// and return the opened ledger: the owner's step that must run before
    /// any sandboxed session can start (the module docs say why).
    pub fn initialize(dir: impl Into<PathBuf>) -> Result<Self, LedgerError> {
        let ledger = Self::create(dir)?;
        ledger.ensure_approver_token()?;
        Ok(ledger)
    }

    /// Open the existing ledger at `dir`. Never creates it: a missing
    /// directory is [`LedgerError::NotInitialized`]. Refuses
    /// ([`LedgerError::Unsafe`]) a directory that is a symbolic link, is not a
    /// directory, is owned by another user, or is accessible to group or other
    /// users.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, LedgerError> {
        let dir = dir.into();
        let metadata = match fs::symlink_metadata(&dir) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(LedgerError::NotInitialized(dir));
            }
            Err(source) => return Err(LedgerError::Io { path: dir, source }),
        };
        let refuse = |reason: String| LedgerError::Unsafe {
            path: dir.clone(),
            reason,
        };
        if metadata.file_type().is_symlink() {
            return Err(refuse("it is a symbolic link".to_string()));
        }
        if !metadata.is_dir() {
            return Err(refuse("it is not a directory".to_string()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let (owner, me) = (metadata.uid(), current_uid());
            if owner != me {
                return Err(refuse(format!(
                    "it is owned by uid {owner}, not by this process's user (uid {me})"
                )));
            }
            if metadata.mode() & 0o077 != 0 {
                return Err(refuse(format!(
                    "it is accessible to other users (mode {:o})",
                    metadata.mode() & 0o777
                )));
            }
        }
        Ok(Self { dir })
    }

    /// The ledger directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The approver credential, if the owner created one. Only reads: a
    /// missing credential is `Ok(None)` and is never created here.
    pub fn approver_token(&self) -> Result<Option<String>, LedgerError> {
        let path = self.dir.join(APPROVER_TOKEN_FILE);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => {
                return Err(LedgerError::Unsafe {
                    path,
                    reason: "the approver credential is not a regular file".to_string(),
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(self.io(err)),
        }
        let text = fs::read_to_string(&path).map_err(|err| self.io(err))?;
        let token = text.trim();
        Ok((!token.is_empty()).then(|| token.to_string()))
    }

    /// The approver credential, created (owner-only, published atomically,
    /// never overwritten) with 244 random bits when there is none.
    fn ensure_approver_token(&self) -> Result<String, LedgerError> {
        if let Some(token) = self.approver_token()? {
            return Ok(token);
        }
        // `Uuid::new_v4` draws 122 random bits from the OS random source.
        let fresh = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        // A named temporary file is created owner-only (0600 on Unix).
        let mut temporary =
            tempfile::NamedTempFile::new_in(&self.dir).map_err(|err| self.io(err))?;
        temporary.write_all(fresh.as_bytes()).map_err(|err| self.io(err))?;
        temporary.as_file().sync_all().map_err(|err| self.io(err))?;
        match temporary.persist_noclobber(self.dir.join(APPROVER_TOKEN_FILE)) {
            Ok(_) => {
                self.sync_dir()?;
                Ok(fresh)
            }
            // Another initializer won the race: its credential stands.
            Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => self
                .approver_token()?
                .ok_or_else(|| self.io(std::io::Error::other("the approver credential is empty"))),
            Err(err) => Err(self.io(err.error)),
        }
    }

    fn io(&self, source: std::io::Error) -> LedgerError {
        LedgerError::Io {
            path: self.dir.clone(),
            source,
        }
    }

    /// Make the directory's entries (a rename into it) durable.
    fn sync_dir(&self) -> Result<(), LedgerError> {
        #[cfg(unix)]
        {
            fs::File::open(&self.dir)
                .and_then(|dir| dir.sync_all())
                .map_err(|err| self.io(err))?;
        }
        Ok(())
    }

    fn entry(&self, id: &str) -> Result<PathBuf, LedgerError> {
        if !is_proposal_id(id) {
            return Err(LedgerError::InvalidId(id.to_string()));
        }
        Ok(self.dir.join(format!("{id}.json")))
    }

    fn write_atomic(
        &self,
        id: &str,
        record: &ProposalRecord,
        replace: bool,
    ) -> Result<(), LedgerError> {
        let path = self.entry(id)?;
        let bytes = serde_json::to_vec_pretty(record).map_err(|err| LedgerError::Corrupt {
            id: id.to_string(),
            reason: err.to_string(),
        })?;
        let mut temporary =
            tempfile::NamedTempFile::new_in(&self.dir).map_err(|err| self.io(err))?;
        temporary.write_all(&bytes).map_err(|err| self.io(err))?;
        temporary.as_file().sync_all().map_err(|err| self.io(err))?;
        if replace {
            temporary.persist(&path).map_err(|err| self.io(err.error))?;
        } else {
            temporary.persist_noclobber(&path).map_err(|err| {
                if err.error.kind() == std::io::ErrorKind::AlreadyExists {
                    LedgerError::Exists(id.to_string())
                } else {
                    self.io(err.error)
                }
            })?;
        }
        // The rename is durable only once the directory is: an execution claim
        // written here must survive a crash before the effect it claims is sent.
        self.sync_dir()
    }

    /// Record a new proposal; refuses an id that exists.
    pub fn insert(&self, record: &ProposalRecord) -> Result<(), LedgerError> {
        self.write_atomic(&record.id, record, false)
    }

    /// Read a proposal.
    pub fn get(&self, id: &str) -> Result<ProposalRecord, LedgerError> {
        let path = self.entry(id)?;
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(LedgerError::NotFound(id.to_string()));
            }
            Err(err) => return Err(self.io(err)),
        };
        let record: ProposalRecord =
            serde_json::from_slice(&bytes).map_err(|err| LedgerError::Corrupt {
                id: id.to_string(),
                reason: err.to_string(),
            })?;
        if record.schema != PROPOSAL_SCHEMA || record.id != id {
            return Err(LedgerError::Corrupt {
                id: id.to_string(),
                reason: "the entry's schema or id does not match its name".to_string(),
            });
        }
        Ok(record)
    }

    /// Every proposal, oldest first (ids sort by creation time). An entry that
    /// does not parse is reported, not skipped silently.
    pub fn list(&self) -> Result<Vec<Result<ProposalRecord, LedgerError>>, LedgerError> {
        let mut ids: Vec<String> = Vec::new();
        for entry in fs::read_dir(&self.dir).map_err(|err| self.io(err))? {
            let entry = entry.map_err(|err| self.io(err))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if let Some(id) = name.strip_suffix(".json") {
                if is_proposal_id(id) {
                    ids.push(id.to_string());
                }
            }
        }
        ids.sort();
        Ok(ids.iter().map(|id| self.get(id)).collect())
    }

    /// Read-modify-write one proposal under its exclusive lock.
    ///
    /// `change` receives the current record; if it returns `Ok`, the (possibly
    /// modified) record is written back atomically before the lock is
    /// released. If it returns `Err`, nothing is written. The outer `Result`
    /// is the ledger's own failure, the inner one `change`'s.
    pub fn update<T, E>(
        &self,
        id: &str,
        change: impl FnOnce(&mut ProposalRecord) -> Result<T, E>,
    ) -> Result<Result<T, E>, LedgerError> {
        // Validate the id before creating a lock file named after it.
        self.entry(id)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join(format!("{id}.lock")))
            .map_err(|err| self.io(err))?;
        lock.lock_exclusive().map_err(|err| self.io(err))?;
        let result = self.update_locked(id, change);
        // Dropping the handle releases the lock; unlock explicitly so a slow
        // close cannot extend the critical section.
        let _ = FileExt::unlock(&lock);
        result
    }

    fn update_locked<T, E>(
        &self,
        id: &str,
        change: impl FnOnce(&mut ProposalRecord) -> Result<T, E>,
    ) -> Result<Result<T, E>, LedgerError> {
        let mut record = self.get(id)?;
        match change(&mut record) {
            Ok(value) => {
                self.write_atomic(id, &record, true)?;
                Ok(Ok(value))
            }
            Err(err) => Ok(Err(err)),
        }
    }
}

/// This process's effective user id: the owner every ledger path must have.
#[cfg(unix)]
fn current_uid() -> u32 {
    nix::unistd::geteuid().as_raw()
}
