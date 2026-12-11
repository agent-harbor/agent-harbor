// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The seams for the balance inputs that no code measures yet (FBAL-M2,
//! "each missing input is reported under `unknown` rather than guessed").
//!
//! * **Signal 1** (`specs/Fleet-Capacity.md`, Host Room): the production
//!   heartbeat is a bare liveness marker with no CPU, memory or disk reading,
//!   and no host-room verdict is computed anywhere (milestone FM8 of the
//!   Fleet-and-Campaign-Manager plan owns it). [`UnmeasuredHosts`] therefore
//!   reports no reading, and every live executor is `unknown`.
//! * **Signal 3** (Backlog Pressure): ready work is read from the daemon's
//!   in-memory index of the checkout the server hosts (decided 2026-11-27,
//!   Fleet-Capacity.md § Signal 3), by
//!   [`super::ready_work::HostedCheckoutReadyWork`]. A server that hosts no
//!   checkout has no source: the provider returns `None`, and the snapshot
//!   reports the backlog as unknown (Balance-Model.md § Backlog supply `B`).
//! * **The operator signals** (`specs/Fleet-Balance/Operator-Capacity.md`):
//!   not measured; [`UnmeasuredOperator`] reports the verdict `unknown` with
//!   no source present, so the model reports the priors, no operator supply,
//!   and `unknown.operator = 1`, and reads each pool's state from the other
//!   supplies (Balance-Model.md, Binding resource and state, design choice
//!   of agent-upgrades 2026-12-07). A real source sets `source_present`, and
//!   its `unknown` verdict then makes the pools `unknown` again.
//!
//! Each provider is a trait so the signal's implementation, when it exists,
//! replaces the production impl without touching the aggregator, and so the
//! end-to-end tests can make each resource scarce in turn.
//!
//! [`ReadyWorkProvider`] alone is `async` and is handed the server state:
//! its production implementation reads the workspace catalog (an async
//! database transaction) and refreshes the index (blocking file I/O, which it
//! moves off the runtime with `spawn_blocking` itself). A synchronous trait
//! called inside `spawn_blocking` by the aggregator would have to block on the
//! database from a blocking thread, and would hide from every other provider
//! that the call may do I/O.

use ah_fleet_balance::inputs::{AttentionSignals, HostMeasures, ObservedFootprint, OperatorInput};
use ah_fleet_balance::pools::RequirementClass;
use ah_rest_api_contract::fleet_balance::{HostRoomStatus, OperatorVerdict};
use async_trait::async_trait;

use crate::state::AppState;

/// One executor's Signal 1 reading: its host-room verdict, its measures and
/// its observed footprint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HostReading {
    /// `room`, `ok` or `full` (or `unknown`); `offline` is decided by the
    /// aggregator from presence and leases, and a reading cannot override it.
    pub verdict: HostRoomStatus,
    /// The measures the verdict was judged on.
    pub measures: HostMeasures,
    /// The median footprint over the executor's own recent sessions.
    pub footprint: Option<ObservedFootprint>,
}

/// Signal 1 per executor.
pub trait HostMeasuresProvider: Send + Sync {
    /// The reading of `executor_id` of `org_id`; `None` when it has none.
    fn reading(&self, org_id: &str, executor_id: &str) -> Option<HostReading>;
}

/// Signal 3 for one organization: its ready work, and the issues that wait on
/// the operator, which the same source reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadyWork {
    /// One session per ready milestone or issue, by requirement class. A
    /// class listed twice is summed.
    pub ready: Vec<(RequirementClass, u32)>,
    /// `filed` and `provisional` issues, which await the operator's
    /// confirmation or decision: `waiting_on_operator.issues` of the pool
    /// `any` (issue files declare no requirements).
    pub waiting_issues: u32,
}

/// Signal 3 per organization.
#[async_trait]
pub trait ReadyWorkProvider: Send + Sync {
    /// The ready work of `org_id` on the server `state`; `None` when the
    /// server has no source of it, which the snapshot reports as an unknown
    /// backlog, never as no work.
    async fn ready_work(&self, state: &AppState, org_id: &str) -> Option<ReadyWork>;
}

/// The operator signals per organization.
pub trait OperatorSignalsProvider: Send + Sync {
    /// The operator input of `org_id`.
    fn operator(&self, org_id: &str) -> OperatorInput;
}

/// The production Signal 1: no executor has a reading (module docs).
#[derive(Debug, Clone, Copy, Default)]
pub struct UnmeasuredHosts;

impl HostMeasuresProvider for UnmeasuredHosts {
    fn reading(&self, _org_id: &str, _executor_id: &str) -> Option<HostReading> {
        None
    }
}

/// The production operator signals: the verdict is `unknown` (module docs).
#[derive(Debug, Clone, Copy, Default)]
pub struct UnmeasuredOperator;

impl OperatorSignalsProvider for UnmeasuredOperator {
    fn operator(&self, _org_id: &str) -> OperatorInput {
        unknown_operator()
    }
}

/// The operator input with the verdict `unknown`: the model reads nothing
/// else of it (`ah_fleet_balance::operator::operator_supply`), so the other
/// fields say "nothing observed".
pub fn unknown_operator() -> OperatorInput {
    OperatorInput {
        // No source measures the operator yet (module docs): its `unknown`
        // verdict is reported under `unknown.operator` and leaves the pool
        // states alone (`ah_fleet_balance::inputs::OperatorInput::source_present`).
        source_present: false,
        verdict: OperatorVerdict::Unknown,
        observed_present_hours: 0.0,
        attention: AttentionSignals::None,
        presence_forecast: Vec::new(),
        present_latency_p50_seconds: None,
        oldest_wait_seconds: None,
        away_until: None,
    }
}
