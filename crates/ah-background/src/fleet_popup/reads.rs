// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Fleet popup's reads, as the daemon serves them
//! (specs/Fleet-Balance/Fleet-Summary.md § Data sources and gaps, A1 to A5 and
//! G1 to G10), and the shared fixtures that carry them
//! (specs/Fleet-Balance/fixtures/README.md).
//!
//! These are private wire types (crate-private: only [`PopupInput`], the
//! popup's input, and the fixture loaders the tests open cases with are
//! public), kept in this one module on purpose: the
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
pub(crate) enum Gap {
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
    pub(crate) fn endpoint(self) -> &'static str {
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
pub(crate) enum Read<T> {
    Ready(T),
    Unavailable(Gap),
}

impl<T> Read<T> {
    pub(crate) fn ready(&self) -> Option<&T> {
        match self {
            Read::Ready(value) => Some(value),
            Read::Unavailable(_) => None,
        }
    }

    pub(crate) fn gap(&self) -> Option<Gap> {
        match self {
            Read::Ready(_) => None,
            Read::Unavailable(gap) => Some(*gap),
        }
    }
}

/// RFC 3339 → Unix milliseconds.
pub(crate) fn parse_time_ms(text: &str) -> anyhow::Result<i64> {
    Ok(chrono::DateTime::parse_from_rfc3339(text)
        .with_context(|| format!("not an RFC 3339 time: {text}"))?
        .timestamp_millis())
}

/// A1: one frame of the activity stream (`TrayActivity` on the wire).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ActivityFrame {
    pub(crate) active_agents: u32,
    pub(crate) tokens_per_sec: f64,
    pub(crate) target_tokens_per_sec: f64,
    #[serde(default)]
    pub(crate) idle_since_ms: Option<u64>,
    #[serde(default)]
    pub(crate) scope: Option<String>,
    #[serde(default)]
    pub(crate) degraded: bool,
    #[serde(default)]
    pub(crate) executors: Vec<FrameExecutor>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FrameExecutor {
    pub(crate) device_name: String,
    #[serde(default)]
    pub(crate) active_agents: u32,
    #[serde(default)]
    pub(crate) tokens_per_sec: f64,
    #[serde(default)]
    pub(crate) online: bool,
}

impl ActivityFrame {
    /// The frame as the tray icon reads it, so the popup's header and the
    /// icon grade one value with one classifier.
    pub(crate) fn to_tray_activity(&self) -> crate::tray_activity::TrayActivity {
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
pub(crate) struct ActivityHistory {
    pub(crate) samples: Vec<ActivityHistorySample>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ActivityHistorySample {
    pub(crate) at: String,
    pub(crate) active_agents: f64,
    pub(crate) tokens_per_sec: f64,
    pub(crate) target_tokens_per_sec: f64,
    #[serde(default)]
    pub(crate) waiting: Option<f64>,
}

/// A2: `AccountLimitsList`, the fields the summary reads.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct AccountLimitsList {
    pub(crate) accounts: Vec<AccountLimits>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct AccountLimits {
    #[serde(default)]
    pub(crate) name: String,
    pub(crate) availability: Availability,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct Availability {
    pub(crate) state: String,
    /// Unix ms; the server may send a fractional value.
    #[serde(default)]
    pub(crate) available_at_ms: Option<f64>,
    #[serde(default)]
    pub(crate) reason: Option<String>,
}

/// A4: `InboxResponse`, the fields the summary reads.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct Inbox {
    pub(crate) items: Vec<InboxItem>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InboxItem {
    pub(crate) session: InboxSession,
    pub(crate) entered_at: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct InboxSession {
    pub(crate) id: String,
}

/// A5: `ExecutorSummaryResponse`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct ExecutorSummary {
    pub(crate) total: u32,
    pub(crate) available: u32,
}

/// G2: the balance snapshot (`fleet-balance-snapshot.v1`), the fields the
/// popup reads.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct BalanceSnapshot {
    pub(crate) at: String,
    pub(crate) sample_interval_seconds: f64,
    pub(crate) pools: Vec<BalancePool>,
    #[serde(default)]
    pub(crate) perishable: Vec<PerishableEntry>,
    #[serde(default)]
    pub(crate) operator: Option<OperatorBlock>,
    #[serde(default)]
    pub(crate) inference: Option<InferenceAcquisition>,
    #[serde(default)]
    pub(crate) away_waste: Option<AwayWaste>,
    pub(crate) fleet: FleetBlock,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct BalancePool {
    pub(crate) pool: String,
    pub(crate) compute: f64,
    pub(crate) inference: f64,
    /// `None` when the server has no source of ready work: `null` on the
    /// wire (Balance-Model.md § Backlog supply `B`, decided 2026-11-27), read
    /// as not known, never as 0.
    #[serde(default)]
    pub(crate) backlog: Option<f64>,
    #[serde(default)]
    pub(crate) operator: Option<f64>,
    pub(crate) throughput: f64,
    pub(crate) state: String,
    #[serde(default)]
    pub(crate) deficit_sessions: Option<f64>,
    pub(crate) unknown: PoolUnknown,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub(crate) struct PoolUnknown {
    #[serde(default)]
    pub(crate) executors: u32,
    #[serde(default)]
    pub(crate) accounts: u32,
    #[serde(default)]
    pub(crate) operator: Option<u32>,
    /// 1 when the server has no source of ready work; absent from a server
    /// before 2026-11-27.
    #[serde(default)]
    pub(crate) backlog: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum PerishableEntry {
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
pub(crate) struct OperatorBlock {
    #[serde(default)]
    pub(crate) near_limit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct InferenceAcquisition {
    pub(crate) acquisition: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct AwayWaste {
    #[serde(default)]
    pub(crate) compute: Option<f64>,
    #[serde(default)]
    pub(crate) inference: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct FleetBlock {
    pub(crate) work: FleetWork,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct FleetWork {
    /// `None` when the server has no source of ready work (`null` on the
    /// wire, decided 2026-11-27): not known, never 0.
    #[serde(default)]
    pub(crate) ready: Option<f64>,
}

/// G4: each executor's latest CPU sample.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct ExecutorCpuRead {
    pub(crate) at: String,
    pub(crate) executors: Vec<ExecutorCpu>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct ExecutorCpu {
    pub(crate) executor: String,
    pub(crate) cores: f64,
    pub(crate) cpu_util: f64,
    #[serde(default)]
    pub(crate) load1: Option<f64>,
    #[serde(default)]
    pub(crate) psi_cpu_some: Option<f64>,
    #[serde(default)]
    pub(crate) steal: Option<f64>,
    pub(crate) online: bool,
}

/// G4: the fleet's CPU over time, one step a minute.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct CpuHistory {
    pub(crate) steps: Vec<CpuHistoryStep>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct CpuHistoryStep {
    pub(crate) at: String,
    pub(crate) online: u32,
    pub(crate) total: u32,
    #[serde(default)]
    pub(crate) mean: Option<f64>,
    #[serde(default)]
    pub(crate) min: Option<f64>,
    #[serde(default)]
    pub(crate) max: Option<f64>,
    #[serde(default)]
    pub(crate) overloaded: u32,
}

/// G5: the offered remedies, ranked.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct RemediesList {
    pub(crate) items: Vec<Remedy>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct Remedy {
    pub(crate) id: String,
    pub(crate) kind: String,
    pub(crate) action: String,
    #[serde(default)]
    pub(crate) summary: String,
    #[serde(default)]
    pub(crate) runs_inline: bool,
    /// Where the remedy opens. `null` (or absent) while the server has no
    /// page for it (agent-upgrades 2026-12-09: the remedy page is not
    /// specified yet); the popup then offers no link.
    #[serde(default)]
    pub(crate) href: Option<String>,
}

/// G6: the operator response latency over 24 h.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct ResponseTimes {
    pub(crate) window_seconds: f64,
    pub(crate) count: u32,
    #[serde(default)]
    pub(crate) median_seconds: Option<f64>,
}

/// G7: who answered, per step.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct OperatorHistory {
    pub(crate) steps: Vec<OperatorHistoryStep>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct OperatorHistoryStep {
    pub(crate) at: String,
    pub(crate) by_responder: ByResponder,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct ByResponder {
    #[serde(default)]
    pub(crate) operator: f64,
    #[serde(default)]
    pub(crate) manager: f64,
    #[serde(default)]
    pub(crate) auto_answer: f64,
}

/// G8: the operator's attention, per step and surface.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct Attention {
    pub(crate) steps: Vec<AttentionStep>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct AttentionStep {
    pub(crate) at: String,
    pub(crate) surfaces: Vec<AttentionSurface>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct AttentionSurface {
    pub(crate) active_seconds: f64,
}

/// G10: tokens per model with the API-rate equivalent, and what the
/// subscriptions cost over the window (`null` without a recorded price).
/// `from` and `to` are the window the sums cover (RFC 3339).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct TokensByModel {
    #[serde(default)]
    pub(crate) from: Option<String>,
    #[serde(default)]
    pub(crate) to: Option<String>,
    pub(crate) models: Vec<ModelUsage>,
    #[serde(default)]
    pub(crate) subscription_cost_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct ModelUsage {
    pub(crate) billing: String,
    #[serde(default)]
    pub(crate) api_rate_equivalent_usd: Option<f64>,
}

/// Everything the popup reads, as one set received at `as_of_ms`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FleetReads {
    /// When the Background Process received these reads (Unix ms).
    pub(crate) as_of_ms: i64,
    pub(crate) frame: Read<ActivityFrame>,
    pub(crate) activity_history: Read<ActivityHistory>,
    pub(crate) accounts: Read<AccountLimitsList>,
    pub(crate) inbox: Read<Inbox>,
    pub(crate) executors: Read<ExecutorSummary>,
    pub(crate) balance: Read<BalanceSnapshot>,
    pub(crate) cpu: Read<ExecutorCpuRead>,
    pub(crate) cpu_history: Read<CpuHistory>,
    pub(crate) remedies: Read<RemediesList>,
    pub(crate) response_times: Read<ResponseTimes>,
    pub(crate) operator_history: Read<OperatorHistory>,
    pub(crate) attention: Read<Attention>,
    pub(crate) by_model: Read<TokensByModel>,
}

/// Whether the local daemon is running (Fleet-Popup.md § When the daemon is
/// asleep: the Background Process never starts it to feed the popup).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DaemonState {
    Awake,
    Asleep,
}

/// The popup's whole input: the clock, the daemon, and the last reads (none
/// when the popup never received any).
#[derive(Debug, Clone, PartialEq)]
pub struct PopupInput {
    pub(crate) now_ms: i64,
    pub(crate) daemon: DaemonState,
    pub(crate) reads: Option<FleetReads>,
}

/// The shared scenarios (fixtures/README.md § Scenarios), in its order.
pub(crate) const FLEET_FIXTURE_SCENARIOS: &[&str] = &[
    "calm",
    "busy",
    "overloaded",
    "limit",
    "remedies-left",
    "capped",
    "away",
    "today",
];

/// The cases the shared set lacks and Fleet-Popup.md § Testing Strategy
/// requires, derived in code: from `busy`, a snapshot older than its sample
/// interval, the daemon asleep with its last snapshot, and asleep with none;
/// from `calm`, the balance states no scenario has (two binding, balanced,
/// unknown) and an empty remedies list.
pub(crate) const FLEET_DERIVED_CASES: &[&str] = &[
    "stale",
    "asleep",
    "asleep-empty",
    "two-binding",
    "balanced",
    "unknown",
    "no-remedies",
];

/// A derived balance state: `pool: any`'s supplies and state, the WebUI
/// stories' (`BALANCE_SHAPES`, webui/app/src/stand-ins/fleet-pulse.ts), so
/// the popup and the dialog are reviewed on the same shapes.
struct BalanceShape {
    state: &'static str,
    compute: f64,
    inference: f64,
    backlog: f64,
    operator: Option<f64>,
    /// What runs: the lowest supply (the binding one's).
    throughput: f64,
    /// How many more could run without the binding capacities: the next
    /// lowest supply less the throughput.
    deficit: Option<f64>,
}

impl BalanceShape {
    fn of(name: &str) -> Option<Self> {
        Some(match name {
            // Ready work and machines bind together at 6; the next lowest
            // supply is the operator's 15, so 9 more could run without them.
            "two-binding" => Self {
                state: "backlog+compute",
                compute: 6.0,
                inference: 18.0,
                backlog: 6.2,
                operator: Some(15.0),
                throughput: 6.0,
                deficit: Some(9.0),
            },
            // Every supply within the balance tolerance of 9.
            "balanced" => Self {
                state: "balanced",
                compute: 9.0,
                inference: 9.5,
                backlog: 9.0,
                operator: Some(10.5),
                throughput: 9.0,
                deficit: None,
            },
            // The operator is not measured.
            "unknown" => Self {
                state: "unknown",
                compute: 14.0,
                inference: 22.0,
                backlog: 6.0,
                operator: None,
                throughput: 6.0,
                deficit: None,
            },
            _ => return None,
        })
    }

    /// `reads` with `pool: any` in this shape.
    fn apply(&self, reads: &mut FleetReads) -> anyhow::Result<()> {
        let Read::Ready(balance) = &mut reads.balance else {
            return Err(anyhow!("the scenario serves no balance"));
        };
        let pool = balance
            .pools
            .iter_mut()
            .find(|pool| pool.pool == "any")
            .ok_or_else(|| anyhow!("the scenario has no pool any"))?;
        pool.state = self.state.to_owned();
        pool.compute = self.compute;
        pool.inference = self.inference;
        pool.backlog = Some(self.backlog);
        pool.operator = self.operator;
        pool.throughput = self.throughput;
        pool.deficit_sessions = self.deficit;
        pool.unknown.operator = Some(u32::from(self.operator.is_none()));
        Ok(())
    }
}

/// How long after `busy`'s reads the derived cases look at them.
pub(crate) const STALE_CASE_AGE_MS: i64 = 12 * 60 * 1000;
pub(crate) const ASLEEP_CASE_AGE_MS: i64 = 2 * 60 * 60 * 1000;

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
    if let Some(shape) = BalanceShape::of(name) {
        let mut reads = load_scenario(&fixtures.join("calm"))?;
        shape.apply(&mut reads).with_context(|| format!("deriving {name} from calm"))?;
        return Ok(PopupInput {
            now_ms: reads.as_of_ms,
            daemon: DaemonState::Awake,
            reads: Some(reads),
        });
    }
    if name == "no-remedies" {
        let mut reads = load_scenario(&fixtures.join("calm"))?;
        match &mut reads.remedies {
            Read::Ready(list) => list.items.clear(),
            Read::Unavailable(_) => return Err(anyhow!("calm serves no remedies")),
        }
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
pub(crate) fn load_scenario(dir: &Path) -> anyhow::Result<FleetReads> {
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
