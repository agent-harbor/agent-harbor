// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mock-capable follower driver.
//!
//! The library exposes a small surface used by thin binaries and by
//! controller-side tools (`ah-fleetctl`) to produce deterministic JSON
//! envelopes for enrollment and mock executions.

use ah_config_types::fleetctl::FollowerConfig;
use ah_domain_types::{
    FenceMetadata, FleetHost, HostExecutionResult, HostRef, OperatingSystem, PathMetadata,
    SessionMetadata, Tag, TargetSelector, TransportMethod,
};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::time::SystemTime;
use tracing::info;

/// Enrollment acknowledgment emitted by a follower.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct EnrollmentRecord {
    pub host: FleetHost,
    pub enrolled_at: DateTime<Utc>,
}

/// Runtime options that influence follower behavior.
#[derive(Debug, Clone)]
pub struct FollowerRuntime {
    pub mock_exec: bool,
    pub non_interactive: bool,
}

impl Default for FollowerRuntime {
    fn default() -> Self {
        Self {
            mock_exec: true,
            non_interactive: false,
        }
    }
}

/// Build a `FleetHost` from configuration, applying sensible defaults.
pub fn host_from_config(cfg: &FollowerConfig) -> FleetHost {
    FleetHost {
        name: cfg.name.clone(),
        os: cfg.os.unwrap_or(OperatingSystem::Linux),
        tags: cfg.tags.clone(),
        transports: if cfg.transports.is_empty() {
            TransportMethod::preference_order()
        } else {
            cfg.transports.clone()
        },
    }
}

/// Emit an enrollment record for a follower.
pub fn enroll(host: FleetHost) -> EnrollmentRecord {
    EnrollmentRecord {
        host,
        enrolled_at: SystemTime::now().into(),
    }
}

/// Produce mock execution results for the matched hosts.
///
/// When `runtime.mock_exec` is `false`, the function emits results with
/// `stdout=None` and zero exit codes to model a no-op path while keeping the
/// envelope shape stable.
pub fn execute_mock(
    session_id: &str,
    fleet: &str,
    leader: &str,
    selector: &TargetSelector,
    fleet_hosts: &[FleetHost],
    command: &[String],
    runtime: &FollowerRuntime,
) -> Result<(SessionMetadata, Vec<HostExecutionResult>)> {
    let matched = selector.select(fleet_hosts);
    let session = SessionMetadata {
        id: session_id.to_string(),
        fleet: fleet.to_string(),
        leader: leader.to_string(),
        started_at: SystemTime::now().into(),
        completed_at: None,
    };

    // If selector yields nothing, surface a clear error.
    if matched.is_empty() {
        anyhow::bail!("no hosts matched selector");
    }

    let mut results = Vec::with_capacity(matched.len());
    for host in &matched {
        let stdout = if runtime.mock_exec {
            Some(format!(
                "mock exec on {} ({:?}): {}",
                host.name,
                host.os,
                command.join(" ")
            ))
        } else {
            None
        };

        results.push(HostExecutionResult {
            host: HostRef {
                name: host.name.clone(),
                os: Some(host.os),
            },
            os: host.os,
            transport: host.transports.first().copied().unwrap_or(TransportMethod::Direct),
            path: Some(PathMetadata {
                method: host.transports.first().copied().unwrap_or(TransportMethod::Direct),
                relay: None,
                rtt_ms: Some(0),
            }),
            exit_code: 0,
            stdout,
            stderr: None,
            filesets: Vec::new(),
        });
    }

    info!(
        component = "ah-followerd",
        matched = matched.len(),
        mock_exec = runtime.mock_exec,
        non_interactive = runtime.non_interactive,
        "mock execution completed"
    );

    Ok((session, results))
}

/// Construct a deterministic fence stub to keep envelopes well-shaped.
pub fn stub_fence(session: &SessionMetadata) -> FenceMetadata {
    FenceMetadata {
        fence_id: format!("{}-fence", session.id),
        snapshot_id: Some(format!("{}-snapshot", session.id)),
        state: ah_domain_types::FenceState::Completed,
        started_at: session.started_at,
        completed_at: Some(SystemTime::now().into()),
        lagging_hosts: Vec::new(),
    }
}

/// Helper to parse `key=value` tag strings into `Tag` structs.
pub fn parse_tag(s: &str) -> Result<Tag> {
    let mut parts = s.splitn(2, '=');
    let key = parts.next().context("tag key is missing (expected key=value)")?.trim();
    let value = parts.next().context("tag value is missing (expected key=value)")?.trim();

    Ok(Tag {
        key: key.to_string(),
        value: value.to_string(),
    })
}
