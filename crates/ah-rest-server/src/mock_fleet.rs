// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet scenarios in the mock server (`specs/Scenario-Format.md` § Fleet
//! scenarios; FES-M1 of
//! `milestones/2026-11-03-Front-End-Surfaces.milestones.org`).
//!
//! The scenario-backed store ([`crate::mock_dependencies`]) plays a fleet on
//! one clock: each session appears at its time (`GET /api/v1/sessions` and
//! `session_created` on the lifecycle feed), its own timeline plays from
//! then, and the fleet events change, question and remove sessions. This
//! module holds what the store and the mock control routes share: the fleet
//! clock that `GET /__mock__/state` reports, and the session a fleet entry
//! describes.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    RuntimeConfig, RuntimeType, SESSION_WITHHELD_PROMPT, SESSION_WITHHELD_WORKSPACE, Session,
    SessionLinks, SessionStatus, TaskInfo, VcsInfo, WorkspaceInfo,
};
use ah_scenario_format::FleetSession;
use chrono::Utc;
use serde::Serialize;

/// The clock a fleet plays on: milliseconds of the scenario since playback
/// started, at the mock's speed multiplier (a multiplier of 0.5 runs the
/// fleet twice as fast as written).
#[derive(Debug)]
pub struct FleetClock {
    name: String,
    started: Instant,
    speed_multiplier: f64,
}

impl FleetClock {
    /// A clock for fleet `name` that starts now.
    pub fn start(name: impl Into<String>, speed_multiplier: f64) -> Self {
        Self {
            name: name.into(),
            started: Instant::now(),
            speed_multiplier: speed_multiplier.max(0.01),
        }
    }

    /// The fleet time now, in scenario milliseconds.
    pub fn now_ms(&self) -> u64 {
        (self.started.elapsed().as_secs_f64() * 1000.0 / self.speed_multiplier) as u64
    }

    /// The wall-clock wait until fleet time `at_ms` (zero once it passed).
    pub fn until(&self, at_ms: u64) -> Duration {
        let target = Duration::from_secs_f64(at_ms as f64 * self.speed_multiplier / 1000.0);
        target.saturating_sub(self.started.elapsed())
    }

    /// What `GET /__mock__/state` reports of it.
    pub fn state(&self) -> FleetClockState {
        FleetClockState {
            name: self.name.clone(),
            clock_ms: self.now_ms(),
            speed_multiplier: self.speed_multiplier,
        }
    }
}

/// The fleet part of `GET /__mock__/state`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetClockState {
    /// The fleet scenario's name.
    pub name: String,
    /// The fleet time, in scenario milliseconds since playback started.
    pub clock_ms: u64,
    pub speed_multiplier: f64,
}

/// The fleet clock the mock control routes read, set once by the store that
/// plays a fleet. Cheap to clone; clones share it.
#[derive(Debug, Clone, Default)]
pub struct SharedFleetClock(Arc<OnceLock<Arc<FleetClock>>>);

impl SharedFleetClock {
    /// Install the playing fleet's clock; a second call is ignored (a mock
    /// plays one fleet).
    pub fn set(&self, clock: Arc<FleetClock>) {
        let _ = self.0.set(clock);
    }

    pub fn get(&self) -> Option<&Arc<FleetClock>> {
        self.0.get()
    }
}

/// The agent a fleet session lists: its `agent`, parsed as the CLI parses
/// one, else Claude Code. A name that does not parse is refused.
pub fn fleet_agent(session: &FleetSession) -> anyhow::Result<AgentChoice> {
    let software = match session.agent.as_deref() {
        Some(name) => name
            .parse::<AgentSoftware>()
            .map_err(|error| anyhow::anyhow!("fleet session {:?}: {error}", session.id))?,
        None => AgentSoftware::Claude,
    };
    Ok(AgentChoice {
        agent: AgentSoftwareBuild {
            software,
            version: "latest".to_string(),
        },
        model: "mock".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
        tier: None,
    })
}

/// The session fleet entry `session` describes, as it appears: `running`,
/// with its front-end. A direct session withholds its working directory and
/// prompt, as a session another machine registers does.
pub fn fleet_session(session: &FleetSession, agent: AgentChoice) -> Session {
    let now = Utc::now();
    let id = session.id.clone();
    let withheld = if session.direct {
        vec![
            SESSION_WITHHELD_WORKSPACE.to_string(),
            SESSION_WITHHELD_PROMPT.to_string(),
        ]
    } else {
        Vec::new()
    };
    Session {
        cost: None,
        id: id.clone(),
        org_id: None,
        project_id: None,
        task: TaskInfo {
            prompt: if session.direct {
                String::new()
            } else {
                format!("fleet session {id}")
            },
            attachments: HashMap::new(),
            labels: HashMap::new(),
        },
        agent,
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: WorkspaceInfo {
            branch_id: None,
            continuous_snapshots: None,
            transport: None,
            snapshot_provider: "git".to_string(),
            snapshot_preference: Default::default(),
            mount_path: if session.direct {
                String::new()
            } else {
                "/tmp/workspace".to_string()
            },
            host: None,
            devcontainer_details: None,
            bound_clone: None,
        },
        vcs: VcsInfo {
            repo_url: None,
            branch: None,
            commit: None,
        },
        sandbox: None,
        llm_provider: None,
        allowed_tools: None,
        status: SessionStatus::Running,
        created_at: now,
        updated_at: now,
        started_at: Some(now),
        ended_at: None,
        parent_session_ids: Vec::new(),
        continues_from: None,
        forked_from: None,
        agentharborfs_branch_id: None,
        base_snapshot: None,
        starting_point_selection: None,
        starting_point_fallback_reason: None,
        head_snapshot: None,
        activity: Default::default(),
        priority: Default::default(),
        origin_front_end: session.origin_front_end.clone().unwrap_or_default(),
        description: None,
        handle: None,
        // A fleet session's Manager consent is not modelled yet.
        manager: None,
        withheld,
        links: SessionLinks {
            self_link: format!("/api/v1/sessions/{id}"),
            events: format!("/api/v1/sessions/{id}/events"),
            logs: format!("/api/v1/sessions/{id}/logs"),
        },
    }
}
