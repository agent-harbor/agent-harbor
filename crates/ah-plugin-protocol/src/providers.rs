// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `forge.provider@1` / `ci.provider@1` normalization + the CI custom-metrics
//! scheme (X5).
//!
//! This module is the **platform-specific** half of the worked example — the code
//! that turns a *recorded* GitHub / GitLab / ci-x API response into the common
//! normalized model defined in
//! [`Forge & CI Provider Contracts`](../../../specs/Public/Forge-CI-Provider-Contracts.md).
//! It lives here, next to the framework, so the aggregator ([`crate::repo_stats`])
//! can stay strictly platform-agnostic: the aggregator never sees a raw GitHub
//! payload, only the normalized [`PullRequest`] / [`Commit`] / [`Review`] /
//! [`CiRun`] / [`MetricRecord`] shapes.
//!
//! Two things are proven here, per the T1 provider-golden discipline:
//!
//! - **Recorded fixtures → normalized golden.** [`normalize_github`],
//!   [`normalize_gitlab`], and [`normalize_ci_runs`] take a provider-shaped JSON
//!   value (the recorded API response — *no live network*) and emit the common
//!   model. Two forges with different field names collapse to the same shape, so a
//!   new forge is validated by its own fixture set, not a re-test of the
//!   aggregator.
//! - **CI per-file custom metrics.** [`parse_metrics_jsonl`] reads a `.ah/metrics`
//!   JSONL artifact into [`MetricRecord`]s and [`ingest_ci_metrics`] appends each
//!   into the X2 plugin-namespaced [`TimeseriesStore`] keyed by
//!   `(plugin, project, file, metric)` — so per-file series (coverage per file,
//!   bundle bytes per file) become queryable time series for free.
//!
//! The provider **handlers** ([`forge_provider_handler`] / [`ci_provider_handler`])
//! are what the host registers into a [`crate::services::ServiceHost`]; they run in
//! the provider's own context, read the provider's own secret, and answer brokered
//! `service/invoke` calls with normalized JSON.

use crate::capabilities::{CallContext, CapabilityBroker, CapabilityError};
use crate::messages::{TimeseriesAppendParams, TimeseriesPoint};
use crate::services::{ProviderContext, ProviderHandler, ServiceError};
use crate::timeseries::TimeseriesStore;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Common normalized model (a subset of the Forge & CI Provider Contracts that
// the aggregator actually derives its metrics from).
// ---------------------------------------------------------------------------

/// Whether an actor is a human or automation. Reviewer stats exclude bots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UserKind {
    Human,
    Bot,
}

/// A normalized actor reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserRef {
    pub login: String,
    pub kind: UserKind,
}

impl UserRef {
    pub fn human(login: impl Into<String>) -> Self {
        Self {
            login: login.into(),
            kind: UserKind::Human,
        }
    }
}

/// Normalized PR lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrState {
    Open,
    Merged,
    Closed,
}

/// A normalized commit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Commit {
    pub sha: String,
    pub author: UserRef,
    pub committed_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additions: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deletions: Option<u64>,
}

/// A normalized pull/merge request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub author: UserRef,
    pub state: PrState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_requested_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_review_at: Option<String>,
}

/// A normalized review-decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    Pending,
    Approved,
    ChangesRequested,
    Commented,
}

/// A normalized review.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    pub pr_number: u64,
    pub reviewer: UserRef,
    pub decision: ReviewDecision,
    pub submitted_at: String,
}

/// A normalized CI conclusion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CiConclusion {
    Success,
    Failure,
    Cancelled,
    TimedOut,
    Running,
    Queued,
}

/// A normalized CI run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CiRun {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    pub conclusion: CiConclusion,
    pub started_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// A normalized CI job (a step within a run).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CiJob {
    pub run_id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub conclusion: CiConclusion,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// One line of a `.ah/metrics/*.jsonl` CI custom-metrics artifact.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricRecord {
    pub metric: String,
    pub value: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// The optional source path that makes a metric "per file".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ts: Option<String>,
}

impl MetricRecord {
    /// The record's `project` label, defaulting to `"default"` when absent.
    pub fn project(&self) -> String {
        self.labels.get("project").cloned().unwrap_or_else(|| "default".to_string())
    }

    /// The record's unix-seconds timestamp, parsed from `ts` (ISO-8601) or the
    /// supplied fallback when the record omits it.
    pub fn ts_unix(&self, fallback: u64) -> u64 {
        self.ts.as_deref().and_then(iso8601_to_unix).unwrap_or(fallback)
    }
}

// ---------------------------------------------------------------------------
// Recorded-fixture → normalized model (per provider). The two forges use
// deliberately DIFFERENT raw field names to prove the normalization seam.
// ---------------------------------------------------------------------------

fn user_kind_of(raw: &Value, key: &str) -> UserKind {
    match raw.get(key).and_then(Value::as_str) {
        Some("bot") | Some("Bot") => UserKind::Bot,
        _ => UserKind::Human,
    }
}

/// Normalize a recorded **GitHub** API response (`{ commits, pullRequests,
/// reviews }`) into the common model. GitHub-shaped fields: `merged_at`,
/// `user.login`, `pull_request.number`.
pub fn normalize_github(raw: &Value) -> ForgeData {
    let commits = raw
        .get("commits")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|c| Commit {
                    sha: c.get("sha").and_then(Value::as_str).unwrap_or_default().to_string(),
                    author: UserRef {
                        login: c
                            .pointer("/author/login")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        kind: user_kind_of(c.get("author").unwrap_or(&Value::Null), "type"),
                    },
                    committed_at: c
                        .get("committed_at")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    merged_at: c.get("merged_at").and_then(Value::as_str).map(str::to_string),
                    additions: c.get("additions").and_then(Value::as_u64),
                    deletions: c.get("deletions").and_then(Value::as_u64),
                })
                .collect()
        })
        .unwrap_or_default();

    let pull_requests = raw
        .get("pullRequests")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|p| PullRequest {
                    number: p.get("number").and_then(Value::as_u64).unwrap_or_default(),
                    title: p.get("title").and_then(Value::as_str).unwrap_or_default().to_string(),
                    url: p.get("html_url").and_then(Value::as_str).unwrap_or_default().to_string(),
                    author: UserRef {
                        login: p
                            .pointer("/user/login")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        kind: user_kind_of(p.get("user").unwrap_or(&Value::Null), "type"),
                    },
                    state: gh_pr_state(p),
                    merged_at: p.get("merged_at").and_then(Value::as_str).map(str::to_string),
                    review_requested_at: p
                        .get("review_requested_at")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    first_review_at: p
                        .get("first_review_at")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                })
                .collect()
        })
        .unwrap_or_default();

    let reviews = raw
        .get("reviews")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().map(gh_review).collect())
        .unwrap_or_default();

    ForgeData {
        commits,
        pull_requests,
        reviews,
    }
}

fn gh_pr_state(p: &Value) -> PrState {
    if p.get("merged_at").and_then(Value::as_str).is_some() {
        PrState::Merged
    } else if p.get("state").and_then(Value::as_str) == Some("closed") {
        PrState::Closed
    } else {
        PrState::Open
    }
}

fn gh_review(r: &Value) -> Review {
    Review {
        pr_number: r.get("pull_number").and_then(Value::as_u64).unwrap_or_default(),
        reviewer: UserRef {
            login: r.pointer("/user/login").and_then(Value::as_str).unwrap_or_default().to_string(),
            kind: user_kind_of(r.get("user").unwrap_or(&Value::Null), "type"),
        },
        decision: match r.get("state").and_then(Value::as_str) {
            Some("APPROVED") => ReviewDecision::Approved,
            Some("CHANGES_REQUESTED") => ReviewDecision::ChangesRequested,
            Some("COMMENTED") => ReviewDecision::Commented,
            _ => ReviewDecision::Pending,
        },
        submitted_at: r.get("submitted_at").and_then(Value::as_str).unwrap_or_default().to_string(),
    }
}

/// Normalize a recorded **GitLab** API response into the SAME common model.
/// GitLab-shaped fields differ: `merged_at` under `merged_at`, MRs under
/// `mergeRequests`, author under `author.username`, states `opened`/`merged`.
pub fn normalize_gitlab(raw: &Value) -> ForgeData {
    let commits = raw
        .get("commits")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|c| Commit {
                    sha: c.get("id").and_then(Value::as_str).unwrap_or_default().to_string(),
                    author: UserRef {
                        login: c
                            .get("author_username")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        kind: user_kind_of(c, "author_kind"),
                    },
                    committed_at: c
                        .get("created_at")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    merged_at: c.get("merged_at").and_then(Value::as_str).map(str::to_string),
                    additions: c.pointer("/stats/additions").and_then(Value::as_u64),
                    deletions: c.pointer("/stats/deletions").and_then(Value::as_u64),
                })
                .collect()
        })
        .unwrap_or_default();

    let pull_requests = raw
        .get("mergeRequests")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|p| PullRequest {
                    number: p.get("iid").and_then(Value::as_u64).unwrap_or_default(),
                    title: p.get("title").and_then(Value::as_str).unwrap_or_default().to_string(),
                    url: p.get("web_url").and_then(Value::as_str).unwrap_or_default().to_string(),
                    author: UserRef {
                        login: p
                            .pointer("/author/username")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        kind: user_kind_of(p.get("author").unwrap_or(&Value::Null), "kind"),
                    },
                    state: match p.get("state").and_then(Value::as_str) {
                        Some("merged") => PrState::Merged,
                        Some("closed") => PrState::Closed,
                        _ => PrState::Open,
                    },
                    merged_at: p.get("merged_at").and_then(Value::as_str).map(str::to_string),
                    review_requested_at: p
                        .get("review_requested_at")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    first_review_at: p
                        .get("first_review_at")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                })
                .collect()
        })
        .unwrap_or_default();

    let reviews = raw
        .get("approvals")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|r| Review {
                    pr_number: r
                        .get("merge_request_iid")
                        .and_then(Value::as_u64)
                        .unwrap_or_default(),
                    reviewer: UserRef {
                        login: r
                            .pointer("/user/username")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        kind: user_kind_of(r.get("user").unwrap_or(&Value::Null), "kind"),
                    },
                    decision: match r.get("decision").and_then(Value::as_str) {
                        Some("approved") => ReviewDecision::Approved,
                        Some("changes_requested") => ReviewDecision::ChangesRequested,
                        Some("commented") => ReviewDecision::Commented,
                        _ => ReviewDecision::Pending,
                    },
                    submitted_at: r
                        .get("submitted_at")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                })
                .collect()
        })
        .unwrap_or_default();

    ForgeData {
        commits,
        pull_requests,
        reviews,
    }
}

/// The normalized forge data a provider returns (all in one call for the golden;
/// the wire methods slice it — see [`forge_provider_handler`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForgeData {
    pub commits: Vec<Commit>,
    pub pull_requests: Vec<PullRequest>,
    pub reviews: Vec<Review>,
}

/// Normalize a recorded **ci-x** API response (`{ runs: [...] }`) into the common
/// CI run/job model.
pub fn normalize_ci_runs(raw: &Value) -> CiData {
    let mut runs = Vec::new();
    let mut jobs = Vec::new();
    if let Some(arr) = raw.get("runs").and_then(Value::as_array) {
        for r in arr {
            let id = r.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
            let project = r.get("pipeline").and_then(Value::as_str).map(str::to_string);
            let conclusion = ci_conclusion(r.get("status").and_then(Value::as_str));
            runs.push(CiRun {
                id: id.clone(),
                project: project.clone(),
                commit_sha: r.get("sha").and_then(Value::as_str).map(str::to_string),
                conclusion,
                started_at: r
                    .get("started_at")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                duration_ms: r.get("duration_ms").and_then(Value::as_u64),
            });
            if let Some(js) = r.get("jobs").and_then(Value::as_array) {
                for j in js {
                    jobs.push(CiJob {
                        run_id: id.clone(),
                        name: j.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
                        project: project.clone(),
                        conclusion: ci_conclusion(j.get("status").and_then(Value::as_str)),
                        duration_ms: j.get("duration_ms").and_then(Value::as_u64),
                    });
                }
            }
        }
    }
    CiData { runs, jobs }
}

fn ci_conclusion(s: Option<&str>) -> CiConclusion {
    match s {
        Some("success") | Some("passed") => CiConclusion::Success,
        Some("failure") | Some("failed") => CiConclusion::Failure,
        Some("cancelled") | Some("canceled") => CiConclusion::Cancelled,
        Some("timed_out") => CiConclusion::TimedOut,
        Some("running") => CiConclusion::Running,
        _ => CiConclusion::Queued,
    }
}

/// The normalized CI data a provider returns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CiData {
    pub runs: Vec<CiRun>,
    pub jobs: Vec<CiJob>,
}

// ---------------------------------------------------------------------------
// The CI custom-metrics scheme: `.ah/metrics/*.jsonl` → per-file timeseries.
// ---------------------------------------------------------------------------

/// Parse a `.ah/metrics/*.jsonl` artifact (one JSON record per line) into
/// [`MetricRecord`]s. Blank lines are skipped; malformed lines are skipped
/// (forward-compatible, the host never crashes on a stray line).
pub fn parse_metrics_jsonl(text: &str) -> Vec<MetricRecord> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<MetricRecord>(l).ok())
        .collect()
}

/// The host-owned series key for a CI custom metric:
/// `"{project}/{file}/{metric}"`. Encoding project + file + metric into the
/// series name makes the X2 store's `(tenant, plugin, series)` key equal to the
/// `(plugin, project, file, metric)` key the scheme calls for, so each per-file
/// metric is its own queryable time series.
pub fn ci_metric_series(project: &str, file: &str, metric: &str) -> String {
    format!("{project}/{file}/{metric}")
}

/// Ingest parsed [`MetricRecord`]s into the X2 plugin-namespaced timeseries store,
/// keyed by `(plugin, project, file, metric)`. The `ctx` is the ingesting
/// plugin's context (a `ci.provider` or a host collector), so the store checks the
/// `timeseries` capability and namespaces the points to `ctx.plugin`. Records
/// without a `file` land under the empty-file key (a project-level series).
/// Returns the number of points appended.
pub fn ingest_ci_metrics(
    store: &mut TimeseriesStore,
    broker: &CapabilityBroker,
    ctx: &CallContext,
    records: &[MetricRecord],
    fallback_ts: u64,
) -> Result<usize, CapabilityError> {
    let mut appended = 0;
    for r in records {
        let project = r.project();
        let file = r.file.clone().unwrap_or_default();
        let series = ci_metric_series(&project, &file, &r.metric);

        let mut labels: Map<String, Value> = Map::new();
        labels.insert("project".to_string(), json!(project));
        if let Some(f) = &r.file {
            labels.insert("file".to_string(), json!(f));
        }
        labels.insert("metric".to_string(), json!(r.metric));
        for (k, v) in &r.labels {
            if k != "project" {
                labels.insert(k.clone(), json!(v));
            }
        }

        let point = TimeseriesPoint {
            labels,
            value: r.value,
            unit: r.unit.clone(),
            ts: r.ts_unix(fallback_ts),
            extra: Map::new(),
        };
        let params = TimeseriesAppendParams {
            series,
            points: vec![point],
            extra: Map::new(),
        };
        appended += store.append(broker, ctx, &params)?;
    }
    Ok(appended)
}

// ---------------------------------------------------------------------------
// Provider handlers registered into the ServiceHost (`service/invoke` dispatch).
// ---------------------------------------------------------------------------

/// Build a `forge.provider` handler serving the given normalized [`ForgeData`].
/// It reads the provider's own `forge_token` secret (proving credential
/// ownership) but returns only normalized data. Methods: `listCommits`,
/// `listPullRequests`, `listReviews`.
pub fn forge_provider_handler(data: ForgeData) -> ProviderHandler {
    let data = Arc::new(data);
    Arc::new(
        move |pctx: &ProviderContext<'_>, method: &str, _args: &Value| {
            // The provider legitimately reads its own credential via the X2 seam.
            let token = pctx
                .secrets
                .get(pctx.caps, pctx.provider, "forge_token")
                .map_err(|e| ServiceError::ProviderError {
                    provider: pctx.provider.plugin.clone(),
                    method: method.to_string(),
                    message: e.to_string(),
                })?
                .unwrap_or_default();
            let authed = !token.is_empty();
            match method {
                "listCommits" => Ok(json!({ "items": data.commits, "authenticated": authed })),
                "listPullRequests" => {
                    Ok(json!({ "items": data.pull_requests, "authenticated": authed }))
                }
                "listReviews" => Ok(json!({ "items": data.reviews, "authenticated": authed })),
                other => Err(ServiceError::ProviderError {
                    provider: pctx.provider.plugin.clone(),
                    method: other.to_string(),
                    message: format!("unknown forge method `{other}`"),
                }),
            }
        },
    )
}

/// Build a `ci.provider` handler serving the given normalized [`CiData`] and
/// custom-metric records. Methods: `listRuns`, `listJobs`, `fetchMetrics`.
pub fn ci_provider_handler(data: CiData, metrics: Vec<MetricRecord>) -> ProviderHandler {
    let data = Arc::new(data);
    let metrics = Arc::new(metrics);
    Arc::new(
        move |pctx: &ProviderContext<'_>, method: &str, _args: &Value| match method {
            "listRuns" => Ok(json!({ "items": data.runs })),
            "listJobs" => Ok(json!({ "items": data.jobs })),
            "fetchMetrics" => Ok(json!({ "items": &*metrics })),
            other => Err(ServiceError::ProviderError {
                provider: pctx.provider.plugin.clone(),
                method: other.to_string(),
                message: format!("unknown ci method `{other}`"),
            }),
        },
    )
}

// ---------------------------------------------------------------------------
// A minimal ISO-8601 (`YYYY-MM-DDTHH:MM:SSZ`) → unix-seconds parser. The
// fixtures are UTC and second-precision, so a compact civil-days conversion is
// enough (no chrono dependency).
// ---------------------------------------------------------------------------

/// Convert `YYYY-MM-DDTHH:MM:SS[Z]` (UTC) to unix seconds. Returns `None` for a
/// shape it does not recognize.
pub fn iso8601_to_unix(s: &str) -> Option<u64> {
    let bytes = s.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let num = |lo: usize, hi: usize| -> Option<i64> { s.get(lo..hi)?.parse::<i64>().ok() };
    let year = num(0, 4)?;
    let month = num(5, 7)?;
    let day = num(8, 10)?;
    let hour = num(11, 13)?;
    let min = num(14, 16)?;
    let sec = num(17, 19)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // days_from_civil (Howard Hinnant), epoch 1970-01-01.
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + hour * 3600 + min * 60 + sec;
    u64::try_from(secs).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_parses_utc_seconds() {
        assert_eq!(iso8601_to_unix("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(iso8601_to_unix("2026-07-17T10:03:00Z"), Some(1_784_282_580));
        assert_eq!(iso8601_to_unix("nonsense"), None);
    }

    #[test]
    fn github_and_gitlab_normalize_to_same_shape() {
        let gh = normalize_github(&json!({
            "pullRequests": [
                { "number": 1, "title": "A", "html_url": "u", "user": { "login": "alice" },
                  "merged_at": "2026-07-10T00:00:00Z", "state": "closed" }
            ]
        }));
        let gl = normalize_gitlab(&json!({
            "mergeRequests": [
                { "iid": 1, "title": "A", "web_url": "u", "author": { "username": "alice" },
                  "merged_at": "2026-07-10T00:00:00Z", "state": "merged" }
            ]
        }));
        assert_eq!(gh.pull_requests[0].state, PrState::Merged);
        assert_eq!(gl.pull_requests[0].state, PrState::Merged);
        assert_eq!(gh.pull_requests[0].author.login, "alice");
        assert_eq!(gl.pull_requests[0].author.login, "alice");
    }

    #[test]
    fn metrics_jsonl_parses_per_file_records() {
        let text = "\
{\"metric\":\"coverage.line\",\"value\":87.4,\"unit\":\"percent\",\"file\":\"src/router.rs\",\"labels\":{\"project\":\"core\"},\"ts\":\"2026-07-17T10:03:00Z\"}

{\"metric\":\"bundle.bytes\",\"value\":148213,\"unit\":\"bytes\",\"file\":\"webui/app/dist/index.js\",\"labels\":{\"project\":\"webui\"}}
";
        let recs = parse_metrics_jsonl(text);
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].file.as_deref(), Some("src/router.rs"));
        assert_eq!(recs[0].project(), "core");
        assert_eq!(
            ci_metric_series("core", "src/router.rs", "coverage.line"),
            "core/src/router.rs/coverage.line"
        );
    }
}
