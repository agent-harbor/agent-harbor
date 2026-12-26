// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The directory a launch writes its capture artifacts, its relay's tunnel log
//! and its CA copy to (`specs/Remote-LLM-Proxy-Launch.md` § "The relay's tunnel
//! log (decision Q104)", and decision Q115 for the directories above it).
//!
//! By default it is `<root>/<agent>/<session>/` ([`default_out_dir`]), the
//! root on disk in the user's cache directory (LRC-AREQ8,
//! [`default_capture_root`]). The session directory was always made owner-only,
//! but the two above it were created with the process's umask, so on a
//! macOS device `request-capture/` and `request-capture/claude/` were
//! `drwxr-xr-x` and any local user could list the session ids under them.
//! [`create_private_dir_all`] creates every missing directory `0700`, and
//! tightens the existing ones of this user from `request-capture/` down to
//! the session's. `agent-harbor/` itself is left as it is: other features keep
//! their own directories under it, and listing it shows only their names.
//!
//! The launch's long-lived process holds its directory for the session's
//! whole life, with a BSD lock on Unix and an open handle that refuses
//! deletion on Windows ([`hold_launch_dir`]), so an age-based cleaner
//! (the `/tmp` cleaner where an operator moved the root there, or
//! [`remove_expired_session_dirs`]) does not delete the CA copy the agent's
//! trust variables name while the session still runs.
//!
//! A closed session's directory is removed once its last write is older
//! than the retention period (LRC-AREQ8, `llm-proxy.capture-retention-days`),
//! by the next launch ([`remove_expired_session_dirs`]).
//!
//! The process that creates the directory is not the one that holds it: the
//! launcher creates it and writes into it, and the proxy it then starts takes
//! the hold. The sweep therefore leaves a directory written since it measured
//! it. It does not look at one that no launch wrote ([`LAUNCH_ARTIFACTS`]).

use std::io;
use std::path::{Path, PathBuf};

pub use ah_domain_types::capture_dir::{default_capture_root, default_out_dir, session_out_dir};

/// The log of a local launch's captured exchanges, in its directory. The
/// capture wrapper creates it as it starts.
pub const CAPTURE_LOG_FILE_NAME: &str = "captures.ndjson";

/// The files by which a sweep knows a launch's directory: only a launch
/// writes them, directly in it. In local mode the capture log; in remote mode
/// what `ah` and the device relay write before the agent starts. The root is
/// the operator's to choose (`llm-proxy.capture-dir`), so a directory with none
/// of them is taken for someone else's and is not removed.
pub const LAUNCH_ARTIFACTS: [&str; 5] = [
    CAPTURE_LOG_FILE_NAME,
    "remote-proxy-ca.pem",
    "verified-proxy-ca.pem",
    "relay-tunnels.jsonl",
    "capture-session-request.json",
];

/// Create `dir` and every missing directory above it, each owner-only
/// (`0700`), and make the existing directories of this user from
/// [`default_capture_root`] down to `dir` owner-only too (module
/// documentation). `dir` itself is tightened wherever it is; a directory of
/// another user, or a symbolic link, is never changed. On a platform without
/// Unix modes this is [`std::fs::create_dir_all`].
pub fn create_private_dir_all(dir: &Path) -> io::Result<()> {
    create_private_dir_all_under(dir, &default_capture_root())
}

/// [`create_private_dir_all`] with the root given (tests use a scratch one).
#[cfg(unix)]
pub fn create_private_dir_all_under(dir: &Path, root: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    // `mode` applies to every directory `recursive` creates, under the umask,
    // which cannot add bits to `0700`.
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    tighten(dir)?;
    if let Ok(below_root) = dir.strip_prefix(root) {
        // The directories from the root to `dir`'s parent. Best effort: one
        // that cannot be changed (a read-only mount) does not fail the
        // launch, whose own directory is owner-only either way.
        let mut current = root.to_path_buf();
        let mut ancestors = vec![current.clone()];
        let components: Vec<_> = below_root.components().collect();
        for component in components.iter().take(components.len().saturating_sub(1)) {
            current.push(component);
            ancestors.push(current.clone());
        }
        for ancestor in ancestors {
            if let Err(error) = tighten(&ancestor) {
                tracing::warn!(
                    dir = %ancestor.display(),
                    %error,
                    "cannot make the capture directory owner-only"
                );
            }
        }
    }
    Ok(())
}

/// [`create_private_dir_all`] with the root given (tests use a scratch one).
#[cfg(not(unix))]
pub fn create_private_dir_all_under(dir: &Path, _root: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)
}

/// A launch's hold on its directory: while it lives, the age-based cleaners
/// that honour BSD locks leave the directory and everything in it alone.
///
/// The session reads files from the launch's directory long after the
/// launch wrote them: the agent's trust
/// variables name the CA copy in it (`remote-proxy-ca.pem`, `ca.pem`), and
/// Node reads `NODE_EXTRA_CA_CERTS` each time a process starts. systemd's
/// `tmp.conf` ages `/tmp` at ten days, so an untouched file there is deleted
/// while a long session still needs it.
///
/// `systemd-tmpfiles` takes an exclusive BSD lock (`flock(2)`) on each
/// directory before it removes anything in it. If any other process holds a
/// lock on that directory, it skips the directory and everything below it.
/// `tmpfiles.d(5)` documents this for exactly this use: "Applications may use
/// this to temporarily exclude certain directory subtrees from the aging
/// algorithm"
/// (<https://www.freedesktop.org/software/systemd/man/latest/tmpfiles.d.html>).
/// The hold is that lock, shared, on a descriptor that is not inherited
/// (`O_CLOEXEC`). The kernel releases it when the process exits, so after
/// the session the directory ages as before.
///
/// On Windows the hold is a handle on the directory opened without
/// `FILE_SHARE_DELETE`. Windows then refuses, with
/// `ERROR_SHARING_VIOLATION`, every later open of the directory for `DELETE`,
/// which deleting or renaming it needs
/// (<https://learn.microsoft.com/en-us/windows/win32/fileio/creating-and-opening-files>).
/// The files in the directory do not protect it: Rust opens files with
/// `FILE_SHARE_DELETE`, so a live session's open captures can be deleted.
/// The handle closes when the process exits.
#[derive(Debug)]
pub struct LaunchDirHold {
    /// The held directory. Closing it releases the hold.
    _dir: std::fs::File,
}

/// How long [`hold_launch_dir_or_warn`] waits for a sweep to let go of the
/// launch's directory. A sweep keeps its claim while it looks at the last
/// write again, or while it removes the directory, which takes longer with
/// many files.
const HOLD_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Hold `dir` for as long as the returned value lives ([`LaunchDirHold`]).
/// The launch's long-lived process calls it once it has created `dir`, and
/// keeps the value until the agent has exited: the device relay in remote
/// mode, the capture wrapper in local mode.
///
/// The hold is tried once, without waiting. One that cannot be taken is
/// returned as an error, `NotFound` when the directory was removed meanwhile.
/// [`hold_launch_dir_or_warn`] tries again for a while.
pub fn hold_launch_dir(dir: &Path) -> io::Result<LaunchDirHold> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        use std::os::unix::io::AsRawFd as _;
        let opened = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
            .open(dir)?;
        // SAFETY: `flock` on a descriptor this function owns, which stays
        // open for the call.
        if unsafe { libc::flock(opened.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // A sweep that removed the directory between the open and the lock
        // leaves a lock on nothing.
        if !is_at(&opened, dir)? {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(LaunchDirHold { _dir: opened })
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        // `FILE_LIST_DIRECTORY` is data access, which the sharing checks
        // count; a handle for attributes alone would hold nothing.
        let opened = std::fs::OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(dir)?;
        Ok(LaunchDirHold { _dir: opened })
    }
}

/// Whether the open directory `opened` is still the one at `dir`.
#[cfg(unix)]
fn is_at(opened: &std::fs::File, dir: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt as _;
    let held = opened.metadata()?;
    match std::fs::metadata(dir) {
        Ok(now) => Ok(held.dev() == now.dev() && held.ino() == now.ino()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// [`hold_launch_dir`], trying again for up to five seconds while a sweep has
/// the directory, and making the directory again when the sweep removed it. A
/// hold that still cannot be taken is logged and does not fail the launch.
/// `None` then: the launch runs without the hold.
pub fn hold_launch_dir_or_warn(dir: &Path) -> Option<LaunchDirHold> {
    match hold_launch_dir_within(dir, HOLD_WAIT) {
        Ok(hold) => Some(hold),
        Err(error) => {
            tracing::warn!(
                dir = %dir.display(),
                %error,
                "cannot hold the launch's directory; a cleaner or another launch's sweep may \
                 delete its files (the CA copy among them) while the session runs"
            );
            None
        }
    }
}

/// [`hold_launch_dir_or_warn`] with the time to wait given.
fn hold_launch_dir_within(dir: &Path, wait: std::time::Duration) -> io::Result<LaunchDirHold> {
    let deadline = std::time::Instant::now() + wait;
    loop {
        let held = match hold_launch_dir(dir) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                tracing::warn!(
                    dir = %dir.display(),
                    "the launch's directory is gone and is made again, empty: what was \
                     written into it for this launch is lost"
                );
                create_private_dir_all(dir).and_then(|()| hold_launch_dir(dir))
            }
            held => held,
        };
        match held {
            Err(error) if refused_for_now(&error) && std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            held => return held,
        }
    }
}

/// Whether a hold failed because a sweep has the directory, or is removing it.
fn refused_for_now(error: &io::Error) -> bool {
    // Windows refuses the open while a claim is held with a sharing violation,
    // and with an access error while a removed directory is still going away.
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
        if error.raw_os_error().is_some_and(|code| {
            code == ERROR_SHARING_VIOLATION.cast_signed()
                || code == ERROR_ACCESS_DENIED.cast_signed()
        }) {
            return true;
        }
    }
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::NotFound
    )
}

/// The per-request `plaintext/` writer as the capture wrapper
/// (`raw-tls-mitm-launch`) configures it (`specs/LLM-Request-Capture.md`
/// LRC-AREQ8): the bodies it keeps capped at `max_bytes`, and an exchange's
/// files removed once its events went to a connected recorder, unless the
/// session asked for request fixtures (`--request-fixtures`).
///
/// The fixtures exception (operator decision of 2026-12-13): the request log
/// keeps only inference requests, so the bodies of the other requests an
/// agent sends exist only in `plaintext/` (Amp's thread-actor WebSocket,
/// Cursor CLI's Connect RPC `BidiAppend`), and the fixtures' readers, the
/// SAC-M8 agent matrix among them, read them there. The files are written
/// with the capture's credential redaction (`specs/LLM-Request-Capture.md`
/// § "Captured Data Model") and stay within the cap.
pub fn launch_plaintext_artifacts(
    dir: ah_config_types::monitoring::PlaintextArtifactDir,
    max_bytes: u64,
    request_fixtures: bool,
) -> ah_config_types::monitoring::PlaintextArtifactDir {
    let dir = dir.with_max_bytes(max_bytes);
    if request_fixtures {
        dir
    } else {
        dir.removing_recorded_exchanges()
    }
}

/// The launches' directories under `root` (`<root>/<agent>/<session>/`): those
/// that hold a file only a launch writes ([`LAUNCH_ARTIFACTS`]). A symbolic
/// link is not followed at either level, and what cannot be read is left out.
fn launch_dirs(root: &Path) -> Vec<PathBuf> {
    let directories = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.path())
            .collect()
    };
    directories(root)
        .into_iter()
        .flat_map(|agent| directories(&agent))
        .filter(|dir| {
            LAUNCH_ARTIFACTS.iter().any(|name| {
                std::fs::symlink_metadata(dir.join(name)).is_ok_and(|meta| meta.is_file())
            })
        })
        .collect()
}

/// Remove every launch's directory under `root` (`<root>/<agent>/<session>/`)
/// whose last write is at least `retention` before `now`, and that no launch
/// holds ([`hold_launch_dir`]): LRC-AREQ8's retention, run by each launch
/// before it creates its own directory. Returns the directories removed.
///
/// The last write is the newest modification time of the directory and of
/// the entries in it: appending to `captures.ndjson` moves the file's, and
/// adding or removing a body moves `plaintext/`'s. A live session is
/// recognised by its hold: the sweep takes the exclusive claim that a hold
/// refuses, without waiting, and leaves a directory whose claim is refused.
/// It also leaves one written since the sweep measured it, which a launch is
/// taking up again. A directory no launch wrote ([`LAUNCH_ARTIFACTS`]) is
/// left, and a symbolic link is never followed or removed. One that cannot be
/// removed is logged and left; the launch goes on either way.
pub fn remove_expired_session_dirs(
    root: &Path,
    retention: std::time::Duration,
    now: std::time::SystemTime,
) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    let expired: Vec<_> = launch_dirs(root)
        .into_iter()
        .filter_map(|dir| {
            let written = last_write(&dir)?;
            let age = now.duration_since(written).unwrap_or_default();
            (age >= retention).then_some((dir, written, age))
        })
        .collect();
    for (dir, written, age) in expired {
        match remove_if_closed(&dir, written) {
            Ok(true) => {
                tracing::info!(
                    dir = %dir.display(),
                    age_days = age.as_secs() / 86_400,
                    "removed a closed session's capture directory past its retention"
                );
                removed.push(dir);
            }
            Ok(false) => {}
            // Another launch's sweep has removed it.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(
                dir = %dir.display(),
                %error,
                "cannot remove a capture directory past its retention"
            ),
        }
    }
    removed
}

/// The newest modification time of `dir` and of its entries.
fn last_write(dir: &Path) -> Option<std::time::SystemTime> {
    let mut newest = std::fs::symlink_metadata(dir).and_then(|meta| meta.modified()).ok()?;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) {
                newest = newest.max(modified);
            }
        }
    }
    Some(newest)
}

/// Remove a closed session's `dir`, whose last write the sweep measured as
/// `measured`. `Ok(false)`, with nothing removed, when a launch holds it
/// ([`hold_launch_dir`]) or it was written since: a launch that takes an old
/// directory up again writes into it before its proxy holds it.
fn remove_if_closed(dir: &Path, measured: std::time::SystemTime) -> io::Result<bool> {
    let Some(_claim) = claim_for_removal(dir)? else {
        return Ok(false);
    };
    if last_write(dir).is_none_or(|last| last > measured) {
        return Ok(false);
    }
    // Removed while the claim is held, so a launch cannot take the directory
    // between the check and the removal.
    remove_launch_dir(dir)?;
    Ok(true)
}

/// Remove a launch's directory, the files that mark it as one
/// ([`LAUNCH_ARTIFACTS`]) last: when the removal fails or is interrupted, the
/// next sweep still knows what is left for a launch's directory.
fn remove_launch_dir(dir: &Path) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            std::fs::remove_dir_all(entry.path())?;
        } else if kind.is_file() && !LAUNCH_ARTIFACTS.iter().any(|name| entry.file_name() == *name)
        {
            std::fs::remove_file(entry.path())?;
        }
    }
    std::fs::remove_dir_all(dir)
}

/// The exclusive claim on `dir` that a launch's hold refuses, kept while the
/// returned file lives; `None` when a launch holds `dir`. A hold is refused
/// in turn while the claim lives. A final symbolic link is not followed.
#[cfg(unix)]
fn claim_for_removal(dir: &Path) -> io::Result<Option<std::fs::File>> {
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::os::unix::io::AsRawFd as _;
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(dir)?;
    // SAFETY: `flock` on a descriptor this function owns, open for the call.
    if unsafe { libc::flock(opened.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
            Ok(None)
        } else {
            Err(error)
        };
    }
    Ok(Some(opened))
}

/// The claim on `dir` that a launch's hold refuses, kept while the returned
/// file lives; `None` when a launch holds `dir`. The claim is a
/// handle with `DELETE` access: a hold does not share deletion, so either of
/// the two refuses the other. The claim shares everything, so the removal
/// itself can open the directory. A reparse point is not followed.
#[cfg(windows)]
fn claim_for_removal(dir: &Path) -> io::Result<Option<std::fs::File>> {
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let opened = std::fs::OpenOptions::new()
        .access_mode(DELETE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir);
    match opened {
        Ok(claim) => Ok(Some(claim)),
        Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION.cast_signed()) => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Make `dir` owner-only when it is a directory of this user (not a link)
/// that others can read, write or enter.
///
/// The directory is opened without following a final symbolic link
/// (`O_NOFOLLOW | O_DIRECTORY`), and its owner and mode are read and changed
/// through that descriptor (`fstat`, `fchmod`), so a link swapped in after
/// the check cannot redirect the change. A final link is left as it is.
#[cfg(unix)]
fn tighten(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(dir);
    let dir = match opened {
        Ok(dir) => dir,
        // `O_NOFOLLOW` on a link fails with `ELOOP` (macOS) or `ENOTDIR`
        // (Linux, with `O_DIRECTORY`): not ours to change. `create` above has
        // already refused a path that is not a directory.
        Err(error) if matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => {
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let meta = dir.metadata()?;
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    if meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 != 0 {
        dir.set_permissions(std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path).expect("meta").permissions().mode() & 0o777
    }

    /// Every directory created on the path is `0700`, and the existing
    /// `request-capture/` and `<agent>/` of this user that are wider are
    /// tightened (the macOS device had them `0755`). The directory above the
    /// root is left as it was, and so is a sibling session.
    #[cfg(unix)]
    #[test]
    fn every_directory_from_the_root_down_is_owner_only() {
        let temp = tempfile::tempdir().expect("dir");
        let base = temp.path().join("agent-harbor");
        let root = base.join("request-capture");
        std::fs::create_dir_all(root.join("claude").join("older-session")).expect("mkdir");
        for dir in [
            &base,
            &root,
            &root.join("claude"),
            &root.join("claude").join("older-session"),
        ] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        let session = root.join("claude").join("new-session");
        create_private_dir_all_under(&session, &root).expect("create");
        assert_eq!(mode(&session), 0o700);
        assert_eq!(mode(&root.join("claude")), 0o700);
        assert_eq!(mode(&root), 0o700);
        assert_eq!(mode(&base), 0o755, "agent-harbor/ is shared and left alone");
        assert_eq!(
            mode(&root.join("claude").join("older-session")),
            0o755,
            "only the path to this session is changed"
        );

        // A fresh tree: every directory the call creates is owner-only.
        let fresh_root = temp.path().join("fresh").join("request-capture");
        let fresh = fresh_root.join("codex").join("s1");
        create_private_dir_all_under(&fresh, &fresh_root).expect("create");
        for dir in [
            temp.path().join("fresh"),
            fresh_root.clone(),
            fresh_root.join("codex"),
            fresh,
        ] {
            assert_eq!(mode(&dir), 0o700, "{}", dir.display());
        }
    }

    /// Outside the default root (`AH_REQUEST_CAPTURE_OUT_DIR`), only the
    /// launch's own directory is tightened, and a symbolic link on the path
    /// is never changed.
    #[cfg(unix)]
    #[test]
    fn an_operators_directory_keeps_its_parents_and_links_are_not_followed() {
        let temp = tempfile::tempdir().expect("dir");
        let parent = temp.path().join("operator");
        std::fs::create_dir_all(&parent).expect("mkdir");
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let out = parent.join("out");
        create_private_dir_all_under(&out, &temp.path().join("elsewhere")).expect("create");
        assert_eq!(mode(&out), 0o700);
        assert_eq!(mode(&parent), 0o755);

        let root = temp.path().join("request-capture");
        let target = temp.path().join("target");
        std::fs::create_dir_all(&target).expect("mkdir");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        std::fs::create_dir_all(&root).expect("mkdir");
        std::os::unix::fs::symlink(&target, root.join("claude")).expect("link");
        create_private_dir_all_under(&root.join("claude").join("s"), &root).expect("create");
        assert_eq!(mode(&target), 0o755, "the link's target is not changed");

        // The launch's directory itself a link: neither it nor its target is
        // changed, and the launch goes on.
        let linked = temp.path().join("linked-out");
        std::os::unix::fs::symlink(&target, &linked).expect("link");
        create_private_dir_all_under(&linked, &temp.path().join("elsewhere")).expect("create");
        assert_eq!(
            mode(&target),
            0o755,
            "a linked launch directory is not changed"
        );
    }

    /// Whether another open of `dir` can take the exclusive BSD lock that
    /// `systemd-tmpfiles` takes before it removes anything in a directory.
    /// A separate open is a separate lock holder, even in this process.
    #[cfg(unix)]
    fn cleaner_could_lock(dir: &Path) -> bool {
        use std::os::unix::io::AsRawFd as _;
        let opened = std::fs::File::open(dir).expect("open the directory");
        // SAFETY: `flock` on a descriptor owned by this function.
        let locked = unsafe { libc::flock(opened.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
        if !locked {
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::EWOULDBLOCK),
                "the lock is refused because it is held, not for another reason"
            );
        }
        locked
    }

    /// While a launch holds its directory, the cleaner's exclusive lock is
    /// refused; a second launch hold is shared and allowed. Once every hold is
    /// dropped the cleaner can lock it again, so the directory ages after the
    /// session.
    #[cfg(unix)]
    #[test]
    fn a_held_launch_directory_refuses_the_cleaners_lock_until_released() {
        let temp = tempfile::tempdir().expect("dir");
        let dir = temp.path().join("claude").join("s1");
        create_private_dir_all_under(&dir, temp.path()).expect("create");
        assert!(
            cleaner_could_lock(&dir),
            "control: an unheld directory can be locked"
        );

        let hold = hold_launch_dir(&dir).expect("hold");
        assert!(
            !cleaner_could_lock(&dir),
            "a held directory refuses the cleaner"
        );
        let second = hold_launch_dir(&dir).expect("a second, shared hold");
        drop(hold);
        assert!(
            !cleaner_could_lock(&dir),
            "the remaining hold still keeps it"
        );
        drop(second);
        assert!(cleaner_could_lock(&dir), "released with the last hold");
    }

    /// A closed session's directory of `bytes` bytes, last written at `at`.
    fn closed_session(root: &Path, name: &str, bytes: usize, at: std::time::SystemTime) -> PathBuf {
        let dir = root.join("claude").join(name);
        create_private_dir_all_under(&dir, root).expect("create");
        let log = dir.join(CAPTURE_LOG_FILE_NAME);
        std::fs::write(&log, vec![b'x'; bytes]).expect("write");
        for path in [&log, &dir] {
            set_modified(path, at);
        }
        dir
    }

    /// Set the modification time of the file or directory `path`.
    fn set_modified(path: &Path, at: std::time::SystemTime) {
        #[cfg(unix)]
        let opened = std::fs::File::open(path);
        // Windows opens a directory only with backup semantics, and sets a
        // time only through a handle that may write attributes.
        #[cfg(windows)]
        let opened = {
            use std::os::windows::fs::OpenOptionsExt as _;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES,
            };
            std::fs::OpenOptions::new()
                .access_mode(FILE_WRITE_ATTRIBUTES)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(path)
        };
        opened.expect("open").set_modified(at).expect("set the time");
    }

    /// LRC-AREQ8 retention: a closed session's directory whose last write
    /// is older than the period is removed; one inside the period, and a
    /// live one (held by its launch) however old, are kept.
    #[test]
    fn a_closed_session_directory_is_removed_after_the_retention_period() {
        let temp = tempfile::tempdir().expect("dir");
        let root = temp.path().join("request-capture");
        let day = std::time::Duration::from_secs(86_400);
        let now = std::time::SystemTime::now();
        let make = |name: &str, age: std::time::Duration| {
            let dir = root.join("claude").join(name);
            create_private_dir_all_under(&dir.join("plaintext"), &root).expect("create");
            std::fs::write(dir.join("captures.ndjson"), "{}\n").expect("write");
            std::fs::write(dir.join("plaintext").join("0001.request.body"), "b").expect("write");
            for path in [
                dir.join("plaintext").join("0001.request.body"),
                dir.join("plaintext"),
                dir.join("captures.ndjson"),
                dir.clone(),
            ] {
                set_modified(&path, now - age);
            }
            dir
        };
        let expired = make("expired", 31 * day);
        let recent = make("recent", 29 * day);
        let live = make("live", 90 * day);
        let touched = make("touched", 40 * day);
        // A write inside the period to one file is the directory's last write.
        set_modified(&touched.join("captures.ndjson"), now - day);

        let hold = hold_launch_dir(&live).expect("hold");
        let removed = remove_expired_session_dirs(&root, 30 * day, now);
        assert_eq!(removed, vec![expired.clone()]);
        assert!(!expired.exists(), "past the period and closed: removed");
        assert!(recent.exists(), "inside the period: kept");
        assert!(
            touched.exists(),
            "its newest write is inside the period: kept"
        );
        assert!(live.exists(), "held by its launch: kept however old");

        drop(hold);
        let removed = remove_expired_session_dirs(&root, 30 * day, now);
        assert_eq!(removed, vec![live.clone()], "closed now, so removed");
    }

    /// The sweep does not remove a directory that no launch wrote: the operator
    /// may have pointed `llm-proxy.capture-dir` at one with other things in it.
    #[test]
    fn a_directory_no_launch_wrote_is_not_removed() {
        let temp = tempfile::tempdir().expect("dir");
        let root = temp.path().join("shared");
        let day = std::time::Duration::from_secs(86_400);
        let now = std::time::SystemTime::now();
        // A file with an artifact's name deeper down makes no launch directory.
        let other = root.join("claude").join("notes");
        std::fs::create_dir_all(other.join("old")).expect("mkdir");
        let thesis = other.join("thesis.txt");
        let nested = other.join("old").join(CAPTURE_LOG_FILE_NAME);
        std::fs::write(&thesis, vec![b't'; 5000]).expect("write");
        std::fs::write(&nested, "{}\n").expect("write");
        for path in [&nested, &other.join("old"), &thesis, &other] {
            set_modified(path, now - 90 * day);
        }
        let expired = closed_session(&root, "expired", 1000, now - 40 * day);

        assert_eq!(
            remove_expired_session_dirs(&root, 30 * day, now),
            vec![expired],
            "control: the retention sweep removes a launch's directory"
        );
        assert!(thesis.exists() && nested.exists(), "left alone");
    }

    /// A removal that fails part way leaves a directory the next sweep still
    /// knows, whatever order the file system lists its entries in. Some list
    /// them by a hash of the name, so the names differ; some by age, so the
    /// log is the older entry in one round and the newer in the next.
    #[cfg(unix)]
    #[test]
    fn what_a_failed_removal_leaves_is_still_a_launchs_directory() {
        use std::os::unix::fs::PermissionsExt as _;
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            ci_skip_tracker::skip_void!("root may remove an entry of a read-only directory");
        }
        let temp = tempfile::tempdir().expect("dir");
        let root = temp.path().join("request-capture");
        let now = std::time::SystemTime::now();
        for name in 0..16 {
            let dir = closed_session(&root, &format!("s{name}"), 1000, now);
            let stuck = dir.join(format!("stuck-{name}"));
            std::fs::create_dir(&stuck).expect("mkdir");
            std::fs::write(stuck.join("body"), "body").expect("write");
            let mode = |mode| std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&stuck, mode(0o500)).expect("chmod");
            if name % 2 == 1 {
                let log = dir.join(CAPTURE_LOG_FILE_NAME);
                std::fs::remove_file(&log).expect("remove the log");
                std::fs::write(&log, "again").expect("write");
            }

            let measured = last_write(&dir).expect("last write");
            let refused = remove_if_closed(&dir, measured);
            std::fs::set_permissions(&stuck, mode(0o700)).expect("chmod back");
            refused.expect_err("an entry cannot be removed");
            assert_eq!(launch_dirs(&root), vec![dir.clone()], "still known");

            let measured = last_write(&dir).expect("last write");
            assert!(remove_if_closed(&dir, measured).expect("remove"));
            assert!(!dir.exists());
        }
    }

    /// Every kind of launch leaves a file a sweep knows it by.
    #[test]
    fn each_launch_artifact_marks_a_launch_directory() {
        for name in LAUNCH_ARTIFACTS {
            let temp = tempfile::tempdir().expect("dir");
            let dir = temp.path().join("codex").join("s1");
            std::fs::create_dir_all(&dir).expect("mkdir");
            assert!(launch_dirs(temp.path()).is_empty(), "control: empty");
            std::fs::write(dir.join(name), "").expect("write");
            assert_eq!(launch_dirs(temp.path()), vec![dir], "{name}");
        }
    }

    /// A launch takes an expired session's directory up again between a
    /// sweep's measurement and its removal: the write it makes before its
    /// proxy holds the directory keeps it.
    #[test]
    fn a_directory_written_since_the_sweep_measured_it_is_kept() {
        let temp = tempfile::tempdir().expect("dir");
        let dir = temp.path().join("claude").join("resumed");
        create_private_dir_all_under(&dir, temp.path()).expect("create");
        let log = dir.join("captures.ndjson");
        std::fs::write(&log, "{}\n").expect("write");
        let month_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(40 * 86_400);
        for path in [&log, &dir] {
            set_modified(path, month_ago);
        }
        let measured = last_write(&dir).expect("measured");

        std::fs::write(dir.join("ca.pem"), "CA").expect("the launch writes");
        assert!(!remove_if_closed(&dir, measured).expect("sweep"));
        assert!(log.exists() && dir.join("ca.pem").exists(), "kept whole");

        let measured = last_write(&dir).expect("measured again");
        assert!(remove_if_closed(&dir, measured).expect("sweep"));
        assert!(!dir.exists(), "control: unwritten since, it is removed");
    }

    /// A held directory is kept whole while the session has a capture file
    /// open for writing, and the session goes on writing it. This is the case
    /// Windows gets wrong without the hold: its open files allow deletion.
    #[test]
    fn a_held_directory_with_an_open_capture_is_kept_whole() {
        use std::io::Write as _;
        let temp = tempfile::tempdir().expect("dir");
        let dir = temp.path().join("claude").join("live");
        create_private_dir_all_under(&dir.join("plaintext"), temp.path()).expect("create");
        let body = dir.join("plaintext").join("0001.request.body");
        std::fs::write(&body, "body").expect("write");
        let path = dir.join("captures.ndjson");
        let mut log = std::fs::File::create(&path).expect("create the log");
        log.write_all(b"one\n").expect("write");

        let hold = hold_launch_dir(&dir).expect("hold");
        let second = hold_launch_dir(&dir).expect("a second, shared hold");
        let measured = last_write(&dir).expect("measured");
        assert!(!remove_if_closed(&dir, measured).expect("sweep"));
        drop(hold);
        assert!(
            !remove_if_closed(&dir, measured).expect("sweep"),
            "the remaining hold still keeps it"
        );
        assert!(body.exists(), "nothing in it was removed");
        log.write_all(b"two\n").expect("write on");
        drop(log);
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "one\ntwo\n");

        drop(second);
        let measured = last_write(&dir).expect("measured");
        assert!(remove_if_closed(&dir, measured).expect("sweep"));
        assert!(!dir.exists(), "control: released, it is removed");
    }

    /// While a sweep claims a directory to remove it, a launch cannot hold
    /// it, and is told so; the claim gone, it can.
    #[test]
    fn a_claimed_directory_cannot_be_held() {
        let temp = tempfile::tempdir().expect("dir");
        let claim = claim_for_removal(temp.path()).expect("claim").expect("unheld");
        hold_launch_dir(temp.path()).expect_err("claimed");
        drop(claim);
        hold_launch_dir(temp.path()).expect("hold");
    }

    /// A launch whose directory a sweep has claimed waits until the sweep lets
    /// go. It then holds the directory, made again when the sweep removed it.
    #[test]
    fn a_hold_refused_for_a_moment_is_taken_when_the_sweep_lets_go() {
        for removes in [false, true] {
            let temp = tempfile::tempdir().expect("dir");
            let dir = temp.path().join("claude").join("s1");
            create_private_dir_all_under(&dir, temp.path()).expect("create");
            let claim = claim_for_removal(&dir).expect("claim").expect("unheld");
            hold_launch_dir_within(&dir, std::time::Duration::from_millis(100))
                .expect_err("claimed the whole time");

            let hold = std::thread::scope(|scope| {
                let launch = scope
                    .spawn(|| hold_launch_dir_within(&dir, std::time::Duration::from_secs(60)));
                std::thread::sleep(std::time::Duration::from_millis(200));
                if removes {
                    std::fs::remove_dir_all(&dir).expect("remove");
                }
                drop(claim);
                launch.join().expect("the launch")
            })
            .expect("held once the sweep let go");
            assert!(dir.is_dir(), "there for the launch, removed: {removes}");
            assert!(
                claim_for_removal(&dir).expect("claim").is_none(),
                "the hold is on the directory that is there, removed: {removes}"
            );
            drop(hold);
        }
    }

    /// A lock taken on a directory that was removed meanwhile, and made again,
    /// is seen not to be on the one at the path.
    #[cfg(unix)]
    #[test]
    fn a_directory_made_again_is_not_the_one_opened_before() {
        let temp = tempfile::tempdir().expect("dir");
        let dir = temp.path().join("s1");
        std::fs::create_dir(&dir).expect("mkdir");
        let opened = std::fs::File::open(&dir).expect("open");
        assert!(is_at(&opened, &dir).expect("compare"), "control");
        std::fs::remove_dir(&dir).expect("rmdir");
        assert!(!is_at(&opened, &dir).expect("compare"), "gone");
        std::fs::create_dir(&dir).expect("mkdir again");
        assert!(!is_at(&opened, &dir).expect("compare"), "another one");
    }

    /// A launch directory that does not exist cannot be held, and says so; the
    /// launch makes it. One that cannot be made is logged, and the launch goes
    /// on without the hold.
    #[test]
    fn a_missing_launch_directory_is_an_error() {
        let temp = tempfile::tempdir().expect("dir");
        let absent = temp.path().join("absent");
        let error = hold_launch_dir(&absent).expect_err("absent");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert!(hold_launch_dir_or_warn(&absent).is_some());
        assert!(absent.is_dir());

        let file = temp.path().join("file");
        std::fs::write(&file, "").expect("write");
        assert!(hold_launch_dir_or_warn(&file.join("below")).is_none());
    }

    /// The real cleaner. `systemd-tmpfiles --clean`, with a rule that ages
    /// the scratch root at ten days by modification time, removes the
    /// 30-day-old CA copy of a launch nobody holds. It leaves the one a
    /// launch holds, and removes that one too once the hold is dropped.
    /// `--clean` with a rule file needs no privileges for the user's own
    /// directories. Where the binary is absent (a host without systemd) the
    /// lock contract above is what holds.
    #[cfg(target_os = "linux")]
    #[test]
    fn systemd_tmpfiles_spares_a_held_launch_directory_and_cleans_it_once_released() {
        let Some(tmpfiles) = systemd_tmpfiles() else {
            tracing::warn!(
                "systemd-tmpfiles is not installed here; the lock contract test covers this"
            );
            return;
        };
        let temp = tempfile::tempdir().expect("dir");
        let root = temp.path().join("request-capture");
        let held = root.join("claude").join("held");
        let free = root.join("claude").join("free");
        let month_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 86_400);
        for dir in [&held, &free] {
            create_private_dir_all_under(dir, &root).expect("create");
            std::fs::write(dir.join("remote-proxy-ca.pem"), "CA").expect("write");
            for path in [dir.join("remote-proxy-ca.pem"), dir.to_path_buf()] {
                std::fs::File::open(&path).expect("open").set_modified(month_ago).expect("age");
            }
        }
        // `m`/`M`: age files and directories by their modification time
        // alone; this test cannot set a change time back.
        let rules = temp.path().join("rules.conf");
        std::fs::write(&rules, format!("d {} - - - mM:10d\n", root.display())).expect("rules");
        let clean = || {
            let status = std::process::Command::new(&tmpfiles)
                .arg("--clean")
                .arg(&rules)
                .status()
                .expect("run systemd-tmpfiles");
            assert!(status.success(), "systemd-tmpfiles --clean: {status}");
        };

        let hold = hold_launch_dir(&held).expect("hold");
        clean();
        assert!(
            !free.join("remote-proxy-ca.pem").exists(),
            "control: the cleaner removed the unheld launch's CA copy"
        );
        assert!(
            held.join("remote-proxy-ca.pem").exists(),
            "the held launch keeps its CA copy"
        );

        drop(hold);
        clean();
        assert!(
            !held.join("remote-proxy-ca.pem").exists(),
            "once released, the launch's directory ages as before"
        );
    }

    /// `systemd-tmpfiles` on `PATH`, else where NixOS and other distributions
    /// install it.
    #[cfg(target_os = "linux")]
    fn systemd_tmpfiles() -> Option<std::path::PathBuf> {
        let on_path = std::env::var_os("PATH")
            .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
            .unwrap_or_default();
        on_path
            .into_iter()
            .chain(["/run/current-system/sw/bin", "/usr/bin", "/bin"].map(Into::into))
            .map(|dir: std::path::PathBuf| dir.join("systemd-tmpfiles"))
            .find(|candidate| candidate.is_file())
    }
}
