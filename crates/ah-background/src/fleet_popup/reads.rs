// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Fleet popup's reads, as the daemon serves them
//! (specs/Fleet-Balance/Fleet-Summary.md § Data sources and gaps, A1 to A5 and
//! G1 to G10), and the shared fixtures that carry them
//! (specs/Fleet-Balance/fixtures/README.md).
//!
//! These are private wire types, kept in this one module on purpose: the
//! daemon's own contract types (`ah_rest_api_contract::fleet_balance`) are
//! not on the mainline yet, and STL-M14 swaps these for them. Every type
//! tolerates unknown fields (serde's default), so a server that adds a field
//! does not break the popup. A read the server does not serve is a [`Read::Unavailable`]
//! naming its [`Gap`]: the popup shows that gap's designed state and never a
//! number of its own.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use anyhow::{Context, anyhow};
use serde::Deserialize;

/// The reads that can be gaps, named as the WebUI names them
/// (`FleetGap` in `webui/shared/src/lib/fleet-summary/model.ts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Gap {
    /// A1, `GET /api/v1/metrics/tokens` (a server without tray metrics).
    Activity,
    /// G1, `GET /api/v1/metrics/tokens/history`.
    ActivityHistory,
    /// A2, `GET /api/v1/account-limits`.
    Accounts,
    /// A4, `GET /api/v1/inbox`.
    Inbox,
    /// A5, `GET /api/v1/executors/summary`.
    ExecutorSummary,
    /// G2, `GET /api/v1/fleet/balance`.
    Balance,
    /// G4, `GET /api/v1/fleet/executors/cpu`.
    ExecutorCpu,
    /// G4, `GET /api/v1/fleet/executors/cpu/history`.
    ExecutorCpuHistory,
    /// G5, `GET /api/v1/fleet/remedies?status=offered`.
    Remedies,
    /// G6, `GET /api/v1/inbox/response-times`.
    ResponseTimes,
    /// G7, `GET /api/v1/inbox/response-times/history`.
    OperatorHistory,
    /// G8, `GET /api/v1/operator/attention`.
    Attention,
    /// G10, `GET /api/v1/metrics/tokens/by-model`.
    ByModel,
}

impl Gap {
    /// The endpoint the read stands for, as `today/gaps.json` names it.
    pub fn endpoint(self) -> &'static str {
        match self {
            Gap::Activity => "GET /api/v1/metrics/tokens",
            Gap::ActivityHistory => "GET /api/v1/metrics/tokens/history",
            Gap::Accounts => "GET /api/v1/account-limits",
            Gap::Inbox => "GET /api/v1/inbox",
            Gap::ExecutorSummary => "GET /api/v1/executors/summary",
            Gap::Balance => "GET /api/v1/fleet/balance",
            Gap::ExecutorCpu => "GET /api/v1/fleet/executors/cpu",
            Gap::ExecutorCpuHistory => "GET /api/v1/fleet/executors/cpu/history",
            Gap::Remedies => "GET /api/v1/fleet/remedies?status=offered",
            Gap::ResponseTimes => "GET /api/v1/inbox/response-times",
            Gap::OperatorHistory => "GET /api/v1/inbox/response-times/history",
            Gap::Attention => "GET /api/v1/operator/attention",
            Gap::ByModel => "GET /api/v1/metrics/tokens/by-model",
        }
    }
}

/// One read: its body, or the gap it is.
#[derive(Debug, Clone, PartialEq)]
pub enum Read<T> {
    Ready(T),
    Unavailable(Gap),
}

impl<T> Read<T> {
    pub fn ready(&self) -> Option<&T> {
        match self {
            Read::Ready(value) => Some(value),
            Read::Unavailable(_) => None,
        }
    }

    pub fn gap(&self) -> Option<Gap> {
        match self {
            Read::Ready(_) => None,
            Read::Unavailable(gap) => Some(*gap),
        }
    }
}

/// RFC 3339 → Unix milliseconds.
pub fn parse_time_ms(text: &str) -> anyhow::Result<i64> {
    Ok(chrono::DateTime::parse_from_rfc3339(text)
        .with_context(|| format!("not an RFC 3339 time: {text}"))?
        .timestamp_millis())
}

/// A1: one frame of the activity stream (`TrayActivity` on the wire).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityFrame {
    pub active_agents: u32,
    pub tokens_per_sec: f64,
    pub target_tokens_per_sec: f64,
    #[serde(default)]
    pub idle_since_ms: Option<u64>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default)]
    pub executors: Vec<FrameExecutor>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameExecutor {
    pub device_name: String,
    #[serde(default)]
    pub active_agents: u32,
    #[serde(default)]
    pub tokens_per_sec: f64,
    #[serde(default)]
    pub online: bool,
}

impl ActivityFrame {
    /// The frame as the tray icon reads it, so the popup's header and the
    /// icon grade one value with one classifier.
    pub fn to_tray_activity(&self) -> crate::tray_activity::TrayActivity {
        crate::tray_activity::TrayActivity {
            active_agents: self.active_agents,
            tokens_per_sec: self.tokens_per_sec,
            target_tokens_per_sec: self.target_tokens_per_sec,
            idle_since_ms: self.idle_since_ms,
            rate_history: Vec::new(),
            fleet: self.scope.as_deref() == Some("fleet"),
            degraded: self.degraded,
            executors: self
                .executors
                .iter()
                .map(|e| crate::tray_activity::ExecutorActivity {
                    device_name: e.device_name.clone(),
                    active_agents: e.active_agents,
                    tokens_per_sec: e.tokens_per_sec,
                    online: e.online,
                })
                .collect(),
        }
    }
}

/// G1: the activity history's samples.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ActivityHistory {
    pub samples: Vec<ActivityHistorySample>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityHistorySample {
    pub at: String,
    pub active_agents: f64,
    pub tokens_per_sec: f64,
    pub target_tokens_per_sec: f64,
    #[serde(default)]
    pub waiting: Option<f64>,
}

/// A2: `AccountLimitsList`, the fields the summary reads.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AccountLimitsList {
    pub accounts: Vec<AccountLimits>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AccountLimits {
    #[serde(default)]
    pub name: String,
    pub availability: Availability,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Availability {
    pub state: String,
    /// Unix ms; the server may send a fractional value.
    #[serde(default)]
    pub available_at_ms: Option<f64>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// A4: `InboxResponse`, the fields the summary reads.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Inbox {
    pub items: Vec<InboxItem>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboxItem {
    pub session: InboxSession,
    pub entered_at: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct InboxSession {
    pub id: String,
}

/// A5: `ExecutorSummaryResponse`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ExecutorSummary {
    pub total: u32,
    pub available: u32,
}

/// G2: the balance snapshot (`fleet-balance-snapshot.v1`), the fields the
/// popup reads.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct BalanceSnapshot {
    pub at: String,
    pub sample_interval_seconds: f64,
    pub pools: Vec<BalancePool>,
    #[serde(default)]
    pub perishable: Vec<PerishableEntry>,
    #[serde(default)]
    pub operator: Option<OperatorBlock>,
    #[serde(default)]
    pub inference: Option<InferenceAcquisition>,
    #[serde(default)]
    pub away_waste: Option<AwayWaste>,
    pub fleet: FleetBlock,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct BalancePool {
    pub pool: String,
    pub compute: f64,
    pub inference: f64,
    pub backlog: f64,
    #[serde(default)]
    pub operator: Option<f64>,
    pub throughput: f64,
    pub state: String,
    #[serde(default)]
    pub deficit_sessions: Option<f64>,
    pub unknown: PoolUnknown,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct PoolUnknown {
    #[serde(default)]
    pub executors: u32,
    #[serde(default)]
    pub accounts: u32,
    #[serde(default)]
    pub operator: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PerishableEntry {
    QuotaResettingUnused {
        account: String,
        session_hours: f64,
        resets_at: String,
    },
    RentedComputeIdling {
        executor: String,
        idle_hours: f64,
    },
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct OperatorBlock {
    #[serde(default)]
    pub near_limit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct InferenceAcquisition {
    pub acquisition: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AwayWaste {
    #[serde(default)]
    pub compute: Option<f64>,
    #[serde(default)]
    pub inference: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct FleetBlock {
    pub work: FleetWork,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct FleetWork {
    pub ready: f64,
}

/// G4: each executor's latest CPU sample.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ExecutorCpuRead {
    pub at: String,
    pub executors: Vec<ExecutorCpu>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ExecutorCpu {
    pub executor: String,
    pub cores: f64,
    pub cpu_util: f64,
    #[serde(default)]
    pub load1: Option<f64>,
    #[serde(default)]
    pub psi_cpu_some: Option<f64>,
    #[serde(default)]
    pub steal: Option<f64>,
    pub online: bool,
}

/// G4: the fleet's CPU over time, one step a minute.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CpuHistory {
    pub steps: Vec<CpuHistoryStep>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CpuHistoryStep {
    pub at: String,
    pub online: u32,
    pub total: u32,
    #[serde(default)]
    pub mean: Option<f64>,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub overloaded: u32,
}

/// G5: the offered remedies, ranked.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RemediesList {
    pub items: Vec<Remedy>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Remedy {
    pub id: String,
    pub kind: String,
    pub action: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub runs_inline: bool,
    #[serde(default)]
    pub href: String,
}

/// G6: the operator response latency over 24 h.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ResponseTimes {
    pub window_seconds: f64,
    pub count: u32,
    #[serde(default)]
    pub median_seconds: Option<f64>,
}

/// G7: who answered, per step.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct OperatorHistory {
    pub steps: Vec<OperatorHistoryStep>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct OperatorHistoryStep {
    pub at: String,
    pub by_responder: ByResponder,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ByResponder {
    #[serde(default)]
    pub operator: f64,
    #[serde(default)]
    pub manager: f64,
    #[serde(default)]
    pub auto_answer: f64,
}

/// G8: the operator's attention, per step and surface.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Attention {
    pub steps: Vec<AttentionStep>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AttentionStep {
    pub at: String,
    pub surfaces: Vec<AttentionSurface>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AttentionSurface {
    pub active_seconds: f64,
}

/// G10: tokens per model with the API-rate equivalent, and what the
/// subscriptions cost over the window (`null` without a recorded price).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TokensByModel {
    pub models: Vec<ModelUsage>,
    #[serde(default)]
    pub subscription_cost_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ModelUsage {
    pub billing: String,
    #[serde(default)]
    pub api_rate_equivalent_usd: Option<f64>,
}

/// Everything the popup reads, as one set received at `as_of_ms`.
#[derive(Debug, Clone, PartialEq)]
pub struct FleetReads {
    /// When the Background Process received these reads (Unix ms).
    pub as_of_ms: i64,
    pub frame: Read<ActivityFrame>,
    pub activity_history: Read<ActivityHistory>,
    pub accounts: Read<AccountLimitsList>,
    pub inbox: Read<Inbox>,
    pub executors: Read<ExecutorSummary>,
    pub balance: Read<BalanceSnapshot>,
    pub cpu: Read<ExecutorCpuRead>,
    pub cpu_history: Read<CpuHistory>,
    pub remedies: Read<RemediesList>,
    pub response_times: Read<ResponseTimes>,
    pub operator_history: Read<OperatorHistory>,
    pub attention: Read<Attention>,
    pub by_model: Read<TokensByModel>,
}

/// Whether the local daemon is running (Fleet-Popup.md § When the daemon is
/// asleep: the Background Process never starts it to feed the popup).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonState {
    Awake,
    Asleep,
}

/// The popup's whole input: the clock, the daemon, and the last reads (none
/// when the popup never received any).
#[derive(Debug, Clone, PartialEq)]
pub struct PopupInput {
    pub now_ms: i64,
    pub daemon: DaemonState,
    pub reads: Option<FleetReads>,
}

/// The shared scenarios (fixtures/README.md § Scenarios), in its order.
pub const FLEET_FIXTURE_SCENARIOS: &[&str] = &[
    "calm",
    "busy",
    "overloaded",
    "limit",
    "remedies-left",
    "capped",
    "away",
    "today",
];

/// The cases the shared set lacks and Fleet-Popup.md requires, derived in
/// code from the `busy` scenario: a snapshot older than its sample interval,
/// the daemon asleep with its last snapshot, and asleep with none.
pub const FLEET_DERIVED_CASES: &[&str] = &["stale", "asleep", "asleep-empty"];

/// How long after `busy`'s reads the derived cases look at them.
pub const STALE_CASE_AGE_MS: i64 = 12 * 60 * 1000;
pub const ASLEEP_CASE_AGE_MS: i64 = 2 * 60 * 60 * 1000;

/// The shared fixtures under a repository root.
pub fn fixtures_root(repo_root: &Path) -> PathBuf {
    repo_root.join("specs/Fleet-Balance/fixtures")
}

/// Every case the popup renders: the shared scenarios, then the derived ones.
pub fn fleet_popup_case_names() -> Vec<&'static str> {
    FLEET_FIXTURE_SCENARIOS.iter().chain(FLEET_DERIVED_CASES).copied().collect()
}

/// The popup's input for one case, read from the shared fixtures.
pub fn fleet_popup_case(fixtures: &Path, name: &str) -> anyhow::Result<PopupInput> {
    if FLEET_FIXTURE_SCENARIOS.contains(&name) {
        let reads = load_scenario(&fixtures.join(name))?;
        return Ok(PopupInput {
            now_ms: reads.as_of_ms,
            daemon: DaemonState::Awake,
            reads: Some(reads),
        });
    }
    let busy = load_scenario(&fixtures.join("busy"))?;
    let at = busy.as_of_ms;
    match name {
        "stale" => Ok(PopupInput {
            now_ms: at + STALE_CASE_AGE_MS,
            daemon: DaemonState::Awake,
            reads: Some(busy),
        }),
        "asleep" => Ok(PopupInput {
            now_ms: at + ASLEEP_CASE_AGE_MS,
            daemon: DaemonState::Asleep,
            reads: Some(busy),
        }),
        "asleep-empty" => Ok(PopupInput {
            now_ms: at + ASLEEP_CASE_AGE_MS,
            daemon: DaemonState::Asleep,
            reads: None,
        }),
        other => Err(anyhow!("no fleet popup case named {other}")),
    }
}

/// A scenario's reads at its last point, `.t30`, with the history files for
/// the indicator plots. A file the scenario does not carry is that read's gap
/// (the `today` scenario serves A1 to A5 only); `gaps.json`, where present,
/// must name exactly the missing reads. A file that does not parse is an
/// error: the fixtures are generated, so drift must fail loudly here.
pub fn load_scenario(dir: &Path) -> anyhow::Result<FleetReads> {
    fn read<T: serde::de::DeserializeOwned>(
        dir: &Path,
        file: &str,
        gap: Gap,
        missing: &mut BTreeSet<Gap>,
    ) -> anyhow::Result<Read<T>> {
        let path = dir.join(file);
        if !path.exists() {
            missing.insert(gap);
            return Ok(Read::Unavailable(gap));
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        let value = serde_json::from_str(&text)
            .with_context(|| format!("{} is not a {gap:?} body", path.display()))?;
        Ok(Read::Ready(value))
    }

    let mut missing = BTreeSet::new();
    let m = &mut missing;
    let frame: Read<ActivityFrame> = read(dir, "metrics-tokens.frame.t30.json", Gap::Activity, m)?;
    let reads = FleetReads {
        as_of_ms: 0,
        frame,
        activity_history: read(dir, "metrics-tokens-history.json", Gap::ActivityHistory, m)?,
        accounts: read(dir, "account-limits.t30.json", Gap::Accounts, m)?,
        inbox: read(dir, "inbox.t30.json", Gap::Inbox, m)?,
        executors: read(dir, "executors-summary.t30.json", Gap::ExecutorSummary, m)?,
        balance: read(dir, "fleet-balance.t30.json", Gap::Balance, m)?,
        cpu: read(dir, "fleet-executors-cpu.t30.json", Gap::ExecutorCpu, m)?,
        cpu_history: read(
            dir,
            "fleet-executors-cpu-history.json",
            Gap::ExecutorCpuHistory,
            m,
        )?,
        remedies: read(dir, "fleet-remedies.t30.json", Gap::Remedies, m)?,
        response_times: read(dir, "inbox-response-times.t30.json", Gap::ResponseTimes, m)?,
        operator_history: read(
            dir,
            "inbox-response-times-history.json",
            Gap::OperatorHistory,
            m,
        )?,
        attention: read(dir, "operator-attention.json", Gap::Attention, m)?,
        by_model: read(dir, "metrics-tokens-by-model.json", Gap::ByModel, m)?,
    };

    let gaps_path = dir.join("gaps.json");
    if gaps_path.exists() {
        let text = std::fs::read_to_string(&gaps_path)
            .with_context(|| format!("reading {}", gaps_path.display()))?;
        let listed: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&text)
            .with_context(|| format!("{} is not a gap map", gaps_path.display()))?;
        for gap in &missing {
            if !listed.contains_key(gap.endpoint()) {
                return Err(anyhow!(
                    "{}: {} is missing but gaps.json does not list it",
                    dir.display(),
                    gap.endpoint()
                ));
            }
        }
    } else if !missing.is_empty() {
        return Err(anyhow!("{}: missing reads {missing:?}", dir.display()));
    }

    // The scenario's clock: the inbox's `generatedAt` (every scenario serves
    // A4), which is the `.t30` point.
    let inbox_path = dir.join("inbox.t30.json");
    let inbox: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&inbox_path)
            .with_context(|| format!("reading {}", inbox_path.display()))?,
    )?;
    let generated = inbox
        .get("generatedAt")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("{} has no generatedAt", inbox_path.display()))?;
    Ok(FleetReads {
        as_of_ms: parse_time_ms(generated)?,
        ..reads
    })
}
