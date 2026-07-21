// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! X5 — the `repo-stats` worked example verification tests (fast, golden, in the
//! `ah-plugin-protocol` crate).
//!
//! These prove composition at the data layer with recorded fixtures + a fixed
//! clock; the *live worker_threads* end-to-end delivery of the SAME aggregator
//! over real `service/invoke`/`service/result` wire messages is proven in the JS
//! Plugin Host (`js-libs/plugin-host/tests/repo-stats-live.test.ts`), where the
//! workers actually run.
//!
//! - `test_repo_stats_renders_over_swappable_providers` — repo-stats produces its
//!   panel + inbox contributions using ONLY the provider registry, and the output
//!   grows (unchanged code) when a second forge provider is added.
//! - `test_ci_per_file_metrics_ingested_as_timeseries` — a real `.ah/metrics`
//!   JSONL artifact with per-file records is ingested into the X2 timeseries store
//!   keyed by `(plugin, project, file, metric)` and is queryable per file.
//! - `test_new_forge_added_without_aggregator_change` — installing another
//!   `forge.provider` surfaces its repos in repo-stats with NO change to the
//!   repo-stats source (asserted at the source level: the file mentions no
//!   platform).

use ah_plugin_protocol::capabilities::{CallContext, CapabilityBroker, TenantId};
use ah_plugin_protocol::messages::TimeseriesQueryParams;
use ah_plugin_protocol::providers::{
    ci_metric_series, ci_provider_handler, forge_provider_handler, ingest_ci_metrics,
    normalize_ci_runs, normalize_github, normalize_gitlab, parse_metrics_jsonl,
};
use ah_plugin_protocol::repo_stats::{
    self, INBOX_CONTRIBUTION, PANEL_CONTRIBUTION, build_inbox_items, render_web_panel,
};
use ah_plugin_protocol::secrets::SecretStore;
use ah_plugin_protocol::services::{
    ProvideDeclaration, RepoRef, ServiceHost, ServiceInterface, SupportsRepo, parse_consumes,
};
use ah_plugin_protocol::timeseries::TimeseriesStore;
use serde_json::json;
use std::sync::Arc;

const GITHUB_FIXTURE: &str = include_str!("../fixtures/providers/github_api.json");
const GITLAB_FIXTURE: &str = include_str!("../fixtures/providers/gitlab_api.json");
const CIX_FIXTURE: &str = include_str!("../fixtures/providers/cix_runs.json");
const METRICS_FIXTURE: &str = include_str!("../fixtures/providers/ah_metrics.jsonl");
/// The aggregator's own source — the artifact the swap test pins to "no platform".
const REPO_STATS_SRC: &str = include_str!("../src/repo_stats.rs");

/// Fixed logical clock for deterministic waiting-durations + timestamps.
const NOW: u64 = 1_784_355_000; // ~2026-07-14

fn tenant() -> TenantId {
    TenantId::new("t1")
}

fn repo_stats_consumes() -> Vec<ah_plugin_protocol::services::ConsumeRequirement> {
    parse_consumes(&json!({
        "consumes": [
            { "interface": "forge.provider", "version": "^1", "cardinality": "many" },
            { "interface": "ci.provider", "version": "^1", "cardinality": "many" }
        ]
    }))
}

fn register_github(host: &mut ServiceHost, t: &TenantId) {
    host.register_provider(
        CallContext::new(t.clone(), "github"),
        ProvideDeclaration {
            interface: ServiceInterface::parse("forge.provider@1.0").unwrap(),
            impl_name: "GithubForge".into(),
        },
        forge_provider_handler(normalize_github(
            &serde_json::from_str(GITHUB_FIXTURE).unwrap(),
        )),
        Some(Arc::new(|r: &RepoRef| r.provider == "github") as SupportsRepo),
    );
}

fn register_cix(host: &mut ServiceHost, t: &TenantId) {
    host.register_provider(
        CallContext::new(t.clone(), "ci-x"),
        ProvideDeclaration {
            interface: ServiceInterface::parse("ci.provider@1.0").unwrap(),
            impl_name: "CiXProvider".into(),
        },
        ci_provider_handler(
            normalize_ci_runs(&serde_json::from_str(CIX_FIXTURE).unwrap()),
            Vec::new(),
        ),
        None, // CI provider supports every repo in this example.
    );
}

/// A host with repo-stats bound to both interfaces, github + ci-x registered, and
/// `gitlab`/`gitea` PRE-ENABLED in the capability snapshot (so a later
/// `register_provider` for them dispatches + reads their own secret). No gitlab /
/// gitea provider is registered yet.
fn base_host() -> ServiceHost {
    let t = tenant();
    let mut caps = CapabilityBroker::new();
    caps.install_from_manifest(
        t.clone(),
        "repo-stats",
        &json!({ "data": ["read"], "timeseries": true }),
    );
    caps.install_from_manifest(t.clone(), "github", &json!({ "secrets": ["forge_token"] }));
    caps.install_from_manifest(t.clone(), "gitlab", &json!({ "secrets": ["forge_token"] }));
    caps.install_from_manifest(t.clone(), "gitea", &json!({ "secrets": ["forge_token"] }));
    caps.install_from_manifest(t.clone(), "ci-x", &json!({ "timeseries": true }));

    let mut secrets = SecretStore::new();
    secrets.set(t.clone(), "forge_token", "ghp_provider_secret");

    let mut host = ServiceHost::new(caps, secrets);
    for req in repo_stats_consumes() {
        host.bind_consumer(CallContext::new(t.clone(), "repo-stats"), req);
    }
    register_github(&mut host, &t);
    register_cix(&mut host, &t);
    host
}

#[test]
fn test_repo_stats_renders_over_swappable_providers() {
    let t = tenant();
    let mut host = base_host();
    let consumer = CallContext::new(t.clone(), "repo-stats");

    // --- One forge (github) ---
    let report = {
        let forge = host.resolve(&consumer, "forge.provider").unwrap();
        let ci = host.resolve(&consumer, "ci.provider").unwrap();
        let repos = vec![RepoRef::new("github", "acme", "core")];
        repo_stats::compute(&forge, &ci, &repos, NOW).expect("compute over registry")
    };

    // Derived purely from the github fixture (2 merged commits, 1 merged PR).
    assert_eq!(report.forge_providers, vec!["github".to_string()]);
    assert_eq!(report.merged_commits, 2, "two commits carry merged_at");
    assert_eq!(report.merged_prs, 1, "PR 101 is merged");
    // Human reviewers only: carol appears; the bot (dependabot) is excluded.
    let reviewers: Vec<&str> = report.reviewer_stats.iter().map(|r| r.reviewer.as_str()).collect();
    assert!(reviewers.contains(&"carol"));
    assert!(!reviewers.contains(&"dependabot"), "bot reviews excluded");
    // The provider held + used its own credential (never surfaced to the aggregator).
    assert!(
        report.all_authenticated,
        "github provider authenticated with its own token"
    );
    // CI status: `core` is currently failed (latest run-1).
    assert!(report.broken_ci().iter().any(|c| c.project == "core"));
    assert!(report.avg_job_ms_by_project.contains_key("core"));
    assert!(report.avg_job_ms_by_project.contains_key("webui"));

    // The panel frame is produced only from the registry-derived report.
    let panel = render_web_panel(&report);
    assert_eq!(panel.contribution_id, PANEL_CONTRIBUTION);
    assert!(panel.html.contains("merged PRs: 1"));
    assert!(panel.html.contains("providers: github"));
    // The provider's secret never leaks into the rendered panel.
    assert!(!panel.html.contains("ghp_provider_secret"));

    // Inbox items: PR 102 is overdue (requested, no first review) → review item;
    // core CI broken → ci-broken item.
    let items = build_inbox_items(&report, 0, NOW);
    assert!(items.iter().any(|i| i.kind == "pr.review-requested"));
    assert!(items.iter().any(|i| i.kind == "ci.broken" && i.title.contains("core")));

    // --- The swap: register a SECOND forge with the SAME aggregator code ---
    host.register_provider(
        CallContext::new(t.clone(), "gitlab"),
        ProvideDeclaration {
            interface: ServiceInterface::parse("forge.provider@1.2").unwrap(),
            impl_name: "GitlabForge".into(),
        },
        forge_provider_handler(normalize_gitlab(
            &serde_json::from_str(GITLAB_FIXTURE).unwrap(),
        )),
        Some(Arc::new(|r: &RepoRef| r.provider == "gitlab") as SupportsRepo),
    );

    let report2 = {
        let forge = host.resolve(&consumer, "forge.provider").unwrap();
        let ci = host.resolve(&consumer, "ci.provider").unwrap();
        let repos = vec![
            RepoRef::new("github", "acme", "core"),
            RepoRef::new("gitlab", "acme", "infra"),
        ];
        repo_stats::compute(&forge, &ci, &repos, NOW).expect("compute with two forges")
    };

    // The SAME aggregator now composes BOTH providers with no code change.
    assert_eq!(
        report2.forge_providers,
        vec!["github".to_string(), "gitlab".to_string()]
    );
    assert_eq!(report2.merged_commits, 3, "gitlab adds one merged commit");
    assert_eq!(report2.merged_prs, 2, "gitlab adds one merged PR");
    let r2: Vec<&str> = report2.reviewer_stats.iter().map(|r| r.reviewer.as_str()).collect();
    assert!(r2.contains(&"carol") && r2.contains(&"grace"));
    let panel2 = render_web_panel(&report2);
    assert!(panel2.html.contains("providers: github, gitlab"));
    assert!(panel2.html.contains("acme/infra"));
}

#[test]
fn test_ci_per_file_metrics_ingested_as_timeseries() {
    let t = tenant();
    let mut caps = CapabilityBroker::new();
    caps.install_from_manifest(t.clone(), "ci-x", &json!({ "timeseries": true }));
    let ctx = CallContext::new(t.clone(), "ci-x");

    // The recorded `.ah/metrics/*.jsonl` artifact → parsed records.
    let records = parse_metrics_jsonl(METRICS_FIXTURE);
    assert_eq!(records.len(), 4, "four metric records in the artifact");
    assert!(records.iter().any(|r| r.file.as_deref() == Some("src/router.rs")));

    // Ingest into the X2 plugin-namespaced timeseries store, keyed by
    // (plugin, project, file, metric).
    let mut store = TimeseriesStore::new();
    let n = ingest_ci_metrics(&mut store, &caps, &ctx, &records, NOW).expect("ingest");
    assert_eq!(n, 4);

    // Per-file series is queryable BY FILE: src/router.rs has two coverage points
    // over time; src/store.rs has its own single point — they never mix.
    let router_series = ci_metric_series("core", "src/router.rs", "coverage.line");
    let store_series = ci_metric_series("core", "src/store.rs", "coverage.line");
    assert_eq!(store.len(&t, "ci-x", &router_series), 2);
    assert_eq!(store.len(&t, "ci-x", &store_series), 1);

    let res = store
        .query(
            &caps,
            &ctx,
            &TimeseriesQueryParams {
                series: router_series.clone(),
                scope: "global".to_string(),
                id: None,
                from: None,
                to: None,
                rollup: Some("raw".to_string()),
                extra: Default::default(),
            },
        )
        .expect("query per-file series");
    // Two points, ascending by ts; the raw rollup returns the latest (88.1).
    assert_eq!(res.points.len(), 2);
    assert!(res.points[0].ts < res.points[1].ts);
    assert_eq!(res.aggregate, 88.1);

    // The per-file series is isolated: the webui bundle metric is its own series
    // and never mixes into a core coverage query.
    let webui_series = ci_metric_series("webui", "webui/app/dist/index.js", "bundle.bytes");
    assert_eq!(store.len(&t, "ci-x", &webui_series), 1);
    assert_eq!(store.len(&t, "ci-x", "core/src/router.rs/bundle.bytes"), 0);
}

#[test]
fn test_new_forge_added_without_aggregator_change() {
    // (1) The literal, source-level guarantee: the aggregator contains ZERO
    // platform-specific code. It never names a forge — it addresses providers by
    // the registry-supplied id at runtime.
    let src = REPO_STATS_SRC.to_lowercase();
    for platform in ["github", "gitlab", "gitea", "bitbucket", "ci-x"] {
        assert!(
            !src.contains(platform),
            "repo-stats source must not mention `{platform}` — it must be platform-agnostic"
        );
    }

    // (2) Behaviorally: installing an ADDITIONAL forge provider (a brand-new
    // `gitea`, never referenced by repo-stats) surfaces its repo with the SAME
    // aggregator entrypoint and NO change to repo-stats.
    let t = tenant();
    let mut host = base_host();
    let consumer = CallContext::new(t.clone(), "repo-stats");
    let repos = vec![
        RepoRef::new("github", "acme", "core"),
        RepoRef::new("gitea", "acme", "tools"),
    ];

    let before = {
        let forge = host.resolve(&consumer, "forge.provider").unwrap();
        let ci = host.resolve(&consumer, "ci.provider").unwrap();
        repo_stats::compute(&forge, &ci, &repos, NOW).unwrap()
    };
    // Before adding a gitea provider, only github answered; the gitea repo has no
    // provider yet.
    assert_eq!(before.forge_providers, vec!["github".to_string()]);

    // Install a NEW gitea forge provider — reusing the github fixture as its
    // recorded response (its real normalization would differ; the point is the
    // aggregator needs no change).
    host.register_provider(
        CallContext::new(t.clone(), "gitea"),
        ProvideDeclaration {
            interface: ServiceInterface::parse("forge.provider@1.1").unwrap(),
            impl_name: "GiteaForge".into(),
        },
        forge_provider_handler(normalize_github(
            &serde_json::from_str(GITHUB_FIXTURE).unwrap(),
        )),
        Some(Arc::new(|r: &RepoRef| r.provider == "gitea") as SupportsRepo),
    );

    let after = {
        let forge = host.resolve(&consumer, "forge.provider").unwrap();
        let ci = host.resolve(&consumer, "ci.provider").unwrap();
        repo_stats::compute(&forge, &ci, &repos, NOW).unwrap()
    };
    // The new forge now answers for its repo — with NO change to repo-stats.
    assert_eq!(
        after.forge_providers,
        vec!["gitea".to_string(), "github".to_string()]
    );
    assert!(
        after.merged_prs > before.merged_prs,
        "the gitea repo contributes more"
    );
    let panel = render_web_panel(&after);
    assert!(panel.html.contains("acme/tools"));
    assert_eq!(INBOX_CONTRIBUTION, "repo-stats:review-waiting");
}
