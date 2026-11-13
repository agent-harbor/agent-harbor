// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Descriptor-relative, confined file access for the template apply
//! (`specs/Workspace-Templates.md` §"Server-Side Template Apply", "Write
//! confinement").
//!
//! A path check followed by a path-based write is a time-of-check to
//! time-of-use race: a process that can modify the checkout may replace
//! `.agents`, a template directory or `.ah-workspace` with a symlink between
//! the check and the write. Everything here instead holds the workspace root as
//! an open directory handle and resolves every path *relative to a handle*
//! through [`cap_std`] (`openat2(RESOLVE_BENEATH)` / `openat` with
//! `O_NOFOLLOW` per component on Unix, the equivalent handle-relative calls on
//! Windows). A symlink that stays inside the workspace is followed (the rule
//! the template has always had); one that would leave it, an absolute one
//! included, is refused by the library at the moment of use, so there is no
//! window to win. Once a directory handle is held, a later swap of its name
//! cannot redirect writes made through the handle.
//!
//! References:
//! - <https://docs.rs/cap-std/4.0.3/cap_std/fs/struct.Dir.html>
//! - <https://man7.org/linux/man-pages/man2/openat2.2.html>
//! - <https://man7.org/linux/man-pages/man2/rename.2.html>

use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, OpenOptions};

/// How many external edits made between our read and our rename are absorbed
/// (the patch is re-applied on top of the new content) before giving up.
const MAX_CONFLICTS: usize = 5;

/// Open the workspace root itself. The root is the one path the caller
/// chooses (the CLI's argument, the server's canonicalized configured root), so
/// it is the single ambient lookup; everything below it is handle-relative.
/// `Ok(None)` when it does not exist.
pub(crate) fn open_root(root: &Path) -> Result<Option<Dir>> {
    match Dir::open_ambient_dir(root, ambient_authority()) {
        Ok(dir) => Ok(Some(dir)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("cannot open the workspace directory"),
    }
}

/// Translate an I/O error from a confined operation on `rel` into the
/// template's refusal text. The text names only the workspace-relative path, so
/// it never discloses a host path.
pub(crate) fn refusal(rel: &str, error: std::io::Error) -> anyhow::Error {
    match error.kind() {
        // cap-std reports a path that would leave the sandbox as
        // `PermissionDenied`.
        ErrorKind::PermissionDenied => anyhow::anyhow!(
            "{rel} is a symlink that leaves the workspace; refusing to write through it"
        ),
        _ => anyhow::Error::new(error).context(format!("cannot access {rel}")),
    }
}

/// Open the directory `rel` below `root`, creating it (and its parents) when
/// absent. Returns the handle and whether it had to be created. A component
/// that is not a directory, or a symlink leaving `root`, is refused.
pub(crate) fn ensure_dir(root: &Dir, rel: &str) -> Result<(Dir, bool)> {
    match root.open_dir(rel) {
        Ok(dir) => return Ok((dir, false)),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(refusal(rel, error)),
    }
    root.create_dir_all(rel).map_err(|error| refusal(rel, error))?;
    let dir = root.open_dir(rel).map_err(|error| refusal(rel, error))?;
    Ok((dir, true))
}

/// Read `rel` below `root`. `Ok(None)` when it does not exist. The read is
/// confined, so a swapped-in symlink cannot make a plan echo a file from outside
/// the workspace.
pub(crate) fn read_to_string(root: &Dir, rel: &str) -> Result<Option<String>> {
    match root.read_to_string(rel) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(refusal(rel, error)),
    }
}

/// Create `name` in `dir` only if it does not exist (`O_CREAT | O_EXCL`, which
/// never follows a symlink at the final component) and write `body` to it.
/// Returns whether a file was written; a file that appeared since planning is
/// kept as it is.
pub(crate) fn create_new(dir: &Dir, name: &str, body: &[u8]) -> Result<bool> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    match dir.open_with(name, &options) {
        Ok(mut file) => {
            file.write_all(body).with_context(|| format!("cannot write {name}"))?;
            Ok(true)
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(refusal(name, error)),
    }
}

/// What [`merge_file`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Merged {
    /// The patched text equals the current text; nothing was written.
    Unchanged,
    /// The patched text was published.
    Written,
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Patch the file `rel` below `root` by compare-and-swap, entirely through
/// directory handles.
///
/// `rel` may name a symlink that stays inside the workspace (dotfile managers
/// link such files in); the write then replaces the link's final target rather
/// than turning the link into a regular file, as the path-based writer did. The
/// target is resolved by [`Dir::canonicalize`], which is confined to `root`,
/// and the directory that holds it is then opened through `root` as well.
///
/// The new text is written to a temporary file in the same directory (created
/// `O_EXCL`), flushed, and published with `renameat` inside that directory
/// handle, so a reader sees the old or the new file and never a partial one.
/// Just before publishing, the file is read again: if somebody edited it since
/// `patch` saw it, the staged text is discarded and `patch` is re-applied to
/// the new content (up to [`MAX_CONFLICTS`] times), so an edit made in the race
/// window is kept. The re-read and the rename are two steps, so an edit landing
/// between exactly those two is lost; the previous path-based writer closed
/// that gap with a kernel atomic exchange, which has no handle-relative form
/// in cap-std. That is a lost update of the file's own content, not an escape
/// from the workspace, and is the narrower of the two windows this change
/// weighs.
pub(crate) fn merge_file(
    root: &Dir,
    rel: &str,
    patch: &dyn Fn(&str) -> Result<String>,
) -> Result<Merged> {
    // Resolve a symlinked target to the file that must be replaced.
    let resolved = match root.canonicalize(rel) {
        Ok(path) => path,
        Err(error) if error.kind() == ErrorKind::NotFound => PathBuf::from(rel),
        Err(error) => return Err(refusal(rel, error)),
    };
    let (parent_rel, name) = split_parent(&resolved)?;
    let (dir, _) = match parent_rel {
        Some(parent) => ensure_dir(root, &parent)?,
        None => (
            root.try_clone().context("cannot duplicate the workspace handle")?,
            false,
        ),
    };

    for _ in 0..=MAX_CONFLICTS {
        let base = read_to_string(&dir, &name)?;
        let rendered = patch(base.as_deref().unwrap_or(""))?;
        if base.as_deref() == Some(rendered.as_str()) {
            return Ok(Merged::Unchanged);
        }

        let mode_source = dir.metadata(&name).ok().map(|meta| meta.permissions());
        let temp = stage(&dir, &name, &rendered, mode_source)?;

        #[cfg(test)]
        test_hooks::fire_before_publish();

        // Re-read: an external edit since `patch` ran is merged, not clobbered.
        if read_to_string(&dir, &name)? != base {
            let _ = dir.remove_file(&temp);
            continue;
        }
        if let Err(error) = dir.rename(&temp, &dir, &name) {
            let _ = dir.remove_file(&temp);
            return Err(refusal(rel, error));
        }
        return Ok(Merged::Written);
    }
    bail!("{rel} kept changing while it was being updated; try again")
}

/// Split a root-relative path into its parent directory (`None` for the root)
/// and its final component.
fn split_parent(path: &Path) -> Result<(Option<String>, String)> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("a managed path has no file name")?
        .to_string();
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(|parent| parent.to_str().map(str::to_string))
        .map(|parent| parent.context("a managed path is not valid UTF-8"))
        .transpose()?;
    Ok((parent, name))
}

/// Write `text` to a fresh temporary sibling of `name` in `dir`, keeping the
/// replaced file's permissions, and return the temporary file's name.
fn stage(
    dir: &Dir,
    name: &str,
    text: &str,
    permissions: Option<cap_std::fs::Permissions>,
) -> Result<String> {
    for _ in 0..16 {
        let temp = format!(
            ".{name}.tmp-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt as _;
            options.mode(0o666);
        }
        match dir.open_with(&temp, &options) {
            Ok(mut file) => {
                let written = (|| -> std::io::Result<()> {
                    file.write_all(text.as_bytes())?;
                    if let Some(permissions) = permissions {
                        file.set_permissions(permissions)?;
                    }
                    file.sync_all()
                })();
                if let Err(error) = written {
                    let _ = dir.remove_file(&temp);
                    return Err(error).with_context(|| format!("cannot write {name}"));
                }
                return Ok(temp);
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(refusal(name, error)),
        }
    }
    bail!("cannot create a temporary file next to {name}")
}

/// Injection seams for the race tests. The window between a path check and a
/// write cannot be hit reliably by timing, so the tests play the attacker at
/// the exact points the library marks.
#[cfg(test)]
pub(crate) mod test_hooks {
    use std::cell::RefCell;

    type Hook = Box<dyn FnOnce()>;

    thread_local! {
        static BEFORE_PUBLISH: RefCell<Option<Hook>> = const { RefCell::new(None) };
        static BEFORE_WRITES: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    /// Run `body` with `hook` armed to fire once, after the merged workspace
    /// file is staged and before it is published.
    pub(crate) fn with_before_publish<R>(
        hook: impl FnOnce() + 'static,
        body: impl FnOnce() -> R,
    ) -> R {
        BEFORE_PUBLISH.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        let result = body();
        BEFORE_PUBLISH.with(|slot| slot.borrow_mut().take());
        result
    }

    pub(super) fn fire_before_publish() {
        if let Some(hook) = BEFORE_PUBLISH.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
    }

    /// Run `body` with `hook` armed to fire once, after `apply_plan` has done
    /// every path check and opened the workspace root, before its first write:
    /// the moment a check-then-write implementation is vulnerable.
    pub(crate) fn with_before_writes<R>(
        hook: impl FnOnce() + 'static,
        body: impl FnOnce() -> R,
    ) -> R {
        BEFORE_WRITES.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        let result = body();
        BEFORE_WRITES.with(|slot| slot.borrow_mut().take());
        result
    }

    pub(crate) fn fire_before_writes() {
        if let Some(hook) = BEFORE_WRITES.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
    }
}
