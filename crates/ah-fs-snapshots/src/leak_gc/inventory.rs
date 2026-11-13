// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reading the substrate for the leak GC, and the real owner probe and
//! destroyer.
//!
//! The inventory is two unprivileged, read-only `zfs` queries over the whole
//! host (or a dataset prefix), so `ah health` can run it as any user:
//!
//! - `zfs get -H -p -s local -t filesystem,snapshot -o name,property,value
//!   ah:owner,ah:branch,ah:lease-id,ah:lifecycle` — **locally set** values
//!   only. A value inherited from an ancestor dataset never makes a
//!   descendant look like Agent Harbor's
//!   (<https://openzfs.github.io/openzfs-docs/man/master/8/zfs-get.8.html>,
//!   `-s source`).
//! - `zfs list -H -p -t filesystem,snapshot -o name,used,creation,origin` —
//!   size, creation time and clone origin.
//!
//! Destruction goes through the privileged snapshots daemon's **exact**
//! operations, which re-check every AH property on the target under the
//! daemon's mutation fence before acting, exactly like the workspace
//! teardown does — so the GC works for an unprivileged user wherever
//! `ah branch rm` does, and cannot destroy an object whose identity changed
//! after the inventory was read.

use super::policy::{Lifecycle, ObjectKind, OwnerProbe, OwnerState, ZfsObject};
use super::registry::{OwnerIdentity, current_boot_id, current_namespaces};
use ah_process_output::ReliableOutput;
use std::collections::HashMap;
use std::time::{Duration, SystemTime};

/// The AH properties the inventory requires, all locally set.
const AH_PROPERTIES: &str = "ah:owner,ah:branch,ah:lease-id,ah:lifecycle";

/// Runs a read-only `zfs` query. Abstracted for tests.
pub trait ZfsQuery {
    /// Run `zfs <args>` and return its standard output.
    fn zfs(&self, args: &[&str]) -> Result<String, String>;
}

/// The system `zfs` binary.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemZfsQuery;

impl ZfsQuery for SystemZfsQuery {
    fn zfs(&self, args: &[&str]) -> Result<String, String> {
        let output = std::process::Command::new("zfs")
            .args(args)
            .stdin(std::process::Stdio::null())
            .reliable_output()
            .map_err(|error| format!("cannot run zfs {}: {error}", args.join(" ")))?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Err(format!(
                "zfs {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }
    }
}

/// Every Agent Harbor object on the host whose name is within one of
/// `dataset_prefixes` (all objects when empty).
pub fn read_inventory(
    query: &dyn ZfsQuery,
    dataset_prefixes: &[String],
) -> Result<Vec<ZfsObject>, String> {
    let properties = query.zfs(&[
        "get",
        "-H",
        "-p",
        "-s",
        "local",
        "-t",
        "filesystem,snapshot",
        "-o",
        "name,property,value",
        AH_PROPERTIES,
    ])?;
    let listing = query.zfs(&[
        "list",
        "-H",
        "-p",
        "-t",
        "filesystem,snapshot",
        "-o",
        "name,used,creation,origin",
    ])?;
    parse_inventory(&properties, &listing, dataset_prefixes)
}

fn within(name: &str, prefixes: &[String]) -> bool {
    if prefixes.is_empty() {
        return true;
    }
    let dataset = name.split_once('@').map_or(name, |(dataset, _)| dataset);
    prefixes.iter().any(|prefix| {
        let prefix = prefix.trim_end_matches('/');
        // A clone of `<prefix>` is named `<prefix>-ah_branch_…`, a sibling of
        // its source, so the prefix matches the name's start, not a path
        // component.
        dataset == prefix || dataset.starts_with(prefix)
    })
}

/// Join the two query outputs. Pure; see [`read_inventory`].
pub fn parse_inventory(
    properties: &str,
    listing: &str,
    dataset_prefixes: &[String],
) -> Result<Vec<ZfsObject>, String> {
    let mut props: HashMap<&str, HashMap<&str, &str>> = HashMap::new();
    for line in properties.lines().filter(|line| !line.trim().is_empty()) {
        let fields: Vec<&str> = line.split('\t').collect();
        let [name, property, value] = fields.as_slice() else {
            return Err(format!("malformed zfs get row {line:?}"));
        };
        if value.is_empty() || *value == "-" {
            continue;
        }
        if props.entry(name).or_default().insert(property, value).is_some() {
            return Err(format!("duplicate {property} for {name}"));
        }
    }

    let mut objects = Vec::new();
    for line in listing.lines().filter(|line| !line.trim().is_empty()) {
        let fields: Vec<&str> = line.split('\t').collect();
        let [name, used, creation, origin] = fields.as_slice() else {
            return Err(format!("malformed zfs list row {line:?}"));
        };
        if !within(name, dataset_prefixes) {
            continue;
        }
        let Some(values) = props.get(name) else {
            continue;
        };
        let (Some(owner), Some(branch), Some(lease_id), Some(lifecycle)) = (
            values.get("ah:owner"),
            values.get("ah:branch"),
            values.get("ah:lease-id"),
            values.get("ah:lifecycle"),
        ) else {
            // Partly tagged: not provably Agent Harbor's.
            continue;
        };
        let lifecycle = match *lifecycle {
            "ephemeral-workspace" => Lifecycle::EphemeralWorkspace,
            "retained-snapshot" => Lifecycle::RetainedSnapshot,
            _ => continue,
        };
        let Some(created) = creation
            .parse::<u64>()
            .ok()
            .filter(|secs| *secs > 0)
            .map(|secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
        else {
            // No verifiable age: never a candidate.
            continue;
        };
        objects.push(ZfsObject {
            name: (*name).to_string(),
            kind: if name.contains('@') {
                ObjectKind::Snapshot
            } else {
                ObjectKind::Clone
            },
            lifecycle,
            owner_tag: (*owner).to_string(),
            branch: (*branch).to_string(),
            lease_id: (*lease_id).to_string(),
            created,
            used_bytes: used.parse().ok(),
            origin: Some(*origin)
                .filter(|origin| !origin.is_empty() && *origin != "-")
                .map(str::to_string),
        });
    }
    objects.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(objects)
}

/// Owner liveness from the process table: pid, start time, boot id and the
/// namespaces the pid was read in.
#[derive(Debug, Clone)]
pub struct SystemOwnerProbe {
    boot_id: Option<String>,
    namespaces: Option<String>,
}

impl Default for SystemOwnerProbe {
    fn default() -> Self {
        Self {
            boot_id: current_boot_id(),
            namespaces: current_namespaces(),
        }
    }
}

/// The boot and namespace context of a record and of the probing process.
struct Context<'a> {
    boot: Option<&'a str>,
    namespaces: Option<&'a str>,
}

/// Decide an owner's state from the boot ids and namespaces of the record and
/// of the prober, and a process probe. Split out so every branch is
/// unit-testable.
fn decide_owner_state(
    recorded: Context<'_>,
    current: Context<'_>,
    probe: impl FnOnce() -> ah_proc_contain::walk::Probe,
    start_ticks: u64,
    signal: impl FnOnce() -> Option<i32>,
) -> OwnerState {
    use ah_proc_contain::walk::Probe;
    match (recorded.boot, current.boot) {
        (Some(recorded), Some(current)) if recorded != current => return OwnerState::Dead,
        (Some(_), Some(_)) => {}
        // Without both boot ids a (pid, start) pair might be from another
        // boot and still collide: establish nothing.
        _ => return OwnerState::Unknown,
    }
    match (recorded.namespaces, current.namespaces) {
        (Some(recorded), Some(current)) if recorded == current => {}
        // The pid was read in another PID (or time) namespace — a container,
        // a sandbox — or the namespaces are unknown: here it may name another
        // process or none at all, so its absence proves nothing.
        _ => return OwnerState::Unknown,
    }
    match probe() {
        Probe::Live(stat) if stat.zombie || stat.start != start_ticks => OwnerState::Dead,
        Probe::Live(_) => OwnerState::Alive,
        Probe::Gone => OwnerState::Dead,
        Probe::Hidden | Probe::Unknown => match signal() {
            // No such process, or one of another user's: the owner (this
            // user's process) is gone.
            Some(libc::ESRCH) | Some(libc::EPERM) => OwnerState::Dead,
            _ => OwnerState::Unknown,
        },
    }
}

impl OwnerProbe for SystemOwnerProbe {
    fn state(&self, owner: &OwnerIdentity) -> OwnerState {
        let Ok(pid) = i32::try_from(owner.pid) else {
            return OwnerState::Dead;
        };
        if pid <= 1 {
            return OwnerState::Unknown;
        }
        decide_owner_state(
            Context {
                boot: owner.boot_id.as_deref(),
                namespaces: owner.namespaces.as_deref(),
            },
            Context {
                boot: self.boot_id.as_deref(),
                namespaces: self.namespaces.as_deref(),
            },
            || ah_proc_contain::walk::probe(pid),
            owner.start_ticks,
            || {
                // SAFETY: signal 0 delivers nothing; a positive pid.
                if unsafe { libc::kill(pid, 0) } == 0 {
                    None
                } else {
                    std::io::Error::last_os_error().raw_os_error()
                }
            },
        )
    }
}

/// Destroys one object. Abstracted for tests.
pub trait ZfsDestroyer {
    /// Destroy `object` (unmounting a clone first) under its exact identity.
    fn destroy(&self, object: &ZfsObject) -> Result<(), String>;
}

/// Destruction through the privileged snapshots daemon's exact operations.
pub struct DaemonZfsDestroyer {
    client: ah_fs_snapshots_daemon::client::DaemonClient,
}

impl DaemonZfsDestroyer {
    /// A destroyer using the daemon at the default socket (or
    /// `AH_FS_SNAPSHOTS_DAEMON_SOCKET`).
    pub fn new() -> Self {
        Self {
            client: ah_fs_snapshots_daemon::client::DaemonClient::new(),
        }
    }

    /// A destroyer using the daemon at `socket_path`.
    pub fn with_socket_path(socket_path: impl AsRef<std::path::Path>) -> Self {
        Self {
            client: ah_fs_snapshots_daemon::client::DaemonClient::with_socket_path(socket_path),
        }
    }
}

impl Default for DaemonZfsDestroyer {
    fn default() -> Self {
        Self::new()
    }
}

impl ZfsDestroyer for DaemonZfsDestroyer {
    fn destroy(&self, object: &ZfsObject) -> Result<(), String> {
        let policy = || ah_fs_snapshots_daemon::types::ZfsExactResourcePolicy {
            owner: object.owner_tag.as_bytes().to_vec(),
            branch: object.branch.as_bytes().to_vec(),
            lease_id: object.lease_id.as_bytes().to_vec(),
            lifecycle: match object.lifecycle {
                Lifecycle::EphemeralWorkspace => {
                    ah_fs_snapshots_daemon::types::ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE
                }
                Lifecycle::RetainedSnapshot => {
                    ah_fs_snapshots_daemon::types::ZFS_LIFECYCLE_RETAINED_SNAPSHOT
                }
            }
            .as_bytes()
            .to_vec(),
        };
        if object.kind == ObjectKind::Clone {
            // Best effort: the exact delete refuses a busy clone either way,
            // and reports why.
            let _ = self.client.unmount_zfs_exact(&object.name, policy());
        }
        self.client
            .delete_zfs_exact(&object.name, policy())
            .map_err(|error| format!("daemon refused to destroy {}: {error}", object.name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_proc_contain::walk::{Probe, Stat};

    const PROPS: &str = "\
tank/ws@ah_snapshot_branch-a\tah:owner\tah-local
tank/ws@ah_snapshot_branch-a\tah:branch\tbranch-a
tank/ws@ah_snapshot_branch-a\tah:lease-id\tzfs-workspace:branch-a
tank/ws@ah_snapshot_branch-a\tah:lifecycle\tephemeral-workspace
tank/ws-ah_branch_branch-a\tah:owner\tah-local
tank/ws-ah_branch_branch-a\tah:branch\tbranch-a
tank/ws-ah_branch_branch-a\tah:lease-id\tzfs-workspace:branch-a
tank/ws-ah_branch_branch-a\tah:lifecycle\tephemeral-workspace
tank/partial\tah:owner\tah-local
other/x@ah_snapshot_retained-snapshot-op\tah:owner\tah-local
other/x@ah_snapshot_retained-snapshot-op\tah:branch\tretained-snapshot-op
other/x@ah_snapshot_retained-snapshot-op\tah:lease-id\tzfs-retained-snapshot-op
other/x@ah_snapshot_retained-snapshot-op\tah:lifecycle\tretained-snapshot
";

    const LIST: &str = "\
tank\t100\t1700000000\t-
tank/ws\t100\t1700000000\t-
tank/ws@ah_snapshot_branch-a\t4096\t1700000100\t-
tank/ws-ah_branch_branch-a\t8192\t1700000101\ttank/ws@ah_snapshot_branch-a
tank/partial\t1\t1700000000\t-
tank/unlisted-props\t1\t1700000000\t-
other/x@ah_snapshot_retained-snapshot-op\t77\t1700000200\t-
";

    #[test]
    fn only_completely_and_locally_tagged_objects_are_inventoried() {
        let objects = parse_inventory(PROPS, LIST, &[]).unwrap();
        let names: Vec<&str> = objects.iter().map(|object| object.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "other/x@ah_snapshot_retained-snapshot-op",
                "tank/ws-ah_branch_branch-a",
                "tank/ws@ah_snapshot_branch-a",
            ]
        );
        let clone = &objects[1];
        assert_eq!(clone.kind, ObjectKind::Clone);
        assert_eq!(
            clone.origin.as_deref(),
            Some("tank/ws@ah_snapshot_branch-a")
        );
        assert_eq!(clone.used_bytes, Some(8192));
        assert_eq!(objects[0].lifecycle, Lifecycle::RetainedSnapshot);
    }

    #[test]
    fn a_dataset_prefix_scopes_the_inventory_to_a_test_pool() {
        let objects = parse_inventory(PROPS, LIST, &["tank/ws".to_string()]).unwrap();
        assert_eq!(objects.len(), 2);
        assert!(objects.iter().all(|object| object.name.starts_with("tank/ws")));
    }

    #[test]
    fn malformed_rows_fail_the_inventory_instead_of_guessing() {
        assert!(parse_inventory("a\tb\n", LIST, &[]).is_err());
        assert!(parse_inventory(PROPS, "a\tb\n", &[]).is_err());
        let duplicated = format!("{PROPS}tank/partial\tah:owner\tah-local\n");
        assert!(parse_inventory(&duplicated, LIST, &[]).is_err());
    }

    fn live(start: u64, zombie: bool) -> Probe {
        Probe::Live(Stat {
            ppid: 1,
            start,
            zombie,
        })
    }

    #[test]
    fn owner_liveness_is_decided_by_boot_pid_and_start_time() {
        const NS: Option<&str> = Some("pid:[1] time:[2]");
        let decide = |recorded: Option<&str>, current: Option<&str>, probe: Probe, signal| {
            decide_owner_state(
                Context {
                    boot: recorded,
                    namespaces: NS,
                },
                Context {
                    boot: current,
                    namespaces: NS,
                },
                || probe,
                7,
                || signal,
            )
        };
        let boot = Some("b1");
        assert_eq!(decide(boot, boot, live(7, false), None), OwnerState::Alive);
        assert_eq!(decide(boot, boot, live(8, false), None), OwnerState::Dead);
        assert_eq!(decide(boot, boot, live(7, true), None), OwnerState::Dead);
        assert_eq!(decide(boot, boot, Probe::Gone, None), OwnerState::Dead);
        assert_eq!(
            decide(Some("b0"), boot, live(7, false), None),
            OwnerState::Dead
        );
        assert_eq!(decide(None, boot, Probe::Gone, None), OwnerState::Unknown);
        assert_eq!(decide(boot, None, Probe::Gone, None), OwnerState::Unknown);
        assert_eq!(
            decide(boot, boot, Probe::Hidden, Some(libc::ESRCH)),
            OwnerState::Dead
        );
        assert_eq!(
            decide(boot, boot, Probe::Hidden, Some(libc::EPERM)),
            OwnerState::Dead
        );
        assert_eq!(
            decide(boot, boot, Probe::Unknown, None),
            OwnerState::Unknown
        );
    }

    /// A pid recorded in another PID (or time) namespace — a container, a
    /// sandbox — names some other process here, or none: its absence never
    /// proves the owner dead. Only another boot still does.
    #[test]
    fn an_owner_recorded_in_another_namespace_is_never_proven_dead() {
        let decide = |recorded_ns: Option<&str>, current_ns: Option<&str>, boot: &str| {
            decide_owner_state(
                Context {
                    boot: Some(boot),
                    namespaces: recorded_ns,
                },
                Context {
                    boot: Some("b1"),
                    namespaces: current_ns,
                },
                || Probe::Gone,
                7,
                || Some(libc::ESRCH),
            )
        };
        let host = Some("pid:[1] time:[2]");
        let container = Some("pid:[9] time:[2]");
        assert_eq!(decide(host, host, "b1"), OwnerState::Dead);
        assert_eq!(decide(container, host, "b1"), OwnerState::Unknown);
        assert_eq!(decide(None, host, "b1"), OwnerState::Unknown);
        assert_eq!(decide(host, None, "b1"), OwnerState::Unknown);
        assert_eq!(decide(container, host, "b0"), OwnerState::Dead);
    }

    /// The real probe: a record written in this process's namespaces names
    /// them, and one whose namespaces differ is not proven dead even when its
    /// pid is gone.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_system_probe_refuses_a_record_from_another_pid_namespace() {
        let probe = SystemOwnerProbe::default();
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let mut identity = OwnerIdentity::of(child.id()).expect("child identity");
        assert!(
            identity.namespaces.as_deref().is_some_and(|ns| ns.starts_with("pid:[")),
            "{identity:?}"
        );
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(probe.state(&identity), OwnerState::Dead);
        identity.namespaces = Some("pid:[1] time:[1]".to_string());
        assert_eq!(probe.state(&identity), OwnerState::Unknown);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_system_probe_sees_this_process_alive_and_a_reaped_child_dead() {
        let probe = SystemOwnerProbe::default();
        let me = OwnerIdentity::current().expect("own identity");
        assert_eq!(probe.state(&me), OwnerState::Alive);
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let identity = OwnerIdentity::of(child.id()).expect("child identity");
        assert_eq!(probe.state(&identity), OwnerState::Alive);
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(probe.state(&identity), OwnerState::Dead);
    }
}
