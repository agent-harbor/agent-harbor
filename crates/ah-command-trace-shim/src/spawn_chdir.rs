// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The directory a `posix_spawn` child will run in, when its file actions
//! change directory (Linux, glibc ≥ 2.29).
//!
//! Spec: `specs/Command-Execution-Tracing.md` § 8.
//! `posix_spawn_file_actions_addchdir_np` and `addfchdir_np`
//! (<https://man7.org/linux/man-pages/man3/posix_spawn_file_actions_addchdir_np.3.html>)
//! make the child change directory before it execs, so the veto must judge a
//! spawn's relative operands against **that** directory, not the caller's —
//! `rm -rf ..` from a spawn into `/home/user/project` removes `/home/user`.
//! Rust's `Command::current_dir` takes this path where glibc offers it.
//!
//! The child performs its file actions in the order they were added
//! (posix_spawn(3)), so the hooks record each one against the file-actions
//! object, and [`directory_for`] replays them **when the spawn happens**: a
//! relative `addchdir` is resolved from the caller's directory at that moment,
//! a descriptor an `addfchdir` names is followed through any earlier
//! `addopen`, `adddup2`, `addclose` or `addclosefrom` that gave it another
//! file, and a descriptor the caller still holds is named by its `/proc` link
//! at that moment. A directory that cannot be named — a descriptor that is
//! closed, or no directory — is unknown, and a destructive-class spawn with
//! an unknown directory is refused. Destroying (or re-initialising) the
//! object forgets it.

use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// What a file-actions object's directory changes amount to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpawnDirectory {
    /// The child will run here.
    Known(PathBuf),
    /// The child changes into a directory this cannot name.
    Unknown,
}

/// One recorded file action, as the child will perform it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    /// `addopen(fd, path, …)`: `fd` becomes `path`, from the child's
    /// directory at that point.
    Open { fd: libc::c_int, path: Vec<u8> },
    /// `adddup2(from, to)`: `to` becomes whatever `from` is.
    Dup2 { from: libc::c_int, to: libc::c_int },
    /// `addclose(fd)`.
    Close { fd: libc::c_int },
    /// `addclosefrom_np(from)`: every descriptor from `from` up.
    CloseFrom { from: libc::c_int },
    /// `addchdir_np(path)`.
    Chdir { path: Vec<u8> },
    /// `addfchdir_np(fd)`.
    Fchdir { fd: libc::c_int },
}

/// The file-actions objects with recorded actions, by address.
///
/// Every spawn with redirected standard streams adds actions, so the table is
/// bounded: past [`MAX_OBJECTS`] the oldest object **without** a directory
/// change is forgotten first (forgetting one with a change would let its
/// spawn be judged in the wrong directory). An object leaked without
/// `destroy` therefore costs a bounded slot, never correctness.
static RECORDED: Mutex<Vec<(usize, Vec<Action>)>> = Mutex::new(Vec::new());

/// The most file-actions objects tracked at once.
const MAX_OBJECTS: usize = 1024;

fn key(actions: *const libc::posix_spawn_file_actions_t) -> usize {
    actions as usize
}

fn changes_directory(list: &[Action]) -> bool {
    list.iter()
        .any(|action| matches!(action, Action::Chdir { .. } | Action::Fchdir { .. }))
}

fn record(actions: *const libc::posix_spawn_file_actions_t, action: Action) {
    let Ok(mut recorded) = RECORDED.lock() else {
        return;
    };
    if let Some((_, list)) = recorded.iter_mut().find(|(k, _)| *k == key(actions)) {
        list.push(action);
        return;
    }
    if recorded.len() >= MAX_OBJECTS {
        if let Some(oldest) = recorded.iter().position(|(_, list)| !changes_directory(list)) {
            recorded.remove(oldest);
        }
    }
    recorded.push((key(actions), vec![action]));
}

/// Record `addopen(actions, fd, path, …)`.
pub fn record_open(actions: *const libc::posix_spawn_file_actions_t, fd: libc::c_int, path: &[u8]) {
    record(
        actions,
        Action::Open {
            fd,
            path: path.to_vec(),
        },
    );
}

/// Record `adddup2(actions, from, to)`.
pub fn record_dup2(
    actions: *const libc::posix_spawn_file_actions_t,
    from: libc::c_int,
    to: libc::c_int,
) {
    record(actions, Action::Dup2 { from, to });
}

/// Record `addclose(actions, fd)`.
pub fn record_close(actions: *const libc::posix_spawn_file_actions_t, fd: libc::c_int) {
    record(actions, Action::Close { fd });
}

/// Record `addclosefrom_np(actions, from)`.
pub fn record_close_from(actions: *const libc::posix_spawn_file_actions_t, from: libc::c_int) {
    record(actions, Action::CloseFrom { from });
}

/// Record `addchdir_np(actions, path)`.
pub fn record_chdir(actions: *const libc::posix_spawn_file_actions_t, path: &[u8]) {
    record(
        actions,
        Action::Chdir {
            path: path.to_vec(),
        },
    );
}

/// Record `addfchdir_np(actions, fd)`.
pub fn record_fchdir(actions: *const libc::posix_spawn_file_actions_t, fd: libc::c_int) {
    record(actions, Action::Fchdir { fd });
}

/// Forget `actions` (`posix_spawn_file_actions_destroy`, or a re-`init` of
/// the same storage).
pub fn forget(actions: *const libc::posix_spawn_file_actions_t) {
    if let Ok(mut recorded) = RECORDED.lock() {
        recorded.retain(|(k, _)| *k != key(actions));
    }
}

/// The directory a spawn with `actions` runs its child in, when its file
/// actions change it; `None` when they do not (or there are none).
pub fn directory_for(actions: *const libc::posix_spawn_file_actions_t) -> Option<SpawnDirectory> {
    if actions.is_null() {
        return None;
    }
    let list = {
        let recorded = RECORDED.lock().ok()?;
        recorded
            .iter()
            .find(|(k, _)| *k == key(actions))
            .map(|(_, list)| list.clone())?
    };
    replay(&list, std::env::current_dir().ok(), &caller_descriptor)
}

/// What the caller's descriptor `fd` names now, when it is a directory.
fn caller_descriptor(fd: libc::c_int) -> SpawnDirectory {
    std::fs::read_link(format!("/proc/self/fd/{fd}"))
        .ok()
        .filter(|dir| dir.is_absolute() && dir.is_dir())
        .map_or(SpawnDirectory::Unknown, SpawnDirectory::Known)
}

/// Play `list` as the child would, from `start` (the caller's directory),
/// with `inherited` naming the descriptors the child inherits. `None` when
/// the actions change no directory.
fn replay(
    list: &[Action],
    start: Option<PathBuf>,
    inherited: &dyn Fn(libc::c_int) -> SpawnDirectory,
) -> Option<SpawnDirectory> {
    if !changes_directory(list) {
        return None;
    }
    let mut cwd = start.map_or(SpawnDirectory::Unknown, SpawnDirectory::Known);
    // What each descriptor the actions touched names (Unknown: closed, or not
    // a directory this can name); the latest entry for a descriptor wins.
    let mut descriptors: Vec<(libc::c_int, SpawnDirectory)> = Vec::new();
    let mut closed_from: Option<libc::c_int> = None;
    let lookup =
        |descriptors: &[(libc::c_int, SpawnDirectory)], closed_from: Option<libc::c_int>, fd| {
            if let Some((_, dir)) = descriptors.iter().rev().find(|(f, _)| *f == fd) {
                return dir.clone();
            }
            if closed_from.is_some_and(|from| fd >= from) {
                return SpawnDirectory::Unknown;
            }
            inherited(fd)
        };
    for action in list {
        match action {
            Action::Open { fd, path } => {
                let opened = resolve(&cwd, path);
                descriptors.push((*fd, opened));
            }
            Action::Dup2 { from, to } => {
                let from = lookup(&descriptors, closed_from, *from);
                descriptors.push((*to, from));
            }
            Action::Close { fd } => descriptors.push((*fd, SpawnDirectory::Unknown)),
            Action::CloseFrom { from } => {
                descriptors.retain(|(fd, _)| fd < from);
                closed_from = Some(closed_from.map_or(*from, |earlier| earlier.min(*from)));
            }
            Action::Chdir { path } => cwd = resolve(&cwd, path),
            Action::Fchdir { fd } => cwd = lookup(&descriptors, closed_from, *fd),
        }
    }
    Some(cwd)
}

/// `path` from `from`: absolute as it is, relative joined, and unknown from
/// an unknown directory.
fn resolve(from: &SpawnDirectory, path: &[u8]) -> SpawnDirectory {
    let path = Path::new(std::ffi::OsStr::from_bytes(path));
    if path.is_absolute() {
        return SpawnDirectory::Known(path.to_path_buf());
    }
    match from {
        SpawnDirectory::Known(dir) => SpawnDirectory::Known(dir.join(path)),
        SpawnDirectory::Unknown => SpawnDirectory::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(path: &str) -> Option<SpawnDirectory> {
        Some(SpawnDirectory::Known(PathBuf::from(path)))
    }

    /// The child's directory, replayed in order: absolute and relative
    /// changes, a descriptor an earlier action opened or duplicated, a closed
    /// one, and an object with no directory change at all.
    #[test]
    fn a_spawns_directory_follows_its_file_actions_in_order() {
        let inherited = |fd| {
            if fd == 9 {
                SpawnDirectory::Known(PathBuf::from("/srv/harmless"))
            } else {
                SpawnDirectory::Unknown
            }
        };
        let run = |list: &[Action]| replay(list, Some(PathBuf::from("/srv/caller")), &inherited);
        let chdir = |path: &str| Action::Chdir {
            path: path.as_bytes().to_vec(),
        };

        assert_eq!(run(&[Action::Dup2 { from: 3, to: 1 }]), None);
        assert_eq!(
            run(&[chdir("/srv/project"), chdir("..")]),
            known("/srv/project/..")
        );
        assert_eq!(run(&[chdir("build")]), known("/srv/caller/build"));
        // The caller's own descriptor 9.
        assert_eq!(run(&[Action::Fchdir { fd: 9 }]), known("/srv/harmless"));
        // Descriptor 9 reopened by the child before the fchdir.
        let open = Action::Open {
            fd: 9,
            path: b"/home/user".to_vec(),
        };
        assert_eq!(run(&[open, Action::Fchdir { fd: 9 }]), known("/home/user"));
        // ... or given descriptor 7's file, which the caller does not hold.
        assert_eq!(
            run(&[Action::Dup2 { from: 7, to: 9 }, Action::Fchdir { fd: 9 }]),
            Some(SpawnDirectory::Unknown)
        );
        // ... or closed.
        assert_eq!(
            run(&[Action::Close { fd: 9 }, Action::Fchdir { fd: 9 }]),
            Some(SpawnDirectory::Unknown)
        );
        assert_eq!(
            run(&[Action::CloseFrom { from: 3 }, Action::Fchdir { fd: 9 }]),
            Some(SpawnDirectory::Unknown)
        );
        // A relative open is resolved from the child's directory at that point.
        let relative = Action::Open {
            fd: 9,
            path: b"sub".to_vec(),
        };
        assert_eq!(
            run(&[chdir("/srv/project"), relative, Action::Fchdir { fd: 9 }]),
            known("/srv/project/sub")
        );
    }

    /// Recording and forgetting by file-actions address.
    #[test]
    fn recorded_actions_are_kept_per_object_until_forgotten() {
        let a = 0x1000 as *const libc::posix_spawn_file_actions_t;
        let b = 0x2000 as *const libc::posix_spawn_file_actions_t;
        assert_eq!(directory_for(a), None);
        record_chdir(a, b"/srv/project");
        record_dup2(b, 3, 1);
        assert_eq!(directory_for(a), known("/srv/project"));
        assert_eq!(directory_for(b), None);
        record_fchdir(b, -1);
        assert_eq!(directory_for(b), Some(SpawnDirectory::Unknown));
        forget(a);
        forget(b);
        assert_eq!(directory_for(a), None);
        assert_eq!(directory_for(b), None);
    }
}
