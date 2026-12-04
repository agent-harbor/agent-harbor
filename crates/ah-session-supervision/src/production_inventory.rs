// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Closed inventory of production boundaries that can allocate execution
//! substrate or start an AH-supervised third-party agent.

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

/// Whether AH owns admission for a surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProductionLaunchClassification {
    /// User-facing launch must call the named shared managed adapter.
    Managed,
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
    pub source_item: &'static str,
    pub shared_adapter: &'static str,
    pub classification: ProductionLaunchClassification,
}

const MANAGED_ADAPTER: &str = "ah_session_supervision::ManagedLaunchCoordinator";
const CAPABILITY_BOUNDARY: &str = "ah_session_supervision::AttestedManagedLaunch";

pub const PRODUCTION_LAUNCH_INVENTORY: &[ProductionLaunchInventoryEntry] = &[
    entry(
        ProductionLaunchSurface::RestFreshTask,
        "ah-rest-server::TaskExecutor",
        "crates/ah-rest-server/src/executor.rs",
        "TaskExecutor::start_task_inner",
        MANAGED_ADAPTER,
        ProductionLaunchClassification::Managed,
    ),
    entry(
        ProductionLaunchSurface::RestDormantResume,
        "ah-rest-server::TaskExecutor",
        "crates/ah-rest-server/src/executor.rs",
        "TaskExecutor::launch_resumed_task",
        MANAGED_ADAPTER,
        ProductionLaunchClassification::Managed,
    ),
    entry(
        ProductionLaunchSurface::RestVmOrContainerSession,
        "ah-rest-server::handlers::vm_sessions",
        "crates/ah-rest-server/src/handlers/vm_sessions.rs",
        "launch",
        MANAGED_ADAPTER,
        ProductionLaunchClassification::Managed,
    ),
    entry(
        ProductionLaunchSurface::TuiMultiplexerTask,
        "ah-tui-multiplexer::SessionLauncher",
        "crates/ah-tui-multiplexer/src/session_launcher.rs",
        "SessionLauncher::launch_via_task_manager",
        MANAGED_ADAPTER,
        ProductionLaunchClassification::Managed,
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
        "ah-cli::supervised_cli_launch",
        "crates/ah-cli/src/supervised_cli_launch.rs",
        "define_agent_launcher!::*::run -> supervised_cli_launch::run -> \
         ControlRequest::LaunchSupervisedSession -> handlers::tasks::create_task_from_body -> \
         TaskExecutor::start_task_inner",
        MANAGED_ADAPTER,
        ProductionLaunchClassification::Managed,
    ),
    entry(
        ProductionLaunchSurface::AcpOrGuiAgent,
        "ah-cli::agent::start::AgentStartArgs",
        "crates/ah-cli/src/agent/start.rs",
        "AgentStartArgs::run",
        MANAGED_ADAPTER,
        ProductionLaunchClassification::Managed,
    ),
    entry(
        ProductionLaunchSurface::AskOrResearchLocalAgent,
        "ah-cli::parallel_query",
        "crates/ah-cli/src/parallel_query.rs",
        "query_agent_cli -> managed_agent_cli_invocation -> AgentStartArgs::run",
        MANAGED_ADAPTER,
        ProductionLaunchClassification::Managed,
    ),
    entry(
        ProductionLaunchSurface::InVmExecuteAgent,
        "ah-cli::server::InVmLocalServices",
        "crates/ah-cli/src/server/in_vm_local_services.rs",
        "dispatch_fenced -> InVmLocalServices::execute_agent -> PassthroughRecorder::start",
        MANAGED_ADAPTER,
        ProductionLaunchClassification::Managed,
    ),
    entry(
        ProductionLaunchSurface::CloudVmOutbox,
        "ah-cli::agent::CloudVmSessionLauncher",
        "crates/ah-cli/src/agent/cloud_vm_session_launcher.rs",
        "CloudVmSessionLauncher::launch_via_outbox",
        MANAGED_ADAPTER,
        ProductionLaunchClassification::Managed,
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
        {
            return Err(format!(
                "incomplete production launch entry: {:?}",
                entry.surface
            ));
        }
        match entry.classification {
            ProductionLaunchClassification::Managed if entry.shared_adapter != MANAGED_ADAPTER => {
                return Err(format!(
                    "managed surface {:?} bypasses the coordinator",
                    entry.surface
                ));
            }
            ProductionLaunchClassification::InternalCapabilityRequired
                if entry.shared_adapter != CAPABILITY_BOUNDARY =>
            {
                return Err(format!(
                    "internal launch primitive {:?} lacks the capability boundary",
                    entry.surface
                ));
            }
            ProductionLaunchClassification::ExternalVendorOwned
                if entry.surface != ProductionLaunchSurface::ExternalVendorOwnedProcess =>
            {
                return Err(format!(
                    "only a wholly external vendor process may be out of scope: {:?}",
                    entry.surface
                ));
            }
            _ => {}
        }
    }
    let expected: HashSet<_> = ProductionLaunchSurface::ALL.into_iter().collect();
    if seen != expected {
        return Err(format!(
            "production launch inventory mismatch: expected {expected:?}, found {seen:?}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_inventory_covers_local_query_and_remote_execute_boundaries() {
        let directory = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-session-supervision/production-inventory");
        std::fs::create_dir_all(&directory).expect("create inventory test log directory");
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let log = directory.join(format!(
            "closed-inventory-{}-{nonce}.log",
            std::process::id()
        ));
        std::fs::write(
            &log,
            format!("inventory={PRODUCTION_LAUNCH_INVENTORY:#?}\n"),
        )
        .expect("write unique inventory test log");

        validate_production_launch_inventory(PRODUCTION_LAUNCH_INVENTORY)
            .unwrap_or_else(|error| panic!("{error}; full log: {}", log.display()));
        for surface in [
            ProductionLaunchSurface::AskOrResearchLocalAgent,
            ProductionLaunchSurface::InVmExecuteAgent,
        ] {
            let entry = PRODUCTION_LAUNCH_INVENTORY
                .iter()
                .find(|entry| entry.surface == surface)
                .unwrap_or_else(|| panic!("missing {surface:?}; full log: {}", log.display()));
            assert_eq!(
                entry.classification,
                ProductionLaunchClassification::Managed,
                "{surface:?} is not managed; full log: {}",
                log.display()
            );
        }
    }
}
