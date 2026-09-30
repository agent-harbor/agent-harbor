// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! File-backed sandbox-job ledger (spec § Concepts "Ledger", rule R1).
//!
//! One JSON file per job, `<ledger_dir>/<job_id>.json`, replaced atomically
//! (write temp → fsync → rename → fsync dir) so a crash leaves either the old
//! or the new record, never a torn one. The per-job artefacts (logs, owned
//! working directory) live in `<ledger_dir>/<job_id>/`.
//!
//! v1 deliberately keeps the ledger out of the daemon SQLite DB: AH6 moves it
//! into the DB under `ah gc`. The record format is versioned for that
//! migration.

use std::path::{Path, PathBuf};

use ah_rest_api_contract::sandbox_jobs::SandboxJob;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Current on-disk record version.
pub const LEDGER_RECORD_VERSION: u32 = 1;

/// A ledger entry: the public job plus the server-private fields that must
/// never be serialized to clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LedgerRecord {
    pub version: u32,
    /// Owning tenant (org id).
    pub tenant: String,
    /// `Idempotency-Key` the job was created with, if any.
    pub idempotency_key: Option<String>,
    /// Whether the working directory was created by the server (and must be
    /// deleted on teardown) rather than supplied by the caller.
    pub owns_working_directory: bool,
    /// Resolved working directory.
    pub working_directory: PathBuf,
    /// Substrate-specific teardown payload (the decoded cleanup token body).
    pub cleanup_payload: serde_json::Value,
    pub job: SandboxJob,
}

/// Directory-of-files ledger.
#[derive(Debug, Clone)]
pub struct Ledger {
    dir: PathBuf,
}

impl Ledger {
    /// Open (creating if needed, mode 0700) a ledger directory.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("creating sandbox-job ledger dir {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                .with_context(|| format!("restricting ledger dir {}", dir.display()))?;
        }
        Ok(Self { dir })
    }

    /// Root directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn record_path(&self, job_id: &str) -> PathBuf {
        self.dir.join(format!("{job_id}.json"))
    }

    /// Per-job artefact directory (logs, owned working dir).
    pub fn job_dir(&self, job_id: &str) -> PathBuf {
        self.dir.join(job_id)
    }

    /// Durably write (create or replace) a record.
    pub fn write(&self, record: &LedgerRecord) -> Result<()> {
        use std::io::Write as _;
        let path = self.record_path(&record.job.id);
        let tmp = self.dir.join(format!(".{}.json.tmp", record.job.id));
        let bytes = serde_json::to_vec_pretty(record).context("serializing ledger record")?;
        {
            let mut f = std::fs::File::create(&tmp)
                .with_context(|| format!("creating {}", tmp.display()))?;
            f.write_all(&bytes)?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &path)
            .with_context(|| format!("committing ledger record {}", path.display()))?;
        // Make the rename itself durable.
        #[cfg(unix)]
        if let Ok(d) = std::fs::File::open(&self.dir) {
            let _ = d.sync_all();
        }
        Ok(())
    }

    /// Remove a record and its artefact directory (tombstone expiry).
    pub fn remove(&self, job_id: &str) -> Result<()> {
        match std::fs::remove_file(self.record_path(job_id)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).context("removing ledger record"),
        }
        remove_dir_all_if_exists(&self.job_dir(job_id))
    }

    /// Load every record. Unreadable/corrupt files are skipped with a warning
    /// (they cannot be reconciled, and refusing to start would strand every
    /// other job's cleanup).
    pub fn load_all(&self) -> Result<Vec<LedgerRecord>> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&self.dir)
            .with_context(|| format!("reading ledger dir {}", self.dir.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            let is_record = path.extension().is_some_and(|e| e == "json")
                && !path.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'));
            if !is_record {
                continue;
            }
            match std::fs::read(&path)
                .map_err(anyhow::Error::from)
                .and_then(|b| serde_json::from_slice::<LedgerRecord>(&b).map_err(Into::into))
            {
                Ok(rec) => out.push(rec),
                Err(e) => tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "skipping unreadable sandbox-job ledger record"
                ),
            }
        }
        Ok(out)
    }
}

/// `remove_dir_all` that treats a missing directory as success (R7).
pub fn remove_dir_all_if_exists(path: &Path) -> Result<()> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
    }
}
