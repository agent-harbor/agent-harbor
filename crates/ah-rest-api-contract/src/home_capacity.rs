// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Contracts and pure calculation helpers for the New Conversation Capacity
//! Dashboard, cloud-fit execution target picker, live SSE task activity, and
//! CoW / CPU / RAM weight-shape tooltips (`specs/Design-System/WebUI/home.md`,
//! HOME-50..HOME-53; `specs/3rd-Party-Agents/Cloud-Coding-Agents-Summary.md`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::account_limits::{AccountLimits, five_hour_limit_state};
use crate::types::{SessionEndOutcome, SessionEvent, SessionStatus, WorkspaceStatus};

/// REST path for the New Conversation capacity snapshot.
pub const HOME_CAPACITY_PATH: &str = "/api/v1/fleet/home-capacity";

/// REST path template for per-session CoW storage and CPU/RAM weight-shape metrics.
pub const SESSION_RESOURCE_METRICS_PATH: &str = "/api/v1/sessions/{id}/resource-metrics";

/// Task label recording the user's selected execution destination
/// (`local-fleet`, `claude-code-web`, `codex-cloud`, `cursor-cloud`,
/// `agent-harbor-cloud`).
pub const TASK_EXECUTION_TARGET_LABEL: &str = "agentHarbor.executionTarget";

/// Billing / quota mode represented by an aggregated account type group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum InferenceBillingMode {
    /// All accounts in the group are bounded by rolling / weekly quota windows.
    RollingWindow,
    /// All accounts in the group are unlimited or metered API billing (no rolling cap).
    Unlimited,
    /// The group contains both rolling-window subscription and unlimited/API accounts.
    Mixed,
}

/// Parameters governing advisable concurrency estimation from rolling windows
/// and configured depletion targets (grounded in `ah-fleet-balance` priors).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConcurrencyConfig {
    /// Target maximum utilization fraction on a 5-hour rolling window before
    /// stopping additional concurrent launches (default `0.85`).
    pub depletion_target_5h: f64,
    /// Target maximum utilization fraction on a weekly window (default `0.90`).
    pub depletion_target_weekly: f64,
    /// Planning horizon in hours for concurrency estimation (default `1.0`).
    pub horizon_hours: f64,
    /// Prior fraction of a 5-hour window burned per session per hour (default `0.20`).
    pub prior_5h_burn_per_session_per_hour: f64,
    /// Prior fraction of a weekly window burned per session per hour (default `0.02`).
    pub prior_weekly_burn_per_session_per_hour: f64,
    /// Hard concurrency ceiling per rolling-window account (default `4`).
    pub max_concurrent_per_rolling_account: u32,
    /// Advisable concurrency per unlimited / API-billed account (default `6`).
    pub max_concurrent_per_unlimited_account: u32,
}

impl Default for ConcurrencyConfig {
    fn default() -> Self {
        Self {
            depletion_target_5h: 0.85,
            depletion_target_weekly: 0.90,
            horizon_hours: 1.0,
            prior_5h_burn_per_session_per_hour: 0.20,
            prior_weekly_burn_per_session_per_hour: 0.02,
            max_concurrent_per_rolling_account: 4,
            max_concurrent_per_unlimited_account: 6,
        }
    }
}

/// Inference capacity aggregated by provider / account type (`Claude`, `Codex`,
/// `Gemini`, `OpenCode`, etc.). Never exposes personal account identifiers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AccountTypeCapacity {
    /// Normalized agent / provider type key (`claude`, `codex`, `gemini`, `opencode`, …).
    pub provider_type: String,
    /// Human-friendly display name (`Claude`, `Codex`, `Gemini`, `OpenCode`, …).
    pub display_name: String,
    /// Accounts currently usable (`availability.state == "now"`).
    pub usable_accounts: u32,
    /// Total configured accounts of this type.
    pub total_accounts: u32,
    /// Accounts governed by a 5-hour rolling window.
    pub rolling_5h_accounts: u32,
    /// Accounts with unlimited / API billing (no rolling window cap).
    pub unlimited_accounts: u32,
    /// Accounts currently at a rate / quota limit.
    pub limited_accounts: u32,
    /// Mean remaining quota percentage (`0..=100`) across windowed accounts, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_headroom_percent: Option<f64>,
    /// Estimated maximum advisable concurrent sessions across this account type.
    pub advisable_max_concurrent: u32,
    /// Soonest reset timestamp (Unix ms) among limited accounts of this type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soonest_reset_at_ms: Option<i64>,
    /// Whether this type uses rolling windows, unlimited/API billing, or both.
    pub billing_mode: InferenceBillingMode,
}

/// High-level execution destination category shown in the capacity dashboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ExecutionTargetKind {
    /// Operator's own local or on-prem self-hosted fleet nodes (cross-OS CoW workspaces).
    LocalFleet,
    /// First-party upstream coding-agent cloud sandboxes (Claude Code Web, Codex Cloud, Cursor Cloud).
    UpstreamCloud,
    /// Managed Agent Harbor Cloud high-capacity CoW NVMe instances.
    AgentHarborCloud,
}

/// Hardware envelope and identity of a selectable execution destination.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ExecutionTarget {
    /// Stable target identifier (`local-fleet`, `claude-code-web`, `codex-cloud`,
    /// `cursor-cloud`, `agent-harbor-cloud`).
    pub id: String,
    /// Destination category.
    pub kind: ExecutionTargetKind,
    /// Display name shown in the picker and composer badge.
    pub label: String,
    /// Optional provider slug (`anthropic`, `openai`, `cursor`, `agent-harbor`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Virtual / physical CPU count per session envelope.
    pub vcpus: u32,
    /// RAM envelope in GiB.
    pub ram_gib: f64,
    /// Usable disk envelope in GiB.
    pub disk_gib: f64,
    /// Short storage descriptor (`Cross-OS CoW`, `Ephemeral VM`, `CoW NVMe`).
    pub storage_kind: String,
}

/// Verdict comparing the active workspace footprint against a target's envelope.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum CloudFitVerdict {
    /// Fits comfortably with headroom margin.
    Fits,
    /// Fits within absolute envelope, but leaves less than the headroom margin.
    FitsTight,
    /// Exceeds the target's disk or RAM envelope.
    DoesNotFit,
    /// Workspace footprint or host capacity is not yet measured.
    Unknown,
}

/// One selectable destination row in the New Conversation capacity dashboard.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CloudFitAssessment {
    /// Target identity and hardware envelope.
    pub target: ExecutionTarget,
    /// Fit verdict for the active workspace.
    pub verdict: CloudFitVerdict,
    /// Whether clicking this destination selects it for launch.
    pub selectable: bool,
    /// Concise user-facing explanation (e.g. `Exceeds 30 GiB disk (needs 44.0 GiB)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Binding resource dimension when tight or not fitting (`disk`, `ram`, `cpu`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bottleneck_dimension: Option<String>,
    /// Concrete additional sessions that fit right now (populated for local fleet).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_more_sessions: Option<u32>,
    /// Online node count for fleet targets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub online_nodes: Option<u32>,
    /// Total node count for fleet targets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_nodes: Option<u32>,
    /// Live fleet CPU utilization percentage (`0..=100`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_util_percent: Option<f64>,
    /// Live fleet RAM currently in use (GiB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram_used_gib: Option<f64>,
    /// Total fleet RAM across online nodes (GiB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram_total_gib: Option<f64>,
}

/// Active workspace / repository footprint used for cloud-fit assessment.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFootprint {
    /// Workspace or active repository display name.
    pub workspace_name: String,
    /// Steady/peak disk footprint required for build + tests (GiB).
    pub disk_needed_gib: f64,
    /// Peak RAM required for build + tests (GiB).
    pub peak_ram_gib: f64,
    /// Unpacked base workspace size in bytes (used as CoW delta reference).
    pub base_workspace_bytes: u64,
    /// Provenance (`measured` or `estimated`).
    pub source: String,
}

/// Body of `GET /api/v1/fleet/home-capacity`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct HomeCapacitySnapshot {
    /// Timestamp (Unix ms) when this snapshot was computed.
    pub as_of_ms: i64,
    /// Active workspace footprint evaluated against execution targets.
    pub workspace_footprint: WorkspaceFootprint,
    /// Aggregated inference capacity grouped by provider/account type.
    pub inference_by_type: Vec<AccountTypeCapacity>,
    /// Total advisable concurrent sessions across all account types.
    pub total_advisable_concurrent: u32,
    /// Estimated additional sessions that fit on the local/on-prem fleet right now.
    pub local_fleet_more_sessions: u32,
    /// Ordered execution destinations (Your Fleet, Upstream Clouds, Agent Harbor Cloud).
    pub execution_targets: Vec<CloudFitAssessment>,
    /// Default recommended target id.
    pub recommended_target_id: String,
}

/// Burstiness classification for a task's CPU or memory weight-shape distribution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum BurstinessKind {
    /// Low peak-to-mean ratio: packs predictably alongside other sessions.
    Steady,
    /// Moderate compile/test bursts above baseline.
    Moderate,
    /// High peak-to-mean spikes: leave extra headroom when packing.
    Spiky,
}

/// Compact quantile/density weight-shape summary (NOT a time-series line plot).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ResourceWeightShape {
    /// Unit of measurement (`cores` or `gib`).
    pub unit: String,
    /// Arithmetic mean over observed samples.
    pub mean: f64,
    /// Median (50th percentile).
    pub p50: f64,
    /// 95th percentile sustained ceiling.
    pub p95: f64,
    /// Maximum observed peak.
    pub peak: f64,
    /// Reference scale ceiling so UI density capsules map cleanly to `0..=100%`.
    pub capacity_reference: f64,
    /// Qualitative burstiness badge (`steady`, `moderate`, `spiky`).
    pub burstiness: BurstinessKind,
    /// Number of samples contributing to this weight shape.
    pub sample_count: u32,
}

/// Body of `GET /api/v1/sessions/{id}/resource-metrics`: CoW storage delta,
/// cumulative CPU time, peak RAM, and CPU/RAM weight-shape distributions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TaskResourceMetrics {
    /// Session identifier.
    pub session_id: String,
    /// True copy-on-write delta bytes consumed by this session so far.
    pub cow_delta_bytes: u64,
    /// Size of the shared base workspace in bytes (proving CoW compactness).
    pub base_workspace_bytes: u64,
    /// Cumulative CPU time consumed in milliseconds.
    pub total_cpu_ms: u64,
    /// Peak resident/anonymous memory observed in bytes.
    pub peak_memory_bytes: u64,
    /// CPU weight-shape distribution over time.
    pub cpu_weight_shape: ResourceWeightShape,
    /// Memory weight-shape distribution over time.
    pub memory_weight_shape: ResourceWeightShape,
    /// Latest concise live activity label derived from SSE events, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_activity: Option<String>,
    /// Measurement timestamp (Unix ms).
    pub measured_at_ms: i64,
}

/// Canonical display name for a provider / agent type slug.
pub fn provider_display_name(provider_type: &str) -> String {
    match provider_type.trim().to_ascii_lowercase().as_str() {
        "claude" | "anthropic" | "claude-code" => "Claude".to_string(),
        "codex" | "openai" | "openai-chatgpt" => "Codex".to_string(),
        "gemini" | "google" | "antigravity" => "Gemini".to_string(),
        "opencode" | "open-code" => "OpenCode".to_string(),
        "cursor" => "Cursor".to_string(),
        "grok" | "grok-build" => "Grok".to_string(),
        "copilot" | "github-copilot" => "Copilot".to_string(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => "Other".to_string(),
            }
        }
    }
}

/// Normalizes an account's agent/provider field into a grouping key.
pub fn normalize_provider_type(agent: &str, limit_provider: &str) -> String {
    let raw = agent.trim().to_ascii_lowercase();
    if !raw.is_empty() {
        return match raw.as_str() {
            "claude-code" | "claude_code" | "anthropic" => "claude".to_string(),
            "openai" | "chatgpt" | "openai-chatgpt" => "codex".to_string(),
            "google" | "agy" | "antigravity" => "gemini".to_string(),
            "open-code" | "open_code" => "opencode".to_string(),
            other => other.to_string(),
        };
    }
    match limit_provider.trim().to_ascii_lowercase().as_str() {
        "anthropic" => "claude".to_string(),
        "openai" | "openai-chatgpt" => "codex".to_string(),
        "google" => "gemini".to_string(),
        "" => "other".to_string(),
        other => other.to_string(),
    }
}

/// Computes the advisable maximum concurrent sessions for a single account at
/// `now_ms`, distinguishing 5-hour rolling windows (respecting configured
/// `depletion_target` and reset horizon) from unlimited / API-billed accounts.
pub fn compute_account_advisable_concurrency(
    account: &AccountLimits,
    now_ms: i64,
    config: &ConcurrencyConfig,
) -> (u32, bool) {
    let signed_out = matches!(account.signed_in.as_str(), "signed_out" | "invalid")
        || matches!(
            account.availability.reason.as_deref(),
            Some("signed_out" | "invalid")
        );
    if signed_out || account.availability.state == "at" {
        let has_5h = account
            .windows
            .iter()
            .any(|w| w.scope.is_empty() && w.window_kind == "rolling_5h");
        return (0, has_5h);
    }

    let five_hour_absent = account
        .five_hour_limit
        .as_ref()
        .is_some_and(|f| f.state == five_hour_limit_state::ABSENT);
    let rolling_5h = if five_hour_absent {
        None
    } else {
        account
            .windows
            .iter()
            .find(|w| w.scope.is_empty() && w.window_kind == "rolling_5h")
    };
    let weekly = account.windows.iter().find(|w| w.scope.is_empty() && w.window_kind == "weekly");

    let has_rolling_window = rolling_5h.is_some();
    let is_unlimited = account.no_limit_source || (rolling_5h.is_none() && weekly.is_none());

    if is_unlimited {
        return (config.max_concurrent_per_unlimited_account, false);
    }

    let cap = if has_rolling_window {
        config.max_concurrent_per_rolling_account
    } else {
        config.max_concurrent_per_unlimited_account
    };
    let mut sessions = f64::from(cap);
    let horizon = config.horizon_hours.max(0.25);

    if let Some(w5) = rolling_5h {
        let used = w5.used_percent.unwrap_or(0.0).clamp(0.0, 100.0) / 100.0;
        let resets_in_hours = w5
            .reset_at_ms
            .map(|r| ((r - now_ms) as f64 / 3_600_000.0).max(0.0))
            .unwrap_or(5.0);
        if resets_in_hours > 0.0 {
            let span = horizon.min(resets_in_hours).max(0.25);
            let usable = (config.depletion_target_5h - used).max(0.0);
            let burn = config.prior_5h_burn_per_session_per_hour.max(0.01);
            let est = usable / (burn * span);
            sessions = sessions.min(est);
        }
    }

    if let Some(ww) = weekly {
        let used = ww.used_percent.unwrap_or(0.0).clamp(0.0, 100.0) / 100.0;
        let resets_in_hours = ww
            .reset_at_ms
            .map(|r| ((r - now_ms) as f64 / 3_600_000.0).max(0.0))
            .unwrap_or(168.0);
        if resets_in_hours > 0.0 {
            let span = horizon.min(resets_in_hours).max(1.0);
            let usable = (config.depletion_target_weekly - used).max(0.0);
            let burn = config.prior_weekly_burn_per_session_per_hour.max(0.001);
            let est = usable / (burn * span);
            sessions = sessions.min(est);
        }
    }

    let whole = if sessions.is_finite() && sessions > 0.0 {
        (sessions + 1e-9).floor() as u32
    } else {
        0
    };
    (whole, has_rolling_window)
}

/// Aggregates individual `AccountLimits` rows by provider / account type and
/// computes each group's advisable max concurrency.
pub fn aggregate_account_type_capacity(
    accounts: &[AccountLimits],
    now_ms: i64,
    config: &ConcurrencyConfig,
) -> Vec<AccountTypeCapacity> {
    struct Acc {
        total: u32,
        usable: u32,
        rolling_5h: u32,
        unlimited: u32,
        limited: u32,
        headroom_sum: f64,
        headroom_count: u32,
        advisable: u32,
        soonest_reset: Option<i64>,
    }

    let mut groups: BTreeMap<String, Acc> = BTreeMap::new();

    for account in accounts {
        let key = normalize_provider_type(&account.agent, &account.limit_provider);
        let entry = groups.entry(key).or_insert(Acc {
            total: 0,
            usable: 0,
            rolling_5h: 0,
            unlimited: 0,
            limited: 0,
            headroom_sum: 0.0,
            headroom_count: 0,
            advisable: 0,
            soonest_reset: None,
        });

        entry.total += 1;
        let (advisable, has_5h) = compute_account_advisable_concurrency(account, now_ms, config);
        entry.advisable = entry.advisable.saturating_add(advisable);

        if has_5h {
            entry.rolling_5h += 1;
        }
        let has_any_window = account.windows.iter().any(|w| {
            w.scope.is_empty()
                && matches!(
                    w.window_kind.as_str(),
                    "rolling_5h" | "weekly" | "daily" | "monthly"
                )
        });
        if account.no_limit_source || !has_any_window {
            entry.unlimited += 1;
        }

        let is_signed_out = matches!(account.signed_in.as_str(), "signed_out" | "invalid")
            || matches!(
                account.availability.reason.as_deref(),
                Some("signed_out" | "invalid")
            );
        if !is_signed_out && account.availability.state == "now" {
            entry.usable += 1;
        } else if account.availability.state == "at" {
            entry.limited += 1;
            if let Some(reset_ms) = account.availability.available_at_ms {
                entry.soonest_reset = Some(match entry.soonest_reset {
                    Some(cur) => cur.min(reset_ms),
                    None => reset_ms,
                });
            }
        }

        if let Some(max_used) = account
            .windows
            .iter()
            .filter(|w| w.scope.is_empty())
            .filter_map(|w| w.used_percent)
            .reduce(f64::max)
        {
            entry.headroom_sum += (100.0 - max_used).clamp(0.0, 100.0);
            entry.headroom_count += 1;
        }
    }

    let mut out: Vec<AccountTypeCapacity> = groups
        .into_iter()
        .map(|(provider_type, acc)| {
            let billing_mode = match (acc.rolling_5h > 0, acc.unlimited > 0) {
                (true, true) => InferenceBillingMode::Mixed,
                (false, true) => InferenceBillingMode::Unlimited,
                _ => InferenceBillingMode::RollingWindow,
            };
            let avg_headroom_percent = if acc.headroom_count > 0 {
                Some((acc.headroom_sum / f64::from(acc.headroom_count)).round())
            } else if acc.unlimited > 0 {
                Some(100.0)
            } else {
                None
            };
            AccountTypeCapacity {
                display_name: provider_display_name(&provider_type),
                provider_type,
                usable_accounts: acc.usable,
                total_accounts: acc.total,
                rolling_5h_accounts: acc.rolling_5h,
                unlimited_accounts: acc.unlimited,
                limited_accounts: acc.limited,
                avg_headroom_percent,
                advisable_max_concurrent: acc.advisable,
                soonest_reset_at_ms: acc.soonest_reset,
                billing_mode,
            }
        })
        .collect();

    // Sort highest advisable concurrency first, then display name for deterministic layout.
    out.sort_by(|a, b| {
        b.advisable_max_concurrent
            .cmp(&a.advisable_max_concurrent)
            .then_with(|| a.display_name.cmp(&b.display_name))
    });
    out
}

/// Default cloud execution targets grounded in
/// `specs/3rd-Party-Agents/Cloud-Coding-Agents-Summary.md` plus Agent Harbor Cloud.
pub fn default_cloud_targets() -> Vec<ExecutionTarget> {
    vec![
        ExecutionTarget {
            id: "claude-code-web".to_string(),
            kind: ExecutionTargetKind::UpstreamCloud,
            label: "Claude Code Web".to_string(),
            provider: Some("anthropic".to_string()),
            vcpus: 4,
            ram_gib: 16.0,
            disk_gib: 30.0,
            storage_kind: "Ephemeral VM".to_string(),
        },
        ExecutionTarget {
            id: "codex-cloud".to_string(),
            kind: ExecutionTargetKind::UpstreamCloud,
            label: "Codex Cloud".to_string(),
            provider: Some("openai".to_string()),
            vcpus: 4,
            ram_gib: 16.0,
            disk_gib: 32.0,
            storage_kind: "Ephemeral VM".to_string(),
        },
        ExecutionTarget {
            id: "cursor-cloud".to_string(),
            kind: ExecutionTargetKind::UpstreamCloud,
            label: "Cursor Cloud".to_string(),
            provider: Some("cursor".to_string()),
            vcpus: 4,
            ram_gib: 15.6,
            disk_gib: 247.0,
            storage_kind: "Ephemeral VM".to_string(),
        },
        ExecutionTarget {
            id: "agent-harbor-cloud".to_string(),
            kind: ExecutionTargetKind::AgentHarborCloud,
            label: "Agent Harbor Cloud".to_string(),
            provider: Some("agent-harbor".to_string()),
            vcpus: 16,
            ram_gib: 64.0,
            disk_gib: 250.0,
            storage_kind: "CoW NVMe".to_string(),
        },
    ]
}

/// Evaluates whether a workspace footprint fits each cloud target's hardware
/// envelope (`headroom_fraction` defaults to `0.10` matching
/// `specs/Workspace-Cloud-Fit-Monitor.md`).
pub fn assess_cloud_fit(
    footprint: &WorkspaceFootprint,
    targets: &[ExecutionTarget],
    headroom_fraction: f64,
) -> Vec<CloudFitAssessment> {
    let margin = (1.0 - headroom_fraction.clamp(0.0, 0.5)).max(0.5);
    targets
        .iter()
        .map(|target| {
            let disk_ratio = if target.disk_gib > 0.0 {
                footprint.disk_needed_gib / target.disk_gib
            } else {
                f64::INFINITY
            };
            let ram_ratio = if target.ram_gib > 0.0 {
                footprint.peak_ram_gib / target.ram_gib
            } else {
                f64::INFINITY
            };

            let disk_over = footprint.disk_needed_gib > target.disk_gib;
            let ram_over = footprint.peak_ram_gib > target.ram_gib;

            if disk_over || ram_over {
                let (bottleneck, reason) = if disk_over && (!ram_over || disk_ratio >= ram_ratio) {
                    (
                        "disk",
                        format!(
                            "Exceeds {:.0} GiB disk (needs {:.1} GiB)",
                            target.disk_gib, footprint.disk_needed_gib
                        ),
                    )
                } else {
                    (
                        "ram",
                        format!(
                            "Exceeds {:.1} GiB RAM (needs {:.1} GiB)",
                            target.ram_gib, footprint.peak_ram_gib
                        ),
                    )
                };
                return CloudFitAssessment {
                    target: target.clone(),
                    verdict: CloudFitVerdict::DoesNotFit,
                    selectable: false,
                    reason: Some(reason),
                    bottleneck_dimension: Some(bottleneck.to_string()),
                    estimated_more_sessions: None,
                    online_nodes: None,
                    total_nodes: None,
                    cpu_util_percent: None,
                    ram_used_gib: None,
                    ram_total_gib: None,
                };
            }

            let tight_disk = disk_ratio > margin;
            let tight_ram = ram_ratio > margin;
            if tight_disk || tight_ram {
                let (bottleneck, reason) = if disk_ratio >= ram_ratio {
                    (
                        "disk",
                        format!(
                            "Tight on disk ({:.1} / {:.0} GiB)",
                            footprint.disk_needed_gib, target.disk_gib
                        ),
                    )
                } else {
                    (
                        "ram",
                        format!(
                            "Tight on RAM ({:.1} / {:.1} GiB)",
                            footprint.peak_ram_gib, target.ram_gib
                        ),
                    )
                };
                return CloudFitAssessment {
                    target: target.clone(),
                    verdict: CloudFitVerdict::FitsTight,
                    selectable: true,
                    reason: Some(reason),
                    bottleneck_dimension: Some(bottleneck.to_string()),
                    estimated_more_sessions: None,
                    online_nodes: None,
                    total_nodes: None,
                    cpu_util_percent: None,
                    ram_used_gib: None,
                    ram_total_gib: None,
                };
            }

            CloudFitAssessment {
                target: target.clone(),
                verdict: CloudFitVerdict::Fits,
                selectable: true,
                reason: Some(format!(
                    "{:.0}% disk · {:.0}% RAM",
                    (disk_ratio * 100.0).round(),
                    (ram_ratio * 100.0).round()
                )),
                bottleneck_dimension: None,
                estimated_more_sessions: None,
                online_nodes: None,
                total_nodes: None,
                cpu_util_percent: None,
                ram_used_gib: None,
                ram_total_gib: None,
            }
        })
        .collect()
}

/// Computes a compact quantile/density weight shape (mean, p50, p95, peak,
/// burstiness) from raw CPU or memory observations.
pub fn compute_weight_shape(
    samples: &[f64],
    unit: &str,
    capacity_reference: f64,
) -> ResourceWeightShape {
    let mut clean: Vec<f64> =
        samples.iter().copied().filter(|v| v.is_finite() && *v >= 0.0).collect();
    if clean.is_empty() {
        return ResourceWeightShape {
            unit: unit.to_string(),
            mean: 0.0,
            p50: 0.0,
            p95: 0.0,
            peak: 0.0,
            capacity_reference: capacity_reference.max(1.0),
            burstiness: BurstinessKind::Steady,
            sample_count: 0,
        };
    }

    clean.sort_by(f64::total_cmp);
    let n = clean.len();
    let sum: f64 = clean.iter().sum();
    let mean = sum / (n as f64);
    let p50 = percentile_sorted(&clean, 0.50);
    let p95 = percentile_sorted(&clean, 0.95);
    let peak = *clean.last().unwrap_or(&0.0);

    let burstiness = if mean <= 1e-6 {
        BurstinessKind::Steady
    } else {
        let ratio = peak / mean;
        if ratio < 1.6 {
            BurstinessKind::Steady
        } else if ratio < 3.0 {
            BurstinessKind::Moderate
        } else {
            BurstinessKind::Spiky
        }
    };

    ResourceWeightShape {
        unit: unit.to_string(),
        mean: round2(mean),
        p50: round2(p50),
        p95: round2(p95),
        peak: round2(peak),
        capacity_reference: capacity_reference.max(peak).max(1.0),
        burstiness,
        sample_count: n as u32,
    }
}

fn percentile_sorted(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let idx = ((sorted.len() - 1) as f64 * q.clamp(0.0, 1.0)).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn short_path(path: &str) -> String {
    let trimmed = path.trim();
    let parts: Vec<&str> = trimmed.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() <= 2 {
        trimmed.to_string()
    } else {
        format!("{}/{}", parts[parts.len() - 2], parts[parts.len() - 1])
    }
}

/// Derives a crisp, scannable one-line live activity string from a session SSE
/// event (`HOME-52`: e.g. `CoW workspace ready`, `Running incremental build…`,
/// `Editing src/server.rs`, `Running tests…`).
pub fn derive_live_activity(event: &SessionEvent) -> Option<String> {
    match event {
        SessionEvent::Workspace(ev) => match ev.status {
            WorkspaceStatus::Provisioning => Some("Provisioning CoW workspace…".to_string()),
            WorkspaceStatus::Ready => {
                let mode = ev
                    .working_copy_mode
                    .as_deref()
                    .and_then(|b| std::str::from_utf8(b).ok())
                    .unwrap_or("overlay");
                if matches!(mode, "overlay" | "snapshot") {
                    Some("CoW workspace ready".to_string())
                } else {
                    Some("Workspace ready".to_string())
                }
            }
            WorkspaceStatus::Error => Some("Workspace setup failed".to_string()),
        },
        SessionEvent::FileEdit(ev) => {
            let path = std::str::from_utf8(&ev.file_path).ok()?;
            Some(format!("Editing {}", short_path(path)))
        }
        SessionEvent::FileRead(ev) => {
            let path = std::str::from_utf8(&ev.file_path).ok()?;
            Some(format!("Reading {}", short_path(path)))
        }
        SessionEvent::ToolUse(ev) => {
            let tool = std::str::from_utf8(&ev.tool_name).unwrap_or("tool");
            let args = std::str::from_utf8(&ev.tool_args).unwrap_or("").to_ascii_lowercase();
            let tool_lower = tool.to_ascii_lowercase();
            if matches!(
                tool_lower.as_str(),
                "bash" | "shell" | "run_command" | "exec" | "terminal"
            ) {
                if args.contains("test")
                    || args.contains("vitest")
                    || args.contains("pytest")
                    || args.contains("nextest")
                {
                    return Some("Running tests…".to_string());
                }
                if args.contains("build")
                    || args.contains("cargo check")
                    || args.contains("clippy")
                    || args.contains("tsc")
                {
                    return Some("Running incremental build…".to_string());
                }
                if args.contains("git ") {
                    return Some("Running git command…".to_string());
                }
                return Some("Running shell command…".to_string());
            }
            Some(format!("Running {tool}…"))
        }
        SessionEvent::Thought(_) => Some("Reasoning…".to_string()),
        SessionEvent::Plan(_) => Some("Updating plan…".to_string()),
        SessionEvent::TurnComplete(_) => Some("Turn complete".to_string()),
        SessionEvent::SessionStarted(_) => Some("Session active".to_string()),
        SessionEvent::SessionAwaitingInput(_) | SessionEvent::AgentQuestion(_) => {
            Some("Waiting on your input".to_string())
        }
        SessionEvent::SessionResumed(_) => Some("Resumed".to_string()),
        SessionEvent::SessionEnded(ev) => Some(match ev.outcome {
            SessionEndOutcome::Completed => "Completed".to_string(),
            SessionEndOutcome::Failed => "Failed".to_string(),
            SessionEndOutcome::Cancelled => "Cancelled".to_string(),
        }),
        SessionEvent::Status(ev) => Some(match ev.status {
            SessionStatus::Queued => "Queued".to_string(),
            SessionStatus::Provisioning => "Provisioning CoW workspace…".to_string(),
            SessionStatus::Running => "Running".to_string(),
            SessionStatus::Pausing | SessionStatus::Paused => "Paused".to_string(),
            SessionStatus::PausedByBudget => "Paused (budget)".to_string(),
            SessionStatus::Resuming => "Resuming…".to_string(),
            SessionStatus::Stopping | SessionStatus::Stopped => "Stopped".to_string(),
            SessionStatus::Completed | SessionStatus::Finished | SessionStatus::Reclaimed => {
                "Completed".to_string()
            }
            SessionStatus::Failed => "Failed".to_string(),
            SessionStatus::Cancelled => "Cancelled".to_string(),
            SessionStatus::Interrupted => "Interrupted".to_string(),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account_limits::{AccountAvailability, AccountLimitWindow};
    use crate::types::{
        SessionFileEditEvent, SessionToolStatus, SessionToolUseEvent, SessionWorkspaceEvent,
    };

    fn make_account(
        agent: &str,
        name: &str,
        used_5h: Option<f64>,
        no_limit_source: bool,
        state: &str,
        now_ms: i64,
    ) -> AccountLimits {
        let windows = match used_5h {
            Some(used) => vec![AccountLimitWindow {
                window_kind: "rolling_5h".to_string(),
                scope: String::new(),
                label: None,
                used_percent: Some(used),
                used: None,
                limit_value: None,
                unit: None,
                status: if used >= 100.0 { "limited" } else { "ok" }.to_string(),
                reset_at_ms: Some(now_ms + 3 * 3_600_000),
                window_seconds: Some(18_000),
                observed_at_ms: now_ms,
                freshness: "fresh".to_string(),
                source: "proxy_header".to_string(),
                source_detail: None,
                device_id: "hub".to_string(),
            }],
            None => Vec::new(),
        };

        AccountLimits {
            account_id: format!("{agent}:{name}"),
            agent: agent.to_string(),
            name: name.to_string(),
            limit_provider: agent.to_string(),
            plan_tier: Some("max_20x".to_string()),
            subscription: None,
            signed_in: "signed_in".to_string(),
            availability: AccountAvailability {
                state: state.to_string(),
                available_at_ms: if state == "at" {
                    Some(now_ms + 1_800_000)
                } else {
                    None
                },
                reason: None,
                stale: false,
            },
            windows,
            credentials: Vec::new(),
            collectors: Vec::new(),
            no_limit_source,
            credential_summary: None,
            refreshing: None,
            last_refresh: None,
            last_fallback: None,
            reset_credits: None,
            pacing: None,
            limit_eta: None,
            runway: None,
            five_hour_limit: None,
            latest_binding: None,
            plan: None,
            created_at_ms: None,
            vault_credentials: Vec::new(),
            view: None,
        }
    }

    #[test]
    fn advisable_concurrency_distinguishes_5h_rolling_depletion_target_from_unlimited() {
        let now = 1_770_000_000_000;
        let cfg = ConcurrencyConfig::default();

        // 5h rolling account at 5% used with 0.85 depletion target -> (0.85 - 0.05) / 0.20 = 4
        let fresh_claude = make_account("claude", "a1", Some(5.0), false, "now", now);
        // 5h rolling account at 65% used -> (0.85 - 0.65) / 0.20 = 1
        let busy_claude = make_account("claude", "a2", Some(65.0), false, "now", now);
        // 5h rolling account at 90% used (past 0.85 depletion target) -> 0
        let near_cap_claude = make_account("claude", "a3", Some(90.0), false, "now", now);
        // Unlimited / API account -> max_concurrent_per_unlimited_account (6)
        let api_codex = make_account("codex", "api-1", None, true, "now", now);

        let grouped = aggregate_account_type_capacity(
            &[fresh_claude, busy_claude, near_cap_claude, api_codex],
            now,
            &cfg,
        );

        let codex = grouped.iter().find(|g| g.provider_type == "codex").expect("codex group");
        assert_eq!(codex.advisable_max_concurrent, 6);
        assert_eq!(codex.billing_mode, InferenceBillingMode::Unlimited);
        assert_eq!(codex.unlimited_accounts, 1);

        let claude = grouped.iter().find(|g| g.provider_type == "claude").expect("claude group");
        assert_eq!(claude.total_accounts, 3);
        assert_eq!(claude.usable_accounts, 3);
        assert_eq!(claude.rolling_5h_accounts, 3);
        assert_eq!(claude.advisable_max_concurrent, 5);
        assert_eq!(claude.billing_mode, InferenceBillingMode::RollingWindow);
    }

    #[test]
    fn cloud_fit_verdicts_flag_large_monorepo_overflow_on_upstream_and_fit_on_ah_cloud() {
        let monorepo = WorkspaceFootprint {
            workspace_name: "agent-harbor-monorepo".to_string(),
            disk_needed_gib: 44.0,
            peak_ram_gib: 20.0,
            base_workspace_bytes: 18_400_000_000,
            source: "measured".to_string(),
        };

        let assessments = assess_cloud_fit(&monorepo, &default_cloud_targets(), 0.10);

        let claude = assessments
            .iter()
            .find(|a| a.target.id == "claude-code-web")
            .expect("claude-code-web");
        assert_eq!(claude.verdict, CloudFitVerdict::DoesNotFit);
        assert!(!claude.selectable);
        assert_eq!(claude.bottleneck_dimension.as_deref(), Some("disk"));
        assert!(claude.reason.as_deref().unwrap_or("").contains("30 GiB"));

        let codex = assessments.iter().find(|a| a.target.id == "codex-cloud").expect("codex-cloud");
        assert_eq!(codex.verdict, CloudFitVerdict::DoesNotFit);
        assert!(!codex.selectable);

        let cursor = assessments
            .iter()
            .find(|a| a.target.id == "cursor-cloud")
            .expect("cursor-cloud");
        assert_eq!(cursor.verdict, CloudFitVerdict::DoesNotFit);
        assert_eq!(cursor.bottleneck_dimension.as_deref(), Some("ram"));

        let ah_cloud = assessments
            .iter()
            .find(|a| a.target.id == "agent-harbor-cloud")
            .expect("agent-harbor-cloud");
        assert_eq!(ah_cloud.verdict, CloudFitVerdict::Fits);
        assert!(ah_cloud.selectable);
    }

    #[test]
    fn sse_live_activity_derives_scannable_labels() {
        let ws_ready = SessionEvent::Workspace(SessionWorkspaceEvent {
            status: WorkspaceStatus::Ready,
            mount_path: Some(b"/tmp/ws".to_vec()),
            working_copy_mode: Some(b"overlay".to_vec()),
            provider: Some(b"agentharborfs".to_vec()),
            error: None,
            timestamp: 1,
        });
        assert_eq!(
            derive_live_activity(&ws_ready).as_deref(),
            Some("CoW workspace ready")
        );

        let edit = SessionEvent::FileEdit(SessionFileEditEvent {
            file_path: b"crates/ah-rest-server/src/server.rs".to_vec(),
            lines_added: 12,
            lines_removed: 2,
            description: None,
            timestamp: 2,
        });
        assert_eq!(
            derive_live_activity(&edit).as_deref(),
            Some("Editing src/server.rs")
        );

        let build = SessionEvent::ToolUse(SessionToolUseEvent {
            tool_name: b"bash".to_vec(),
            tool_args: br#"{"command":"cargo check -p ah-rest-server"}"#.to_vec(),
            tool_execution_id: b"tool-1".to_vec(),
            status: SessionToolStatus::Started,
            timestamp: 3,
        });
        assert_eq!(
            derive_live_activity(&build).as_deref(),
            Some("Running incremental build…")
        );

        let test_run = SessionEvent::ToolUse(SessionToolUseEvent {
            tool_name: b"run_command".to_vec(),
            tool_args: br#"{"cmd":"yarn vitest run"}"#.to_vec(),
            tool_execution_id: b"tool-2".to_vec(),
            status: SessionToolStatus::Started,
            timestamp: 4,
        });
        assert_eq!(
            derive_live_activity(&test_run).as_deref(),
            Some("Running tests…")
        );
    }

    #[test]
    fn weight_shape_classifies_steady_vs_spiky_distributions() {
        let steady = compute_weight_shape(&[0.50, 0.55, 0.60, 0.58, 0.62, 0.65], "gib", 4.0);
        assert_eq!(steady.burstiness, BurstinessKind::Steady);
        assert!(steady.mean > 0.5 && steady.mean < 0.65);
        assert_eq!(steady.peak, 0.65);
        assert_eq!(steady.sample_count, 6);

        let spiky = compute_weight_shape(&[0.2, 0.25, 0.3, 0.25, 0.3, 0.25, 3.6], "cores", 4.0);
        assert_eq!(spiky.burstiness, BurstinessKind::Spiky);
        assert!(spiky.p95 >= spiky.p50);
        assert_eq!(spiky.peak, 3.6);
    }
}
