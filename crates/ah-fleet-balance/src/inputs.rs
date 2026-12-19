// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The model's inputs: the verdicts and measurements of
//! `specs/Fleet-Capacity.md` Signals 1 to 3 and the operator signals of
//! `specs/Fleet-Balance/Operator-Capacity.md`, as plain values.
//!
//! None of the signals is implemented in code yet, so the server (FBAL-M2)
//! fills these structs from whatever it has; the model never reads a store,
//! a clock or the network itself.

use std::collections::BTreeMap;

use ah_domain_types::executor_features::FeatureDescriptor;

use ah_rest_api_contract::fleet_balance::{
    ExecutorOwnership, HostRoomStatus, OperatorVerdict, WaitingOnOperator,
};
use chrono::{DateTime, Utc};

use crate::pools::RequirementClass;

/// Everything one snapshot is computed from.
#[derive(Debug, Clone, PartialEq)]
pub struct BalanceInputs {
    /// Every enrolled executor the caller may enumerate, in the order
    /// `fleet.machines.executors` lists them. Names must be unique.
    pub executors: Vec<ExecutorInput>,
    /// The fleet median footprint over all recent sessions
    /// (`fleet.balance.footprint-window`), the fallback for an executor with
    /// too few observations of its own. `None` when nothing was observed.
    pub fleet_footprint: Option<ObservedFootprint>,
    /// Every account the selection policy knows, in rotation or signed out.
    /// Account ids must be unique.
    pub accounts: Vec<AccountInput>,
    /// Running, ready and waiting work per requirement class. A class listed
    /// twice is summed.
    pub work: Vec<ClassWork>,
    /// Whether the server has a source of ready work (it hosts a checkout of
    /// a workspace, so the daemon's index of its milestones and issues is
    /// there). When `false` the `ready` counts in `work` are not read: the
    /// backlog supply is unknown (`null`, `unknown.backlog` 1, state
    /// `unknown`), never zero ready work (Balance-Model.md, Backlog supply
    /// `B`, decided 2026-11-27).
    pub ready_work_known: bool,
    /// The operator signals and their verdict.
    pub operator: OperatorInput,
}

/// One executor: its Signal 1 verdict and measures, its footprint, the
/// features it satisfies and its ownership.
#[derive(Debug, Clone, PartialEq)]
pub struct ExecutorInput {
    /// The executor's unique id: its enrollment id, not a display name. Two
    /// executors with one id are refused, as they would count one machine
    /// twice. It is what `fleet.machines.executors[].name`, the executor rows
    /// and the perishable entries report.
    pub name: String,
    /// The host-room verdict, `offline` split out of `unknown`
    /// (Snapshot additions, `fleet.machines`).
    pub verdict: HostRoomStatus,
    /// `owned`, `managed` or `cloud` (Balance-Model.md, Executor ownership).
    pub ownership: ExecutorOwnership,
    /// The features it advertises (Executor Enrollment §6.8), with their
    /// attributes, versions and health. The `os.*` feature's `arch`
    /// attribute is its architecture.
    pub features: Vec<FeatureDescriptor>,
    /// Signal 1's measures.
    pub measures: HostMeasures,
    /// The median footprint over its own recent sessions, `None` when none
    /// was observed.
    pub footprint: Option<ObservedFootprint>,
    /// The sessions running on it now, by the requirement class of their
    /// work. They count towards the compute supply of that class's pool,
    /// even when the executor no longer satisfies the class (a feature has
    /// since degraded or changed version): the session runs where it was
    /// placed.
    pub running: BTreeMap<RequirementClass, u32>,
    /// Since when it has run no session; `None` while one runs. Read only
    /// for rented executors (perishable surplus).
    pub idle_since: Option<DateTime<Utc>>,
    /// Its auto-stop, if it has one (rented executors).
    pub auto_stop_at: Option<DateTime<Utc>>,
}

/// Signal 1's measures of one host (Fleet-Capacity.md, Signal 1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HostMeasures {
    /// The host's core count.
    pub cores: f64,
    /// The mean number of busy cores over `fleet.capacity.window`.
    pub busy_cores: f64,
    /// Total memory, bytes.
    pub memory_total_bytes: f64,
    /// Available memory, bytes, from the latest heartbeat.
    pub memory_available_bytes: f64,
    /// Free session slots, reported only when the owner configured a cap.
    pub free_slots: Option<u32>,
}

/// A measured footprint: the median busy cores and memory one session added,
/// over a number of observed sessions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ObservedFootprint {
    /// How many sessions the medians are over.
    pub sessions: u32,
    /// Median busy cores per session.
    pub cpu_per_session: f64,
    /// Median memory per session, bytes.
    pub memory_per_session_bytes: f64,
}

/// One account and its limit windows (Fleet-Capacity.md, Signal 2).
#[derive(Debug, Clone, PartialEq)]
pub struct AccountInput {
    /// The account id.
    pub account: String,
    /// In rotation, or signed out.
    pub status: AccountStatus,
    /// Its Signal 2 verdict.
    pub verdict: AccountSignal,
    /// `max_concurrent_per_account` of the selection policy.
    pub max_concurrent: u32,
    /// Its limit windows.
    pub windows: Vec<LimitWindow>,
}

/// Whether the selection policy may pick an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountStatus {
    /// The selection policy may pick it (exhausted ones included).
    InRotation,
    /// Signed out: not in rotation, counted under `needs_login`.
    SignedOut,
}

/// An account's Signal 2 verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountSignal {
    /// Projected unused quota above the surplus threshold.
    Surplus,
    /// Neither surplus nor exhausted.
    Ok,
    /// A window is at its cap; the verdict carries the reset time when known.
    Exhausted {
        /// When the capping window resets.
        resets_at: Option<DateTime<Utc>>,
    },
    /// No fresh observation.
    Unknown,
}

/// One limit window of an account.
#[derive(Debug, Clone, PartialEq)]
pub struct LimitWindow {
    /// The window kind of the account limits store (`five_hour`, `weekly`).
    pub kind: String,
    /// Utilization, 0 to 1.
    pub used: f64,
    /// When the window resets.
    pub resets_at: DateTime<Utc>,
    /// Signal 2's `burn`: the account's consumption over the last hour, in
    /// window fractions per hour.
    pub burn_per_hour: f64,
    /// `burn_per_session_w` measured from the proxy's reconciled usage, in
    /// window fractions per session-hour; `None` without observations.
    pub burn_per_session_per_hour: Option<f64>,
    /// The plan prior for `burn_per_session_w` (`plan-capacity-priors.toml`).
    pub prior_burn_per_session_per_hour: f64,
}

/// The work of one requirement class.
#[derive(Debug, Clone, PartialEq)]
pub struct ClassWork {
    /// The requirement class.
    pub class: RequirementClass,
    /// Live implementation, fix and hunting sessions, not blocked in the
    /// inbox.
    pub running: u32,
    /// Ready milestones and ready issues, one session each.
    pub ready: u32,
    /// Work waiting on the operator, by kind.
    pub waiting: WaitingOnOperator,
}

/// The operator signals (Operator-Capacity.md) the operator supply reads.
#[derive(Debug, Clone, PartialEq)]
pub struct OperatorInput {
    /// Whether a source of the operator signals exists: something measures
    /// the operator's presence and responses, so its verdict can be other
    /// than `unknown`. `false` while no such source is built (the server's
    /// `UnmeasuredOperator`).
    ///
    /// It decides whether an `unknown` verdict makes a pool's state
    /// `unknown` (Balance-Model.md, Binding resource and state, design
    /// choice of agent-upgrades 2026-12-07): without a source the verdict is
    /// always `unknown`, which would hold every pool `unknown` for good, so
    /// it is reported only under `unknown.operator`; with a source the rule
    /// of the spec's table applies.
    pub source_present: bool,
    /// The operator verdict.
    pub verdict: OperatorVerdict,
    /// Present hours observed over `fleet.balance.footprint-window`; below
    /// `min-observed-hours` the priors apply.
    pub observed_present_hours: f64,
    /// What the attention per session can be computed from.
    pub attention: AttentionSignals,
    /// `p_present(h)` for each hour `h` of the horizon, starting now. It must
    /// cover the horizon (a partial last hour counts by its fraction).
    pub presence_forecast: Vec<f64>,
    /// Median present latency of the last 2 hours, seconds; `None` with
    /// fewer than 3 responses.
    pub present_latency_p50_seconds: Option<f64>,
    /// Present age of the oldest waiting item, seconds; `None` when none
    /// waits.
    pub oldest_wait_seconds: Option<f64>,
    /// The end of the current away span in the presence forecast.
    pub away_until: Option<DateTime<Utc>>,
}

/// The measurements `a` and `A_present` come from (Balance-Model.md,
/// Operator supply `O`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AttentionSignals {
    /// The daemon's two derived numbers (attention signals S3, S4).
    Measured {
        /// `a`: operator minutes one session needs per session-hour.
        attention_per_session_minutes: f64,
        /// `A_present`: the 90th percentile of active minutes per present
        /// hour.
        attention_per_present_hour_minutes: f64,
    },
    /// No attention signals: `a` is the operator items per session-hour times
    /// the median handling time of their channels (S1, S2).
    ResponsesOnly {
        /// Operator items one session raises per session-hour.
        items_per_session_hour: f64,
        /// Median handling time of their channels, seconds.
        median_handling_seconds: f64,
    },
    /// Nothing measured: the priors apply.
    None,
}
