// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable invocation keys.
//!
//! Every materialization runs under a key, and the preparer records what it
//! did under that key in its state directory before and after each step that
//! matters: started (with the staging directory), verified (with the checked
//! result), published. The record survives the preparer: a retry with the same
//! key — from the same process or after a restart — returns the published
//! result without invoking the materializer again, finishes a publication
//! that was interrupted after verification, or discards a staging directory a
//! killed attempt left behind and starts over. A key is bound to one plan and
//! one destination; reusing it for another is refused. An attempt holds the
//! key's lock ([`InvocationStore::lock`]) throughout, so concurrent preparers
//! with one key run one after the other: the later one finds the earlier one's
//! record.
//!
//! Records are written atomically (temporary file, `fsync`, `rename`, `fsync`
//! of the directory), so a crash leaves either the old record or the new one.

use crate::error::{ProjectMaterializerError as Error, Result};
use crate::protocol::MaterializeResult;
use serde::{Deserialize, Serialize};
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// A validated invocation key.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct InvocationKey(String);

impl InvocationKey {
    /// Validate `key`: 1-128 ASCII letters, digits, `.`, `_` or `-`, not
    /// starting with a punctuation character (it names a file).
    pub fn new(key: impl Into<String>) -> Result<Self> {
        let key = key.into();
        let mut chars = key.chars();
        let valid = chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
            && key.len() <= 128
            && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        if valid {
            Ok(Self(key))
        } else {
            Err(Error::InvalidInvocationKey(key))
        }
    }

    /// The key derived from a plan digest and a destination: the same
    /// command repeated is the same invocation.
    pub fn derived(plan_digest: &str, destination: &Path) -> Self {
        let material = format!("{plan_digest}\0{}", destination.display());
        let address = crate::canonical::sha256_address(material.as_bytes());
        let hex = address.trim_start_matches("sha256:");
        Self(format!("auto-{}", &hex[..32]))
    }

    /// The key text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for InvocationKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where an invocation got to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum InvocationState {
    /// The materializer was (or was about to be) started in `staging`.
    Started {
        /// The staging directory.
        staging: PathBuf,
    },
    /// The result was verified in `staging`; publication may not have
    /// happened yet.
    Verified {
        /// The staging directory.
        staging: PathBuf,
        /// The verified result.
        result: MaterializeResult,
    },
    /// The destination was published.
    Published {
        /// The published result.
        result: MaterializeResult,
    },
    /// The attempt failed; nothing was published.
    Failed {
        /// Why.
        reason: String,
    },
}

/// One key's record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvocationRecord {
    /// The key.
    pub key: String,
    /// The materializer ID.
    pub materializer: String,
    /// Content address of the authorized plan.
    pub plan_digest: String,
    /// The destination it publishes to.
    pub destination: PathBuf,
    /// Where it got to.
    #[serde(flatten)]
    pub state: InvocationState,
}

/// The records of one preparer state directory.
#[derive(Clone, Debug)]
pub struct InvocationStore {
    dir: PathBuf,
}

impl InvocationStore {
    /// The store under `state_dir`.
    pub fn new(state_dir: &Path) -> Self {
        Self {
            dir: state_dir.join("invocations"),
        }
    }

    fn path(&self, key: &InvocationKey) -> PathBuf {
        self.dir.join(format!("{}.json", key.as_str()))
    }

    /// The record of `key`, if any.
    pub fn load(&self, key: &InvocationKey) -> Result<Option<InvocationRecord>> {
        let path = self.path(key);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|e| Error::io("cannot parse invocation record", &path, e)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(Error::io("cannot read invocation record", &path, error)),
        }
    }

    /// Take the key's exclusive lock, waiting for another holder. The lock is
    /// an advisory lock on `<key>.lock` beside the record, released when the
    /// returned file is dropped (or its process dies), so two preparers — two
    /// processes, or two tasks of one — never run the same key at once: the
    /// second waits and then finds the first one's record.
    pub async fn lock(&self, key: &InvocationKey) -> Result<std::fs::File> {
        std::fs::create_dir_all(&self.dir).map_err(|e| Error::io("cannot create", &self.dir, e))?;
        let path = self.dir.join(format!("{}.lock", key.as_str()));
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| Error::io("cannot open the invocation lock", &path, e))?;
        tokio::task::spawn_blocking(move || file.lock().map(|()| file))
            .await
            .map_err(|e| Error::io("cannot wait for the invocation lock", &path, e))?
            .map_err(|e| Error::io("cannot take the invocation lock", &path, e))
    }

    /// Replace the record of `record.key` atomically and durably.
    pub fn save(&self, record: &InvocationRecord) -> Result<()> {
        std::fs::create_dir_all(&self.dir).map_err(|e| Error::io("cannot create", &self.dir, e))?;
        let key = InvocationKey::new(record.key.clone())?;
        let path = self.path(&key);
        let bytes = serde_json::to_vec_pretty(record).expect("invocation records serialize");
        write_durably(&path, &bytes)
    }
}

/// Write `bytes` to `path` so that a crash leaves either the old content or
/// the new: a sibling temporary file, `fsync`, `rename`, `fsync` of the
/// directory.
pub fn write_durably(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().ok_or_else(|| Error::io("no parent directory for", path, "-"))?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)
        .map_err(|e| Error::io("cannot create a temporary file in", dir, e))?;
    temp.write_all(bytes)
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|e| Error::io("cannot write", temp.path().to_path_buf(), e))?;
    temp.persist(path).map_err(|e| Error::io("cannot replace", path, e.error))?;
    sync_dir(dir)
}

/// `fsync` a directory, so a rename inside it is durable. A no-op where
/// directories cannot be opened for syncing (Windows).
pub fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(dir)
            .and_then(|handle| handle.sync_all())
            .map_err(|e| Error::io("cannot sync", dir, e))?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keys name files: separators, dots first and empty keys are refused.
    #[test]
    fn invocation_keys_are_file_safe() {
        for good in ["k", "run-1", "a.b_c-D9", &"x".repeat(128)] {
            assert!(InvocationKey::new(good).is_ok(), "{good}");
        }
        for bad in ["", ".hidden", "-x", "a/b", "..", "a b", &"x".repeat(129)] {
            assert!(InvocationKey::new(bad).is_err(), "{bad}");
        }
        let derived = InvocationKey::derived("sha256:00", Path::new("/w"));
        assert!(InvocationKey::new(derived.as_str()).is_ok());
        assert_ne!(
            derived,
            InvocationKey::derived("sha256:00", Path::new("/v"))
        );
    }

    /// A record round-trips through the store, and a second save replaces it.
    #[test]
    fn records_round_trip_and_replace() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = InvocationStore::new(dir.path());
        let key = InvocationKey::new("k1").expect("key");
        assert_eq!(store.load(&key).expect("load"), None);
        let mut record = InvocationRecord {
            key: "k1".to_string(),
            materializer: "m".to_string(),
            plan_digest: "sha256:1".to_string(),
            destination: PathBuf::from("/d"),
            state: InvocationState::Started {
                staging: PathBuf::from("/s"),
            },
        };
        store.save(&record).expect("save");
        assert_eq!(store.load(&key).expect("load").as_ref(), Some(&record));
        record.state = InvocationState::Failed {
            reason: "x".to_string(),
        };
        store.save(&record).expect("save again");
        assert_eq!(store.load(&key).expect("load"), Some(record));
    }
}
