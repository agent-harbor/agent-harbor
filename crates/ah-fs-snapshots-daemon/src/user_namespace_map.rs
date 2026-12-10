// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`Request::MapSandboxUserNamespace`](crate::types::Request::MapSandboxUserNamespace):
//! the daemon writes the id maps of a sandbox's new user namespace, so the
//! sandbox can drop the caller's supplementary groups (Linux).
//!
//! A process without `CAP_SETGID` over a user namespace's parent may write
//! the namespace's `gid_map` only after it wrote `deny` to its `setgroups`,
//! and then no process in the namespace can ever change its supplementary
//! groups: an unprivileged sandbox launcher has to leave its workload every
//! group of the caller (`docker`, `wheel`, ...), which the kernel keeps
//! checking although they show as the overflow gid inside. The daemon holds
//! `CAP_SETGID` over the initial namespace, so it may write the maps and leave
//! `setgroups` allowed. See user_namespaces(7), "Defining user and group ID
//! mappings: writing to uid_map and gid_map" and "The /proc/\[pid\]/setgroups
//! file": <https://man7.org/linux/man-pages/man7/user_namespaces.7.html>.
//!
//! An allowed `setgroups` lets the namespace's root (the sandbox setup that
//! created it) set any supplementary group *mapped in the namespace*. So the
//! daemon maps exactly one uid, the peer's own, and exactly one gid, the
//! peer's primary gid, never a supplementary group the peer holds: in the
//! namespace that gid can only be kept or dropped (`setgroups(2)` refuses an
//! unmapped gid with `EINVAL`), and no group the caller has besides it can be
//! kept. What the peer gains is the power to *drop* its own supplementary
//! groups in that namespace, the reason the kernel denies `setgroups` to an
//! unprivileged writer (a file whose group permissions are narrower than its
//! "other" permissions; CVE-2014-8989). Only members of the daemon's access
//! group can ask (the socket's mode).
//!
//! The request names the process whose namespace is mapped. The daemon maps
//! it only for a process the peer itself started (its parent is the peer),
//! that runs as the peer, in a user namespace of its own that the peer's uid
//! owns, one level below the daemon's, with nothing mapped yet and
//! `setgroups` still allowed: a namespace the peer could map itself, except
//! for that last point. The peer is known by its socket credentials, never
//! by the request. Every check and both writes go through one descriptor of
//! the process's `/proc/<pid>` directory, which keeps naming that process if
//! the pid is reused (proc(5),
//! <https://man7.org/linux/man-pages/man5/proc.5.html>), and nothing is read
//! through a symbolic link but the namespace's own `ns/user` entry.

use std::ffi::CStr;
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};

use tracing::{info, warn};

use crate::server::PeerCred;
use crate::types::{Response, SandboxUserNamespaceMapRequest};

/// The name refusals and logs give the request.
const REQUEST: &str = "MapSandboxUserNamespace";

/// `NS_GET_OWNER_UID` and `NS_GET_PARENT` from `<linux/nsfs.h>`
/// (`_IO(0xb7, 4)` and `_IO(0xb7, 2)`), the namespace ioctls (Linux 4.11 and
/// 4.9): ioctl_ns(2), <https://man7.org/linux/man-pages/man2/ioctl_ns.2.html>.
/// The request type differs between C libraries (`c_ulong` in glibc,
/// `c_int` in musl), hence the casts at the calls.
const NS_GET_OWNER_UID: u32 = 0xb704;
const NS_GET_PARENT: u32 = 0xb702;

/// What an authorised request maps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NamespaceMaps {
    /// The process whose user namespace is mapped.
    pub(crate) pid: i32,
    /// The peer, which must be that process's parent.
    pub(crate) parent_pid: i32,
    /// The peer's uid: the namespace's owner, the process's identity and
    /// the only uid mapped.
    pub(crate) uid: u32,
    /// The peer's primary gid: the process's gid and the only gid mapped.
    pub(crate) gid: u32,
    /// The `uid_map` line: one id, a count of one.
    pub(crate) uid_map: String,
    /// The `gid_map` line: one id, a count of one.
    pub(crate) gid_map: String,
}

/// Serve a [`Request::MapSandboxUserNamespace`](crate::types::Request::MapSandboxUserNamespace):
/// authorise it against the peer's credentials ([`authorize`]), check the
/// process it names and write the maps ([`write_namespace_maps`]).
pub(crate) fn handle(request: SandboxUserNamespaceMapRequest, peer: Option<PeerCred>) -> Response {
    match authorize(&request, peer).and_then(|maps| write_namespace_maps(&maps).map(|()| maps)) {
        Ok(maps) => {
            info!(
                operation = "map_sandbox_user_namespace",
                pid = maps.pid,
                uid = maps.uid,
                gid = maps.gid,
                "Mapped a sandbox's user namespace with setgroups allowed"
            );
            Response::success()
        }
        Err(reason) => {
            warn!(
                operation = "map_sandbox_user_namespace_denied",
                pid = request.pid,
                requested_uid = request.uid,
                requested_gid = request.gid,
                peer_uid = ?peer.map(|p| p.uid),
                peer_gid = ?peer.map(|p| p.gid),
                peer_pid = ?peer.and_then(|p| p.pid),
                reason = %reason,
                "Refused to map a sandbox's user namespace"
            );
            Response::error(reason)
        }
    }
}

/// Authorise `request` against the peer's socket credentials: the peer must
/// be known (uid, primary gid and pid), the uid must be the peer's own and
/// the gid its primary gid (a supplementary group it holds is refused, root
/// included), and the process must be another one than the peer. Touches
/// nothing.
pub(crate) fn authorize(
    request: &SandboxUserNamespaceMapRequest,
    peer: Option<PeerCred>,
) -> Result<NamespaceMaps, String> {
    let Some(peer) = peer else {
        return Err(format!(
            "{REQUEST} refused: the peer's credentials are unknown"
        ));
    };
    let Some(parent_pid) = peer.pid.and_then(|pid| i32::try_from(pid).ok()) else {
        return Err(format!(
            "{REQUEST} refused: the peer's process id is unknown"
        ));
    };
    if request.uid != peer.uid {
        return Err(format!(
            "{REQUEST} refused: peer uid {} cannot map uid {}",
            peer.uid, request.uid
        ));
    }
    if request.gid != peer.gid {
        return Err(format!(
            "{REQUEST} refused: only the peer's primary gid {} can be mapped, not gid {}",
            peer.gid, request.gid
        ));
    }
    let pid = i32::try_from(request.pid)
        .ok()
        .filter(|pid| *pid > 0)
        .ok_or_else(|| format!("{REQUEST} refused: {} is not a process id", request.pid))?;
    if pid == parent_pid {
        return Err(format!(
            "{REQUEST} refused: process {pid} is the peer itself, not a child of it"
        ));
    }
    // `(uid_t)-1` is no id: setresuid(2) reads it as "unchanged".
    for (kind, id) in [("uid", request.inside_uid), ("gid", request.inside_gid)] {
        if id == u32::MAX {
            return Err(format!(
                "{REQUEST} refused: inside {kind} {id} is not an id"
            ));
        }
    }
    Ok(NamespaceMaps {
        pid,
        parent_pid,
        uid: peer.uid,
        gid: peer.gid,
        uid_map: format!("{} {} 1\n", request.inside_uid, peer.uid),
        gid_map: format!("{} {} 1\n", request.inside_gid, peer.gid),
    })
}

/// The ids `/proc/<pid>/status` gives a process (in the reader's namespace).
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ProcessIds {
    /// `PPid:`.
    pub(crate) parent_pid: Option<i32>,
    /// `Uid:`: real, effective, saved and filesystem uid.
    pub(crate) uids: Vec<u32>,
    /// `Gid:`: real, effective, saved and filesystem gid.
    pub(crate) gids: Vec<u32>,
}

/// Parse the `PPid:`, `Uid:` and `Gid:` lines of a `/proc/<pid>/status`.
pub(crate) fn parse_status(text: &str) -> ProcessIds {
    let ids = |value: &str| -> Vec<u32> {
        value.split_whitespace().map_while(|id| id.parse().ok()).collect()
    };
    let mut parsed = ProcessIds::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key {
            "PPid" => parsed.parent_pid = value.trim().parse().ok(),
            "Uid" => parsed.uids = ids(value),
            "Gid" => parsed.gids = ids(value),
            _ => {}
        }
    }
    parsed
}

/// Check the process `maps` names and write its namespace's maps, leaving
/// `setgroups` allowed. Refuses, writing nothing, unless the process is a
/// child of the peer running as the peer, in a user namespace of its own
/// that the peer's uid owns, whose parent is the daemon's namespace, with
/// `setgroups` allowed and no map written. The maps are opened before the
/// namespace is checked again, and written only if the process is still in
/// the namespace checked: a map file writes the maps of the namespace its
/// process was in when it was opened.
pub(crate) fn write_namespace_maps(maps: &NamespaceMaps) -> Result<(), String> {
    let pid = maps.pid;
    let refuse = |what: String| format!("{REQUEST} refused: {what}");
    let failed = |what: &str, e: std::io::Error| refuse(format!("{what} of process {pid}: {e}"));

    let path = std::ffi::CString::new(format!("/proc/{pid}")).expect("no NUL in a pid path");
    let proc_dir = open_at(libc::AT_FDCWD, &path, libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .map_err(|e| failed("cannot open the /proc directory", e))?;

    let ids = parse_status(
        &read_at(&proc_dir, c"status").map_err(|e| failed("cannot read the status", e))?,
    );
    if ids.parent_pid != Some(maps.parent_pid) {
        return Err(refuse(format!(
            "process {pid} is not a child of the peer (pid {}): its parent is {:?}",
            maps.parent_pid, ids.parent_pid
        )));
    }
    if ids.uids.len() != 4 || ids.uids.iter().any(|uid| *uid != maps.uid) {
        return Err(refuse(format!(
            "process {pid} does not run as uid {} alone (uids {:?})",
            maps.uid, ids.uids
        )));
    }
    if ids.gids.len() != 4 || ids.gids.iter().any(|gid| *gid != maps.gid) {
        return Err(refuse(format!(
            "process {pid} does not run as gid {} alone (gids {:?})",
            maps.gid, ids.gids
        )));
    }

    let own_namespace = namespace_identity(
        &open_at(libc::AT_FDCWD, c"/proc/self/ns/user", 0)
            .map_err(|e| refuse(format!("cannot open the daemon's user namespace: {e}")))?,
    )
    .map_err(|e| refuse(format!("cannot inspect the daemon's user namespace: {e}")))?;
    // `ns/user` is the one symbolic link followed: the kernel's own link to
    // the process's namespace.
    let namespace = open_at(proc_dir.as_raw_fd(), c"ns/user", 0)
        .map_err(|e| failed("cannot open the user namespace", e))?;
    let namespace_id = namespace_identity(&namespace)
        .map_err(|e| failed("cannot inspect the user namespace", e))?;
    if namespace_id == own_namespace {
        return Err(refuse(format!(
            "process {pid} has no user namespace of its own"
        )));
    }
    let owner = namespace_owner(&namespace)
        .map_err(|e| failed("cannot read the owner of the user namespace", e))?;
    if owner != maps.uid {
        return Err(refuse(format!(
            "the user namespace of process {pid} belongs to uid {owner}, not uid {}",
            maps.uid
        )));
    }
    let parent = namespace_parent(&namespace)
        .and_then(|parent| namespace_identity(&parent))
        .map_err(|e| failed("cannot inspect the parent of the user namespace", e))?;
    if parent != own_namespace {
        return Err(refuse(format!(
            "the user namespace of process {pid} is not a child of the daemon's"
        )));
    }
    let setgroups =
        read_at(&proc_dir, c"setgroups").map_err(|e| failed("cannot read setgroups", e))?;
    if setgroups.trim() != "allow" {
        return Err(refuse(format!(
            "setgroups is {:?} in the user namespace of process {pid}, so its groups \
             could not be dropped",
            setgroups.trim()
        )));
    }
    for map in [c"uid_map", c"gid_map"] {
        let written = read_at(&proc_dir, map).map_err(|e| failed("cannot read a map", e))?;
        if !written.trim().is_empty() {
            return Err(refuse(format!(
                "the user namespace of process {pid} is mapped already"
            )));
        }
    }

    let uid_map = File::from(
        open_at(
            proc_dir.as_raw_fd(),
            c"uid_map",
            libc::O_WRONLY | libc::O_NOFOLLOW,
        )
        .map_err(|e| failed("cannot open uid_map", e))?,
    );
    let gid_map = File::from(
        open_at(
            proc_dir.as_raw_fd(),
            c"gid_map",
            libc::O_WRONLY | libc::O_NOFOLLOW,
        )
        .map_err(|e| failed("cannot open gid_map", e))?,
    );
    let still = open_at(proc_dir.as_raw_fd(), c"ns/user", 0)
        .and_then(|namespace| namespace_identity(&namespace))
        .map_err(|e| failed("cannot inspect the user namespace again", e))?;
    if still != namespace_id {
        return Err(refuse(format!(
            "process {pid} left the user namespace that was checked"
        )));
    }
    // The kernel takes a map from a single write(2) at offset 0.
    write_once(uid_map, &maps.uid_map).map_err(|e| failed("cannot write uid_map", e))?;
    write_once(gid_map, &maps.gid_map).map_err(|e| failed("cannot write gid_map", e))?;
    Ok(())
}

/// `openat(2)` with `O_CLOEXEC` added to `flags` (read-only unless `flags`
/// says otherwise).
fn open_at(dir: libc::c_int, name: &CStr, flags: libc::c_int) -> std::io::Result<OwnedFd> {
    // SAFETY: `name` is NUL-terminated; the result is a new descriptor this
    // function owns or -1.
    let fd = unsafe { libc::openat(dir, name.as_ptr(), flags | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is a valid descriptor nobody else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// The text of the file `name` in the directory `dir`, read without
/// following a symbolic link.
fn read_at(dir: &OwnedFd, name: &CStr) -> std::io::Result<String> {
    let mut text = String::new();
    File::from(open_at(dir.as_raw_fd(), name, libc::O_NOFOLLOW)?).read_to_string(&mut text)?;
    Ok(text)
}

/// Write `text` with one `write(2)`; a short write is an error.
fn write_once(mut file: File, text: &str) -> std::io::Result<()> {
    let written = file.write(text.as_bytes())?;
    if written != text.len() {
        return Err(std::io::Error::other(format!(
            "short write: {written} of {} bytes",
            text.len()
        )));
    }
    Ok(())
}

/// A namespace's identity: the device and inode of its `nsfs` file.
fn namespace_identity(namespace: &OwnedFd) -> std::io::Result<(libc::dev_t, libc::ino_t)> {
    // SAFETY: an all-zero `stat` is a valid value to be overwritten.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `namespace` is an open descriptor and `stat` is writable.
    if unsafe { libc::fstat(namespace.as_raw_fd(), &mut stat) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((stat.st_dev, stat.st_ino))
}

/// The uid that owns a user namespace, as seen from the daemon's namespace.
fn namespace_owner(namespace: &OwnedFd) -> std::io::Result<u32> {
    let mut owner: libc::uid_t = 0;
    // SAFETY: NS_GET_OWNER_UID writes one `uid_t` through the pointer.
    if unsafe { libc::ioctl(namespace.as_raw_fd(), NS_GET_OWNER_UID as _, &mut owner) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(owner)
}

/// The parent of a user namespace (`EPERM` when it lies outside the
/// daemon's own namespace).
fn namespace_parent(namespace: &OwnedFd) -> std::io::Result<OwnedFd> {
    // SAFETY: NS_GET_PARENT takes no argument and returns a new descriptor
    // or -1.
    let fd = unsafe { libc::ioctl(namespace.as_raw_fd(), NS_GET_PARENT as _) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is a new descriptor nobody else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(uid: u32, gid: u32) -> SandboxUserNamespaceMapRequest {
        SandboxUserNamespaceMapRequest {
            pid: 4321,
            uid,
            gid,
            inside_uid: uid,
            inside_gid: gid,
        }
    }

    /// A peer with uid 1000, primary gid 1000, the supplementary groups 27
    /// (`sudo`) and 998 (`docker`), connected from pid 1234.
    fn peer() -> PeerCred {
        PeerCred::new(1000, 1000)
            .with_supplementary_gids(&[27, 998])
            .with_pid(Some(1234))
    }

    /// The maps hold the peer's uid and its primary gid, each alone, and
    /// none of its supplementary groups.
    #[test]
    fn the_maps_hold_only_the_peers_uid_and_primary_gid_not_its_groups() {
        let maps = authorize(&request(1000, 1000), Some(peer())).expect("authorised");
        assert_eq!(maps.uid_map, "1000 1000 1\n");
        assert_eq!(maps.gid_map, "1000 1000 1\n");
        assert_eq!((maps.pid, maps.parent_pid), (4321, 1234));

        let inside_root = SandboxUserNamespaceMapRequest {
            inside_uid: 0,
            inside_gid: 0,
            ..request(1000, 1000)
        };
        let maps = authorize(&inside_root, Some(peer())).expect("authorised");
        assert_eq!(
            (maps.uid_map.as_str(), maps.gid_map.as_str()),
            ("0 1000 1\n", "0 1000 1\n")
        );
    }

    #[test]
    fn another_uid_is_refused_root_peer_included() {
        let refusal = authorize(&request(1001, 1000), Some(peer())).expect_err("refused");
        assert!(refusal.contains("cannot map uid 1001"), "{refusal}");
        let root = PeerCred::new(0, 0).with_pid(Some(1));
        let refusal = authorize(&request(1000, 0), Some(root)).expect_err("refused");
        assert!(refusal.contains("cannot map uid 1000"), "{refusal}");
    }

    /// A supplementary group the peer holds is not its primary gid: mapped,
    /// it is the group the sandbox could keep.
    #[test]
    fn a_held_supplementary_gid_is_refused() {
        for gid in [998, 27, 0] {
            let refusal = authorize(&request(1000, gid), Some(peer())).expect_err("refused");
            assert!(refusal.contains(&format!("not gid {gid}")), "{refusal}");
        }
    }

    #[test]
    fn an_unknown_peer_or_a_bad_pid_is_refused() {
        assert!(authorize(&request(1000, 1000), None).is_err());
        assert!(authorize(&request(1000, 1000), Some(PeerCred::new(1000, 1000))).is_err());
        for pid in [0, 1234, u32::MAX] {
            let bad = SandboxUserNamespaceMapRequest {
                pid,
                ..request(1000, 1000)
            };
            assert!(authorize(&bad, Some(peer())).is_err(), "pid {pid}");
        }
        let bad = SandboxUserNamespaceMapRequest {
            inside_gid: u32::MAX,
            ..request(1000, 1000)
        };
        assert!(authorize(&bad, Some(peer())).is_err());
    }

    #[test]
    fn status_ids_are_parsed() {
        let status = "Name:\tsleep\nUmask:\t0022\nState:\tS (sleeping)\nTgid:\t77\nPid:\t77\n\
                      PPid:\t70\nUid:\t1000\t1000\t1000\t1000\nGid:\t100\t100\t100\t100\n\
                      Groups:\t27 998\n";
        assert_eq!(
            parse_status(status),
            ProcessIds {
                parent_pid: Some(70),
                uids: vec![1000; 4],
                gids: vec![100; 4],
            }
        );
        assert_eq!(parse_status(""), ProcessIds::default());
    }

    /// The daemon refuses a process that is not the peer's child, whatever
    /// else it is: here the test's own process, for a peer whose pid no
    /// process can have.
    #[test]
    fn a_process_that_is_not_the_peers_child_is_refused() {
        let own = i32::try_from(std::process::id()).expect("a pid fits in i32");
        // SAFETY: getuid/getgid have no preconditions.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let maps = NamespaceMaps {
            pid: own,
            parent_pid: i32::MAX,
            uid,
            gid,
            uid_map: format!("{uid} {uid} 1\n"),
            gid_map: format!("{gid} {gid} 1\n"),
        };
        let refusal = write_namespace_maps(&maps).expect_err("refused");
        assert!(refusal.contains("not a child of the peer"), "{refusal}");
    }
}
