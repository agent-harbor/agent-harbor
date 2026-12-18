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
//! The launch's long-lived process holds its directory with a BSD lock for
//! the session's whole life ([`hold_launch_dir`]), so an age-based cleaner
//! (the `/tmp` cleaner where an operator moved the root there, or
//! [`remove_expired_session_dirs`]) does not delete the CA copy the agent's
//! trust variables name while the session still runs.
//!
//! A closed session's directory is removed once its last write is older
//! than the retention period (LRC-AREQ8, `llm-proxy.capture-retention-days`),
//! by the next launch ([`remove_expired_session_dirs`]).

use std::io;
use std::path::Path;

pub use ah_domain_types::capture_dir::{default_capture_root, default_out_dir, session_out_dir};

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
/// The launch's directory is under `$TMPDIR` by default, and the session
/// reads files from it long after the launch wrote them: the agent's trust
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
#[derive(Debug)]
pub struct LaunchDirHold {
    /// The locked directory. Closing it releases the lock.
    #[cfg(unix)]
    _dir: std::fs::File,
}

/// Hold `dir` for as long as the returned value lives ([`LaunchDirHold`]).
/// The launch's long-lived process calls it once it has created `dir`, and
/// keeps the value until the agent has exited: the device relay in remote
/// mode, the capture wrapper in local mode.
///
/// A lock that cannot be taken is returned as an error. The launch logs it
/// and goes on, since the session works without the hold until a cleaner
/// runs. The lock is taken without waiting: the cleaner holds its exclusive
/// lock only while it removes entries, and a directory it is removing is not
/// one this launch can use anyway. On a platform without BSD locks this does
/// nothing.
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
        Ok(LaunchDirHold { _dir: opened })
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(LaunchDirHold {})
    }
}

/// [`hold_launch_dir`], logging a lock that cannot be taken instead of
/// failing the launch. `None` then: the launch runs without the hold.
pub fn hold_launch_dir_or_warn(dir: &Path) -> Option<LaunchDirHold> {
    match hold_launch_dir(dir) {
        Ok(hold) => Some(hold),
        Err(error) => {
            tracing::warn!(
                dir = %dir.display(),
                %error,
                "cannot lock the launch's directory; a /tmp cleaner may delete its files \
                 (the CA copy among them) while the session runs"
            );
            None
        }
    }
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

/// Remove every session directory under `root` (`<root>/<agent>/<session>/`)
/// whose last write is at least `retention` before `now`, and that no launch
/// holds ([`hold_launch_dir`]): LRC-AREQ8's retention, run by each launch
/// before it creates its own directory. Returns the directories removed.
///
/// The last write is the newest modification time of the directory and of
/// the entries in it: appending to `captures.ndjson` moves the file's, and
/// adding or removing a body moves `plaintext/`'s. A live session is
/// recognised by its hold: the sweep takes the same exclusive lock an
/// age-based cleaner takes, without waiting, and leaves a directory whose
/// lock is refused. A symbolic link is never followed or removed, and an
/// entry that cannot be read or removed is logged and left; the launch goes
/// on either way.
pub fn remove_expired_session_dirs(
    root: &Path,
    retention: std::time::Duration,
    now: std::time::SystemTime,
) -> Vec<std::path::PathBuf> {
    let mut removed = Vec::new();
    let Ok(agents) = std::fs::read_dir(root) else {
        return removed;
    };
    for agent in agents.flatten() {
        if !agent.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let Ok(sessions) = std::fs::read_dir(agent.path()) else {
            continue;
        };
        for session in sessions.flatten() {
            if !session.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let dir = session.path();
            let Some(last_write) = last_write(&dir) else {
                continue;
            };
            let age = now.duration_since(last_write).unwrap_or_default();
            if age < retention {
                continue;
            }
            match remove_unless_held(&dir) {
                Ok(true) => {
                    tracing::info!(
                        dir = %dir.display(),
                        age_days = age.as_secs() / 86_400,
                        "removed a closed session's capture directory past its retention"
                    );
                    removed.push(dir);
                }
                Ok(false) => {}
                Err(error) => tracing::warn!(
                    dir = %dir.display(),
                    %error,
                    "cannot remove a capture directory past its retention"
                ),
            }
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

/// Remove `dir` unless a launch holds it; `Ok(false)` when one does.
#[cfg(unix)]
fn remove_unless_held(dir: &Path) -> io::Result<bool> {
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
            Ok(false)
        } else {
            Err(error)
        };
    }
    // Removed while the lock is held, so a launch cannot take the directory
    // between the check and the removal.
    std::fs::remove_dir_all(dir)?;
    Ok(true)
}

/// Remove `dir`: a platform without BSD locks has no hold to honour, and a
/// live launch's open files make the removal fail there instead.
#[cfg(not(unix))]
fn remove_unless_held(dir: &Path) -> io::Result<bool> {
    std::fs::remove_dir_all(dir)?;
    Ok(true)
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path).expect("meta").permissions().mode() & 0o777
    }

    /// Every directory created on the path is `0700`, and the existing
    /// `request-capture/` and `<agent>/` of this user that are wider are
    /// tightened (the macOS device had them `0755`). The directory above the
    /// root is left as it was, and so is a sibling session.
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
                std::fs::File::open(&path).expect("open").set_modified(now - age).expect("age");
            }
            dir
        };
        let expired = make("expired", 31 * day);
        let recent = make("recent", 29 * day);
        let live = make("live", 90 * day);
        let touched = make("touched", 40 * day);
        // A write inside the period to one file is the directory's last write.
        std::fs::File::open(touched.join("captures.ndjson"))
            .expect("open")
            .set_modified(now - day)
            .expect("touch");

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

    /// A launch directory that does not exist cannot be held, and says so
    /// (the launch logs it and goes on).
    #[test]
    fn a_missing_launch_directory_is_an_error() {
        let temp = tempfile::tempdir().expect("dir");
        let error = hold_launch_dir(&temp.path().join("absent")).expect_err("absent");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert!(hold_launch_dir_or_warn(&temp.path().join("absent")).is_none());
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
