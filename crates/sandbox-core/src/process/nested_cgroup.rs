// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The setup helper's part of a nested-sandbox delegation
//! (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §31.2).
//!
//! The launcher's cgroup manager has built `sbx-<uuid>/job/workload/` and
//! named both cgroups in [`NestedCgroupPlacement`]. The setup helper then:
//!
//! 1. enters `job/` ([`enter_job_cgroup`]) while still in the host's
//!    namespaces, so that
//! 2. the `CLONE_NEWCGROUP` it adds to its `unshare` roots the new cgroup
//!    namespace at `job/`, owned by the sandbox's user namespace;
//! 3. moves into `job/workload/` ([`enter_workload_cgroup`]) before it forks
//!    the namespace init, so `job/` holds no process and a nested launcher can
//!    enable controllers in it;
//! 4. once the tree is sealed, the init mounts a fresh `cgroup2` at
//!    `/sys/fs/cgroup` ([`mount_delegated_cgroupfs`]), whose root is `job/`.
//!
//! Every step verifies its result and fails the launch otherwise.

use std::path::{Path, PathBuf};

use crate::Result;
use crate::error::Error;

/// Where the setup helper places the workload of a sandbox that allows
/// nesting. Built by the cgroup manager (`sandbox_cgroups::nested`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NestedCgroupPlacement {
    /// `sbx-<uuid>/job`, the delegated subtree and cgroup-namespace root.
    pub job: PathBuf,
    /// `sbx-<uuid>/job/workload`, where the workload starts.
    pub workload: PathBuf,
}

/// Where the delegated `cgroup2` is mounted inside the sandbox.
pub(super) const CGROUPFS: &str = "/sys/fs/cgroup";

/// Move this process into `placement.job`, verified through
/// `/proc/self/cgroup`. Runs before the namespaces are unshared.
pub(super) fn enter_job_cgroup(placement: &NestedCgroupPlacement) -> Result<()> {
    move_self_into(&placement.job)?;
    let observed = own_cgroup()?;
    let expected =
        Path::new(CGROUPFS).join(placement.job.strip_prefix(CGROUPFS).map_err(|_| {
            fail(format!(
                "{} is not below {CGROUPFS}",
                placement.job.display()
            ))
        })?);
    if Path::new(CGROUPFS).join(observed.trim_start_matches('/')) != expected {
        return Err(fail(format!(
            "after entering {} this process is in {observed}",
            placement.job.display()
        )));
    }
    Ok(())
}

/// Move this process from `job/` into `job/workload/`. Runs right after the
/// unshare, so `/proc/self/cgroup` is relative to the new namespace root and
/// must read `/workload`: anything else means the cgroup namespace was not
/// rooted at `job/`.
pub(super) fn enter_workload_cgroup(placement: &NestedCgroupPlacement) -> Result<()> {
    move_self_into(&placement.workload)?;
    let observed = own_cgroup()?;
    let leaf = placement
        .workload
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| fail(format!("{} has no leaf name", placement.workload.display())))?;
    if observed != format!("/{leaf}") {
        return Err(fail(format!(
            "in the new cgroup namespace this process is in {observed}, not /{leaf}; the \
             namespace is not rooted at the delegated {}",
            placement.job.display()
        )));
    }
    Ok(())
}

/// Mount a fresh, writable `cgroup2` at [`CGROUPFS`]. Runs in the namespace
/// init after the tree is sealed: a mount made after sealing keeps its own
/// flags, and the workload, with no capabilities, cannot remount it. Its root
/// is the cgroup namespace's (`job/`), so nothing above it is visible.
pub(super) fn mount_delegated_cgroupfs() -> Result<()> {
    use nix::mount::{MsFlags, mount};
    // The kernel refuses to mount a filesystem on a mount point whose mount
    // is the same superblock ("Refuse the same filesystem on the same mount
    // point", `do_add_mount` in fs/namespace.c), and every cgroup2 mount
    // shares the hierarchy's one superblock: mounting straight onto the
    // host's `/sys/fs/cgroup` fails with EBUSY. A tiny empty tmpfs goes in
    // between; the cgroup2 then covers it.
    mount(
        Some("tmpfs"),
        CGROUPFS,
        Some("tmpfs"),
        MsFlags::MS_NOSUID | MsFlags::MS_NODEV | MsFlags::MS_NOEXEC,
        Some("size=4k,mode=0755"),
    )
    .map_err(|e| {
        fail(format!(
            "mount a tmpfs under the delegated cgroup2 at {CGROUPFS}: {e}"
        ))
    })?;
    mount(
        Some("cgroup2"),
        CGROUPFS,
        Some("cgroup2"),
        MsFlags::MS_NOSUID | MsFlags::MS_NODEV | MsFlags::MS_NOEXEC,
        None::<&str>,
    )
    .map_err(|e| fail(format!("mount a delegated cgroup2 at {CGROUPFS}: {e}")))?;
    // The mount's root must be the namespace root this process is under.
    let own = own_cgroup()?;
    if !Path::new(CGROUPFS).join(own.trim_start_matches('/')).is_dir() {
        return Err(fail(format!(
            "the delegated cgroup2 at {CGROUPFS} does not contain this process's cgroup {own}"
        )));
    }
    Ok(())
}

fn move_self_into(cgroup: &Path) -> Result<()> {
    let procs = cgroup.join("cgroup.procs");
    std::fs::write(&procs, std::process::id().to_string()).map_err(|e| {
        fail(format!(
            "move the sandbox setup into {}: {e}",
            cgroup.display()
        ))
    })
}

/// This process's unified-hierarchy cgroup, as `/proc/self/cgroup` names it
/// (relative to its cgroup namespace root).
fn own_cgroup() -> Result<String> {
    let raw = std::fs::read_to_string("/proc/self/cgroup")
        .map_err(|e| fail(format!("read /proc/self/cgroup: {e}")))?;
    raw.lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(str::to_string)
        .ok_or_else(|| fail("/proc/self/cgroup has no cgroup v2 entry".to_string()))
}

fn fail(what: String) -> Error {
    Error::Execution(format!("nested sandbox delegation: {what}"))
}
