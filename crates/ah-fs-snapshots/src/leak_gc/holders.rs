// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which processes **hold** an Agent Harbor ZFS dataset, so that the leak GC
//! never destroys one that is in use and so that a busy dataset's report names
//! its holders (issue proposal 4 in
//! `issues/2026-10-24-leaked-safety-harness-sandboxes-spin-for-hours-and-pin-zfs-branch-snapshots.org`).
//!
//! Two kinds of hold are found from `/proc`:
//!
//! - **A private mount in another mount namespace.** A sandbox makes its mount
//!   tree private, so the clone mounts it inherited stay mounted there after
//!   the host unmounts them, and `zfs destroy` then reports the dataset busy —
//!   the leak's exact shape. A process's namespace is recognized without
//!   `ptrace` access (which `/proc/<pid>/ns/mnt` needs) by its `mountinfo`
//!   differing from this process's own. Only rows with no `shared:`/`master:`
//!   propagation tag count: an unmount on the host propagates to a peer or
//!   slave mount, so such a row does not keep the dataset busy
//!   (<https://man7.org/linux/man-pages/man5/proc_pid_mountinfo.5.html>,
//!   <https://docs.kernel.org/filesystems/sharedsubtree.html>).
//! - **A working directory or root inside the dataset's mount point** in this
//!   process's own namespace.
//!
//! A process whose `mountinfo` cannot be read is not seen. That is why the
//! scan is one protection, not the only one: destruction goes through the
//! snapshots daemon, and a dataset that is still busy fails there (`EBUSY`)
//! and is kept and reported.

use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// How a process holds a dataset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum HoldKind {
    /// Mounted privately in the process's (other) mount namespace.
    MountNamespace,
    /// The process's working directory or root is inside the mount.
    WorkingDirectory,
}

/// One process holding a dataset.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct Holder {
    /// Its pid.
    pub pid: i32,
    /// Its `comm`.
    pub comm: String,
    /// Its real uid.
    pub uid: u32,
    /// How it holds the dataset.
    pub how: HoldKind,
}

impl std::fmt::Display for Holder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let how = match self.how {
            HoldKind::MountNamespace => "mounted in its mount namespace",
            HoldKind::WorkingDirectory => "working directory inside it",
        };
        write!(
            f,
            "pid {} ({}, uid {}): {how}",
            self.pid, self.comm, self.uid
        )
    }
}

/// Holders by dataset name.
pub type Holders = HashMap<String, Vec<Holder>>;

/// One `mountinfo` row, reduced to what the scan needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountRow {
    /// The mount point.
    pub mount_point: PathBuf,
    /// The filesystem type.
    pub fstype: String,
    /// The mount source (a ZFS dataset name for `zfs`).
    pub source: String,
    /// Whether the mount has a `shared:` or `master:` propagation tag.
    pub propagates: bool,
}

/// Unescape `\040`-style octal escapes `mountinfo` uses in paths.
fn unescape(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..=i + 3].iter().all(|b| (b'0'..=b'7').contains(b))
        {
            let value =
                (bytes[i + 1] - b'0') * 64 + (bytes[i + 2] - b'0') * 8 + (bytes[i + 3] - b'0');
            out.push(value);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse a `mountinfo` file. Malformed rows are skipped.
pub fn parse_mountinfo(text: &str) -> Vec<MountRow> {
    text.lines()
        .filter_map(|line| {
            let (before, after) = line.split_once(" - ")?;
            let fields: Vec<&str> = before.split(' ').collect();
            let mount_point = unescape(fields.get(4)?);
            let propagates = fields
                .iter()
                .skip(6)
                .any(|tag| tag.starts_with("shared:") || tag.starts_with("master:"));
            let mut tail = after.split(' ');
            let fstype = tail.next()?.to_string();
            let source = unescape(tail.next()?);
            Some(MountRow {
                mount_point: PathBuf::from(mount_point),
                fstype,
                source,
                propagates,
            })
        })
        .collect()
}

/// One process as the scan sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessView {
    /// Its pid.
    pub pid: i32,
    /// Its `comm`.
    pub comm: String,
    /// Its real uid.
    pub uid: u32,
    /// Its `mountinfo`, or `None` when unreadable.
    pub mountinfo: Option<String>,
    /// Its working directory and root, when readable.
    pub dirs: Vec<PathBuf>,
}

/// Find the holders of `datasets` among `processes`, given this process's own
/// `mountinfo`. Pure.
pub fn find_holders(
    datasets: &HashSet<String>,
    own_mountinfo: &str,
    processes: &[ProcessView],
) -> Holders {
    // Where each dataset is mounted in this namespace (for working dirs).
    let own_rows = parse_mountinfo(own_mountinfo);
    let own_mounts: Vec<(&Path, &str)> = own_rows
        .iter()
        .filter(|row| row.fstype == "zfs" && datasets.contains(&row.source))
        .map(|row| (row.mount_point.as_path(), row.source.as_str()))
        .collect();
    let mut holders: Holders = HashMap::new();
    let mut add = |dataset: &str, process: &ProcessView, how| {
        let entry = holders.entry(dataset.to_string()).or_default();
        let holder = Holder {
            pid: process.pid,
            comm: process.comm.clone(),
            uid: process.uid,
            how,
        };
        if !entry.contains(&holder) {
            entry.push(holder);
        }
    };
    for process in processes {
        match process.mountinfo.as_deref() {
            Some(text) if text != own_mountinfo => {
                for row in parse_mountinfo(text) {
                    if row.fstype == "zfs" && !row.propagates && datasets.contains(&row.source) {
                        add(&row.source, process, HoldKind::MountNamespace);
                    }
                }
            }
            Some(_) => {
                for dir in &process.dirs {
                    for (mount_point, dataset) in &own_mounts {
                        if dir.starts_with(mount_point) {
                            add(dataset, process, HoldKind::WorkingDirectory);
                        }
                    }
                }
            }
            None => {}
        }
    }
    for list in holders.values_mut() {
        list.sort_by_key(|holder| holder.pid);
    }
    holders
}

fn read_process(pid: i32) -> Option<ProcessView> {
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?.trim().to_string();
    let uid = std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|uid| uid.parse().ok())?;
    let mountinfo = std::fs::read_to_string(format!("/proc/{pid}/mountinfo")).ok();
    let dirs = ["cwd", "root"]
        .iter()
        .filter_map(|link| std::fs::read_link(format!("/proc/{pid}/{link}")).ok())
        .filter(|dir| dir != Path::new("/"))
        .collect();
    Some(ProcessView {
        pid,
        comm,
        uid,
        mountinfo,
        dirs,
    })
}

/// Scan `/proc` for the holders of `datasets`. Empty when there is nothing to
/// ask about (no `/proc` walk then).
pub fn scan(datasets: &HashSet<String>) -> Holders {
    if datasets.is_empty() {
        return Holders::new();
    }
    let Ok(own) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return Holders::new();
    };
    let me = std::process::id() as i32;
    let processes: Vec<ProcessView> = std::fs::read_dir("/proc")
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
                .filter(|pid| *pid != me)
                .filter_map(read_process)
                .collect()
        })
        .unwrap_or_default();
    find_holders(datasets, &own, &processes)
}

/// The holders of `name`, as a sentence fragment for an error or a report.
pub fn describe(holders: &[Holder]) -> String {
    holders.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "\
22 1 0:21 / / rw shared:1 - zfs tank/root rw
90 22 0:50 / /tmp/ah-zfs-clones/ws-clone rw,relatime shared:60 - zfs tank/ws-ah_branch_b rw
";

    /// A sandbox namespace: its root became private, so the clone it inherited
    /// stays mounted there; plus a slave copy elsewhere that propagates.
    const SANDBOX: &str = "\
300 299 0:21 / / rw - zfs tank/root rw
301 300 0:50 / /tmp/ah-zfs-clones/ws-clone rw,relatime - zfs tank/ws-ah_branch_b rw
302 300 0:51 / /work rw master:61 - zfs tank/ws-ah_branch_c rw
";

    fn process(pid: i32, mountinfo: Option<&str>, dirs: &[&str]) -> ProcessView {
        ProcessView {
            pid,
            comm: format!("p{pid}"),
            uid: 1000,
            mountinfo: mountinfo.map(str::to_string),
            dirs: dirs.iter().map(PathBuf::from).collect(),
        }
    }

    fn datasets() -> HashSet<String> {
        [
            "tank/ws-ah_branch_b",
            "tank/ws-ah_branch_c",
            "tank/ws-ah_branch_d",
        ]
        .into_iter()
        .map(str::to_string)
        .collect()
    }

    #[test]
    fn mountinfo_rows_parse_with_escapes_and_propagation() {
        let rows =
            parse_mountinfo("40 22 0:5 / /a\\040b rw shared:3 - zfs pool/x\\040y rw\nmalformed\n");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].mount_point, PathBuf::from("/a b"));
        assert_eq!(rows[0].source, "pool/x y");
        assert!(rows[0].propagates);
    }

    #[test]
    fn a_private_mount_in_another_namespace_and_a_working_directory_hold() {
        let holders = find_holders(
            &datasets(),
            HOST,
            &[
                // Same namespace, idle: not a holder.
                process(10, Some(HOST), &["/home/u"]),
                // Same namespace, working inside the clone.
                process(11, Some(HOST), &["/tmp/ah-zfs-clones/ws-clone/src"]),
                // A sandbox: the private copy holds b; the slave copy of c
                // propagates and does not hold.
                process(12, Some(SANDBOX), &[]),
                // Unreadable: not seen (the daemon's EBUSY is the backstop).
                process(13, None, &[]),
            ],
        );
        let b = &holders["tank/ws-ah_branch_b"];
        assert_eq!(
            b.iter().map(|h| (h.pid, h.how)).collect::<Vec<_>>(),
            vec![
                (11, HoldKind::WorkingDirectory),
                (12, HoldKind::MountNamespace)
            ]
        );
        assert!(!holders.contains_key("tank/ws-ah_branch_c"));
        assert!(!holders.contains_key("tank/ws-ah_branch_d"));
        assert_eq!(
            b[1].to_string(),
            "pid 12 (p12, uid 1000): mounted in its mount namespace"
        );
    }

    /// The real kernel: a process in a private mount namespace of its own is
    /// recognized as a different namespace from this process's `mountinfo`
    /// alone, and the scan reads the processes it can.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_scan_reads_this_hosts_processes() {
        let own = std::fs::read_to_string("/proc/self/mountinfo").expect("own mountinfo");
        assert!(!parse_mountinfo(&own).is_empty());
        // Nothing asked: no walk, no holders.
        assert!(scan(&HashSet::new()).is_empty());
        // A dataset nobody mounts: no holders.
        let none: HashSet<String> = ["no-such-pool/no-such-dataset".to_string()].into();
        assert!(scan(&none).is_empty());
    }
}
