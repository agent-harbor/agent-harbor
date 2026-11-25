// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Private request files beside the daemon's PID file.
//!
//! Several hand-overs pass a small JSON document from one process to another
//! through a file next to the PID file: the launchd start request
//! (`crate::launchd_start`, `<pid file>.launchd-request`) and the in-place
//! hand-over's request, state and record (`crate::exec_handover`). Each is
//! honoured only when this user wrote it privately, so another local user, or
//! a link planted in its place, cannot steer the daemon:
//!
//! * it is written atomically (a temporary file created with `O_EXCL` and
//!   mode `0600`, renamed over the final name), optionally made durable
//!   (`fsync` of the file and of its directory) when a crash must not lose it;
//! * it is read without following a symlink (`O_NOFOLLOW`), and only when it is
//!   a regular file owned by this process's effective user and neither
//!   readable nor writable by anyone else ([`read_own_private_file`]);
//! * a request is honoured once and only while fresh
//!   ([`take_fresh_request`]): reading removes it, and one older than the
//!   window it was written for is dropped.
//!
//! The `open(2)` flags: <https://man7.org/linux/man-pages/man2/open.2.html>
//! (`O_NOFOLLOW` fails with `ELOOP` on a symlink).

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use tracing::warn;

/// The current time in Unix milliseconds, the clock every request carries.
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// `<file name of base><suffix>` in the directory of `base`.
pub fn sibling_path(base: &Path, suffix: &str) -> PathBuf {
    let mut name = base.file_name().map(|name| name.to_os_string()).unwrap_or_default();
    name.push(suffix);
    base.with_file_name(name)
}

/// Write `body` to `path` atomically, readable and writable by its owner only.
/// With `durable`, the file and the directory entry are flushed to stable
/// storage before this returns, so a crash right after cannot lose it.
///
/// # Errors
/// The directory cannot be created, or the file cannot be written or renamed.
pub fn write_private_file(path: &Path, body: &[u8], durable: bool) -> Result<()> {
    crate::paths::ensure_parent_dir(path)
        .with_context(|| format!("creating the directory of {}", path.display()))?;
    let mut tmp_name = path.file_name().map(|name| name.to_os_string()).unwrap_or_default();
    tmp_name.push(format!(".tmp-{}", std::process::id()));
    let tmp = path.with_file_name(tmp_name);
    {
        use std::io::Write as _;
        // A leftover temporary file of an earlier attempt of this pid is
        // replaced, never written through: `create_new` refuses an existing
        // path (a symlink included), so the mode below always applies.
        let _ = std::fs::remove_file(&tmp);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
        file.write_all(body).with_context(|| format!("writing {}", tmp.display()))?;
        if durable {
            file.sync_all().with_context(|| format!("flushing {}", tmp.display()))?;
        }
    }
    std::fs::rename(&tmp, path).with_context(|| format!("publishing {}", path.display()))?;
    if durable {
        if let Some(parent) = path.parent() {
            // The rename is durable once the directory is: fsync(2) of the
            // directory. Best effort where a directory cannot be opened.
            if let Ok(dir) = std::fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
    }
    Ok(())
}

/// Read the file the way [`write_private_file`] leaves it, or say why it is
/// not one: on Unix it must be a regular file (opened without following a
/// symlink), owned by this process's effective user and readable or writable
/// by nobody else (`0600`). A file another user could have written, or a link
/// planted in its place, is not honoured.
///
/// # Errors
/// An I/O error other than "it is a symlink" (`NotFound` included).
pub fn read_own_private_file(path: &Path) -> std::io::Result<Result<Vec<u8>, String>> {
    #[cfg(unix)]
    {
        // SAFETY: geteuid cannot fail and touches no memory.
        let euid = unsafe { libc::geteuid() };
        read_private_file_owned_by(path, euid)
    }
    #[cfg(not(unix))]
    {
        read_private_file_owned_by(path, 0)
    }
}

/// [`read_own_private_file`] with the expected owner given, so a test can
/// show that a file owned by another user is refused without being root.
#[doc(hidden)]
pub fn read_private_file_owned_by(
    path: &Path,
    owner_uid: u32,
) -> std::io::Result<Result<Vec<u8>, String>> {
    use std::io::Read as _;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // O_NONBLOCK: a FIFO planted under the name must not block the reader.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = match options.open(path) {
        Ok(file) => file,
        // ELOOP: the path is a symlink, which O_NOFOLLOW refuses.
        #[cfg(unix)]
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return Ok(Err("it is a symbolic link".to_string()));
        }
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Ok(Err("it is not a regular file".to_string()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if metadata.uid() != owner_uid {
            return Ok(Err(format!(
                "it is owned by uid {}, not by this user ({owner_uid})",
                metadata.uid()
            )));
        }
        if metadata.mode() & 0o077 != 0 {
            return Ok(Err(format!(
                "its mode {:o} lets other users read or write it",
                metadata.mode() & 0o777
            )));
        }
    }
    #[cfg(not(unix))]
    let _ = owner_uid;
    let mut body = Vec::new();
    file.read_to_end(&mut body)?;
    Ok(Ok(body))
}

/// Read, remove and decode the request at `path`. `None` when there is none,
/// it is not this user's own private file ([`read_own_private_file`]), it
/// does not decode, or `requested_at_ms` of it is more than `fresh_for` ago
/// (or in the future). Removing it first makes each request count once.
/// `what` names the request in the log.
pub fn take_fresh_request<T: DeserializeOwned>(
    path: &Path,
    fresh_for: Duration,
    requested_at_ms: impl Fn(&T) -> i64,
    what: &str,
) -> Option<T> {
    take_fresh_request_owned_by(path, None, fresh_for, requested_at_ms, what)
}

/// [`take_fresh_request`] with the expected owner given (`None`: this
/// process's effective user), for a test of the owner check.
#[doc(hidden)]
pub fn take_fresh_request_owned_by<T: DeserializeOwned>(
    path: &Path,
    owner_uid: Option<u32>,
    fresh_for: Duration,
    requested_at_ms: impl Fn(&T) -> i64,
    what: &str,
) -> Option<T> {
    let read = match owner_uid {
        Some(uid) => read_private_file_owned_by(path, uid),
        None => read_own_private_file(path),
    }
    .ok()?;
    if let Err(error) = std::fs::remove_file(path) {
        warn!(path = %path.display(), %error, what, "could not remove a consumed request");
    }
    let body = match read {
        Ok(body) => body,
        Err(reason) => {
            warn!(path = %path.display(), reason, what, "ignoring a request this user did not write privately");
            return None;
        }
    };
    let request: T = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(error) => {
            warn!(path = %path.display(), %error, what, "ignoring a request that does not decode");
            return None;
        }
    };
    let age_ms = now_ms().saturating_sub(requested_at_ms(&request));
    if age_ms < 0 || age_ms > fresh_for.as_millis() as i64 {
        warn!(path = %path.display(), age_ms, what, "ignoring a stale request");
        return None;
    }
    Some(request)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq)]
    struct Probe {
        at: i64,
    }

    /// The writer leaves an owner-only file that the reader honours once.
    #[test]
    fn a_private_file_is_owner_only_and_read_once_while_fresh() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("x.request");
        let body = serde_json::to_vec(&Probe { at: now_ms() }).expect("encode");
        write_private_file(&path, &body, true).expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{mode:o}");
        }
        let taken: Option<Probe> =
            take_fresh_request(&path, Duration::from_secs(5), |p: &Probe| p.at, "probe");
        assert!(taken.is_some());
        let again: Option<Probe> =
            take_fresh_request(&path, Duration::from_secs(5), |p: &Probe| p.at, "probe");
        assert!(again.is_none(), "a request counts once");
    }

    /// A file owned by another user is refused (and removed).
    #[cfg(unix)]
    #[test]
    fn a_request_owned_by_another_user_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("x.request");
        let body = serde_json::to_vec(&Probe { at: now_ms() }).expect("encode");
        write_private_file(&path, &body, false).expect("write");
        // SAFETY: geteuid cannot fail.
        let other = unsafe { libc::geteuid() }.wrapping_add(1);
        let refused = read_private_file_owned_by(&path, other).expect("read");
        assert!(refused.unwrap_err().contains("owned by uid"), "owner check");
        let taken: Option<Probe> = take_fresh_request_owned_by(
            &path,
            Some(other),
            Duration::from_secs(5),
            |p: &Probe| p.at,
            "probe",
        );
        assert!(taken.is_none());
        assert!(!path.exists(), "a refused request is removed");
    }
}
