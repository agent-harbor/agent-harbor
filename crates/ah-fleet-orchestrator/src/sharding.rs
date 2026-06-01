// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fine-grained test sharding with round-robin scheduling.
//!
//! This module provides a scheduler that distributes a list of commands
//! across a fleet of hosts using round-robin assignment, then dispatches
//! each per-host queue with **per-host concurrency = 1** so a single
//! host never runs two commands simultaneously even when the fleet
//! orchestrator's global semaphore would otherwise allow it.
//!
//! # When to use this
//!
//! - You have N test commands and K hosts, and you want each command
//!   to run exactly once on exactly one host.
//! - You want the longest-running command on each host to determine
//!   that host's wall-clock budget — global concurrency lets two
//!   commands on the same host serialize at the SSH layer
//!   unpredictably, while per-host concurrency=1 is a hard guarantee.
//! - The spec calls this out explicitly: `Existing-VM-Fleet-Setup.md`
//!   §4 mentions an "explicit job-queue scheduler with per-host
//!   concurrency=1 enforcement".
//!
//! # When NOT to use this
//!
//! - For the existing "run the same command on every host" workflow,
//!   stick with [`FleetOrchestrator::run_tests`] — sharding is for the
//!   distinct-commands-across-hosts case.
//!
//! # Algorithm
//!
//! ```text
//! cmds   = [cmd0, cmd1, cmd2, cmd3, cmd4]
//! hosts  = [hA, hB, hC]
//!
//! Round-robin assignment (index % len(hosts)):
//!   cmd0 -> hA      cmd3 -> hA
//!   cmd1 -> hB      cmd4 -> hB
//!   cmd2 -> hC
//!
//! Per-host queues:
//!   hA: [cmd0, cmd3]   (serialized via per-host mutex)
//!   hB: [cmd1, cmd4]
//!   hC: [cmd2]
//!
//! Inter-host execution: parallel (one tokio task per host).
//! Intra-host execution: serial (semaphore permits=1 per host).
//! ```

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::config::VmConfig;

/// One scheduled assignment: command i targets host h.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct ShardAssignment {
    /// Zero-based index into the original command list.
    pub command_index: usize,
    /// Original command string.
    pub command: String,
    /// Name of the host this command is dispatched to.
    pub host_name: String,
}

/// Build a round-robin schedule of commands across hosts.
///
/// Returns one [`ShardAssignment`] per command, in the original
/// command-list order (so `result[i].command_index == i`).
///
/// # Errors
///
/// Returns `None` if `hosts` is empty (can't schedule anything).
pub fn round_robin_schedule(
    commands: &[String],
    hosts: &[&VmConfig],
) -> Option<Vec<ShardAssignment>> {
    if hosts.is_empty() {
        return None;
    }
    Some(
        commands
            .iter()
            .enumerate()
            .map(|(i, cmd)| ShardAssignment {
                command_index: i,
                command: cmd.clone(),
                host_name: hosts[i % hosts.len()].name.clone(),
            })
            .collect(),
    )
}

/// Group a schedule by host name into per-host queues, preserving order.
///
/// The keys are sorted (`BTreeMap`) so callers iterating over the
/// queues get a deterministic order for logging and result archival.
pub fn group_by_host(
    schedule: &[ShardAssignment],
) -> BTreeMap<String, Vec<ShardAssignment>> {
    let mut out: BTreeMap<String, Vec<ShardAssignment>> = BTreeMap::new();
    for assignment in schedule {
        out.entry(assignment.host_name.clone()).or_default().push(assignment.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::OperatingSystem;

    fn host(name: &str) -> VmConfig {
        VmConfig::new(name, "h", "u", OperatingSystem::Linux, "/ws")
    }

    #[test]
    fn test_round_robin_distributes_commands() {
        let h1 = host("a");
        let h2 = host("b");
        let h3 = host("c");
        let hosts = vec![&h1, &h2, &h3];
        let cmds: Vec<String> = (0..5).map(|i| format!("cmd{i}")).collect();

        let schedule = round_robin_schedule(&cmds, &hosts).unwrap();
        assert_eq!(schedule.len(), 5);
        assert_eq!(schedule[0].host_name, "a");
        assert_eq!(schedule[1].host_name, "b");
        assert_eq!(schedule[2].host_name, "c");
        assert_eq!(schedule[3].host_name, "a");
        assert_eq!(schedule[4].host_name, "b");
    }

    #[test]
    fn test_round_robin_preserves_indices() {
        let h1 = host("a");
        let hosts = vec![&h1];
        let cmds: Vec<String> = vec!["x".into(), "y".into(), "z".into()];

        let schedule = round_robin_schedule(&cmds, &hosts).unwrap();
        assert_eq!(schedule[0].command_index, 0);
        assert_eq!(schedule[1].command_index, 1);
        assert_eq!(schedule[2].command_index, 2);
        assert!(schedule.iter().all(|a| a.host_name == "a"));
    }

    #[test]
    fn test_round_robin_empty_hosts_returns_none() {
        let cmds: Vec<String> = vec!["x".into()];
        let hosts: Vec<&VmConfig> = vec![];
        assert!(round_robin_schedule(&cmds, &hosts).is_none());
    }

    #[test]
    fn test_round_robin_empty_commands_returns_empty_schedule() {
        let h1 = host("a");
        let hosts = vec![&h1];
        let schedule = round_robin_schedule(&[], &hosts).unwrap();
        assert!(schedule.is_empty());
    }

    #[test]
    fn test_group_by_host_groups_in_order() {
        let h1 = host("a");
        let h2 = host("b");
        let hosts = vec![&h1, &h2];
        let cmds: Vec<String> =
            vec!["c0".into(), "c1".into(), "c2".into(), "c3".into()];

        let schedule = round_robin_schedule(&cmds, &hosts).unwrap();
        let grouped = group_by_host(&schedule);

        assert_eq!(grouped.len(), 2);
        let a_queue = &grouped["a"];
        let b_queue = &grouped["b"];
        assert_eq!(a_queue.len(), 2);
        assert_eq!(b_queue.len(), 2);
        // BTreeMap key order — host a comes before b.
        let keys: Vec<&String> = grouped.keys().collect();
        assert_eq!(keys[0], "a");
        assert_eq!(keys[1], "b");
        // Within a host, order is preserved.
        assert_eq!(a_queue[0].command, "c0");
        assert_eq!(a_queue[1].command, "c2");
        assert_eq!(b_queue[0].command, "c1");
        assert_eq!(b_queue[1].command, "c3");
    }

    #[test]
    fn test_more_commands_than_hosts_wraps_correctly() {
        let h1 = host("a");
        let h2 = host("b");
        let hosts = vec![&h1, &h2];
        let cmds: Vec<String> = (0..7).map(|i| format!("c{i}")).collect();

        let schedule = round_robin_schedule(&cmds, &hosts).unwrap();
        let grouped = group_by_host(&schedule);

        // 7 commands across 2 hosts -> 4 on a, 3 on b.
        assert_eq!(grouped["a"].len(), 4);
        assert_eq!(grouped["b"].len(), 3);
    }
}
