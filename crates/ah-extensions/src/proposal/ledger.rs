// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The proposal ledger: the server-owned, authoritative record of every held
//! write-gated call.
//!
//! One JSON file per proposal, `<dir>/<id>.json`, in a directory the server
//! owns (outside any workspace, so the requesting agent cannot edit what will
//! run: see the module docs of [`super`]). Writes are atomic (a temporary file
//! renamed into place) and every read-modify-write runs under an exclusive
//! advisory lock on `<dir>/<id>.lock`, so two approvals of one proposal
//! serialize: the second reads the first's decision. The lock is the
//! [`fs2`] one the extension store already uses, held only for the length of
//! the closure the caller passes ([`ProposalLedger::update`]).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use fs2::FileExt;

use super::{PROPOSAL_SCHEMA, ProposalRecord, is_proposal_id};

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
    /// The filesystem refused.
    #[error("the proposal ledger at {path} failed: {source}")]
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
    /// Open (creating it, private to the user on Unix) the ledger at `dir`.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, LedgerError> {
        let dir = dir.into();
        let io = |source| LedgerError::Io {
            path: dir.clone(),
            source,
        };
        fs::create_dir_all(&dir).map_err(io)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(io)?;
        }
        Ok(Self { dir })
    }

    /// The ledger directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn io(&self, source: std::io::Error) -> LedgerError {
        LedgerError::Io {
            path: self.dir.clone(),
            source,
        }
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
        Ok(())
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
        // Validate (and fail NotFound) before creating a lock file.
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
