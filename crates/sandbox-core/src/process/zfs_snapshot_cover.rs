// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Covers the snapshot control directory (`.zfs`) of every ZFS dataset the
//! sandbox can see, so that a workload sees the datasets' present content only.
//!
//! Spec: `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.2.
//!
//! The datasets come from the sandbox's own mount table. A mount that shows
//! only a part of a dataset (a bind of a folder or of one file) has no control
//! directory and is left out. The cover is an empty read-only tmpfs, made after
//! every bind of the setup: a later one could show a dataset's root without its
//! cover.
//!
//! A control directory that does not exist, or that neither the setup process
//! nor the workload's own identity can reach, needs no cover. Any other
//! failure stops the launch, and so does a launch that works in a snapshot.

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use nix::libc;
use nix::mount::{MsFlags, mount};
use nix::unistd::{Gid, Uid, geteuid, setfsgid, setfsuid};

use sandbox_fs::policy::WritePlan;

use super::ProcessManager;
use super::fs_policy::resolved;
use crate::Result;
use crate::error::Error;

/// The name of the control directory in a dataset's root.
const CONTROL_DIR: &str = ".zfs";

/// One line of `/proc/<pid>/mountinfo`, as far as the covers need it
/// (`proc_pid_mountinfo(5)`).
#[derive(Debug, PartialEq, Eq)]
pub(super) struct MountEntry {
    /// The directory of the filesystem that forms the root of this mount:
    /// `/` for a whole filesystem, something else for a bind of a part of it.
    root: Vec<u8>,
    pub(super) mount_point: PathBuf,
    pub(super) fs_type: Vec<u8>,
}

/// Parse a mount table. It is bytes, not text: a mount point need not be
/// UTF-8. A line that does not parse is an error, since skipping it could
/// leave out a mount that needs a cover.
pub(super) fn parse_mountinfo(table: &[u8]) -> io::Result<Vec<MountEntry>> {
    table
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            parse_mountinfo_line(line).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "unexpected mount table line: {}",
                        String::from_utf8_lossy(line)
                    ),
                )
            })
        })
        .collect()
}

/// Fields: mount id, parent id, device, root, mount point, options, any
/// number of tags, `-`, filesystem type, source, super options.
fn parse_mountinfo_line(line: &[u8]) -> Option<MountEntry> {
    let mut fields = line.split(|b| *b == b' ');
    let root = unescape(fields.nth(3)?);
    let mount_point = unescape(fields.next()?);
    let fs_type = fields.skip_while(|field| *field != b"-").nth(1)?;
    Some(MountEntry {
        root,
        mount_point: PathBuf::from(OsString::from_vec(mount_point)),
        fs_type: fs_type.to_vec(),
    })
}

/// Undo the octal escapes (`\040` for a space) the kernel writes in the
/// paths of a mount table.
fn unescape(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut rest = raw;
    while let Some((&first, tail)) = rest.split_first() {
        if let (
            b'\\',
            [
                a @ b'0'..=b'3',
                b @ b'0'..=b'7',
                c @ b'0'..=b'7',
                after @ ..,
            ],
        ) = (first, tail)
        {
            out.push((a - b'0') * 64 + (b - b'0') * 8 + (c - b'0'));
            rest = after;
        } else {
            out.push(first);
            rest = tail;
        }
    }
    out
}

/// The control directories to cover for a mount table: one for each mount
/// point that shows the root of a ZFS dataset, parents before children. A
/// mount below a listed control directory disappears behind that one's cover
/// and is left out.
fn zfs_control_dirs(mounts: &[MountEntry]) -> Vec<PathBuf> {
    let mut mount_points: Vec<&PathBuf> = mounts
        .iter()
        .filter(|entry| entry.fs_type == b"zfs" && entry.root == b"/")
        .map(|entry| &entry.mount_point)
        .collect();
    mount_points.sort();
    mount_points.dedup();
    let mut controls: Vec<PathBuf> = Vec::new();
    for mount_point in mount_points {
        if !controls.iter().any(|control| mount_point.starts_with(control)) {
            controls.push(mount_point.join(CONTROL_DIR));
        }
    }
    controls
}

/// What became of one control directory.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Cover {
    Covered,
    /// It does not exist: the dataset has it disabled, its root is itself
    /// behind another mount, or the mount shows a single file.
    Absent,
    /// This identity may not search a directory on the way to it.
    Denied,
}

/// Why `path` needs no cover for the calling identity, or `None` when that
/// identity can reach it.
pub(super) fn needs_no_cover(path: &Path) -> io::Result<Option<Cover>> {
    let looked_up = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path);
    match looked_up {
        Ok(_) => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Some(Cover::Absent)),
        Err(e) if e.raw_os_error() == Some(libc::EACCES) => Ok(Some(Cover::Denied)),
        Err(e) if e.raw_os_error() == Some(libc::ENOTDIR) && lies_below_a_file(path) => {
            Ok(Some(Cover::Absent))
        }
        Err(e) => Err(e),
    }
}

/// Whether the parent of `path` is something other than a directory, as the
/// mount point of a single file bound from a dataset is. Nothing lies below
/// it. A `path` that is itself a file or a link does not count.
fn lies_below_a_file(path: &Path) -> bool {
    path.parent()
        .is_some_and(|parent| std::fs::symlink_metadata(parent).is_ok_and(|meta| !meta.is_dir()))
}

/// Cover `control` if the calling identity can reach it. The lookup comes
/// first so that "may not reach it" is never confused with "may not mount
/// there", which is a failure.
pub(super) fn cover_if_reachable(control: &Path) -> io::Result<Cover> {
    if let Some(reason) = needs_no_cover(control)? {
        return Ok(reason);
    }
    mount(
        Some("tmpfs"),
        control,
        Some("tmpfs"),
        MsFlags::MS_RDONLY | MsFlags::MS_NOSUID | MsFlags::MS_NODEV | MsFlags::MS_NOEXEC,
        Some("size=4k,mode=0555"),
    )?;
    Ok(Cover::Covered)
}

/// Whether a directory on the way to `path` refuses this process although it
/// belongs to `uid`, who could therefore open it later.
fn denied_by_own_directory(path: &Path, uid: u32) -> bool {
    let mut ancestors: Vec<&Path> = path.ancestors().skip(1).collect();
    ancestors.reverse();
    // The deepest directory that can still be examined is the refusing one.
    ancestors
        .into_iter()
        .map_while(|dir| std::fs::symlink_metadata(dir).ok())
        .last()
        .is_some_and(|meta| meta.uid() == uid || meta.uid() == geteuid().as_raw())
}

/// Path lookups with the workload's user and group while it lives.
///
/// With subordinate ids the setup process is the namespace's root, mapped to
/// a subordinate id; the workload becomes the caller. Ownership or an ACL can
/// then admit the workload where the setup process is refused. Changing the
/// filesystem ids keeps `CAP_SYS_ADMIN`, so the mounts still work, but clears
/// the parent-death signal and the dumpable flag (`prctl(2)`); both are put
/// back at each change.
pub(super) struct WorkloadFsIds {
    previous_uid: Uid,
    previous_gid: Gid,
}

impl WorkloadFsIds {
    /// `None` when this process cannot take the ids: then no privilege drop
    /// to them is possible either, and the workload keeps this process's own.
    pub(super) fn assume(uid: u32, gid: u32) -> io::Result<Option<Self>> {
        let (uid, gid) = (Uid::from_raw(uid), Gid::from_raw(gid));
        keeping_process_flags(|| {
            let guard = Self {
                previous_gid: setfsgid(gid),
                previous_uid: setfsuid(uid),
            };
            // The calls report no failure; a second one returns what is set.
            (setfsgid(gid) == gid && setfsuid(uid) == uid).then_some(guard)
        })
    }
}

impl Drop for WorkloadFsIds {
    fn drop(&mut self) {
        let restored = keeping_process_flags(|| {
            setfsuid(self.previous_uid);
            setfsgid(self.previous_gid);
        });
        if let Err(e) = restored {
            super::abort_sandbox_setup(format_args!(
                "Failed to restore the sandbox setup's process flags: {e}"
            ));
        }
    }
}

/// Run `change`, a change of credentials, and put back the parent-death
/// signal and the dumpable flag it clears.
fn keeping_process_flags<T>(change: impl FnOnce() -> T) -> io::Result<T> {
    let mut signal: libc::c_int = 0;
    // SAFETY: PR_GET_PDEATHSIG writes one int to the valid pointer given;
    // PR_GET_DUMPABLE takes no pointer.
    let dumpable = unsafe {
        if libc::prctl(libc::PR_GET_PDEATHSIG, &mut signal as *mut libc::c_int) != 0 {
            return Err(io::Error::last_os_error());
        }
        libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0)
    };
    let changed = change();
    // SAFETY: plain prctl calls on the calling process, integer arguments.
    // The kernel accepts only 0 and 1 for the dumpable flag.
    unsafe {
        if libc::prctl(libc::PR_SET_PDEATHSIG, signal as libc::c_ulong, 0, 0, 0) != 0
            || (dumpable == 1 && libc::prctl(libc::PR_SET_DUMPABLE, 1, 0, 0, 0) != 0)
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(changed)
}

/// Cover the control directory of every ZFS dataset in `table`, for a
/// workload that will run as `uid` and `gid`. A launch that works below one, in
/// one of `launch_paths`, is refused. Returns how many were covered.
fn cover_zfs_control_dirs(
    table: &[u8],
    launch_paths: &[PathBuf],
    uid: u32,
    gid: u32,
) -> Result<usize> {
    let mounts = parse_mountinfo(table)
        .map_err(|e| Error::Execution(format!("read the sandbox's mount table: {e}")))?;
    let controls = zfs_control_dirs(&mounts);
    for control in &controls {
        if let Some(path) = launch_paths.iter().find(|path| path.starts_with(control)) {
            return Err(Error::Execution(format!(
                "the launch works in the ZFS snapshot {}, which the sandbox hides; use a copy or \
                 a clone of it",
                path.display()
            )));
        }
    }
    cover_as_setup_or_workload(controls, uid, gid)
}

/// Cover each snapshot directory in `controls` that this process or a
/// workload running as `uid` and `gid` can reach, and return how many were
/// covered. A server or a closed directory may refuse this process, which is
/// not the user when the sandbox has subordinate ids, and admit the workload;
/// so what this process may not reach is looked up again as the workload.
pub(super) fn cover_as_setup_or_workload(
    controls: Vec<PathBuf>,
    uid: u32,
    gid: u32,
) -> Result<usize> {
    let failed = |control: &Path, e: io::Error| {
        Error::Execution(format!(
            "cover the snapshot directory {}: {e}",
            control.display()
        ))
    };
    let mut covered = 0;
    let mut denied = Vec::new();
    for control in controls {
        match cover_if_reachable(&control).map_err(|e| failed(&control, e))? {
            Cover::Covered => covered += 1,
            Cover::Absent => {
                tracing::debug!(control = %control.display(), "no snapshot directory");
            }
            Cover::Denied => denied.push(control),
        }
    }
    if denied.is_empty() {
        return Ok(covered);
    }
    let _as_workload = WorkloadFsIds::assume(uid, gid)
        .map_err(|e| Error::Execution(format!("look up paths as the workload: {e}")))?;
    for control in denied {
        match cover_if_reachable(&control).map_err(|e| failed(&control, e))? {
            Cover::Covered => covered += 1,
            Cover::Denied if denied_by_own_directory(&control, uid) => {
                return Err(failed(
                    &control,
                    io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "a directory on the way to it is closed, but belongs to the user the \
                         command runs as",
                    ),
                ));
            }
            Cover::Absent | Cover::Denied => {
                tracing::debug!(
                    control = %control.display(),
                    "snapshot directory out of the workload's reach"
                );
            }
        }
    }
    Ok(covered)
}

impl ProcessManager {
    /// The paths this launch works in, resolved: its mounts and overlays, its
    /// writable areas and endpoints, and its working directory.
    fn launch_paths(&self, plan: &WritePlan) -> Vec<PathBuf> {
        let mut paths = self.sandbox_mount_targets();
        paths.extend(plan.overlays.iter().cloned());
        paths.extend(plan.writable.iter().cloned());
        paths.extend(plan.ipc_endpoint_dirs.iter().cloned());
        paths.extend(plan.preserved_ipc_paths.iter().cloned());
        match &self.config.working_dir {
            Some(dir) => paths.push(PathBuf::from(dir)),
            None => paths.extend(std::env::current_dir()),
        }
        paths.iter().map(|path| resolved(path)).collect()
    }

    /// Cover the control directory of every ZFS dataset the sandbox can see,
    /// for a workload that will run as `uid` and `gid`. Runs after every bind
    /// of the setup; fails closed (see the module documentation).
    pub(super) fn hide_zfs_snapshot_dirs(
        &self,
        uid: u32,
        gid: u32,
        plan: &WritePlan,
    ) -> Result<()> {
        let table = std::fs::read("/proc/self/mountinfo")
            .map_err(|e| Error::Execution(format!("read the sandbox's mount table: {e}")))?;
        let covered = cover_zfs_control_dirs(&table, &self.launch_paths(plan), uid, gid)?;
        tracing::debug!(covered, "ZFS snapshot directories covered");
        Ok(())
    }
}

#[cfg(test)]
#[path = "zfs_snapshot_cover_tests.rs"]
mod tests;
