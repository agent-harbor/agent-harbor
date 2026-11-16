// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Agent Browser Profile lock: a small JSON file at
//! `<profile-root>/.ah-browser.lock` naming the live process that holds the
//! profile, shared by `ah browser` (which holds it for an instance's
//! lifetime) and the forwarding-setup window of `ah credentials
//! email-forwarding setup --browser-profile` (which holds it for the run;
//! `specs/Email-Login-Link-Forwarding.md` § 4, "Profile").
//!
//! The file is published complete: its content is written to a private
//! temporary file, which is then hard-linked to the lock's name. The link fails
//! when the name exists, so exactly one process wins, and no reader ever finds
//! the lock empty. (A lock created empty and written afterwards was taken for
//! stale by a peer that read it in between, which then removed it and took the
//! profile too.) A lock whose holder is no longer alive (same pid *and* start
//! time), or that cannot be read as a lock, is stale and is replaced.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use ah_automation_sessions::{ProcessRef, read_process_info};
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

/// The lock file's name under a profile root.
pub(crate) const PROFILE_LOCK_FILE: &str = ".ah-browser.lock";

/// The lock file's content.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BrowserProfileLock {
    /// The holder's instance id (`b-…` for `ah browser`, `forwarding-setup-…`
    /// for a setup run).
    pub(crate) instance_id: String,
    /// The holder's pid.
    pub(crate) pid: u32,
    /// The holder's process start time (guards against pid reuse).
    pub(crate) pid_start_time: u64,
    /// The profile name.
    pub(crate) profile: String,
}

/// A held lock; dropping it removes the file if it is still ours.
#[derive(Debug)]
pub(crate) struct ReservedProfileLock {
    path: PathBuf,
    instance_id: String,
}

impl ReservedProfileLock {
    /// The lock file.
    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ReservedProfileLock {
    fn drop(&mut self) {
        remove_lock_if_matches(&self.path, &self.instance_id);
    }
}

/// Why a lock was not acquired.
#[derive(Debug)]
pub(crate) enum ProfileLockError {
    /// A live process holds the profile.
    Held(BrowserProfileLock),
    /// The lock file could not be created or read.
    Io(anyhow::Error),
}

impl std::fmt::Display for ProfileLockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Held(lock) => write!(
                f,
                "browser profile '{}' is in use by {} (pid {})",
                lock.profile, lock.instance_id, lock.pid
            ),
            Self::Io(error) => write!(f, "{error:#}"),
        }
    }
}

impl std::error::Error for ProfileLockError {}

/// The current process, as a lock holder.
pub(crate) fn self_process_ref() -> Result<ProcessRef> {
    let pid = std::process::id();
    let info = read_process_info(pid)?.ok_or_else(|| anyhow!("current process is not visible"))?;
    Ok(ProcessRef {
        pid: info.pid,
        start_time: info.start_time,
    })
}

/// Take the lock at `lock_path` for `instance_id`, replacing a stale one;
/// [`ProfileLockError::Held`] when a live process holds it.
pub(crate) fn try_acquire_profile_lock(
    lock_path: &Path,
    instance_id: &str,
    profile: &str,
) -> std::result::Result<ReservedProfileLock, ProfileLockError> {
    // A stale lock is removed and the creation retried; bound the retries so
    // a racing peer cannot keep this loop alive.
    for _ in 0..16 {
        let self_info = self_process_ref().map_err(ProfileLockError::Io)?;
        let lock = BrowserProfileLock {
            instance_id: instance_id.to_string(),
            pid: self_info.pid,
            pid_start_time: self_info.start_time,
            profile: profile.to_string(),
        };
        let serialized =
            serde_json::to_vec_pretty(&lock).map_err(|e| ProfileLockError::Io(e.into()))?;
        match publish_new_lock(lock_path, &lock, &serialized) {
            Ok(()) => {
                return Ok(ReservedProfileLock {
                    path: lock_path.to_path_buf(),
                    instance_id: instance_id.to_string(),
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                match read_profile_lock(lock_path) {
                    Ok(existing)
                        if ah_automation_sessions::process_alive(ProcessRef {
                            pid: existing.pid,
                            start_time: existing.pid_start_time,
                        }) =>
                    {
                        return Err(ProfileLockError::Held(existing));
                    }
                    _ => {
                        let _ = fs::remove_file(lock_path);
                    }
                }
            }
            Err(err) => {
                return Err(ProfileLockError::Io(
                    anyhow::Error::new(err).context(format!("creating {}", lock_path.display())),
                ));
            }
        }
    }
    Err(ProfileLockError::Io(anyhow!(
        "could not take {} (it keeps changing)",
        lock_path.display()
    )))
}

/// Create the lock at `path` holding `body`, failing with `AlreadyExists` when
/// it exists. The content is written to a temporary file first and then linked
/// to `path` (link(2) does not replace an existing name), so the lock is never
/// visible without its content. Where hard links are not supported, it falls
/// back to `O_CREAT | O_EXCL` and a write.
fn publish_new_lock(path: &Path, lock: &BrowserProfileLock, body: &[u8]) -> std::io::Result<()> {
    let tmp_path = profile_lock_tmp_path(path, lock);
    let written = (|| {
        let mut file =
            OpenOptions::new().write(true).create(true).truncate(true).open(&tmp_path)?;
        file.write_all(body)?;
        file.sync_all()
    })();
    let linked = written.and_then(|()| fs::hard_link(&tmp_path, path));
    let _ = fs::remove_file(&tmp_path);
    match linked {
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::Unsupported | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
            file.write_all(body)
        }
        other => other,
    }
}

/// Replace the lock's content atomically (write a temporary file, rename).
pub(crate) fn rewrite_profile_lock(path: &Path, lock: &BrowserProfileLock) -> Result<()> {
    let tmp_path = profile_lock_tmp_path(path, lock);
    let body = serde_json::to_vec_pretty(lock)?;
    let mut file =
        fs::File::create(&tmp_path).with_context(|| format!("creating {}", tmp_path.display()))?;
    file.write_all(&body)
        .with_context(|| format!("writing {}", tmp_path.display()))?;
    drop(file);
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err)
            .with_context(|| format!("renaming {} to {}", tmp_path.display(), path.display()));
    }
    Ok(())
}

fn profile_lock_tmp_path(path: &Path, lock: &BrowserProfileLock) -> PathBuf {
    let lock_name = path.file_name().and_then(|name| name.to_str()).unwrap_or(PROFILE_LOCK_FILE);
    let instance_id = lock
        .instance_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    path.with_file_name(format!(".{lock_name}.{}.{}.tmp", lock.pid, instance_id))
}

/// Read the lock at `path`.
pub(crate) fn read_profile_lock(path: &Path) -> Result<BrowserProfileLock> {
    let mut file = fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut body = String::new();
    file.read_to_string(&mut body)
        .with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&body).with_context(|| format!("parsing {}", path.display()))
}

/// Remove the lock at `path` if `instance_id` holds it.
pub(crate) fn remove_lock_if_matches(path: &Path, instance_id: &str) {
    if let Ok(lock) = read_profile_lock(path) {
        if lock.instance_id == instance_id {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn one_holder_at_a_time_and_stale_locks_are_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROFILE_LOCK_FILE);
        let held = try_acquire_profile_lock(&path, "first", "work").expect("free");
        // This process is alive, so a second taker is refused.
        match try_acquire_profile_lock(&path, "second", "work") {
            Err(ProfileLockError::Held(lock)) => assert_eq!(lock.instance_id, "first"),
            other => panic!("expected Held, got {other:?}"),
        }
        drop(held);
        assert!(!path.exists(), "dropping the lock removes it");
        // A lock left by a dead process is stale.
        std::fs::write(
            &path,
            serde_json::to_vec(&BrowserProfileLock {
                instance_id: "dead".into(),
                pid: u32::MAX - 1,
                pid_start_time: 1,
                profile: "work".into(),
            })
            .unwrap(),
        )
        .unwrap();
        let taken = try_acquire_profile_lock(&path, "third", "work").expect("stale replaced");
        assert_eq!(
            read_profile_lock(taken.path()).unwrap().instance_id,
            "third"
        );
    }

    /// A peer never finds the lock without its holder. While one thread takes and
    /// releases the lock over and over, another reads it whenever it exists: every
    /// read must parse and name the holder. With a lock created empty and written
    /// afterwards, the reader finds it empty, which is when a peer took it for
    /// stale and removed it.
    #[test]
    #[serial_test::parallel(env)]
    fn a_lock_is_never_visible_without_its_holder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROFILE_LOCK_FILE);
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reader = {
            let (path, stop) = (path.clone(), stop.clone());
            std::thread::spawn(move || {
                let (mut seen, mut torn) = (0u32, Vec::new());
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let Ok(body) = std::fs::read(&path) else {
                        continue;
                    };
                    seen += 1;
                    if serde_json::from_slice::<BrowserProfileLock>(&body).is_err() {
                        torn.push(body.len());
                    }
                }
                (seen, torn)
            })
        };
        for round in 0..3000 {
            let lock = try_acquire_profile_lock(&path, &format!("holder-{round}"), "work")
                .expect("the lock is free between rounds");
            drop(lock);
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let (seen, torn) = reader.join().unwrap();
        assert!(
            seen > 0,
            "vacuity guard: the reader saw the lock at least once"
        );
        assert!(
            torn.is_empty(),
            "the reader found the lock incomplete {} times of {seen}",
            torn.len()
        );
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert!(
            leftovers.is_empty(),
            "no temporary file is left: {leftovers:?}"
        );
    }

    /// A lock that exists is not replaced by a new one, and keeps its content.
    #[test]
    #[serial_test::parallel(env)]
    fn publishing_over_an_existing_lock_fails_and_leaves_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROFILE_LOCK_FILE);
        std::fs::write(&path, b"held").unwrap();
        let lock = BrowserProfileLock {
            instance_id: "second".into(),
            pid: std::process::id(),
            pid_start_time: 1,
            profile: "work".into(),
        };
        let error = publish_new_lock(&path, &lock, b"{}").expect_err("an existing lock stays");
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"held");
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "no temporary file is left"
        );
    }
}
