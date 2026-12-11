// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Owner-only files, and per-launch directories to hold them, for launch
//! configuration that can carry credentials (issue #394).
//!
//! An MCP configuration holds each server's `env` and `headers`, and a
//! connector server's `HTTPS_PROXY` is
//! `http://ah-session:<broker secret>@127.0.0.1:<port>`. A file holding it must
//! be readable by its owner only, a write must never follow a link planted
//! where the file goes, and one session's launch must never replace a file
//! another session's launch handed its agent.
//!
//! [`write_private_file`] is this crate's one synchronous owner-only writer.
//! `ah-credentials` has an asynchronous one
//! (`storage::atomic_write_private_file`), which refuses a symbolic link at the
//! destination where this one replaces it, and creates no parent directory;
//! the launch code that calls this one is synchronous.

use std::path::{Path, PathBuf};

use tracing::debug;

/// Write `contents` to `path` readable by its owner only.
///
/// The bytes go to a new file beside `path`, created owner-only (`0600` on
/// Unix) before anything is written to it, which then replaces `path` by an
/// atomic rename. Whatever was at `path` before, a file with wider permissions
/// or a symlink planted there, is replaced rather than written through, and no
/// reader can catch the file half-written. Creates `path`'s parent directories.
pub fn write_private_file(path: &Path, contents: impl AsRef<[u8]>) -> std::io::Result<()> {
    use std::io::Write as _;

    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(parent)?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(".ah-private-").suffix(".tmp");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(std::fs::Permissions::from_mode(0o600));
    }
    let mut staged = builder.tempfile_in(parent)?;
    staged.write_all(contents.as_ref())?;
    staged.as_file().sync_all()?;
    staged.persist(path).map_err(|refused| refused.error)?;
    Ok(())
}

/// Create `dir` and its missing parents, each new one owner-only (`0700` on
/// Unix). An existing directory is left as it is.
pub(crate) fn create_private_dir_all(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// A new owner-only (`0700` on Unix) directory in the existing directory
/// `root`, for one launch's private files, named
/// `<prefix>-<launcher pid>-<random>`.
///
/// The name is fresh and the directory created exclusively, so launches that
/// share `root` (the concurrent sessions of one managed agent home, or every
/// launch of the user under a system temporary directory) never share one.
///
/// The directory is not removed when the launch ends: the command a launch
/// prepares outlives the preparation, and only the launcher that runs it knows
/// when its agent has exited. Instead, each launch first removes the
/// directories under `root` whose launcher has exited
/// ([`remove_exited_launch_dirs`]). That assumes what `ah agent start` does:
/// the process that prepares a launch runs the agent and waits for it.
pub(crate) fn create_launch_dir(root: &Path, prefix: &str) -> std::io::Result<PathBuf> {
    remove_exited_launch_dirs(root, prefix);
    let name_prefix = format!("{prefix}-{}-", std::process::id());
    let mut builder = tempfile::Builder::new();
    builder.prefix(&name_prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    Ok(builder.tempdir_in(root)?.keep())
}

/// The launcher pid in the name of a directory [`create_launch_dir`] made
/// with `prefix`: `<prefix>-<pid>-<random>`.
fn launcher_of(name: &str, prefix: &str) -> Option<u32> {
    let (pid, _random) = name.strip_prefix(prefix)?.strip_prefix('-')?.split_once('-')?;
    pid.parse().ok()
}

/// Remove each directory under `root` that [`create_launch_dir`] made with
/// `prefix` and whose launcher has exited.
///
/// Only the current user's own directories count, a symbolic link is never
/// followed or removed, and a launcher counts as running while any process has
/// its pid (`kill(pid, 0)`), so a reused pid only delays a removal. A failure
/// is logged and skipped: a leftover directory is no reason to refuse a launch.
#[cfg(unix)]
fn remove_exited_launch_dirs(root: &Path, prefix: &str) {
    use std::os::unix::fs::MetadataExt as _;

    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    // SAFETY: geteuid(2) has no preconditions and always succeeds.
    let owner = unsafe { libc::geteuid() };
    let own_pid = std::process::id();
    for entry in entries.flatten() {
        let Some(launcher) = entry.file_name().to_str().and_then(|name| launcher_of(name, prefix))
        else {
            continue;
        };
        if launcher == own_pid || crate::native_session_owner::unix_pid_exists(launcher) {
            continue;
        }
        let dir = entry.path();
        let Ok(metadata) = std::fs::symlink_metadata(&dir) else {
            continue;
        };
        if !metadata.is_dir() || metadata.uid() != owner {
            continue;
        }
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => {
                debug!(dir = %dir.display(), launcher, "removed an exited launch's private files")
            }
            Err(error) => debug!(
                dir = %dir.display(),
                %error,
                "could not remove an exited launch's private files"
            ),
        }
    }
}

/// Without a cheap liveness check for another process, the directories stay.
#[cfg(not(unix))]
fn remove_exited_launch_dirs(_root: &Path, _prefix: &str) {}
