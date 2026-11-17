// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `repo-stats` aggregator — the worked example's platform-agnostic consumer
//! (X5).
//!
//! `repo-stats` composes `forge.provider` + `ci.provider` implementations through
//! the X4 host-brokered [`RegistryHandle`] and computes its metrics. It is
//! **strictly platform-agnostic**: this module contains no forge-specific or
//! CI-vendor-specific code — not even the vendor names — so a text search for any
//! platform name over this source finds nothing. Every provider it talks to is
//! discovered at runtime from the registry (`forges.detect(repo) → [provider…]`)
//! and addressed by the [`ProviderRef::plugin`] id the host hands back, never a
//! hard-coded platform name. That is what makes "adding a new forge is a new
//! package and no aggregator change" literally true, and it is asserted by the X5
//! verification tests (the swap test + a source-level check that this file
//! mentions no platform).
//!
//! From the normalized model it derives, per the sufficiency table in the Forge &
//! CI Provider Contracts: merged-commit and merged-PR counts; the
//! PRs-waiting-for-review series; human-reviewer stats; current CI status and
//! average CI job time per project. It renders a `panel` frame (web + TUI) and
//! upserts actionable `inbox-item`s.

use crate::messages::{InboxAction, InboxItem, PanelTuiFrameParams, PanelWebFrameParams};
use crate::providers::{
    CiConclusion, CiJob, CiRun, Commit, PrState, PullRequest, Review, UserKind,
};
use crate::services::{RegistryHandle, RepoRef, ServiceError};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// Per-reviewer rollup (human reviewers only).
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewerStat {
    pub reviewer: String,
    pub reviews: u64,
}

/// One PR's waiting-for-review span, the raw material for the waiting series.
#[derive(Debug, Clone, PartialEq)]
pub struct WaitingSpan {
    pub provider: String,
    pub pr_number: u64,
    pub requested_at: String,
    /// `None` while still waiting (no human review yet).
    pub first_review_at: Option<String>,
    /// Waiting duration in seconds (to `first_review_at`, or to `now` if open).
    pub waited_secs: u64,
}

/// Current CI status for a project (latest run's conclusion).
#[derive(Debug, Clone, PartialEq)]
pub struct CiStatusEntry {
    pub project: String,
    pub conclusion: CiConclusion,
    pub run_id: String,
}

/// The aggregate `repo-stats` produces from the composed providers.
#[derive(Debug, Clone, PartialEq)]
pub struct RepoStatsReport {
    /// The forge providers (by id) that answered — proof of dynamic composition.
    pub forge_providers: Vec<String>,
    /// The distinct repositories rolled up (owner/name), sorted.
    pub repos: Vec<String>,
    pub merged_commits: u64,
    pub merged_prs: u64,
    pub reviewer_stats: Vec<ReviewerStat>,
    pub waiting: Vec<WaitingSpan>,
    pub ci_status: Vec<CiStatusEntry>,
    pub avg_job_ms_by_project: BTreeMap<String, u64>,
    /// Whether every forge call authenticated (the provider held its own token).
    pub all_authenticated: bool,
}

impl RepoStatsReport {
    /// The PRs that have waited for review longer than `threshold_secs` — the
    /// source of the "PR waiting for review" inbox items.
    pub fn overdue_reviews(&self, threshold_secs: u64) -> Vec<&WaitingSpan> {
        self.waiting
            .iter()
            .filter(|w| w.first_review_at.is_none() && w.waited_secs >= threshold_secs)
            .collect()
    }

    /// The projects whose CI is currently broken — the source of the "CI broken"
    /// inbox items.
    pub fn broken_ci(&self) -> Vec<&CiStatusEntry> {
        self.ci_status
            .iter()
            .filter(|c| c.conclusion == CiConclusion::Failure)
            .collect()
    }
}

/// Extract `{ items: [...] }` from a brokered result and deserialize the array.
fn items_of<T: DeserializeOwned>(value: &Value) -> Vec<T> {
    value
        .get("items")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(|v| serde_json::from_value(v.clone()).ok()).collect())
        .unwrap_or_default()
}

/// Compute the `repo-stats` rollup over the composed registries.
///
/// `forge` and `ci` are the consumer's registry handles for `forge.provider` and
/// `ci.provider`. `repos` is the set of repositories to roll up; for each repo the
/// aggregator asks the registry which providers support it
/// (`forge.detect(repo)`), then invokes their normalized methods through the
/// broker. `now` is a logical unix-seconds clock for deterministic rate windows +
/// waiting durations.
pub fn compute(
    forge: &RegistryHandle<'_>,
    ci: &RegistryHandle<'_>,
    repos: &[RepoRef],
    now: u64,
) -> Result<RepoStatsReport, ServiceError> {
    let mut merged_commits = 0u64;
    let mut merged_prs = 0u64;
    let mut reviewer_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut waiting: Vec<WaitingSpan> = Vec::new();
    let mut forge_providers: Vec<String> = Vec::new();
    let mut repo_names: Vec<String> = Vec::new();
    let mut all_authenticated = true;

    // Per-project CI accumulation.
    let mut latest_run: BTreeMap<String, (String, CiConclusion, String)> = BTreeMap::new(); // project -> (started_at, conclusion, run_id)
    let mut job_ms: BTreeMap<String, (u64, u64)> = BTreeMap::new(); // project -> (sum_ms, count)

    for repo in repos {
        repo_names.push(format!("{}/{}", repo.owner, repo.name));

        // Runtime detection: which forge providers claim this repo? The aggregator
        // never names a platform — it uses whatever the registry returns.
        for provider in forge.detect(repo) {
            let id = provider.plugin.clone();
            if !forge_providers.contains(&id) {
                forge_providers.push(id.clone());
            }
            let args = json!({ "repo": repo });

            let commits_res = forge.invoke(&id, "listCommits", &args, now)?;
            if commits_res.get("authenticated") == Some(&Value::Bool(false)) {
                all_authenticated = false;
            }
            for c in items_of::<Commit>(&commits_res) {
                if c.merged_at.is_some() {
                    merged_commits += 1;
                }
            }

            let prs_res = forge.invoke(&id, "listPullRequests", &args, now)?;
            for p in items_of::<PullRequest>(&prs_res) {
                if p.state == PrState::Merged {
                    merged_prs += 1;
                }
                if let Some(req) = &p.review_requested_at {
                    let waited = waiting_secs(req, p.first_review_at.as_deref(), now);
                    waiting.push(WaitingSpan {
                        provider: id.clone(),
                        pr_number: p.number,
                        requested_at: req.clone(),
                        first_review_at: p.first_review_at.clone(),
                        waited_secs: waited,
                    });
                }
            }

            let reviews_res = forge.invoke(&id, "listReviews", &args, now)?;
            for r in items_of::<Review>(&reviews_res) {
                // Human-reviewer stats exclude automation.
                if r.reviewer.kind == UserKind::Human {
                    *reviewer_counts.entry(r.reviewer.login.clone()).or_default() += 1;
                }
            }
        }

        // CI providers for this repo.
        for provider in ci.detect(repo) {
            let id = provider.plugin.clone();
            let args = json!({ "repo": repo });

            let runs_res = ci.invoke(&id, "listRuns", &args, now)?;
            for run in items_of::<CiRun>(&runs_res) {
                let project = run.project.clone().unwrap_or_else(|| "default".to_string());
                let entry = latest_run.entry(project.clone()).or_insert((
                    String::new(),
                    run.conclusion,
                    run.id.clone(),
                ));
                if run.started_at >= entry.0 {
                    *entry = (run.started_at.clone(), run.conclusion, run.id.clone());
                }
            }
            let jobs_res = ci.invoke(&id, "listJobs", &args, now)?;
            for j in items_of::<CiJob>(&jobs_res) {
                if let Some(ms) = j.duration_ms {
                    let project = j.project.clone().unwrap_or_else(|| "default".to_string());
                    let acc = job_ms.entry(project).or_insert((0, 0));
                    acc.0 += ms;
                    acc.1 += 1;
                }
            }
        }
    }

    repo_names.sort();
    repo_names.dedup();
    forge_providers.sort();

    let reviewer_stats = reviewer_counts
        .into_iter()
        .map(|(reviewer, reviews)| ReviewerStat { reviewer, reviews })
        .collect();

    let ci_status = latest_run
        .into_iter()
        .map(|(project, (_, conclusion, run_id))| CiStatusEntry {
            project,
            conclusion,
            run_id,
        })
        .collect();

    let avg_job_ms_by_project = job_ms
        .into_iter()
        .map(|(project, (sum, count))| (project, if count == 0 { 0 } else { sum / count }))
        .collect();

    Ok(RepoStatsReport {
        forge_providers,
        repos: repo_names,
        merged_commits,
        merged_prs,
        reviewer_stats,
        waiting,
        ci_status,
        avg_job_ms_by_project,
        all_authenticated,
    })
}

/// The seconds a PR waited for its first review (to `first_review_at`, or to
/// `now` while still open). Falls back to 0 when timestamps are unparseable.
fn waiting_secs(requested_at: &str, first_review_at: Option<&str>, now: u64) -> u64 {
    let start = crate::providers::iso8601_to_unix(requested_at);
    let end = match first_review_at {
        Some(t) => crate::providers::iso8601_to_unix(t),
        None => Some(now),
    };
    match (start, end) {
        (Some(s), Some(e)) if e >= s => e - s,
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// Rendering: the `panel` frame + the actionable `inbox-item`s.
// ---------------------------------------------------------------------------

/// The contribution id of the repo-stats panel (`{pluginId}:{panelId}`).
pub const PANEL_CONTRIBUTION: &str = "repo-stats:repo-overview";
/// The contribution id of the repo-stats inbox stream.
pub const INBOX_CONTRIBUTION: &str = "repo-stats:review-waiting";

/// Render the repo-stats `panel/web/frame` — a self-contained HTML fragment
/// summarizing the rollup. Deterministic given the report.
pub fn render_web_panel(report: &RepoStatsReport) -> PanelWebFrameParams {
    let mut reviewers = String::new();
    for r in &report.reviewer_stats {
        reviewers.push_str(&format!("<li>{}: {}</li>", r.reviewer, r.reviews));
    }
    let mut ci_rows = String::new();
    for c in &report.ci_status {
        ci_rows.push_str(&format!(
            "<tr><td>{}</td><td>{:?}</td></tr>",
            c.project, c.conclusion
        ));
    }
    let mut job_rows = String::new();
    for (project, ms) in &report.avg_job_ms_by_project {
        job_rows.push_str(&format!("<tr><td>{project}</td><td>{ms}ms</td></tr>"));
    }
    let html = format!(
        "<section data-ah-panel=\"repo-overview\">\
<h3>Repository Stats</h3>\
<p class=\"providers\">providers: {providers}</p>\
<p class=\"repos\">repos: {repos}</p>\
<ul class=\"counts\"><li>merged commits: {mc}</li><li>merged PRs: {mp}</li></ul>\
<ul class=\"reviewers\">{reviewers}</ul>\
<table class=\"ci\">{ci_rows}</table>\
<table class=\"jobtime\">{job_rows}</table>\
</section>",
        providers = report.forge_providers.join(", "),
        repos = report.repos.join(", "),
        mc = report.merged_commits,
        mp = report.merged_prs,
    );
    PanelWebFrameParams {
        contribution_id: PANEL_CONTRIBUTION.to_string(),
        viewer: None,
        html,
        morph: Some("outer".to_string()),
        span: None,
        extra: Map::new(),
    }
}

/// Render the repo-stats `panel/tui/frame` — a plain-text summary line block.
pub fn render_tui_panel(report: &RepoStatsReport) -> PanelTuiFrameParams {
    let ansi = format!(
        "Repository Stats\nproviders: {providers}\nrepos: {repos}\nmerged commits: {mc}  merged PRs: {mp}\n",
        providers = report.forge_providers.join(", "),
        repos = report.repos.join(", "),
        mc = report.merged_commits,
        mp = report.merged_prs,
    );
    PanelTuiFrameParams {
        contribution_id: PANEL_CONTRIBUTION.to_string(),
        viewer: None,
        ansi: Some(ansi),
        extra: Map::new(),
    }
}

/// Build the actionable `inbox-item`s: a "PR waiting for review" item per overdue
/// PR (actions: Open, Snooze) and a "CI broken" item per broken project (actions:
/// Open run, Dismiss). `now` seeds the item timestamps deterministically.
pub fn build_inbox_items(
    report: &RepoStatsReport,
    review_threshold_secs: u64,
    now: u64,
) -> Vec<InboxItem> {
    let mut items = Vec::new();
    for w in report.overdue_reviews(review_threshold_secs) {
        items.push(InboxItem {
            id: format!("review-{}-{}", w.provider, w.pr_number),
            kind: "pr.review-requested".to_string(),
            title: format!("PR #{} waiting for review", w.pr_number),
            body: format!("waiting {}h", w.waited_secs / 3600),
            urgency: "high".to_string(),
            actions: vec![
                InboxAction {
                    id: "open".to_string(),
                    label: "Open".to_string(),
                    kind: "open".to_string(),
                    href: Some(format!("pr://{}/{}", w.provider, w.pr_number)),
                    confirm: false,
                    extra: Map::new(),
                },
                InboxAction {
                    id: "snooze".to_string(),
                    label: "Snooze".to_string(),
                    kind: "snooze".to_string(),
                    href: None,
                    confirm: false,
                    extra: Map::new(),
                },
            ],
            state: "pending".to_string(),
            links: Vec::new(),
            ts: now,
            extra: Map::new(),
        });
    }
    for c in report.broken_ci() {
        items.push(InboxItem {
            id: format!("ci-broken-{}", c.project),
            kind: "ci.broken".to_string(),
            title: format!("CI broken on {}", c.project),
            body: format!("run {} failed", c.run_id),
            urgency: "critical".to_string(),
            actions: vec![
                InboxAction {
                    id: "open".to_string(),
                    label: "Open run".to_string(),
                    kind: "open".to_string(),
                    href: Some(format!("ci://{}", c.run_id)),
                    confirm: false,
                    extra: Map::new(),
                },
                InboxAction {
                    id: "dismiss".to_string(),
                    label: "Dismiss".to_string(),
                    kind: "dismiss".to_string(),
                    href: None,
                    confirm: false,
                    extra: Map::new(),
                },
            ],
            state: "pending".to_string(),
            links: Vec::new(),
            ts: now,
            extra: Map::new(),
        });
    }
    items
}
