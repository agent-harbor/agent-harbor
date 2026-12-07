// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Nested sandboxes: the cgroup subtree an outer sandbox delegates, and how
//! a launcher inside it recognises the delegation.
//!
//! Spec: `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §31. The outer side
//! (`CgroupManager::with_nested_delegation`) builds
//!
//! ```text
//! sbx-<uuid>/        the outer limits; distributes controllers, holds no process
//!   job/             the delegated subtree, root of the workload's cgroup namespace
//!     workload/      where the outer workload starts
//! ```
//!
//! and marks `job/` with [`DELEGATE_XATTR`]` = 1`, the attribute systemd puts
//! on a cgroup it delegates to a user. The inner side
//! ([`detect_in_place_root`]) accepts a delegation only when the marker, the
//! cgroup namespace and write access all line up, and refuses (never falls
//! back to the user manager) when the marker is there but something else is
//! not.
//!
//! The kernel rules this relies on are those of cgroup v2 delegation with
//! `nsdelegate`:
//! <https://docs.kernel.org/admin-guide/cgroup-v2.html#delegation>.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

/// The extended attribute marking a cgroup as delegated to its owner. The
/// same name systemd uses for the cgroups of user units with `Delegate=yes`
/// (<https://systemd.io/CGROUP_DELEGATION/>).
pub const DELEGATE_XATTR: &str = "user.delegate";

/// The delegated child of the outer sandbox's `sbx-<uuid>/` cgroup.
pub const JOB_CGROUP: &str = "job";

/// The child of [`JOB_CGROUP`] the outer workload starts in. `job/` itself
/// must stay free of processes, or nothing below it could distribute
/// controllers (cgroup v2's "no internal processes" rule).
pub const WORKLOAD_CGROUP: &str = "workload";

/// Cap on `job/cgroup.max.descendants`: bounds the kernel memory a workload
/// can spend creating cgroups. Generous for nested `ah` launches, each of
/// which creates one or a few cgroups.
pub const JOB_MAX_DESCENDANTS: u32 = 512;

/// Cap on `job/cgroup.max.depth`. Each nesting level adds three
/// (`sbx-<uuid>/job/workload`).
pub const JOB_MAX_DEPTH: u32 = 16;

/// Controllers an outer sandbox passes down so a nested one can enforce the
/// same kinds of limits it does (`pids.max`, `memory.*`, `cpu.max`).
pub const NESTABLE_CONTROLLERS: &[&str] = &["cpu", "memory", "pids"];

/// Where the outer launcher puts its workload, for the sandbox setup helper
/// (sandbox-core's `NestedCgroupPlacement` carries the same two paths into
/// the helper).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NestedPlacement {
    /// `sbx-<uuid>/job`: the setup helper enters it before it unshares its
    /// namespaces, so the new cgroup namespace is rooted here.
    pub job: PathBuf,
    /// `sbx-<uuid>/job/workload`: the setup helper moves into it right after
    /// the unshare, before it forks the namespace init.
    pub workload: PathBuf,
}

/// Why a delegation marked with [`DELEGATE_XATTR`] cannot be used in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InPlaceRefusal(pub String);

impl std::fmt::Display for InPlaceRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "the cgroup subtree delegated to this process cannot be used for a nested sandbox: {}",
            self.0
        )
    }
}

impl std::error::Error for InPlaceRefusal {}

/// The message a launch gets when it runs inside an Agent Harbor sandbox
/// that does not allow nesting (§31.3).
pub const NOT_OPTED_IN_MESSAGE: &str = "this process runs inside an Agent Harbor sandbox that does not allow \
     nested sandboxes: its cgroup filesystem is read-only and its user bus is hidden, so a nested \
     sandbox could not enforce its resource limits; start the outer sandbox with \
     --allow-nested-sandbox yes (sandbox jobs: sandbox.allowNestedSandbox)";

/// The delegated root an `ah` inside a nesting-enabled sandbox uses in place
/// of a user-manager scope (§31.3), read from the live system:
/// `/sys/fs/cgroup` and `/proc/self/cgroup`.
///
/// - `Ok(None)`: no delegation marker; the caller uses its other paths.
/// - `Ok(Some(root))`: the cgroup namespace root, writable and marked.
/// - `Err(_)`: marked, but unusable; the caller must refuse, naming why.
pub fn detect_in_place_root() -> Result<Option<PathBuf>, InPlaceRefusal> {
    let proc_self_cgroup = std::fs::read_to_string("/proc/self/cgroup").ok();
    detect_in_place_root_at(Path::new("/sys/fs/cgroup"), proc_self_cgroup.as_deref())
}

/// [`detect_in_place_root`] against a given cgroup mount point and
/// `/proc/self/cgroup` contents.
pub fn detect_in_place_root_at(
    mount: &Path,
    proc_self_cgroup: Option<&str>,
) -> Result<Option<PathBuf>, InPlaceRefusal> {
    // The marker comes first: without it this is not a delegation offered to
    // us, and nothing else here is our business.
    match read_xattr(mount, DELEGATE_XATTR) {
        Some(value) if value.trim_ascii() == b"1" => {}
        _ => return Ok(None),
    }
    let refuse = |why: String| Err(InPlaceRefusal(why));

    if !is_cgroup2(mount) {
        return refuse(format!("{} is not a cgroup v2 mount", mount.display()));
    }
    if mount_is_read_only(mount) {
        // A marked but read-only cgroupfs is what a process sees inside a
        // sandbox that did not allow nesting, itself running inside one
        // that did: the enclosing delegation is visible, sealed read-only.
        // The useful answer is the flag that sandbox's creator must pass.
        return refuse(format!(
            "{} is mounted read-only; {NOT_OPTED_IN_MESSAGE}",
            mount.display()
        ));
    }
    let Some(relative) = proc_self_cgroup.and_then(unified_cgroup_path) else {
        return refuse("/proc/self/cgroup names no cgroup v2 membership".to_string());
    };
    if !relative.starts_with('/') || relative.split('/').any(|part| part == "..") {
        return refuse(format!(
            "/proc/self/cgroup names an invalid path {relative:?}"
        ));
    }
    if relative == "/" {
        // A process in the namespace root itself: enabling controllers there
        // would fail (the root would hold a process), so this is not the
        // layout an outer sandbox builds.
        return refuse(format!(
            "this process is in the root of its cgroup namespace, which must stay free of \
             processes; the outer sandbox starts its workload in /{WORKLOAD_CGROUP}"
        ));
    }
    let current = mount.join(relative.trim_start_matches('/'));
    if !current.is_dir() {
        return refuse(format!(
            "this process's cgroup {relative} is not below {}; the mount's root is not this \
             process's cgroup namespace root",
            mount.display()
        ));
    }
    for (path, what) in [
        (mount.to_path_buf(), "the delegated root"),
        (
            mount.join("cgroup.procs"),
            "cgroup.procs of the delegated root",
        ),
        (
            mount.join("cgroup.subtree_control"),
            "cgroup.subtree_control of the delegated root",
        ),
    ] {
        if !writable(&path) {
            return refuse(format!("{what} ({}) is not writable", path.display()));
        }
    }
    std::fs::canonicalize(mount)
        .map(Some)
        .map_err(|error| InPlaceRefusal(format!("cannot resolve {}: {error}", mount.display())))
}

/// Whether this process looks like it runs inside an Agent Harbor sandbox
/// that does not delegate a cgroup subtree: the sandbox marker in the
/// environment and a read-only cgroup filesystem.
pub fn inside_sandbox_without_delegation(container_env: Option<&std::ffi::OsStr>) -> bool {
    container_env.is_some_and(|value| value == "agent-harbor-sandbox")
        && mount_is_read_only(Path::new("/sys/fs/cgroup"))
}

/// Whether the cgroup v2 hierarchy mounted at the cgroup `path` lies on was
/// mounted with `nsdelegate`, according to `mountinfo` (the contents of
/// `/proc/self/mountinfo`). The option is a property of the hierarchy, so
/// every cgroup2 mount reports it in its super options.
pub fn cgroup2_has_nsdelegate(mountinfo: &str) -> bool {
    mountinfo.lines().any(|line| {
        // `... - <fstype> <source> <super options>`
        let Some((_, after)) = line.split_once(" - ") else {
            return false;
        };
        let mut fields = after.split_whitespace();
        let fstype = fields.next();
        let _source = fields.next();
        let options = fields.next().unwrap_or("");
        fstype == Some("cgroup2") && options.split(',').any(|option| option == "nsdelegate")
    })
}

/// [`cgroup2_has_nsdelegate`] for this process's mount namespace.
pub fn host_cgroup2_has_nsdelegate() -> bool {
    std::fs::read_to_string("/proc/self/mountinfo")
        .map(|mountinfo| cgroup2_has_nsdelegate(&mountinfo))
        .unwrap_or(false)
}

/// The unified-hierarchy path in `/proc/<pid>/cgroup` contents (`0::<path>`).
pub fn unified_cgroup_path(proc_cgroup: &str) -> Option<&str> {
    proc_cgroup.lines().find_map(|line| line.strip_prefix("0::"))
}

/// Set [`DELEGATE_XATTR`]` = 1` on the cgroup directory `path`.
pub fn mark_delegated(path: &Path) -> std::io::Result<()> {
    let path_c = c_path(path)?;
    let name = CString::new(DELEGATE_XATTR).expect("constant has no NUL");
    // SAFETY: both strings are NUL-terminated and the value buffer is valid
    // for the length passed.
    let rc = unsafe { libc::setxattr(path_c.as_ptr(), name.as_ptr(), b"1".as_ptr().cast(), 1, 0) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn read_xattr(path: &Path, name: &str) -> Option<Vec<u8>> {
    let path_c = c_path(path).ok()?;
    let name_c = CString::new(name).ok()?;
    let mut buffer = [0u8; 64];
    // SAFETY: NUL-terminated strings; the buffer is valid for its length.
    let len = unsafe {
        libc::getxattr(
            path_c.as_ptr(),
            name_c.as_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    usize::try_from(len).ok().map(|len| buffer[..len].to_vec())
}

fn is_cgroup2(path: &Path) -> bool {
    let Ok(path_c) = c_path(path) else {
        return false;
    };
    // SAFETY: NUL-terminated path; `stat` is valid storage for statfs(2).
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statfs(path_c.as_ptr(), &mut stat) }) == 0
        && stat.f_type as u64 == libc::CGROUP2_SUPER_MAGIC as u64
}

fn mount_is_read_only(path: &Path) -> bool {
    let Ok(path_c) = c_path(path) else {
        return true;
    };
    // SAFETY: NUL-terminated path; `stat` is valid storage for statvfs(3).
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path_c.as_ptr(), &mut stat) } != 0 {
        return true;
    }
    stat.f_flag & libc::ST_RDONLY != 0
}

fn writable(path: &Path) -> bool {
    let Ok(path_c) = c_path(path) else {
        return false;
    };
    // SAFETY: NUL-terminated path.
    (unsafe { libc::access(path_c.as_ptr(), libc::W_OK) }) == 0
}

fn c_path(path: &Path) -> std::io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("path contains a NUL byte: {}", path.display()),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nsdelegate_is_read_from_the_cgroup2_super_options() {
        let with = "35 27 0:35 / /sys/fs/cgroup rw,nosuid,nodev,noexec,relatime shared:9 - cgroup2 cgroup2 rw,nsdelegate,memory_recursiveprot\n";
        let without = "35 27 0:35 / /sys/fs/cgroup rw,nosuid shared:9 - cgroup2 cgroup2 rw,memory_recursiveprot\n";
        // A mount option named like it on another filesystem does not count.
        let elsewhere = "40 27 0:40 / /mnt rw - tmpfs tmpfs rw,nsdelegate\n";
        assert!(cgroup2_has_nsdelegate(with));
        assert!(!cgroup2_has_nsdelegate(without));
        assert!(!cgroup2_has_nsdelegate(elsewhere));
        assert!(!cgroup2_has_nsdelegate(""));
    }

    #[test]
    fn the_unified_path_is_the_0_entry() {
        assert_eq!(
            unified_cgroup_path("12:cpu:/x\n0::/workload\n"),
            Some("/workload")
        );
        assert_eq!(unified_cgroup_path("1:name=systemd:/\n"), None);
    }

    /// A directory that is not a cgroup and carries no marker is not a
    /// delegation: detection steps aside rather than refusing.
    #[test]
    fn an_unmarked_directory_is_not_a_delegation() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            detect_in_place_root_at(dir.path(), Some("0::/workload\n")),
            Ok(None)
        );
    }

    /// A marker on something that is not a cgroup v2 mount is refused, with
    /// the reason, instead of being trusted. (A user xattr on a regular
    /// directory is how a forged marker would look.)
    #[test]
    fn a_marker_outside_cgroupfs_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        if mark_delegated(dir.path()).is_err() {
            // The scratch filesystem does not support user xattrs (tmpfs
            // before 6.6); nothing to test here.
            return;
        }
        let refusal = detect_in_place_root_at(dir.path(), Some("0::/workload\n"))
            .expect_err("a marked non-cgroup directory is refused");
        assert!(refusal.0.contains("not a cgroup v2 mount"), "{refusal}");
    }

    #[test]
    fn the_refusal_names_the_delegation() {
        let text = InPlaceRefusal("x is not writable".to_string()).to_string();
        assert!(text.contains("nested sandbox") && text.contains("x is not writable"));
        assert!(NOT_OPTED_IN_MESSAGE.contains("--allow-nested-sandbox yes"));
    }
}
