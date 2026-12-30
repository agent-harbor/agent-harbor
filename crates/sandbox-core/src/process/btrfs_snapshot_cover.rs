// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Covers the Btrfs snapshots that lie as ordinary directories in the
//! sandbox's view, so that a workload sees present content only.
//!
//! Spec: `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.2.
//!
//! Every Btrfs mount in the sandbox's own mount table is walked by the
//! kernel's list of subvolumes, not by reading directories. Covered are:
//!
//! - each read-only subvolume (a snapshot, or a received copy of one);
//! - each subvolume the Btrfs provider made, by its name
//!   ([`is_btrfs_provider_copy`]), writable or not;
//! - each subvolume's `.snapshots` directory whole: that is where snapshot
//!   tools put new ones, also while the sandbox runs.
//!
//! The folder the launch works in stays usable when it lies in one of them,
//! and only that folder: everything around it is covered. The copy that a
//! branch view shows at the workspace's place shows the same at its own path,
//! with everything hidden in the workspace hidden there too: a nested launcher
//! compares the two places. Any other path the launch grants in a covered copy
//! is refused before the first mount. Other writable
//! snapshots stay visible; the launch names those with a copy of the home.
//!
//! The walk runs with the setup process's identity and with the workload's
//! (see [`super::zfs_snapshot_cover`]). What neither can reach needs no cover;
//! any other failure stops the launch.
//!
//! The ioctls and their structures are the kernel's ABI
//! (`include/uapi/linux/btrfs.h`, Linux 4.18). None of the three needs a
//! privilege.

use std::ffi::OsStr;
use std::io::{self, Write as _};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use ah_domain_types::fs_snapshots::is_btrfs_provider_copy;
use nix::fcntl::AtFlags;
use nix::libc;
use nix::mount::{MsFlags, mount};
use nix::sys::stat::{Mode, umask};
use nix::unistd::{AccessFlags, faccessat};
use sandbox_fs::mount_api;

use super::ProcessManager;
use super::copy_roots::{credential_copy_at, home_copy_at};
use super::fs_policy::{resolved, top_level_under};
use super::zfs_snapshot_cover::{
    Cover, MountEntry, WorkloadFsIds, cover_if_reachable, needs_no_cover, parse_mountinfo,
};
use crate::Result;
use crate::error::Error;

/// The directory snapshot tools keep a subvolume's snapshots in.
const SNAPSHOTS_DIR: &str = ".snapshots";

/// `BTRFS_SUPER_MAGIC` (`include/uapi/linux/magic.h`).
const BTRFS_SUPER_MAGIC: u64 = 0x9123_683E;
/// `BTRFS_ROOT_SUBVOL_RDONLY` (`include/uapi/linux/btrfs_tree.h`).
const SUBVOL_RDONLY: u64 = 1;
/// `BTRFS_FIRST_FREE_OBJECTID`: the inode number of every subvolume's root.
const SUBVOLUME_ROOT_INODE: u64 = 256;

/// `struct btrfs_ioctl_get_subvol_info_args`.
#[repr(C)]
struct SubvolInfo {
    treeid: u64,
    name: [u8; 256],
    parent_id: u64,
    dirid: u64,
    generation: u64,
    flags: u64,
    uuid: [u8; 16],
    parent_uuid: [u8; 16],
    received_uuid: [u8; 16],
    /// Transaction ids, times and reserved words; not read here.
    rest: [u64; 20],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RootRef {
    treeid: u64,
    dirid: u64,
}

const MAX_ROOT_REFS: usize = 255;

/// `struct btrfs_ioctl_get_subvol_rootref_args`.
#[repr(C)]
struct SubvolRootRefs {
    min_treeid: u64,
    refs: [RootRef; MAX_ROOT_REFS],
    count: u8,
    align: [u8; 7],
}

const LOOKUP_PATH_LEN: usize = 3824;

/// `struct btrfs_ioctl_ino_lookup_user_args`.
#[repr(C)]
struct InoLookupUser {
    dirid: u64,
    treeid: u64,
    /// Out: the subvolume's name.
    name: [u8; 256],
    /// Out: its directory, relative to the descriptor's, ending in `/`.
    path: [u8; LOOKUP_PATH_LEN],
}

const _: () = assert!(std::mem::size_of::<SubvolInfo>() == 504);
const _: () = assert!(std::mem::size_of::<SubvolRootRefs>() == 4096);
const _: () = assert!(std::mem::size_of::<InoLookupUser>() == 4096);

/// `_IOC(direction, BTRFS_IOCTL_MAGIC, number, size)`, generic encoding.
const fn request(direction: u32, number: u32, size: usize) -> u32 {
    (direction << 30) | ((size as u32) << 16) | (0x94 << 8) | number
}
const GET_SUBVOL_INFO: u32 = request(2, 60, std::mem::size_of::<SubvolInfo>());
const GET_SUBVOL_ROOTREF: u32 = request(3, 61, std::mem::size_of::<SubvolRootRefs>());
const INO_LOOKUP_USER: u32 = request(3, 62, std::mem::size_of::<InoLookupUser>());

/// Run `request` on `dir`.
///
/// # Safety
///
/// `T` must be the structure the request reads and writes.
unsafe fn btrfs_ioctl<T>(dir: &OwnedFd, request: u32, args: &mut T) -> io::Result<()> {
    // SAFETY: `args` is valid for reads and writes of its own size, which the
    // request encodes; the caller vouches that it is the right structure.
    ioctl_result(request, unsafe {
        libc::ioctl(dir.as_raw_fd(), request as _, args as *mut T)
    })
}

/// Some kernels answer a successful [`GET_SUBVOL_INFO`] with a positive number,
/// and `errno` is then left from an earlier call. The other requests fill
/// their structure only when they answer 0.
fn ioctl_result(request: u32, answer: libc::c_int) -> io::Result<()> {
    match answer {
        0 => Ok(()),
        1.. if request == GET_SUBVOL_INFO => Ok(()),
        1.. => Err(io::Error::other(format!(
            "unexpected ioctl answer {answer}"
        ))),
        _ => Err(io::Error::last_os_error()),
    }
}

fn subvol_info(dir: &OwnedFd) -> io::Result<SubvolInfo> {
    // SAFETY: plain integers and byte arrays; all zeros is a valid value.
    let mut info: SubvolInfo = unsafe { std::mem::zeroed() };
    // SAFETY: the structure of this request.
    unsafe { btrfs_ioctl(dir, GET_SUBVOL_INFO, &mut info) }?;
    Ok(info)
}

/// The subvolumes directly below the one `dir` lies in.
fn child_subvolumes(dir: &OwnedFd) -> io::Result<Vec<RootRef>> {
    let mut children = Vec::new();
    let mut min_treeid = 0;
    loop {
        // SAFETY: as in `subvol_info`.
        let mut page: SubvolRootRefs = unsafe { std::mem::zeroed() };
        page.min_treeid = min_treeid;
        // SAFETY: the structure of this request.
        let more = match unsafe { btrfs_ioctl(dir, GET_SUBVOL_ROOTREF, &mut page) } {
            Ok(()) => false,
            // A full page, and there are more; the kernel moved `min_treeid`.
            Err(e) if e.raw_os_error() == Some(libc::EOVERFLOW) => true,
            Err(e) => return Err(e),
        };
        children.extend_from_slice(&page.refs[..usize::from(page.count)]);
        if !more {
            return Ok(children);
        }
        if page.min_treeid <= min_treeid {
            return Err(io::Error::other("the subvolume list does not advance"));
        }
        min_treeid = page.min_treeid;
    }
}

/// Where `child` lies below `dir`. `None` when it does not lie below it, when
/// this identity may not look there, or when it is gone.
fn child_path(dir: &OwnedFd, child: RootRef) -> io::Result<Option<PathBuf>> {
    // SAFETY: as in `subvol_info`.
    let mut args: InoLookupUser = unsafe { std::mem::zeroed() };
    args.dirid = child.dirid;
    args.treeid = child.treeid;
    // SAFETY: the structure of this request.
    match unsafe { btrfs_ioctl(dir, INO_LOOKUP_USER, &mut args) } {
        Ok(()) => {}
        Err(e) if matches!(e.raw_os_error(), Some(libc::EACCES | libc::ENOENT)) => {
            return Ok(None);
        }
        Err(e) => return Err(e),
    }
    Ok(Some(
        Path::new(c_bytes(&args.path)).join(c_bytes(&args.name)),
    ))
}

fn c_bytes(buffer: &[u8]) -> &OsStr {
    let end = buffer.iter().position(|b| *b == 0).unwrap_or(buffer.len());
    OsStr::from_bytes(&buffer[..end])
}

/// Open a directory for the ioctls, which an `O_PATH` descriptor refuses.
fn open_dir(path: &Path) -> io::Result<OwnedFd> {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .map(OwnedFd::from)
}

/// `dir` may be an `O_PATH` descriptor.
fn is_btrfs(dir: &OwnedFd) -> io::Result<bool> {
    // SAFETY: plain integers; all zeros is a valid value.
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: a valid descriptor and a valid structure to fill.
    if unsafe { libc::fstatfs(dir.as_raw_fd(), &mut stat) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat.f_type as u64 == BTRFS_SUPER_MAGIC)
}

/// Where the walks start, parents first: the Btrfs mount points, and `known`,
/// places a parent directory that cannot be listed would hide from them.
/// Nothing when no Btrfs is mounted.
fn walk_starts(mounts: &[MountEntry], known: &[PathBuf]) -> Vec<PathBuf> {
    let mut points: Vec<PathBuf> = mounts
        .iter()
        .filter(|entry| entry.fs_type == b"btrfs")
        .map(|entry| entry.mount_point.clone())
        .collect();
    if !points.is_empty() {
        points.extend_from_slice(known);
    }
    points.sort();
    points.dedup();
    points
}

/// `e` with the step and the place it happened at.
fn at(step: &str, path: &Path, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{step} {}: {e}", path.display()))
}

/// Whether the subvolume at `path` has a name the Btrfs provider gives.
fn is_provider_copy(path: &Path) -> bool {
    path.file_name().and_then(OsStr::to_str).is_some_and(is_btrfs_provider_copy)
}

/// Whether the subvolume at `path` is read-only, for one that may be entered
/// but not opened: the kernel answers a write check with `EROFS` before it
/// looks at the permissions (`btrfs_permission`, `fs/btrfs/inode.c`). Asked
/// with the effective ids, which the way to `path` was looked up with.
fn is_closed_read_only(path: &Path) -> bool {
    faccessat(None, path, AccessFlags::W_OK, AtFlags::AT_EACCESS) == Err(nix::errno::Errno::EROFS)
}

/// The uuid of the subvolume the directory `path` lies in, if it can be told.
fn subvolume_uuid(path: &Path) -> Option<[u8; 16]> {
    let uuid = open_dir(path).and_then(|dir| {
        if is_btrfs(&dir)? {
            subvol_info(&dir).map(|info| Some(info.uuid))
        } else {
            Ok(None)
        }
    });
    uuid.unwrap_or_else(|e| {
        tracing::debug!(path = %path.display(), error = %e, "subvolume cannot be examined");
        None
    })
}

/// A writable snapshot the walk left visible.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WritableSnapshot {
    path: PathBuf,
    /// The uuid of the subvolume it was taken from.
    source: [u8; 16],
}

/// The most paths [`home_copies_warning`] names.
const MAX_NAMED_COPIES: usize = 5;

/// The snapshots among `snapshots` that hold a copy of `home`: those taken
/// from the subvolume the home lies in, and those in which the home's path
/// exists, from `/` or from the root of its subvolume.
fn home_copies<'a>(snapshots: &'a [WritableSnapshot], home: &Path) -> Vec<&'a Path> {
    let home = resolved(home);
    let source = subvolume_uuid(&home);
    let subvolume_root = source.and_then(|_| {
        home.ancestors().find(|dir| {
            std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.ino() == SUBVOLUME_ROOT_INODE)
        })
    });
    let places: Vec<&Path> = [Some(Path::new("/")), subvolume_root]
        .into_iter()
        .flatten()
        .filter_map(|root| home.strip_prefix(root).ok())
        .filter(|place| !place.as_os_str().is_empty())
        .collect();
    let holds = |copy: PathBuf| {
        copy.try_exists().unwrap_or_else(|e| {
            tracing::debug!(path = %copy.display(), error = %e, "cannot be examined");
            false
        })
    };
    snapshots
        .iter()
        .filter(|snapshot| {
            source == Some(snapshot.source)
                || places.iter().any(|place| holds(snapshot.path.join(place)))
        })
        .map(|snapshot| snapshot.path.as_path())
        .collect()
}

/// Every subvolume the calling identity can examine from `starts`: its uuid
/// and the uuid of the subvolume it was taken from (all zeros for none).
fn known_subvolumes(starts: &[PathBuf]) -> Vec<([u8; 16], [u8; 16])> {
    let mut known = Vec::new();
    let mut open: Vec<PathBuf> = starts.to_vec();
    while let Some(path) = open.pop() {
        let Ok(dir) = open_dir(&path) else { continue };
        if !is_btrfs(&dir).unwrap_or(false) {
            continue;
        }
        let Ok(info) = subvol_info(&dir) else {
            continue;
        };
        // A received copy does not say what it was made from.
        let received = info.received_uuid != [0; 16];
        if !received && !known.contains(&(info.uuid, info.parent_uuid)) {
            known.push((info.uuid, info.parent_uuid));
        }
        for child in child_subvolumes(&dir).unwrap_or_default() {
            if let Ok(Some(relative)) = child_path(&dir, child) {
                open.push(path.join(relative));
            }
        }
    }
    known
}

/// The uuids of `subvolume` and of everything it was taken from, back to one
/// that is no snapshot. `None` when a step is not among `known`.
fn lineage(subvolume: [u8; 16], known: &[([u8; 16], [u8; 16])]) -> Option<Vec<[u8; 16]>> {
    let mut line = Vec::new();
    let mut next = subvolume;
    while next != [0; 16] {
        if line.contains(&next) {
            return None;
        }
        line.push(next);
        next = known.iter().find(|(uuid, _)| *uuid == next)?.1;
    }
    Some(line)
}

/// Where a copy of the launch comes from.
enum Origin<'a> {
    /// The launcher says which host folder it was made from; the lineage, if
    /// known, must agree.
    Folder(&'a Path, Option<&'a [[u8; 16]]>),
    /// Only the filesystem can tell: the copy's [`lineage`], if it is known.
    Lineage(Option<&'a [[u8; 16]]>),
}

/// Whether the folder `root` in the copy at `copy` holds `home` or a copy of
/// it, inside it or at it. What cannot be told counts as holding one.
/// `home_line` is the lineage of the subvolume the home lies in.
fn holds_home(
    root: &Path,
    copy: &Path,
    home: &Path,
    home_line: Option<&[[u8; 16]]>,
    origin: &Origin<'_>,
) -> bool {
    let home = resolved(home);
    let there = |path: &Path| path.try_exists().unwrap_or(true);
    // Whether the copy of the home's place below `folder` lies in `root`. The
    // same folder can have another path, at another mount.
    let copied_from = |folder: &Path| {
        let Ok(identity) = std::fs::metadata(folder).map(|meta| (meta.dev(), meta.ino())) else {
            return true;
        };
        home.ancestors()
            .find(|dir| {
                std::fs::metadata(dir).is_ok_and(|meta| (meta.dev(), meta.ino()) == identity)
            })
            .and_then(|dir| home.strip_prefix(dir).ok())
            .is_some_and(|place| copy.join(place).starts_with(root))
    };
    // Whether the copy and the home's subvolume go back to a common one.
    let related = |line: &[[u8; 16]]| {
        let Some(home_root) = home.ancestors().find(|dir| is_subvolume_root(dir)) else {
            // The home is not on Btrfs, so no Btrfs copy was taken from it.
            return false;
        };
        home_line.is_none_or(|home_line| home_line.iter().any(|uuid| line.contains(uuid)))
            && copied_from(home_root)
    };
    if home.starts_with(root) || home.strip_prefix("/").is_ok_and(|place| there(&root.join(place)))
    {
        return true;
    }
    match origin {
        Origin::Folder(folder, line) => copied_from(folder) || line.is_some_and(related),
        Origin::Lineage(None) => true,
        Origin::Lineage(Some(line)) => related(line),
    }
}

/// Whether the check the folders of copies share finds a home or a credential
/// folder at or in `root`, by the launcher's origin or by the names.
fn origin_named(
    copy: &Path,
    root: &Path,
    homes: &[PathBuf],
    origin: Option<&(PathBuf, PathBuf)>,
) -> bool {
    let Some(folder) = copy.parent() else {
        return true;
    };
    credential_copy_at(root, folder, homes, origin).is_some()
        || home_copy_at(root, folder, homes, origin).is_some()
}

/// `root`, the repository root the launcher itself grants, when it counts as
/// the working folder: the launch works at or below it, it lies in the launch's
/// own copy, reached without following a link, and it holds no copy of one of `homes`.
/// `origin` is the copy and the host folder it was made from, if the launcher
/// names them.
fn own_workspace_root(
    root: &Path,
    origin: Option<&(PathBuf, PathBuf)>,
    working: &Path,
    homes: &[PathBuf],
    starts: &[PathBuf],
) -> Option<PathBuf> {
    // The path as given: resolving it would hide a link.
    mount_api::open_directory_no_symlinks(root).ok()?;
    let copy = root.ancestors().find(|dir| is_provider_copy(dir) && is_subvolume_root(dir))?;
    if !working.starts_with(root) {
        return None;
    }
    let known = known_subvolumes(starts);
    let line_of = |path: &Path| subvolume_uuid(path).and_then(|uuid| lineage(uuid, &known));
    let line = line_of(copy);
    let launcher_origin = origin;
    let origin = match origin {
        Some((named, folder)) if resolved(named) == copy => Origin::Folder(folder, line.as_deref()),
        _ => Origin::Lineage(line.as_deref()),
    };
    // Without a home nothing can be told. The copy lies beside a workspace, so
    // its own parent is the folder of copies the shared check asks for.
    let named = origin_named(copy, root, homes, launcher_origin);
    let held = homes.is_empty()
        || named
        || homes
            .iter()
            .any(|home| holds_home(root, copy, home, line_of(home).as_deref(), &origin));
    (!held).then(|| root.to_path_buf())
}

/// The homes a copy can hold: `home`, which the environment names, and the
/// user's own, which differs for a session with a home of its own.
fn homes_of(uid: u32, home: Option<&Path>) -> Vec<PathBuf> {
    let mut homes: Vec<PathBuf> = home.map(resolved).into_iter().collect();
    match nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid)) {
        Ok(user) => homes.extend(user.map(|user| resolved(&user.dir))),
        Err(e) => tracing::debug!(error = %e, "the user's home cannot be looked up"),
    }
    homes.sort();
    homes.dedup();
    homes
}

/// The warning that names `copies`, or `None` when there are none. One line:
/// control characters in a path are escaped.
fn home_copies_warning(copies: &[&Path]) -> Option<String> {
    if copies.is_empty() {
        return None;
    }
    let mut named: Vec<String> = copies
        .iter()
        .take(MAX_NAMED_COPIES)
        .map(|path| path.to_string_lossy().escape_debug().to_string())
        .collect();
    if copies.len() > MAX_NAMED_COPIES {
        named.push(format!("and {} more", copies.len() - MAX_NAMED_COPIES));
    }
    Some(format!(
        "agent-harbor sandbox: warning: writable Btrfs snapshots hold a copy of the home \
         directory, and the sandbox does not hide their content: {}\n",
        named.join(", ")
    ))
}

/// Say on stderr which writable snapshots with a copy of one of `homes` the
/// command can read. Never fails the launch.
fn warn_about_home_copies(snapshots: &[WritableSnapshot], homes: &[PathBuf]) {
    if snapshots.is_empty() {
        return;
    }
    let mut copies: Vec<&Path> =
        homes.iter().flat_map(|home| home_copies(snapshots, home)).collect();
    copies.sort();
    copies.dedup();
    if let Some(warning) = home_copies_warning(&copies) {
        // One write, so that it stays one line beside other output.
        if let Err(e) = io::stderr().write_all(warning.as_bytes()) {
            tracing::debug!(error = %e, "the warning about home copies was not written");
        }
    }
}

/// Cover `path` with an empty read-only tmpfs in which each of `kept`, paths
/// below it, shows what it showed before.
fn cover_around(path: &Path, kept: &[PathBuf]) -> io::Result<()> {
    let failed = |e: sandbox_fs::error::Error| io::Error::other(e.to_string());
    let mut carried = Vec::new();
    for target in kept {
        carried.push((
            target,
            !target.is_dir(),
            mount_api::clone_tree(target).map_err(failed)?,
        ));
    }
    let flags = MsFlags::MS_NOSUID | MsFlags::MS_NODEV | MsFlags::MS_NOEXEC;
    mount(
        Some("tmpfs"),
        path,
        Some("tmpfs"),
        flags,
        Some("size=1m,mode=0755"),
    )?;
    // The workload must be able to pass through the directories made here.
    let previous = umask(Mode::S_IWGRP | Mode::S_IWOTH);
    let attached = carried.iter().try_for_each(|(target, is_file, tree)| {
        mount_api::ensure_mountpoint(target, *is_file)?;
        mount_api::attach_tree(tree, target)
    });
    umask(previous);
    attached.map_err(failed)?;
    // Only this mount: what was carried keeps its own flags.
    mount(
        None::<&str>,
        path,
        None::<&str>,
        flags | MsFlags::MS_REMOUNT | MsFlags::MS_BIND | MsFlags::MS_RDONLY,
        None::<&str>,
    )?;
    Ok(())
}

/// The subvolume a branch view shows at the workspace's place.
struct View {
    /// The root of the workspace, as the sandbox shows it.
    shown: PathBuf,
    uuid: [u8; 16],
}

/// The view `folder` lies in: the nearest subvolume root, unless `folder` lies
/// in a copy at the copy's own path.
fn view_around(folder: &Path) -> Option<View> {
    let shown = folder.ancestors().find(|dir| is_subvolume_root(dir))?;
    let info = open_dir(shown).and_then(|dir| subvol_info(&dir)).ok()?;
    (!is_provider_copy(shown) && info.flags & SUBVOL_RDONLY == 0).then(|| View {
        shown: shown.to_path_buf(),
        uuid: info.uuid,
    })
}

/// Whether `path` is the root of a Btrfs subvolume, if this can be told.
fn is_subvolume_root(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.ino() == SUBVOLUME_ROOT_INODE)
        && is_btrfs_dir(path).unwrap_or(false)
}

/// The walks over the visible Btrfs mounts, one for each identity.
struct Walk<'a> {
    /// The folders the launch works in, resolved ([`ProcessManager::working_folders`]).
    kept: &'a [PathBuf],
    /// The paths the launch mounts, resolved.
    grants: &'a [PathBuf],
    /// The uuids of the subvolumes `kept` lies in: a second mount shows them
    /// at another path.
    own: Vec<[u8; 16]>,
    /// Folders another cover hides whole. Nothing below one is looked at.
    hidden_whole: &'a [PathBuf],
    /// What the workspace shows, when that can be a branch view.
    view: Option<View>,
    /// Where the launcher says the view comes from; it is not bound yet when
    /// the snapshots are listed.
    view_source: Option<PathBuf>,
    /// The paths at which `view` is found a second time.
    second_places: Vec<PathBuf>,
    /// The Btrfs mount points. The root of a mount is never covered.
    mounted: Vec<PathBuf>,
    /// The workload's user, when this is its own identity, the second and
    /// last one.
    workload: Option<u32>,
    /// List in `covered` what would be covered, and mount nothing.
    list_only: bool,
    covered: Vec<PathBuf>,
    /// Writable snapshots left visible, without those the launch works in.
    writable: Vec<WritableSnapshot>,
}

impl Walk<'_> {
    fn is_behind_a_folder_hidden_whole(&self, path: &Path) -> bool {
        self.hidden_whole.iter().any(|folder| path.starts_with(folder))
    }

    /// Whether `path` lies behind a cover, and not in something carried
    /// across it.
    fn is_behind_a_cover(&self, path: &Path) -> bool {
        if self.is_behind_a_folder_hidden_whole(path) {
            return true;
        }
        self.covered.iter().any(|cover| {
            path.starts_with(cover)
                && !self.kept.iter().any(|kept| kept.starts_with(cover) && path.starts_with(kept))
        })
    }

    /// Cover the snapshot, or the directory of snapshots, at `path`.
    fn cover(&mut self, path: &Path) -> io::Result<()> {
        // The working folder itself was asked for, a snapshot or not.
        if self.kept.iter().any(|kept| kept == path)
            || self.covered.iter().any(|covered| covered == path)
            || self.is_behind_a_cover(path)
        {
            return Ok(());
        }
        match needs_no_cover(path) {
            Ok(None) => {}
            Ok(Some(_)) => return Ok(()),
            // A link or a file. A link's target is found in its own place.
            Err(e) if is_out_of_reach(&e) => return Ok(()),
            Err(e) => return Err(at("look up", path, e)),
        }
        // The setup process cannot tell whose copy this is; the workload can.
        if self.workload.is_none() && is_subvolume_root(path) && subvolume_uuid(path).is_none() {
            return Ok(());
        }
        if self.is_second_place_of_the_view(path) {
            self.second_places.push(path.to_path_buf());
            self.covered.push(path.to_path_buf());
            return Ok(());
        }
        // A working folder above `path` allows nothing in it.
        if let Some(grant) = self.grants.iter().find(|grant| {
            let working = |kept: &&PathBuf| kept.starts_with(path) && grant.starts_with(kept);
            grant.starts_with(path) && !self.kept.iter().any(|kept| working(&kept))
        }) {
            return Err(io::Error::other(self.refusal(grant, path)));
        }
        if self.list_only {
            self.covered.push(path.to_path_buf());
            return Ok(());
        }
        let mut inside = Vec::new();
        for kept in top_level_under(path, self.kept) {
            match std::fs::symlink_metadata(&kept) {
                Ok(_) => inside.push(kept),
                Err(e) if is_out_of_reach(&e) => {}
                // The workload's own identity decides.
                Err(e) if e.raw_os_error() == Some(libc::EACCES) && self.workload.is_none() => {
                    return Ok(());
                }
                Err(e) => return Err(e),
            }
        }
        if inside.is_empty() {
            let covered = cover_if_reachable(path).map_err(|e| at("cover", path, e))?;
            if covered == Cover::Covered {
                self.covered.push(path.to_path_buf());
            }
            return Ok(());
        }
        cover_around(path, &inside)
            .map_err(|e| at("cover around the working directory", path, e))?;
        self.covered.push(path.to_path_buf());
        // What was carried is a mount of its own now, with its own snapshots.
        for kept in inside {
            self.visit_mount_point(&kept)?;
        }
        Ok(())
    }

    /// Whether the copy at `path` is the one the workspace shows, and no
    /// working folder lies in it at this path.
    fn is_second_place_of_the_view(&self, path: &Path) -> bool {
        let named = self.list_only && self.view_source.as_deref() == Some(path);
        let same = self
            .view
            .as_ref()
            .is_some_and(|view| view.shown != path && subvolume_uuid(path) == Some(view.uuid))
            // A folder has the uuid of the subvolume around it.
            && is_subvolume_root(path);
        (named || same) && !self.kept.iter().any(|kept| kept.starts_with(path))
    }

    /// Show the workspace, with all its covers, at its second places. Runs
    /// after both walks.
    fn attach_view(&self) -> Result<()> {
        let Some(view) = self.view.as_ref().filter(|_| !self.list_only) else {
            return Ok(());
        };
        let failed = |place: &Path, e: String| {
            Error::Execution(format!(
                "show the workspace at its copy {}: {e}",
                place.display()
            ))
        };
        // First empty, so that no clone carries what lies at another place.
        for place in &self.second_places {
            cover_if_reachable(place).map_err(|e| failed(place, e.to_string()))?;
        }
        for place in &self.second_places {
            mount_api::clone_tree(&view.shown)
                .and_then(|tree| mount_api::attach_tree(&tree, place))
                .map_err(|e| failed(place, e.to_string()))?;
        }
        Ok(())
    }

    /// Cover the copies `start` lies in or is: a walk from above does not find
    /// one below a directory that cannot be listed.
    fn cover_enclosing(&mut self, start: &Path) -> io::Result<()> {
        let mut ancestors: Vec<&Path> = start.ancestors().collect();
        ancestors.reverse();
        for dir in ancestors {
            // `/` can be no mount point of this table (a chroot), and is never
            // covered either.
            if dir.parent().is_none()
                || self.mounted.iter().any(|point| point == dir)
                || !is_subvolume_root(dir)
            {
                continue;
            }
            let read_only = match open_dir(dir) {
                Ok(opened) => subvol_info(&opened)?.flags & SUBVOL_RDONLY != 0,
                Err(_) => is_closed_read_only(dir),
            };
            if read_only || is_provider_copy(dir) {
                self.cover(dir)?;
            }
        }
        Ok(())
    }

    /// Why the launch is refused, and what to do: `grant` lies in the copy at
    /// `copy`, and not in a working folder.
    fn refusal(&self, grant: &Path, copy: &Path) -> String {
        let way_out = if self.kept.iter().any(|kept| kept.starts_with(grant)) {
            format!("start in {}, or use `ah branch`", grant.display())
        } else {
            "leave it out".to_string()
        };
        format!(
            "the launch grants {}, which lies in {}, a copy the sandbox hides except for the \
             working directory: {way_out}",
            grant.display(),
            copy.display()
        )
    }

    fn note_writable(&mut self, path: &Path, uuid: [u8; 16], source: [u8; 16]) {
        if !self.is_behind_a_folder_hidden_whole(path)
            && !self.own.contains(&uuid)
            && !self.kept.iter().any(|kept| kept.starts_with(path))
            && !self.writable.iter().any(|seen| seen.path == path)
        {
            self.writable.push(WritableSnapshot {
                path: path.to_path_buf(),
                source,
            });
        }
    }

    /// Cover the `.snapshots` of the subvolume whose root is `path`. A bind
    /// can show a folder inside a subvolume, whose `.snapshots` is not one of
    /// the tools' directories; neither is one on another filesystem.
    fn cover_snapshots_dir(&mut self, path: &Path) -> io::Result<()> {
        let snapshots = path.join(SNAPSHOTS_DIR);
        if !std::fs::symlink_metadata(path).is_ok_and(|meta| meta.ino() == SUBVOLUME_ROOT_INODE)
            || !is_btrfs_dir(&snapshots)?
        {
            return Ok(());
        }
        // In a workspace the name can be the project's own directory. The
        // tools make theirs a subvolume; what lies in another is listed.
        if self.kept.iter().chain(self.grants).any(|own| path.starts_with(own))
            && std::fs::symlink_metadata(&snapshots)?.ino() != SUBVOLUME_ROOT_INODE
        {
            return Ok(());
        }
        if self.kept.contains(&snapshots) && !self.covered.contains(&snapshots) {
            return Err(io::Error::other(format!(
                "the launch works in {}, which holds the snapshots of a whole subvolume; start it \
                 in another directory",
                snapshots.display()
            )));
        }
        self.cover(&snapshots)
    }

    /// Cover the snapshots below `dir`, a directory of a Btrfs subvolume.
    fn visit(&mut self, path: &Path, dir: &OwnedFd) -> io::Result<()> {
        self.cover_snapshots_dir(path)?;
        for child in child_subvolumes(dir).map_err(|e| at("list", path, e))? {
            let Some(relative) = child_path(dir, child).map_err(|e| at("list", path, e))? else {
                continue;
            };
            let child_dir_path = path.join(relative);
            if self.is_behind_a_cover(&child_dir_path) {
                continue;
            }
            let child_dir = match open_dir(&child_dir_path) {
                Ok(child_dir) => child_dir,
                Err(e) if is_out_of_reach(&e) => continue,
                Err(e) if e.raw_os_error() == Some(libc::EACCES) => {
                    if is_provider_copy(&child_dir_path) || is_closed_read_only(&child_dir_path) {
                        self.cover(&child_dir_path)?;
                    } else if self.workload.is_some_and(|uid| {
                        std::fs::symlink_metadata(&child_dir_path)
                            .is_ok_and(|meta| meta.uid() == uid)
                    }) {
                        return Err(io::Error::other(format!(
                            "the subvolume {} is closed, but belongs to the user the command \
                             runs as",
                            child_dir_path.display()
                        )));
                    } else {
                        self.cover_snapshots_dir(&child_dir_path)?;
                        tracing::debug!(
                            path = %child_dir_path.display(),
                            "subvolume cannot be listed"
                        );
                    }
                    continue;
                }
                Err(e) => return Err(at("open", &child_dir_path, e)),
            };
            // What is visible at the path decides: another mount may lie on
            // it, which its own entry in the mount table takes care of.
            if !is_btrfs(&child_dir)? {
                continue;
            }
            let info = match subvol_info(&child_dir) {
                Ok(info) => info,
                // Deleted since it was opened.
                Err(e) if is_out_of_reach(&e) => continue,
                Err(e) => return Err(at("examine", &child_dir_path, e)),
            };
            if info.treeid != child.treeid {
                continue;
            }
            if info.flags & SUBVOL_RDONLY != 0 || is_provider_copy(&child_dir_path) {
                self.cover(&child_dir_path)?;
            } else {
                if info.parent_uuid != [0; 16] {
                    self.note_writable(&child_dir_path, info.uuid, info.parent_uuid);
                }
                self.visit(&child_dir_path, &child_dir)?;
            }
        }
        Ok(())
    }

    /// Cover the snapshots below `point`, never `point` itself.
    fn visit_mount_point(&mut self, point: &Path) -> io::Result<()> {
        match open_dir(point) {
            Ok(dir) if is_btrfs(&dir)? => self.visit(point, &dir),
            // Another mount lies on it, or it is a bind of one file.
            Ok(_) => Ok(()),
            Err(e) if is_out_of_reach(&e) => Ok(()),
            // It cannot be listed; the tools' directory has a fixed name.
            Err(e) if e.raw_os_error() == Some(libc::EACCES) => self.cover_snapshots_dir(point),
            Err(e) => Err(e),
        }
    }

    /// Walk from every one of `starts` with the calling identity, and cover
    /// `also`.
    fn run(&mut self, starts: &[PathBuf], also: &[PathBuf]) -> Result<()> {
        for path in also {
            self.cover(path).map_err(|e| {
                Error::Execution(format!("cover the Btrfs snapshot {}: {e}", path.display()))
            })?;
        }
        for point in starts {
            if self.is_behind_a_folder_hidden_whole(point) {
                continue;
            }
            self.cover_enclosing(point)
                .and_then(|()| self.visit_mount_point(point))
                .map_err(|e| {
                    Error::Execution(format!(
                        "cover the Btrfs snapshots below {}: {e}",
                        point.display()
                    ))
                })?;
        }
        Ok(())
    }
}

/// Whether `path` is a directory on Btrfs, if this identity can reach it.
fn is_btrfs_dir(path: &Path) -> io::Result<bool> {
    let dir = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path);
    match dir {
        Ok(dir) => is_btrfs(&dir.into()),
        Err(e) if is_out_of_reach(&e) || e.raw_os_error() == Some(libc::EACCES) => Ok(false),
        Err(e) => Err(e),
    }
}

/// The path is gone, or is not a directory of the tree that was listed.
fn is_out_of_reach(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP)
    )
}

impl ProcessManager {
    /// The folders the launch works in, resolved. The one place that decides
    /// what stays visible in a covered copy.
    fn working_folders(&self) -> Vec<PathBuf> {
        let folder = match &self.config.working_dir {
            Some(dir) => Ok(PathBuf::from(dir)),
            None => std::env::current_dir(),
        };
        folder.iter().map(|folder| resolved(folder)).collect()
    }

    /// The repository root inside the launch's own copy that the launcher itself
    /// grants, if it names one. It widens the working folder only as far as
    /// [`own_workspace_root`] allows.
    fn granted_workspace_root(&self) -> Option<PathBuf> {
        self.launch_options.own_workspace_root.clone()
    }

    /// The launch's own copy and the host folder it was made from, if the
    /// launcher names them.
    fn own_copy_origin(&self) -> Option<(PathBuf, PathBuf)> {
        self.launch_options.own_copy_origin.clone()
    }

    /// The folders of copies that a cover of their own hides whole.
    fn folders_hidden_whole(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    /// The paths the launch mounts, resolved: both ends of its binds, and its
    /// overlays.
    fn granted_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if let Some(fs) = &self.filesystem_config {
            for (source, target) in fs.bind_mounts.iter().chain(&fs.readonly_bind_mounts) {
                paths.extend([source, target]);
            }
            paths.extend(&fs.overlay_paths);
        }
        paths.into_iter().map(|path| resolved(Path::new(path))).collect()
    }

    /// The Btrfs snapshots visible before the setup mounts anything. An
    /// overlay or a branch view mounted later shows the snapshots below its
    /// place, but the kernel no longer says through it which directories they
    /// are. A grant inside one is refused here, before the first mount.
    /// [`Self::hide_btrfs_snapshots`] covers what this returns.
    pub(super) fn list_btrfs_snapshots(
        &self,
        uid: u32,
        gid: u32,
        home: Option<&Path>,
    ) -> Result<Vec<PathBuf>> {
        self.walk_btrfs(uid, gid, home, None)
    }

    /// Cover the Btrfs snapshots the sandbox can see, for a workload that
    /// will run as `uid` and `gid`, and warn about visible copies of `home`.
    /// Runs after every bind of the setup; fails closed (see the module
    /// documentation).
    pub(super) fn hide_btrfs_snapshots(
        &self,
        uid: u32,
        gid: u32,
        seen_before: &[PathBuf],
        home: Option<&Path>,
    ) -> Result<()> {
        let covered = self.walk_btrfs(uid, gid, home, Some(seen_before))?;
        tracing::debug!(covered = covered.len(), "Btrfs snapshots covered");
        Ok(())
    }

    /// Walk with the setup process's identity and then the workload's. With
    /// `seen_before`, cover the snapshots and those paths, and warn about
    /// copies of `home`; without it, only list. Returns the paths.
    fn walk_btrfs(
        &self,
        uid: u32,
        gid: u32,
        home: Option<&Path>,
        seen_before: Option<&[PathBuf]>,
    ) -> Result<Vec<PathBuf>> {
        let table_failed =
            |e: io::Error| Error::Execution(format!("read the sandbox's mount table: {e}"));
        let table = std::fs::read("/proc/self/mountinfo").map_err(table_failed)?;
        let mounts = parse_mountinfo(&table).map_err(table_failed)?;
        let (mut kept, grants) = (self.working_folders(), self.granted_paths());
        let hidden_whole = self.folders_hidden_whole();
        let mut known = [kept.as_slice(), &grants].concat();
        let homes = homes_of(uid, home);
        known.extend_from_slice(&homes);
        let starts = walk_starts(&mounts, &known);
        if starts.is_empty() {
            return Ok(Vec::new());
        }
        if let (Some(root), Some(working)) = (self.granted_workspace_root(), kept.first()) {
            let origin = self.own_copy_origin();
            if let Some(root) = own_workspace_root(&root, origin.as_ref(), working, &homes, &starts)
            {
                kept = vec![root];
            }
        }
        let mut walk = Walk {
            kept: &kept,
            grants: &grants,
            own: kept.iter().filter_map(|path| subvolume_uuid(path)).collect(),
            hidden_whole: &hidden_whole,
            view: kept.first().and_then(|folder| view_around(folder)),
            view_source: self
                .config
                .agentharborfs_overlay
                .as_ref()
                .map(|view| resolved(Path::new(&view.branch_view_path))),
            second_places: Vec::new(),
            mounted: walk_starts(&mounts, &[]),
            workload: None,
            list_only: seen_before.is_none(),
            covered: Vec::new(),
            writable: Vec::new(),
        };
        let also = seen_before.unwrap_or_default();
        walk.run(&starts, also)?;
        let _as_workload = WorkloadFsIds::assume(uid, gid)
            .map_err(|e| Error::Execution(format!("look up paths as the workload: {e}")))?;
        walk.workload = Some(uid);
        if walk.view.is_none() {
            walk.view = kept.first().and_then(|folder| view_around(folder));
            walk.own.extend(kept.iter().filter_map(|path| subvolume_uuid(path)));
        }
        walk.run(&starts, also)?;
        walk.attach_view()?;
        if !walk.list_only {
            warn_about_home_copies(&walk.writable, &homes);
        }
        Ok(walk.covered)
    }
}

#[cfg(test)]
#[path = "btrfs_snapshot_cover_tests.rs"]
mod tests;
