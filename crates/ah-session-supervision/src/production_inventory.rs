// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Closed inventory of production boundaries that can allocate execution
//! substrate or start an AH-supervised third-party agent.
//!
//! The inventory states what each surface does today, not what it should
//! do: a surface that commits an obligation, capsule and fence through the
//! [`crate::ManagedLaunchCoordinator`] before it spawns is `Managed`; one that
//! does so only when the launch asks for it is `ManagedOnRequest`; one that is
//! not routed yet is `UnmanagedUntilRouted` and names the plan deliverable
//! that routes it (Agent Session Supervision §3.1, §3.2 and §4; milestone M4,
//! deliverable 9: "A surface not yet routed stays unmanaged or
//! `legacy_unmanaged` and claims no ledger row").

use std::collections::HashSet;

/// Every production third-party-agent allocation/spawn boundary known at M1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProductionLaunchSurface {
    RestFreshTask,
    RestDormantResume,
    RestVmOrContainerSession,
    TuiMultiplexerTask,
    DirectCliAgent,
    AcpOrGuiAgent,
    AskOrResearchLocalAgent,
    InVmExecuteAgent,
    CloudVmOutbox,
    AgentExecutorPrimitive,
    PtyAgentPrimitive,
    ExternalVendorOwnedProcess,
}

impl ProductionLaunchSurface {
    pub const ALL: [Self; 12] = [
        Self::RestFreshTask,
        Self::RestDormantResume,
        Self::RestVmOrContainerSession,
        Self::TuiMultiplexerTask,
        Self::DirectCliAgent,
        Self::AcpOrGuiAgent,
        Self::AskOrResearchLocalAgent,
        Self::InVmExecuteAgent,
        Self::CloudVmOutbox,
        Self::AgentExecutorPrimitive,
        Self::PtyAgentPrimitive,
        Self::ExternalVendorOwnedProcess,
    ];
}

/// Whether AH owns admission for a surface, as the code does it today.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProductionLaunchClassification {
    /// Every launch of the surface reaches the shared managed adapter, which
    /// commits the obligation, capsule and fence before the spawn: its
    /// `source_item` route ends in one of [`COORDINATOR_ROUTES`].
    Managed,
    /// Admitted through the shared managed adapter only when the launch asks
    /// for it (`opt_in`), along the `source_item` route, which ends in one of
    /// [`COORDINATOR_ROUTES`]. Without the opt-in the launch is unmanaged and
    /// claims no ledger row; `default_owner` is the plan deliverable that
    /// decides and routes the default.
    ManagedOnRequest {
        opt_in: &'static str,
        default_owner: &'static str,
    },
    /// Not routed through the shared managed adapter yet: the launch is
    /// unmanaged and claims no ledger row (M4 deliverable 9). `owner` names
    /// the plan deliverable that routes it.
    UnmanagedUntilRouted { owner: &'static str },
    /// Low-level primitive is callable only by an already capable adapter.
    InternalCapabilityRequired,
    /// Process lifecycle is wholly outside AH; this is the only out-of-scope class.
    ExternalVendorOwned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProductionLaunchInventoryEntry {
    pub surface: ProductionLaunchSurface,
    pub owner_component: &'static str,
    pub source_path: &'static str,
    /// The route a launch takes, as `->`-separated hops from the surface's
    /// entry point to the item that spawns (or asks the daemon to). Each hop
    /// names an item that exists in the source tree.
    pub source_item: &'static str,
    /// The adapter the surface calls, or, for a surface not routed yet, the
    /// adapter it must be routed to.
    pub shared_adapter: &'static str,
    pub classification: ProductionLaunchClassification,
}

const MANAGED_ADAPTER: &str = "ah_session_supervision::ManagedLaunchCoordinator";
const CAPABILITY_BOUNDARY: &str = "ah_session_supervision::AttestedManagedLaunch";

/// The items whose launch commits the obligation, capsule and fence through
/// the [`crate::ManagedLaunchCoordinator`] before the spawn. A managed route
/// must end in one of them.
///
/// `TaskExecutor::start_task_inner` (`crates/ah-rest-server/src/executor.rs`)
/// is the only start of the daemon's agent launcher, and it starts through
/// `executor/managed_launch.rs`, which builds the coordinator
/// (`ManagedLaunchCoordinator::new` / `for_development`) and commits before it
/// spawns (Agent Session Supervision SS-1, §3.1 rule 4).
pub const COORDINATOR_ROUTES: &[&str] = &["TaskExecutor::start_task_inner"];

/// The hops of a `source_item` route, trimmed.
pub fn route_hops(source_item: &str) -> impl Iterator<Item = &str> {
    source_item.split("->").map(str::trim)
}

/// Whether a `source_item` route ends in an item that commits through the
/// coordinator before the spawn ([`COORDINATOR_ROUTES`]).
pub fn route_reaches_coordinator(source_item: &str) -> bool {
    route_hops(source_item)
        .last()
        .is_some_and(|last| COORDINATOR_ROUTES.contains(&last))
}

const OWNER_DELIVERABLE_2: &str = "Agent-Session-Supervision M4 deliverable 2 (route direct \
     `ah <agent>` launchers through the daemon RPC; blocked on its operator questions)";
const OWNER_DELIVERABLE_9: &str = "Agent-Session-Supervision M4 deliverable 9 (admit every \
     remaining launch surface through the daemon RPC; blocked on how remote VM, in-VM and \
     cloud surfaces hold an obligation)";
const OWNER_DORMANT_RESUME: &str = "Agent-Session-Supervision M5 (route dormant resume through \
     the §3.1 start sequence as a recovery attempt under a recovery claim, §3.1 rule 6)";

pub const PRODUCTION_LAUNCH_INVENTORY: &[ProductionLaunchInventoryEntry] = &[
    entry(
        ProductionLaunchSurface::RestFreshTask,
        "ah-rest-server::TaskExecutor",
        "crates/ah-rest-server/src/executor.rs",
        "TaskExecutor::start_task_inner",
        MANAGED_ADAPTER,
        ProductionLaunchClassification::Managed,
    ),
    // The relaunch spawns through `AgentExecutor::spawn_agent_process_observed`
    // directly: it claims no ledger row and advances no epoch. A session first
    // launched managed keeps the obligation of that first launch, which this
    // relaunch does not touch; §3.1 rule 6 makes it a recovery attempt, which
    // M5 routes.
    entry(
        ProductionLaunchSurface::RestDormantResume,
        "ah-rest-server::TaskExecutor",
        "crates/ah-rest-server/src/executor.rs",
        "TaskExecutor::launch_resumed_task -> AgentExecutor::spawn_agent_process_observed",
        MANAGED_ADAPTER,
        ProductionLaunchClassification::UnmanagedUntilRouted {
            owner: OWNER_DORMANT_RESUME,
        },
    ),
    entry(
        ProductionLaunchSurface::RestVmOrContainerSession,
        "ah-rest-server::handlers::vm_sessions",
        "crates/ah-rest-server/src/handlers/vm_sessions.rs",
        "launch",
        MANAGED_ADAPTER,
        ProductionLaunchClassification::UnmanagedUntilRouted {
            owner: OWNER_DELIVERABLE_9,
        },
    ),
    // The TUI prepares each session through the local task manager and starts
    // it in a multiplexer pane; nothing on the route commits an obligation.
    entry(
        ProductionLaunchSurface::TuiMultiplexerTask,
        "ah-tui-multiplexer::SessionLauncher",
        "crates/ah-tui-multiplexer/src/session_launcher.rs",
        "SessionLauncher::launch_via_task_manager -> LocalTaskManager::prepare_session",
        MANAGED_ADAPTER,
        ProductionLaunchClassification::UnmanagedUntilRouted {
            owner: OWNER_DELIVERABLE_9,
        },
    ),
    // Admitted only on request (Agent Session Supervision §3.2 "The CLI"):
    // `ah <agent> --supervised`, or `supervision.launch = true`, asks the
    // daemon (`ControlRequest::LaunchSupervisedSession`), whose task executor
    // commits the obligation through the coordinator and starts the runner.
    // Without it a direct launch is still unmanaged and claims no ledger row
    // (M4 deliverable 2; `tests/session_supervision_direct_launcher.rs` in
    // `ah-cli` checks both).
    entry(
        ProductionLaunchSurface::DirectCliAgent,
        "ah-cli::agent_launchers::AgentLaunch",
        "crates/ah-cli/src/agent_launchers.rs",
        "AgentLaunch::run -> supervised_cli_launch::run -> \
         ControlRequest::LaunchSupervisedSession -> handlers::tasks::create_task_from_body -> \
         TaskExecutor::start_task_inner",
        MANAGED_ADAPTER,
        ProductionLaunchClassification::ManagedOnRequest {
            opt_in: "`ah <agent> --supervised` or `supervision.launch = true` \
                     (supervised_cli_launch::requested)",
            default_owner: OWNER_DELIVERABLE_2,
        },
    ),
    entry(
        ProductionLaunchSurface::AcpOrGuiAgent,
        "ah-cli::agent::start::AgentStartArgs",
        "crates/ah-cli/src/agent/start.rs",
        "AgentStartArgs::run",
        MANAGED_ADAPTER,
        ProductionLaunchClassification::UnmanagedUntilRouted {
            owner: OWNER_DELIVERABLE_2,
        },
    ),
    // `ah ask` / `ah research` with a local agent (and the daemon's ask
    // service, `ask_engine.rs`, which fans out the same way) run the agent's
    // one-shot CLI as a child process of their own.
    entry(
        ProductionLaunchSurface::AskOrResearchLocalAgent,
        "ah-cli::parallel_query",
        "crates/ah-cli/src/parallel_query.rs",
        "AskArgs::run -> query_parallel -> query_single -> query_agent_cli -> run_agent_command",
        MANAGED_ADAPTER,
        ProductionLaunchClassification::UnmanagedUntilRouted {
            owner: OWNER_DELIVERABLE_2,
        },
    ),
    entry(
        ProductionLaunchSurface::InVmExecuteAgent,
        "ah-cli::server::InVmLocalServices",
        "crates/ah-cli/src/server/in_vm_local_services.rs",
        "dispatch_fenced -> InVmLocalServices::execute_agent -> PassthroughRecorder::start",
        MANAGED_ADAPTER,
        ProductionLaunchClassification::UnmanagedUntilRouted {
            owner: OWNER_DELIVERABLE_9,
        },
    ),
    entry(
        ProductionLaunchSurface::CloudVmOutbox,
        "ah-cli::agent::CloudVmSessionLauncher",
        "crates/ah-cli/src/agent/cloud_vm_session_launcher.rs",
        "CloudVmSessionLauncher::launch_via_outbox",
        MANAGED_ADAPTER,
        ProductionLaunchClassification::UnmanagedUntilRouted {
            owner: OWNER_DELIVERABLE_9,
        },
    ),
    entry(
        ProductionLaunchSurface::AgentExecutorPrimitive,
        "ah-core::AgentExecutor",
        "crates/ah-core/src/agent_executor.rs",
        "AgentExecutor::spawn_agent_process_with_env",
        CAPABILITY_BOUNDARY,
        ProductionLaunchClassification::InternalCapabilityRequired,
    ),
    entry(
        ProductionLaunchSurface::PtyAgentPrimitive,
        "ah-agents::PtyRunningAgent",
        "crates/ah-agents/src/pty_running_agent.rs",
        "PtyRunningAgent::spawn",
        CAPABILITY_BOUNDARY,
        ProductionLaunchClassification::InternalCapabilityRequired,
    ),
    entry(
        ProductionLaunchSurface::ExternalVendorOwnedProcess,
        "external vendor",
        "external://vendor-owned-process",
        "outside Agent Harbor process ownership",
        "none",
        ProductionLaunchClassification::ExternalVendorOwned,
    ),
];

const fn entry(
    surface: ProductionLaunchSurface,
    owner_component: &'static str,
    source_path: &'static str,
    source_item: &'static str,
    shared_adapter: &'static str,
    classification: ProductionLaunchClassification,
) -> ProductionLaunchInventoryEntry {
    ProductionLaunchInventoryEntry {
        surface,
        owner_component,
        source_path,
        source_item,
        shared_adapter,
        classification,
    }
}

/// The inventory entry of `surface` in [`PRODUCTION_LAUNCH_INVENTORY`].
pub fn production_launch_entry(
    surface: ProductionLaunchSurface,
) -> Option<&'static ProductionLaunchInventoryEntry> {
    PRODUCTION_LAUNCH_INVENTORY.iter().find(|entry| entry.surface == surface)
}

/// Check that `entries` covers every [`ProductionLaunchSurface`] once and that
/// each entry's classification agrees with its route:
///
/// - a `Managed` or `ManagedOnRequest` entry names the managed adapter and its
///   route ends in one of [`COORDINATOR_ROUTES`] (a "managed" surface that
///   bypasses the coordinator is refused); a `ManagedOnRequest` entry names
///   its opt-in and the owner of its unmanaged default;
/// - an `UnmanagedUntilRouted` entry names its owner and the adapter it is to
///   be routed to, and its route does not reach the coordinator (that would
///   be a managed surface misfiled as unmanaged);
/// - internal primitives sit behind the capability boundary, and only the
///   wholly external vendor process is out of scope.
pub fn validate_production_launch_inventory(
    entries: &[ProductionLaunchInventoryEntry],
) -> Result<(), String> {
    let mut seen = HashSet::new();
    for entry in entries {
        if !seen.insert(entry.surface) {
            return Err(format!(
                "duplicate production launch surface: {:?}",
                entry.surface
            ));
        }
        if entry.owner_component.trim().is_empty()
            || entry.source_path.trim().is_empty()
            || entry.source_item.trim().is_empty()
            || entry.shared_adapter.trim().is_empty()
            || route_hops(entry.source_item).any(str::is_empty)
        {
            return Err(format!(
                "incomplete production launch entry: {:?}",
                entry.surface
            ));
        }
        validate_classification(entry)?;
    }
    let expected: HashSet<_> = ProductionLaunchSurface::ALL.into_iter().collect();
    if seen != expected {
        return Err(format!(
            "production launch inventory mismatch: expected {expected:?}, found {seen:?}"
        ));
    }
    Ok(())
}

fn validate_classification(entry: &ProductionLaunchInventoryEntry) -> Result<(), String> {
    use ProductionLaunchClassification as Class;
    let managed_route = || -> Result<(), String> {
        if entry.shared_adapter != MANAGED_ADAPTER || !route_reaches_coordinator(entry.source_item)
        {
            return Err(format!(
                "managed surface {:?} bypasses the coordinator: its route `{}` does not end in \
                 one of {COORDINATOR_ROUTES:?} through {MANAGED_ADAPTER}",
                entry.surface, entry.source_item
            ));
        }
        Ok(())
    };
    match entry.classification {
        Class::Managed => managed_route(),
        Class::ManagedOnRequest {
            opt_in,
            default_owner,
        } => {
            if opt_in.trim().is_empty() || default_owner.trim().is_empty() {
                return Err(format!(
                    "surface {:?} managed on request must name its opt-in and the owner of its \
                     unmanaged default",
                    entry.surface
                ));
            }
            managed_route()
        }
        Class::UnmanagedUntilRouted { owner } => {
            if owner.trim().is_empty() {
                return Err(format!(
                    "unmanaged surface {:?} names no owner that routes it",
                    entry.surface
                ));
            }
            if entry.shared_adapter != MANAGED_ADAPTER {
                return Err(format!(
                    "unmanaged surface {:?} must be routed to {MANAGED_ADAPTER}, not {}",
                    entry.surface, entry.shared_adapter
                ));
            }
            if route_reaches_coordinator(entry.source_item) {
                return Err(format!(
                    "surface {:?} reaches the coordinator but is classified unmanaged",
                    entry.surface
                ));
            }
            Ok(())
        }
        Class::InternalCapabilityRequired if entry.shared_adapter != CAPABILITY_BOUNDARY => {
            Err(format!(
                "internal launch primitive {:?} lacks the capability boundary",
                entry.surface
            ))
        }
        Class::ExternalVendorOwned
            if entry.surface != ProductionLaunchSurface::ExternalVendorOwnedProcess =>
        {
            Err(format!(
                "only a wholly external vendor process may be out of scope: {:?}",
                entry.surface
            ))
        }
        Class::InternalCapabilityRequired | Class::ExternalVendorOwned => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn repository_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn unique_log(name: &str) -> PathBuf {
        let directory =
            repository_root().join("target/test-logs/ah-session-supervision/production-inventory");
        std::fs::create_dir_all(&directory).expect("create inventory test log directory");
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let log = directory.join(format!("{name}-{}-{nonce}.log", std::process::id()));
        std::fs::write(
            &log,
            format!("inventory={PRODUCTION_LAUNCH_INVENTORY:#?}\n"),
        )
        .expect("write unique inventory test log");
        log
    }

    fn with_entry(
        surface: ProductionLaunchSurface,
        change: impl FnOnce(&mut ProductionLaunchInventoryEntry),
    ) -> Vec<ProductionLaunchInventoryEntry> {
        let mut entries = PRODUCTION_LAUNCH_INVENTORY.to_vec();
        let entry = entries
            .iter_mut()
            .find(|entry| entry.surface == surface)
            .expect("surface in the inventory");
        change(entry);
        entries
    }

    #[test]
    fn closed_inventory_covers_local_query_and_remote_execute_boundaries() {
        let log = unique_log("closed-inventory");
        validate_production_launch_inventory(PRODUCTION_LAUNCH_INVENTORY)
            .unwrap_or_else(|error| panic!("{error}; full log: {}", log.display()));
        // Both are inventoried, and neither is routed yet: each is unmanaged
        // and names the deliverable that routes it.
        for surface in [
            ProductionLaunchSurface::AskOrResearchLocalAgent,
            ProductionLaunchSurface::InVmExecuteAgent,
        ] {
            let entry = production_launch_entry(surface)
                .unwrap_or_else(|| panic!("missing {surface:?}; full log: {}", log.display()));
            assert!(
                matches!(
                    entry.classification,
                    ProductionLaunchClassification::UnmanagedUntilRouted { .. }
                ),
                "{surface:?} is not recorded as unmanaged until routed; full log: {}",
                log.display()
            );
        }
    }

    /// Every hop of every in-repository route, and the coordinator routes,
    /// name an item that exists: the entry's own file declares one of its
    /// hops, and every lower-case hop is a `fn` declared somewhere under
    /// `crates/*/src` (an upper-case hop, an enum variant, is a word there).
    /// This is what keeps a route from naming an item no code has, as the
    /// ask entry once named `managed_agent_cli_invocation`.
    fn check_routes_name_existing_items(
        entries: &[ProductionLaunchInventoryEntry],
    ) -> Result<(), String> {
        let root = repository_root();
        let mut needles: Vec<String> = Vec::new();
        let leaf = |hop: &str| -> Option<String> {
            let leaf = hop.rsplit("::").next()?.trim_end_matches('!').trim();
            (!leaf.is_empty() && leaf != "*").then(|| leaf.to_string())
        };
        let in_repo = |entry: &&ProductionLaunchInventoryEntry| !entry.source_path.contains("://");
        for entry in entries.iter().filter(in_repo) {
            let file = root.join(entry.source_path);
            let text = std::fs::read_to_string(&file).map_err(|error| {
                format!("{:?}: read {}: {error}", entry.surface, file.display())
            })?;
            let declared_here = route_hops(entry.source_item).filter_map(leaf).any(|name| {
                regex::Regex::new(&format!(r"\bfn\s+{}\b", regex::escape(&name)))
                    .expect("regex")
                    .is_match(&text)
            });
            if !declared_here {
                return Err(format!(
                    "{:?}: no hop of `{}` is a fn of {}",
                    entry.surface, entry.source_item, entry.source_path
                ));
            }
            needles.extend(route_hops(entry.source_item).filter_map(leaf));
        }
        needles.extend(COORDINATOR_ROUTES.iter().copied().filter_map(leaf));
        needles.sort();
        needles.dedup();

        let alternation = needles.iter().map(|name| regex::escape(name)).collect::<Vec<_>>();
        let pattern =
            regex::Regex::new(&format!(r"\b(fn\s+)?({})\b", alternation.join("|"))).expect("regex");
        let mut found: HashSet<String> = HashSet::new();
        let mut stack: Vec<PathBuf> = std::fs::read_dir(root.join("crates"))
            .map_err(|error| format!("read crates/: {error}"))?
            .filter_map(Result::ok)
            .map(|crate_dir| crate_dir.path().join("src"))
            .filter(|src| src.is_dir())
            .collect();
        while let Some(path) = stack.pop() {
            if path.is_dir() {
                stack.extend(
                    std::fs::read_dir(&path)
                        .map_err(|error| format!("read {}: {error}", path.display()))?
                        .filter_map(Result::ok)
                        .map(|item| item.path()),
                );
                continue;
            }
            if path.extension().is_none_or(|extension| extension != "rs") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            for capture in pattern.captures_iter(&text) {
                let name = &capture[2];
                let is_type_like = name.starts_with(|c: char| c.is_ascii_uppercase());
                if capture.get(1).is_some() || is_type_like {
                    found.insert(name.to_string());
                }
            }
        }
        let missing: Vec<&String> =
            needles.iter().filter(|name| !found.contains(name.as_str())).collect();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(format!("routes name items no code declares: {missing:?}"))
        }
    }

    /// The coordinator route is real: `start_task_inner` is declared in the
    /// executor, and the managed-launch module it starts through builds the
    /// coordinator.
    fn check_coordinator_route_is_real() -> Result<(), String> {
        let root = repository_root();
        let read = |relative: &str| {
            std::fs::read_to_string(root.join(relative))
                .map_err(|error| format!("read {relative}: {error}"))
        };
        let executor = read("crates/ah-rest-server/src/executor.rs")?;
        let managed = read("crates/ah-rest-server/src/executor/managed_launch.rs")?;
        if !executor.contains("async fn start_task_inner(")
            || !executor.contains("managed_launch::ManagedSpawn")
        {
            return Err(
                "TaskExecutor::start_task_inner no longer starts through managed_launch".into(),
            );
        }
        if !managed.contains("ManagedLaunchCoordinator::new(") {
            return Err(
                "executor/managed_launch.rs no longer builds the ManagedLaunchCoordinator".into(),
            );
        }
        Ok(())
    }

    fn fail_with_log(log: &Path, what: String) -> ! {
        panic!("{what}; full log: {}", log.display())
    }

    #[track_caller]
    fn rejection(entries: &[ProductionLaunchInventoryEntry]) -> String {
        validate_production_launch_inventory(entries).expect_err("the validator must reject this")
    }

    /// Milestone M4 verification entry
    /// `test_session_supervision_launch_inventory_surfaces_admitted_or_unmanaged`
    /// (Agent Session Supervision §3.1 and §4), the inventory half: every
    /// surface other than the REST first launch is either admitted through
    /// the coordinator (a route that ends where the obligation, capsule and
    /// fence are committed before the spawn) or recorded as unmanaged with
    /// the deliverable that routes it; the validator refuses a managed
    /// surface that bypasses the coordinator and an unmanaged one with no
    /// owner. The real-process half (an unmanaged launch claims no ledger
    /// row) is `crates/ah-cli/tests/session_supervision_unrouted_surfaces.rs`.
    #[test]
    fn test_session_supervision_launch_inventory_surfaces_admitted_or_unmanaged() {
        let log = unique_log("surfaces-admitted-or-unmanaged");
        let fail = |what: String| fail_with_log(&log, what);

        validate_production_launch_inventory(PRODUCTION_LAUNCH_INVENTORY)
            .unwrap_or_else(|error| fail_with_log(&log, error));
        check_routes_name_existing_items(PRODUCTION_LAUNCH_INVENTORY)
            .unwrap_or_else(|error| fail_with_log(&log, error));
        check_coordinator_route_is_real().unwrap_or_else(|error| fail_with_log(&log, error));

        // The REST first launch is the managed one; every other user-facing
        // surface is admitted on request or unmanaged, with an owner.
        for entry in PRODUCTION_LAUNCH_INVENTORY {
            use ProductionLaunchClassification as Class;
            match (entry.surface, entry.classification) {
                (ProductionLaunchSurface::RestFreshTask, Class::Managed) => {}
                (ProductionLaunchSurface::RestFreshTask, other) => {
                    fail(format!("the REST first launch is {other:?}, not managed"))
                }
                (_, Class::Managed | Class::ManagedOnRequest { .. }) => {
                    assert!(route_reaches_coordinator(entry.source_item))
                }
                (_, Class::UnmanagedUntilRouted { owner }) => assert!(!owner.is_empty()),
                (
                    ProductionLaunchSurface::AgentExecutorPrimitive
                    | ProductionLaunchSurface::PtyAgentPrimitive,
                    Class::InternalCapabilityRequired,
                )
                | (
                    ProductionLaunchSurface::ExternalVendorOwnedProcess,
                    Class::ExternalVendorOwned,
                ) => {}
                (surface, other) => fail(format!("{surface:?} is classified {other:?}")),
            }
        }
        assert!(
            matches!(
                production_launch_entry(ProductionLaunchSurface::DirectCliAgent)
                    .map(|entry| entry.classification),
                Some(ProductionLaunchClassification::ManagedOnRequest { .. })
            ),
            "a direct launch is managed only on request; full log: {}",
            log.display()
        );

        // Negative: a surface classified managed whose route bypasses the
        // coordinator (the ask surface as it actually runs).
        let bypass = with_entry(ProductionLaunchSurface::AskOrResearchLocalAgent, |entry| {
            entry.classification = ProductionLaunchClassification::Managed;
        });
        assert!(rejection(&bypass).contains("bypasses the coordinator"));
        // ... and the same for one managed on request.
        let bypass_on_request = with_entry(ProductionLaunchSurface::DirectCliAgent, |entry| {
            entry.source_item = "AgentLaunch::run -> AgentStartArgs::run";
        });
        assert!(rejection(&bypass_on_request).contains("bypasses the coordinator"));
        // A managed entry naming another adapter.
        let other_adapter = with_entry(ProductionLaunchSurface::RestFreshTask, |entry| {
            entry.shared_adapter = "legacy::SurfaceOwnedLauncher";
        });
        assert!(rejection(&other_adapter).contains("bypasses the coordinator"));
        // An unmanaged entry with no owner.
        let ownerless = with_entry(ProductionLaunchSurface::CloudVmOutbox, |entry| {
            entry.classification =
                ProductionLaunchClassification::UnmanagedUntilRouted { owner: "  " };
        });
        assert!(rejection(&ownerless).contains("names no owner"));
        // Managed on request without its opt-in or the owner of its default.
        for (opt_in, default_owner) in [("", "M4 deliverable 2"), ("--supervised", "")] {
            let incomplete = with_entry(ProductionLaunchSurface::DirectCliAgent, |entry| {
                entry.classification = ProductionLaunchClassification::ManagedOnRequest {
                    opt_in,
                    default_owner,
                };
            });
            assert!(rejection(&incomplete).contains("must name its opt-in"));
        }
        // A surface that reaches the coordinator filed as unmanaged.
        let misfiled = with_entry(ProductionLaunchSurface::RestFreshTask, |entry| {
            entry.classification =
                ProductionLaunchClassification::UnmanagedUntilRouted { owner: "someone" };
        });
        assert!(rejection(&misfiled).contains("classified unmanaged"));
        // A route naming an item no code declares (the ask entry's old route).
        let stale = with_entry(ProductionLaunchSurface::AskOrResearchLocalAgent, |entry| {
            entry.source_item =
                "query_agent_cli -> managed_agent_cli_invocation -> AgentStartArgs::run";
        });
        validate_production_launch_inventory(&stale).expect("well-formed apart from the stale hop");
        let error = check_routes_name_existing_items(&stale)
            .expect_err("a route naming a missing item must be refused");
        assert!(error.contains("managed_agent_cli_invocation"), "{error}");
    }
}
