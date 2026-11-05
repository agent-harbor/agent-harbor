// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A task's fleet target as the TUI spells it (Self-Hosted-Fleet M14,
//! `specs/Self-Hosted-Fleet.md` §3.8): the launch options' **Fleet** choice,
//! carried to the daemon in [`crate::task_manager::TaskLaunchParams::fleet`].
//!
//! `default` (or nothing) runs the task on the workstation, as before.
//! `<server>` creates it on the connected server `<server>` (a
//! `[servers.<name>]` catalog name of the daemon), which decides where it
//! runs; `<server>/<executor>` places it on that server's enrolled executor
//! (§3.4). The daemon creates such a task on the server over its pooled
//! connection (`ah_server::fleet_tasks`), with the labels the server's
//! placement reads.

use std::collections::HashMap;

/// The Fleet choice that runs a task on the workstation.
pub const LOCAL_FLEET_CHOICE: &str = "default";

/// The executor placement label a server reads (`agentHarbor.executorId`,
/// Self-Hosted-Fleet M4).
pub const EXECUTOR_LABEL: &str = "agentHarbor.executorId";

/// A connected server, and optionally one of its executors, to create a task
/// on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FleetTarget {
    /// The `[servers.<name>]` catalog name.
    pub server: String,
    /// The server's executor to place the task on; `None`: the server's
    /// choice.
    pub executor: Option<String>,
}

impl FleetTarget {
    /// Parse a Fleet choice: `None` for [`LOCAL_FLEET_CHOICE`] or a blank one.
    #[must_use]
    pub fn parse(choice: &str) -> Option<Self> {
        let choice = choice.trim();
        if choice.is_empty() || choice == LOCAL_FLEET_CHOICE {
            return None;
        }
        let (server, executor) = match choice.split_once('/') {
            Some((server, executor)) => (server.trim(), Some(executor.trim())),
            None => (choice, None),
        };
        if server.is_empty() {
            return None;
        }
        Some(Self {
            server: server.to_string(),
            executor: executor.filter(|executor| !executor.is_empty()).map(str::to_string),
        })
    }

    /// The Fleet choice that names this target ([`Self::parse`]'s inverse).
    #[must_use]
    pub fn choice(&self) -> String {
        match &self.executor {
            Some(executor) => format!("{}/{executor}", self.server),
            None => self.server.clone(),
        }
    }

    /// Put this target's placement into a task's labels: the executor label
    /// when an executor is named. (The server itself is the daemon's routing
    /// decision and is never sent to the server.)
    pub fn apply_placement_labels(&self, labels: &mut HashMap<String, String>) {
        if let Some(executor) = &self.executor {
            labels.insert(EXECUTOR_LABEL.to_string(), executor.clone());
        }
    }
}

/// The Fleet choices for a picker: the workstation, then for each connected
/// server `(name, executor ids)` the server's choice and each executor.
#[must_use]
pub fn fleet_choices<'a>(
    servers: impl IntoIterator<Item = (&'a str, &'a [String])>,
) -> Vec<String> {
    let mut choices = vec![LOCAL_FLEET_CHOICE.to_string()];
    for (server, executors) in servers {
        choices.push(server.to_string());
        for executor in executors {
            choices.push(
                FleetTarget {
                    server: server.to_string(),
                    executor: Some(executor.clone()),
                }
                .choice(),
            );
        }
    }
    choices
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fleet_choices_parse_and_round_trip() {
        assert_eq!(FleetTarget::parse("default"), None);
        assert_eq!(FleetTarget::parse("  "), None);
        assert_eq!(FleetTarget::parse("/exec"), None);
        let server = FleetTarget::parse("hub").expect("server");
        assert_eq!(server.executor, None);
        assert_eq!(server.choice(), "hub");
        let placed = FleetTarget::parse(" hub / exec-a ").expect("server and executor");
        assert_eq!(placed.server, "hub");
        assert_eq!(placed.executor.as_deref(), Some("exec-a"));
        assert_eq!(FleetTarget::parse(&placed.choice()), Some(placed.clone()));
        let mut labels = HashMap::new();
        server.apply_placement_labels(&mut labels);
        assert!(labels.is_empty(), "the server's choice names no executor");
        placed.apply_placement_labels(&mut labels);
        assert_eq!(
            labels.get(EXECUTOR_LABEL).map(String::as_str),
            Some("exec-a")
        );
    }

    #[test]
    fn the_picker_lists_the_workstation_then_each_server_and_its_executors() {
        let executors = vec!["a".to_string(), "b".to_string()];
        let none: Vec<String> = Vec::new();
        assert_eq!(
            fleet_choices([("hub", executors.as_slice()), ("lab", none.as_slice())]),
            vec!["default", "hub", "hub/a", "hub/b", "lab"]
        );
    }
}
