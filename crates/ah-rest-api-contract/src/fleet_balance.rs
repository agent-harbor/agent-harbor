// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Fleet Balance snapshot: the body of `GET /api/v1/fleet/balance` and the
//! data of the `balance` event on the fleet event stream.
//!
//! **Status: proposed.** The shape follows
//! `specs/Fleet-Balance/Balance-Model.md` (Interfaces, Snapshot additions) and
//! its JSON Schema `specs/Schemas/fleet-balance-snapshot.v1.schema.json`, both
//! awaiting the operator's approval (milestone FBAL-M0). The types mirror the
//! schema field for field so the server, the CLI and the tray popup cannot
//! drift from it; `tests/fleet_balance_fixtures.rs` round-trips every shared
//! fixture (`fixtures/fleet-balance/snapshots/`) through them and validates the
//! same files against the schema.
//!
//! How the mirror is kept exact:
//!
//! - every struct is `#[serde(deny_unknown_fields)]`, the schema's
//!   `additionalProperties: false`;
//! - a field the schema makes optional is an `Option` that is omitted when
//!   `None` (`operator` and the `detail` arrays, all proposed later than the
//!   rest);
//! - a field the schema requires but allows to be `null` (`deficit_sessions`,
//!   `soonest_reset_at`, `machines.executors`, `auto_stop_at`,
//!   `projected_idle_hours`, the pools' and the total's `backlog`,
//!   `fleet.work.ready`,
//!   `present_latency_p50_seconds`, `oldest_wait_seconds`) is an `Option` that
//!   always serializes, as an explicit `null`, and must be present when read
//!   ([`required_nullable`]): serde would otherwise read a missing field as
//!   `None` and accept a document the schema rejects.
//!
//! Supplies are `f64` sustainable sessions (inference is a ratio, so they are
//! fractional); counts are `u32`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The current snapshot (Balance-Model.md, Interfaces).
pub const FLEET_BALANCE_PATH: &str = "/api/v1/fleet/balance";

/// The fleet event stream (Server-Sent Events) that carries [`BALANCE_EVENT`].
///
/// Proposed with the spec edit of 2026-11-25 (Balance-Model.md, Interfaces,
/// "The fleet event stream"), which gives "the fleet event stream" this path;
/// it is settled when the operator approves Balance-Model.md (FBAL-M0).
pub const FLEET_EVENTS_PATH: &str = "/api/v1/fleet/events";

/// The SSE event name of a balance snapshot on [`FLEET_EVENTS_PATH`].
pub const BALANCE_EVENT: &str = "balance";

/// The query parameter that adds the breakdown arrays to [`FLEET_BALANCE_PATH`].
pub const DETAIL_QUERY: &str = "detail";

/// `detail` value that adds [`FleetBalanceSnapshot::accounts`].
pub const DETAIL_ACCOUNTS: &str = "accounts";

/// `detail` value that adds [`FleetBalanceSnapshot::executors`].
pub const DETAIL_EXECUTORS: &str = "executors";

/// One snapshot of the balance model (schema root).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetBalanceSnapshot {
    /// When the snapshot was computed.
    pub at: DateTime<Utc>,
    /// The balance horizon `H` (`fleet.balance.horizon`) in hours.
    pub horizon_hours: f64,
    /// `fleet.balance.sample-interval` in seconds. The popup shows the
    /// snapshot's age once it is older than one interval.
    pub sample_interval_seconds: u32,
    /// Every pool with ready work or executors, plus the pool `any`, which is
    /// always present.
    pub pools: Vec<PoolBalance>,
    /// The fleet total; it has no state and no deficit.
    pub total: TotalBalance,
    /// Perishable surplus: quota entries first (largest `session_hours`
    /// first), then rented-compute entries (largest `idle_hours` first).
    pub perishable: Vec<PerishableSurplus>,
    /// The Fleet popup's machines, accounts and work rows.
    pub fleet: FleetRows,
    /// One row per account in rotation; present only with `?detail=accounts`
    /// and never in the `balance` event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounts: Option<Vec<AccountRow>>,
    /// One row per executor; present only with `?detail=executors` and never
    /// in the `balance` event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executors: Option<Vec<ExecutorRow>>,
    /// The operator-capacity block (Balance-Model.md, Operator supply;
    /// approved 2026-11-26). Optional, as in the schema.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator: Option<OperatorBlock>,
    /// Whether the workspace can buy more inference (Inference-Remedies.md,
    /// Acquisition open or capped; approved 2026-11-26 with FBAL-AREQ16).
    /// Optional: snapshots that predate it stay valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inference: Option<InferenceAcquisition>,
    /// The capacity that went unused while the operator was away, present only
    /// while that evidence holds (Away-Hours.md, Going to waste; approved
    /// 2026-11-26).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub away_waste: Option<AwayWaste>,
}

/// `inference`: whether more inference can be acquired, and why not.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InferenceAcquisition {
    /// `open` or `capped`.
    pub acquisition: AcquisitionState,
    /// Why acquisition is capped; `null` while open.
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub reason: Option<AcquisitionCapReason>,
}

/// Whether inference acquisition is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionState {
    /// More inference may be bought.
    Open,
    /// The workspace's limit is reached.
    Capped,
}

/// Why inference acquisition is capped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionCapReason {
    /// `fleet.balance.inference.acquisition` or the monthly limit.
    Policy,
    /// No `spend.approve` holder has room.
    Authority,
    /// No option for the ready work's agent families.
    Supply,
    /// The operator's standing "Don't suggest this again".
    Rule,
}

/// `away_waste`: unused capacity per away night.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AwayWaste {
    /// Away windows in the evidence's span (at least 1).
    pub away_nights: u32,
    /// Machine capacity unused per night; `null` when compute did not raise
    /// the evidence.
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub compute: Option<f64>,
    /// Inference quota unused per night; `null` when inference did not raise
    /// the evidence.
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub inference: Option<f64>,
}

impl FleetBalanceSnapshot {
    /// The snapshot with only the breakdown arrays `detail` asks for.
    ///
    /// Balance-Model.md: "Without `detail` both arrays are absent, and the
    /// `balance` event never carries them." A source may hold both arrays
    /// whatever the request, so every response passes through here; the
    /// event uses [`BalanceDetail::NONE`].
    #[must_use]
    pub fn with_detail(mut self, detail: BalanceDetail) -> Self {
        if !detail.accounts {
            self.accounts = None;
        }
        if !detail.executors {
            self.executors = None;
        }
        self
    }

    /// The pool `any`, which the popup's headline reads.
    pub fn any_pool(&self) -> Option<&PoolBalance> {
        self.pools.iter().find(|pool| pool.pool == ANY_POOL)
    }
}

/// The identifier of the pool every executor satisfies.
pub const ANY_POOL: &str = "any";

/// One capacity pool's supplies, state and deficit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PoolBalance {
    /// `any`, or a deterministic name the server derives from the class's
    /// required features. Opaque: compare and link with it, do not parse it.
    pub pool: String,
    /// The pool's display name ("Any", "macOS").
    pub label: String,
    /// Compute supply `C`.
    pub compute: f64,
    /// Inference supply `I`.
    pub inference: f64,
    /// Backlog supply `B`; `null` when the server has no source of ready
    /// work (Balance-Model.md, Backlog supply `B`, decided 2026-11-27), never
    /// 0 for an unknown backlog. The state is then `unknown`.
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub backlog: Option<f64>,
    /// Operator supply `O`, this pool's share (proposed 2026-11-24).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator: Option<f64>,
    /// `min` of the supplies present (an unknown operator or backlog takes
    /// no part).
    pub throughput: f64,
    /// Work waiting on the operator, by kind.
    pub waiting_on_operator: WaitingOnOperator,
    /// Inputs the model could not judge (never counted as zero supply).
    pub unknown: UnknownInputs,
    /// The reported state: the one that has held for `fleet.balance.window`.
    pub state: BalanceState,
    /// The supply of the next resource to bind minus `throughput`, floored at
    /// 0; `null` exactly when the state is `balanced` or `unknown`.
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub deficit_sessions: Option<f64>,
}

/// The fleet total. Supplies and throughput are sums over the pools;
/// `unknown.accounts` is fleet-wide, not a sum.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TotalBalance {
    /// Sum of the pools' compute supplies.
    pub compute: f64,
    /// Sum of the pools' inference supplies.
    pub inference: f64,
    /// Sum of the pools' backlog supplies; `null` while the backlog is
    /// unknown.
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub backlog: Option<f64>,
    /// The fleet-wide operator supply `O` (proposed 2026-11-24).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator: Option<f64>,
    /// Sum of the pools' throughputs (work is not fungible across pools).
    pub throughput: f64,
    /// Work waiting on the operator, by kind.
    pub waiting_on_operator: WaitingOnOperator,
    /// Inputs the model could not judge; each executor counted once.
    pub unknown: UnknownInputs,
}

/// Work that waits on the operator and is not in the backlog supply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaitingOnOperator {
    /// Specs awaiting approval.
    pub specs: u32,
    /// Plans awaiting review.
    pub plans: u32,
    /// Initiatives without a manager.
    pub initiatives: u32,
    /// Sessions blocked in the inbox.
    pub inbox: u32,
    /// Provisional issues that await a decision.
    pub issues: u32,
}

/// Inputs the model could not judge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnknownInputs {
    /// Executors satisfying the pool whose host-room verdict is unknown,
    /// offline ones included.
    pub executors: u32,
    /// Accounts with an unknown verdict, fleet-wide.
    pub accounts: u32,
    /// 1 when the operator verdict is unknown, else 0 (proposed 2026-11-24).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator: Option<u32>,
    /// 1 when the server has no source of ready work, else 0; fleet-wide,
    /// the same in every pool and the total (decided 2026-11-27). Optional
    /// like `operator`, so older snapshots stay valid; absent reads as 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backlog: Option<u32>,
}

/// A pool's state (Balance-Model.md, Binding resource and state).
///
/// An enum rather than a `String`: the schema fixes the 16 values, two- and
/// three-resource states have exactly one spelling (alphabetical, joined by
/// `+`), and consumers branch on the state to pick the popup's headline and
/// remedies, so an unknown spelling must fail at the boundary instead of
/// falling through every `match` as "something else". Adding a state is a
/// schema change, and so a change here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BalanceState {
    /// No resource has meaningful slack.
    #[serde(rename = "balanced")]
    Balanced,
    /// Backlog binds.
    #[serde(rename = "backlog")]
    Backlog,
    /// Compute binds.
    #[serde(rename = "compute")]
    Compute,
    /// Inference binds.
    #[serde(rename = "inference")]
    Inference,
    /// The operator binds (proposed 2026-11-24).
    #[serde(rename = "operator")]
    Operator,
    /// Backlog and compute bind.
    #[serde(rename = "backlog+compute")]
    BacklogCompute,
    /// Backlog and inference bind.
    #[serde(rename = "backlog+inference")]
    BacklogInference,
    /// Backlog and the operator bind.
    #[serde(rename = "backlog+operator")]
    BacklogOperator,
    /// Compute and inference bind.
    #[serde(rename = "compute+inference")]
    ComputeInference,
    /// Compute and the operator bind.
    #[serde(rename = "compute+operator")]
    ComputeOperator,
    /// Inference and the operator bind.
    #[serde(rename = "inference+operator")]
    InferenceOperator,
    /// Backlog, compute and inference bind.
    #[serde(rename = "backlog+compute+inference")]
    BacklogComputeInference,
    /// Backlog, compute and the operator bind.
    #[serde(rename = "backlog+compute+operator")]
    BacklogComputeOperator,
    /// Backlog, inference and the operator bind.
    #[serde(rename = "backlog+inference+operator")]
    BacklogInferenceOperator,
    /// Compute, inference and the operator bind.
    #[serde(rename = "compute+inference+operator")]
    ComputeInferenceOperator,
    /// Too many inputs are unknown to judge.
    #[serde(rename = "unknown")]
    Unknown,
}

impl BalanceState {
    /// The wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::Backlog => "backlog",
            Self::Compute => "compute",
            Self::Inference => "inference",
            Self::Operator => "operator",
            Self::BacklogCompute => "backlog+compute",
            Self::BacklogInference => "backlog+inference",
            Self::BacklogOperator => "backlog+operator",
            Self::ComputeInference => "compute+inference",
            Self::ComputeOperator => "compute+operator",
            Self::InferenceOperator => "inference+operator",
            Self::BacklogComputeInference => "backlog+compute+inference",
            Self::BacklogComputeOperator => "backlog+compute+operator",
            Self::BacklogInferenceOperator => "backlog+inference+operator",
            Self::ComputeInferenceOperator => "compute+inference+operator",
            Self::Unknown => "unknown",
        }
    }

    /// Whether the state carries a deficit (`deficit_sessions` is a number):
    /// every state but `balanced` and `unknown`.
    pub const fn has_deficit(self) -> bool {
        !matches!(self, Self::Balanced | Self::Unknown)
    }
}

impl std::fmt::Display for BalanceState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A perishable surplus entry, tagged by `kind`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PerishableSurplus {
    /// An account window whose quota will reset partly unused.
    QuotaResettingUnused {
        /// The account.
        account: String,
        /// The limit window kind (`five_hour`, `weekly`, ...).
        window: String,
        /// The projected unused fraction at reset over `burn_per_session_w`.
        session_hours: f64,
        /// When the window resets.
        resets_at: DateTime<Utc>,
    },
    /// A rented executor running with no session.
    RentedComputeIdling {
        /// The executor.
        executor: String,
        /// Who rents it.
        ownership: RentedOwnership,
        /// Hours run with no session so far: the elapsed idle time only
        /// (Balance-Model.md, Perishable surplus, decided by the operator
        /// 2026-11-27). The popup's "idle for more than an hour" reads it,
        /// and compute entries are ordered by it.
        idle_hours: f64,
        /// `idle_hours` plus the hours left until the auto-stop; `null` when
        /// the executor has none (decided 2026-11-27, as `idle_hours`).
        /// Required and nullable, like `auto_stop_at`.
        #[serde(deserialize_with = "required_nullable::deserialize")]
        projected_idle_hours: Option<f64>,
        /// The executor's auto-stop; `null` when it has none.
        #[serde(deserialize_with = "required_nullable::deserialize")]
        auto_stop_at: Option<DateTime<Utc>>,
    },
}

/// The ownership of a rented executor (owned compute is never perishable).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RentedOwnership {
    /// A managed executor Agent Harbor rents for the operator.
    Managed,
    /// A cloud VM on the operator's own cloud account.
    Cloud,
}

/// The ownership of any executor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutorOwnership {
    /// The operator's own machine.
    Owned,
    /// A managed executor.
    Managed,
    /// A cloud VM.
    Cloud,
}

/// The Fleet popup's three rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetRows {
    /// Executors by host-room verdict.
    pub machines: FleetMachines,
    /// Accounts as the selection policy sees them.
    pub accounts: FleetAccounts,
    /// Fleet-wide work counts.
    pub work: FleetWork,
}

/// Executors by host-room verdict, each counted once. `offline` and
/// `unknown` together are Signal 1's unknown verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetMachines {
    /// Executors with room.
    pub room: u32,
    /// Executors that are ok.
    pub ok: u32,
    /// Executors that are full.
    pub full: u32,
    /// Online executors whose verdict is unknown.
    pub unknown: u32,
    /// Executors with no heartbeat within the liveness window.
    pub offline: u32,
    /// Every executor by name when there are six or fewer in all, else
    /// `null`.
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub executors: Option<Vec<MachineEntry>>,
}

/// One executor in [`FleetMachines::executors`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineEntry {
    /// The executor's name.
    pub name: String,
    /// Its host-room verdict, `offline` split out.
    pub status: HostRoomStatus,
}

/// A host-room verdict with `offline` split out of `unknown`
/// (`fleet.machines.executors[].status`, `executors[].verdict`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostRoomStatus {
    /// Room for more sessions.
    Room,
    /// Ok.
    Ok,
    /// Full.
    Full,
    /// Unknown while online.
    Unknown,
    /// No heartbeat within the liveness window.
    Offline,
}

/// Accounts as the selection policy sees them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetAccounts {
    /// Accounts the selection policy may pick, exhausted ones included.
    pub in_rotation: u32,
    /// Accounts in rotation whose verdict is exhausted.
    pub exhausted: u32,
    /// The soonest reset among the exhausted accounts; `null` when none is
    /// exhausted or no exhausted account reports its reset.
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub soonest_reset_at: Option<DateTime<Utc>>,
    /// Signed-out accounts (not in rotation).
    pub needs_login: u32,
}

/// Fleet-wide work counts, each unit counted once across pools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetWork {
    /// Live implementation, fix and hunting sessions not blocked in the inbox.
    pub running: u32,
    /// Ready milestones and ready issues; `null` when the server has no
    /// source of ready work (decided 2026-11-27), never 0 for an unknown
    /// count.
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub ready: Option<u32>,
    /// The sum of `total.waiting_on_operator`'s kinds.
    pub waiting_on_operator: u32,
}

/// One account row of `?detail=accounts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountRow {
    /// The account.
    pub account: String,
    /// `I_account`; 0 for exhausted and unknown accounts.
    pub sessions: f64,
    /// Its Signal 2 verdict.
    pub verdict: AccountVerdict,
}

/// An account's Signal 2 verdict (Fleet-Capacity.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountVerdict {
    /// More quota than its share of the work.
    Surplus,
    /// Ok.
    Ok,
    /// At a limit.
    Exhausted,
    /// Not checked.
    Unknown,
}

/// One executor row of `?detail=executors`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutorRow {
    /// The executor.
    pub executor: String,
    /// `C_executor`: running plus spare sessions; 0 when unknown or offline.
    pub sessions: f64,
    /// Its host-room verdict, `offline` split out.
    pub verdict: HostRoomStatus,
    /// Its ownership.
    pub ownership: ExecutorOwnership,
}

/// The operator-capacity block (Operator-Capacity.md; proposed 2026-11-24).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorBlock {
    /// The operator verdict.
    pub verdict: OperatorVerdict,
    /// What `O` was computed from.
    pub basis: OperatorBasis,
    /// `a`: attention one session needs, minutes per session-hour.
    pub attention_per_session_minutes: f64,
    /// `A_H`: attention available, minutes per hour over the horizon.
    pub attention_available_minutes_per_hour: f64,
    /// Median present latency over the last 2 hours; `null` with fewer than
    /// 3 responses.
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub present_latency_p50_seconds: Option<f64>,
    /// `fleet.balance.operator.target-response` in seconds.
    pub target_response_seconds: f64,
    /// Present age of the oldest item waiting; `null` when none waits.
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub oldest_wait_seconds: Option<f64>,
    /// Whether `O` was capped at `fleet.balance.operator.max-sessions`.
    pub capped: bool,
    /// How far the fleet is from its end state (Remedies.md, Near the
    /// practical limit; approved 2026-11-26 with FBAL-AREQ16). Optional: a
    /// presentation computes it while absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub near_limit: Option<NearLimit>,
    /// When the operator is expected back (approved 2026-11-26,
    /// Balance-Model.md, Snapshot additions).
    ///
    /// Optional *and* nullable, so it is a double `Option`: `None` is a
    /// snapshot without the field (one that predates it), `Some(None)` is
    /// `null` (not away, or the forecast does not say), and `Some(Some(t))`
    /// is the time. A single `Option` would turn an explicit `null` into an
    /// absent field on the way back out.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_nullable::deserialize"
    )]
    pub away_until: Option<Option<DateTime<Utc>>>,
}

/// `operator.near_limit` (Remedies.md, Near the practical limit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NearLimit {
    /// Neither of the others.
    Normal,
    /// Near the limit, with reasonable remedies left.
    RemediesLeft,
    /// Near the limit with the reasonable remedies exhausted.
    NearPracticalLimit,
}

/// The operator verdict (Operator-Capacity.md, The verdict).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperatorVerdict {
    /// Spare attention.
    Room,
    /// Ok.
    Ok,
    /// More waiting than the operator can answer.
    Overwhelmed,
    /// Not present.
    Away,
    /// Not judged.
    Unknown,
}

/// What the operator supply was computed from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperatorBasis {
    /// Attention signals.
    Measured,
    /// Response latency and waiting only.
    ResponsesOnly,
    /// Configured priors.
    Priors,
}

/// Which breakdown arrays a `GET /api/v1/fleet/balance` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BalanceDetail {
    /// `detail` includes `accounts`.
    pub accounts: bool,
    /// `detail` includes `executors`.
    pub executors: bool,
}

/// A `detail` value that is not `accounts`, `executors` or both.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("detail takes accounts, executors or both, comma-separated; got {0:?}")]
pub struct InvalidBalanceDetail(pub String);

impl BalanceDetail {
    /// Neither array: the default response and every `balance` event.
    pub const NONE: Self = Self {
        accounts: false,
        executors: false,
    };

    /// Parses the `detail` query value: `accounts`, `executors` or both,
    /// comma-separated, in either order.
    ///
    /// Strict on purpose: an empty value, an empty item (`accounts,`), a
    /// space or an unknown name is refused rather than ignored, so a client
    /// that misspells `detail` learns it at once instead of reading an
    /// absent array as "no rows". A repeated name is harmless and accepted.
    pub fn parse(value: &str) -> Result<Self, InvalidBalanceDetail> {
        let mut detail = Self::NONE;
        for item in value.split(',') {
            match item {
                DETAIL_ACCOUNTS => detail.accounts = true,
                DETAIL_EXECUTORS => detail.executors = true,
                _ => return Err(InvalidBalanceDetail(value.to_string())),
            }
        }
        Ok(detail)
    }
}

/// Deserializes a schema-optional field whose value may be `null` into a
/// double `Option`. `#[serde(default)]` supplies the outer `None` when the
/// field is absent; when it is present, the inner `Option` reads `null` as
/// `None` and a value as `Some`, and the outer is always `Some`.
mod optional_nullable {
    use serde::{Deserialize, Deserializer};

    pub fn deserialize<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de>,
    {
        Option::<T>::deserialize(deserializer).map(Some)
    }
}

/// Deserializes a schema-required field whose value may be `null`.
///
/// serde reads a missing `Option` field as `None`; a field with
/// `deserialize_with` is instead reported missing, which is what a required
/// field needs. Serialization is the default one (`None` → `null`).
pub(crate) mod required_nullable {
    use serde::{Deserialize, Deserializer};

    pub fn deserialize<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de>,
    {
        Option::<T>::deserialize(deserializer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pool() -> serde_json::Value {
        json!({
            "pool": "any", "label": "Any",
            "compute": 5, "inference": 5.5, "backlog": 12,
            "throughput": 5, "state": "compute+inference", "deficit_sessions": 7,
            "waiting_on_operator": {"specs": 0, "plans": 0, "initiatives": 0, "inbox": 1, "issues": 0},
            "unknown": {"executors": 0, "accounts": 0}
        })
    }

    #[test]
    fn a_required_nullable_field_must_be_present() {
        let mut value = pool();
        value.as_object_mut().expect("object").remove("deficit_sessions");
        let error = serde_json::from_value::<PoolBalance>(value).expect_err("missing field");
        assert!(error.to_string().contains("deficit_sessions"), "{error}");
    }

    #[test]
    fn a_null_deficit_serializes_as_null_and_an_absent_operator_is_omitted() {
        let mut value = pool();
        value["state"] = json!("balanced");
        value["deficit_sessions"] = json!(null);
        let parsed: PoolBalance = serde_json::from_value(value).expect("valid pool");
        let out = serde_json::to_value(&parsed).expect("serialize");
        assert_eq!(out["deficit_sessions"], json!(null));
        assert!(out.get("operator").is_none(), "{out}");
    }

    /// The backlog without a source of ready work (Balance-Model.md, Backlog
    /// supply `B`, decided 2026-11-27): a pool's and the total's `backlog`
    /// and `fleet.work.ready` are required and nullable, so a missing one is
    /// refused and a `null` one round-trips; `unknown.backlog` is optional
    /// like `unknown.operator`.
    #[test]
    fn an_unknown_backlog_is_null_never_missing() {
        let mut value = pool();
        value["backlog"] = serde_json::Value::Null;
        value["state"] = json!("unknown");
        value["deficit_sessions"] = serde_json::Value::Null;
        value["unknown"] = json!({"executors": 0, "accounts": 0, "operator": 0, "backlog": 1});
        let parsed: PoolBalance = serde_json::from_value(value.clone()).expect("null backlog");
        assert_eq!(parsed.backlog, None);
        assert_eq!(parsed.unknown.backlog, Some(1));
        let back = serde_json::to_value(&parsed).expect("serialize");
        assert!(
            back["backlog"].is_null() && back.get("backlog").is_some(),
            "{back}"
        );
        assert_eq!(back["unknown"]["backlog"], json!(1));

        let mut missing = value.clone();
        missing.as_object_mut().expect("object").remove("backlog");
        assert!(serde_json::from_value::<PoolBalance>(missing).is_err());

        // An older snapshot without unknown.backlog still reads, and writes
        // it back without one.
        let older = pool();
        let parsed: PoolBalance = serde_json::from_value(older.clone()).expect("older pool");
        assert_eq!((parsed.backlog, parsed.unknown.backlog), (Some(12.0), None));
        let back = serde_json::to_value(&parsed).expect("serialize");
        assert!(back["unknown"].get("backlog").is_none(), "{back}");

        let work = json!({"running": 2, "ready": null, "waiting_on_operator": 3});
        let parsed: FleetWork = serde_json::from_value(work.clone()).expect("null ready");
        assert_eq!(parsed.ready, None);
        assert_eq!(serde_json::to_value(parsed).expect("serialize"), work);
        let missing = json!({"running": 2, "waiting_on_operator": 3});
        assert!(serde_json::from_value::<FleetWork>(missing).is_err());
    }

    #[test]
    fn an_unknown_field_or_state_is_refused() {
        let mut value = pool();
        value["extra"] = json!(1);
        assert!(serde_json::from_value::<PoolBalance>(value).is_err());
        let mut value = pool();
        value["state"] = json!("inference+compute");
        assert!(serde_json::from_value::<PoolBalance>(value).is_err());
    }

    #[test]
    fn a_perishable_entry_with_an_unknown_field_is_refused() {
        let entry = json!({
            "kind": "rented_compute_idling", "executor": "x", "ownership": "cloud",
            "idle_hours": 1, "projected_idle_hours": null, "auto_stop_at": null, "extra": true
        });
        assert!(serde_json::from_value::<PerishableSurplus>(entry).is_err());
    }

    /// `projected_idle_hours` is required and nullable like `auto_stop_at`
    /// (the schema's `rented_compute_idling`, operator decision 2026-11-27):
    /// it round-trips as a number or `null`, and an entry without it is
    /// refused rather than read as "no auto-stop".
    #[test]
    fn a_rented_compute_entry_requires_projected_idle_hours() {
        let projected = json!({
            "kind": "rented_compute_idling", "executor": "x", "ownership": "cloud",
            "idle_hours": 0.52, "projected_idle_hours": 1.18,
            "auto_stop_at": "2026-11-09T11:00:00Z"
        });
        let entry: PerishableSurplus =
            serde_json::from_value(projected.clone()).expect("a projected entry");
        assert!(matches!(
            entry,
            PerishableSurplus::RentedComputeIdling {
                idle_hours,
                projected_idle_hours: Some(p),
                ..
            } if idle_hours == 0.52 && p == 1.18
        ));
        assert_eq!(serde_json::to_value(&entry).expect("serialize"), projected);

        let open_ended = json!({
            "kind": "rented_compute_idling", "executor": "x", "ownership": "cloud",
            "idle_hours": 0.52, "projected_idle_hours": null, "auto_stop_at": null
        });
        let entry: PerishableSurplus =
            serde_json::from_value(open_ended.clone()).expect("an entry with no auto-stop");
        assert_eq!(serde_json::to_value(&entry).expect("serialize"), open_ended);

        let missing = json!({
            "kind": "rented_compute_idling", "executor": "x", "ownership": "cloud",
            "idle_hours": 0.52, "auto_stop_at": null
        });
        assert!(serde_json::from_value::<PerishableSurplus>(missing).is_err());
    }

    #[test]
    fn every_state_spells_as_its_serde_name() {
        use BalanceState::*;
        for state in [
            Balanced,
            Backlog,
            Compute,
            Inference,
            Operator,
            BacklogCompute,
            BacklogInference,
            BacklogOperator,
            ComputeInference,
            ComputeOperator,
            InferenceOperator,
            BacklogComputeInference,
            BacklogComputeOperator,
            BacklogInferenceOperator,
            ComputeInferenceOperator,
            Unknown,
        ] {
            assert_eq!(
                serde_json::to_value(state).expect("serialize"),
                json!(state.as_str())
            );
        }
    }

    #[test]
    fn detail_parses_each_name_both_and_refuses_the_rest() {
        let both = BalanceDetail {
            accounts: true,
            executors: true,
        };
        assert_eq!(
            BalanceDetail::parse("accounts"),
            Ok(BalanceDetail {
                accounts: true,
                executors: false
            })
        );
        assert_eq!(
            BalanceDetail::parse("executors"),
            Ok(BalanceDetail {
                accounts: false,
                executors: true
            })
        );
        assert_eq!(BalanceDetail::parse("accounts,executors"), Ok(both));
        assert_eq!(BalanceDetail::parse("executors,accounts"), Ok(both));
        assert_eq!(
            BalanceDetail::parse("accounts,accounts"),
            Ok(BalanceDetail {
                accounts: true,
                executors: false
            })
        );
        for bad in [
            "",
            "account",
            "accounts,",
            "accounts, executors",
            "ACCOUNTS",
            "all",
        ] {
            assert!(
                BalanceDetail::parse(bad).is_err(),
                "{bad:?} must be refused"
            );
        }
    }
}
