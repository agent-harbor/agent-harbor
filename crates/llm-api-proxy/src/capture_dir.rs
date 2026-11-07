// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The directory a launch writes its capture artifacts, its relay's tunnel log
//! and its CA copy to (`specs/Remote-LLM-Proxy-Launch.md` § "The relay's tunnel
//! log (decision Q104)", and decision Q115 for the directories above it).
//!
//! By default it is `$TMPDIR/agent-harbor/request-capture/<agent>/<session>/`
//! ([`default_out_dir`]). The session directory was always made owner-only,
//! but the two above it were created with the process's umask, so on a
//! macOS device `request-capture/` and `request-capture/claude/` were
//! `drwxr-xr-x` and any local user could list the session ids under them.
//! [`create_private_dir_all`] creates every missing directory `0700`, and
//! tightens the existing ones of this user from `request-capture/` down to
//! the session's. `agent-harbor/` itself is left as it is: other features keep
//! their own directories under it, and listing it shows only their names.

use std::io;
use std::path::{Path, PathBuf};

/// The default root of every launch's directory:
/// `$TMPDIR/agent-harbor/request-capture`.
pub fn default_capture_root() -> PathBuf {
    std::env::temp_dir().join("agent-harbor").join("request-capture")
}

/// The default directory of `agent`'s session `session_id`, under
/// [`default_capture_root`].
pub fn default_out_dir(agent: &str, session_id: &str) -> PathBuf {
    default_capture_root().join(agent).join(session_id)
}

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
}
