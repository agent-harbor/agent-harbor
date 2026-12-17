// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The current-project lock.
//!
//! Every agy CLI of one login shares one *current project*: switching it in
//! one instance moves every other instance's view (Track G, Pilot 2, m4,
//! 2026-12-16: a second instance switched the first one's project; the
//! remote run went on and pushed). A setup script written, or a prompt sent,
//! while another instance switches lands in the wrong project. So every
//! Agent Harbor call that selects a project holds this lock, an exclusive
//! `flock(2)` on one file beside agy's own state, from the switch until its
//! CLI has exited. The holder writes who it is into the file, so a waiter
//! that gives up names it.
//!
//! The lock serializes Agent Harbor's own agy calls (every process, every
//! thread). An agy someone runs by hand does not take it; the driver
//! therefore also checks agy's footer before it acts (`driver` module).

use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fs2::FileExt;

/// The lock file's name, in agy's state directory (`~/.gemini`).
pub const LOCK_FILE: &str = "ah-agy-current-project.lock";

/// A held lock; released when dropped (closing the file releases the
/// `flock`).
#[derive(Debug)]
pub struct ProjectLock {
    file: File,
    path: PathBuf,
}

/// Why the lock was not taken.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LockError {
    /// Another call held it for the whole wait.
    #[error(
        "another Agent Harbor agy call holds the current-project lock {path} ({holder}); \
         agy CLIs share one current project, so calls run one at a time. Waited {waited_s} s"
    )]
    Busy {
        /// The lock file.
        path: PathBuf,
        /// What the holder wrote (pid, operation, project).
        holder: String,
        /// How long this call waited.
        waited_s: u64,
    },
    /// The file could not be opened.
    #[error("the current-project lock {path}: {reason}")]
    Io {
        /// The lock file.
        path: PathBuf,
        /// Why.
        reason: String,
    },
}

impl ProjectLock {
    /// Take the lock at `path`, waiting at most `wait`; then record
    /// `holder` in it.
    pub fn acquire(path: &Path, holder: &str, wait: Duration) -> Result<Self, LockError> {
        let io = |e: std::io::Error| LockError::Io {
            path: path.to_path_buf(),
            reason: e.to_string(),
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(io)?;
        }
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(io)?;
        let start = Instant::now();
        loop {
            match FileExt::try_lock_exclusive(&file) {
                Ok(()) => break,
                Err(e) if e.kind() == fs2::lock_contended_error().kind() => {
                    if start.elapsed() >= wait {
                        let mut holder = String::new();
                        let _ = file.read_to_string(&mut holder);
                        return Err(LockError::Busy {
                            path: path.to_path_buf(),
                            holder: holder.trim().to_string(),
                            waited_s: start.elapsed().as_secs(),
                        });
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) => return Err(io(e)),
            }
        }
        file.set_len(0).map_err(io)?;
        file.seek(SeekFrom::Start(0)).map_err(io)?;
        writeln!(file, "pid {} {holder}", std::process::id()).map_err(io)?;
        Ok(Self {
            file,
            path: path.to_path_buf(),
        })
    }

    /// The lock file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ProjectLock {
    fn drop(&mut self) {
        // The holder line goes with the lock; closing releases it anyway.
        let _ = self.file.set_len(0);
        let _ = FileExt::unlock(&self.file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_holder_waits_and_names_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LOCK_FILE);
        let first = ProjectLock::acquire(&path, "apply project alpha", Duration::ZERO).unwrap();
        let err =
            ProjectLock::acquire(&path, "launch beta", Duration::from_millis(300)).unwrap_err();
        match &err {
            LockError::Busy { holder, .. } => {
                assert!(holder.contains("apply project alpha"), "{holder}");
                assert!(holder.contains(&std::process::id().to_string()), "{holder}");
            }
            other => panic!("{other:?}"),
        }
        assert!(
            err.to_string().contains("share one current project"),
            "{err}"
        );
        drop(first);
        let second = ProjectLock::acquire(&path, "launch beta", Duration::ZERO).unwrap();
        assert!(std::fs::read_to_string(second.path()).unwrap().contains("launch beta"));
    }
}
