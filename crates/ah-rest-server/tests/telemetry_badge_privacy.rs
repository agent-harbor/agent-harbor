// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public-Telemetry-Badges privacy verification.
//!
//! **M2** — `test_telemetry_badge_config_default_off_and_category_redaction`:
//! the server's badge service layer (`ah_rest_server::telemetry_badges`) over
//! the production stores, with nothing mocked: a real migrated SQLite
//! database behind the real [`DatabaseSessionStore`]; a task created by user
//! `alice` through the real `TaskStore`, whose sessions are inserted bound to
//! it exactly as the task handler binds them; recorded events added through
//! `add_session_event` into the durable `session_events` log (built with the
//! executor-side builders of `ah-badge-attribution` and the contract's
//! constructors). The badge config is saved through
//! `save_telemetry_badge_config`, the call `PUT
//! /api/v1/user/telemetry-badge-config` (M4) will make.
//!
//! It proves: an unsaved config is disabled and exposes nothing; enabling with
//! every category on exposes each; turning one flag off masks exactly that
//! category; the rollup is materialized once per 5-minute bucket and a config
//! save invalidates it immediately; another user's session counts nowhere;
//! and the public output carries no fingerprint, commit id or session id.
//!
//! The test log is written under the temporary directory and its path is
//! printed only when an assertion fails.

use ah_analytics::PublicBadgeRollup;
use ah_badge_attribution::{
    CommitStats, Inventory, PullRequestAttribution, RepoFingerprints, commit_event, commit_events,
    commit_patch_id_event, inventory_event, pull_request_event,
};
use ah_domain_types::telemetry_badge::{
    BadgeWindow, TelemetryBadgeConfig, TelemetryBadgeVisibility,
};
use ah_local_db::{
    BadgeUserRollupStore, CreateTaskParams, Database, TaskId, TaskStore, TenantContext,
};
use ah_rest_api_contract::{
    BadgeForgeKind, BadgePullRequestState, CreateTaskRequest, DeepResearchProvider, SessionEvent,
    SessionLlmRequestEvent, SessionStatus, TokenUsage, TokenUsageSource,
};
use ah_rest_server::DeploymentMode;
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
use ah_rest_server::telemetry_badges::{
    BadgeIngest, BadgeIngestOutcome, BadgeOwner, badge_org_inclusions, public_user_badge_rollup,
    record_session_attribution, save_org_badge_opt_out, save_telemetry_badge_config,
    user_badge_rollup,
};
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A 5-minute bucket boundary well after every event below.
const NOW: u64 = 1_800_000_000;
const ALICE: &str = "user-alice";

/// Alice's badge: a user of the installation who is not its local owner, so
/// her badge counts only the sessions of the tasks she created.
fn alice() -> BadgeOwner {
    BadgeOwner::for_user(DeploymentMode::SingleUser, ALICE)
}

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(dir: &Path, name: &str) -> Self {
        let path = dir.join(format!("{name}.log"));
        let file = std::fs::File::create(&path).expect("test log");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write log");
    }

    fn hint(&self) -> String {
        format!(
            "log: {} ({} bytes)",
            self.path.display(),
            std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0)
        )
    }
}

fn request() -> CreateTaskRequest {
    serde_json::from_value(json!({
        "prompt": "badge privacy",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "text", "flavor": "native" },
        "agents": [{
            "agent": { "software": "claude", "version": "latest" },
            "model": "sonnet",
            "count": 1,
        }],
    }))
    .expect("request")
}

fn fingerprints(seed: char) -> RepoFingerprints {
    RepoFingerprints {
        repo: std::iter::repeat_n(seed, 64).collect(),
        project: std::iter::repeat_n('f', 64).collect(),
    }
}

fn commit(id: char, patch: char, lines: (u64, u64)) -> CommitStats {
    CommitStats {
        sha: std::iter::repeat_n(id, 40).collect(),
        parents: vec!["0".repeat(40)],
        authored_at: "2027-01-15T08:00:00Z".to_string(),
        committed_at: 0,
        lines_added: lines.0,
        lines_removed: lines.1,
        doc_lines_delta: 0,
        patch_id_sha256: Some(std::iter::repeat_n(patch, 64).collect()),
        message_digest_sha256: None,
    }
}

/// A commit whose patch id is unavailable (a merge, an empty commit, or one
/// a build before patch ids recorded), with the message digest of `message`
/// when given, as the producers compute it.
fn unpatched(id: char, message: Option<&str>, lines: (u64, u64)) -> CommitStats {
    CommitStats {
        patch_id_sha256: None,
        message_digest_sha256: message.and_then(ah_badge_attribution::commit_message_digest),
        ..commit(id, '0', lines)
    }
}

/// The `SessionGitCommitPatchId` event producers emit after [`commit_event`]'s
/// event for a commit with a patch.
fn patch_id_event(
    session_id: &str,
    fingerprints: &RepoFingerprints,
    commit: &CommitStats,
    at: u64,
) -> SessionEvent {
    commit_patch_id_event(session_id, fingerprints, commit, at).expect("the commit has a patch")
}

fn llm(input: u64, output: u64, cached: u64, at: u64) -> SessionEvent {
    SessionEvent::LlmRequest(SessionLlmRequestEvent {
        model: b"claude-opus".to_vec(),
        message_count: 1,
        response_summary: Vec::new(),
        has_tool_calls: false,
        usage: Some(
            TokenUsage {
                source: TokenUsageSource::ProviderReported,
                input_tokens: Some(input),
                output_tokens: Some(output),
                input_cached_tokens: Some(cached),
                ..TokenUsage::default()
            }
            .into(),
        ),
        serving_credential_account: None,
        is_session_tied: true,
        timestamp: at,
        capture: None,
    })
}

/// A session bound to `task_id` (or to none), inserted as the task handler
/// inserts one, with `events` added to its durable log.
async fn session_with_events(
    store: &DatabaseSessionStore,
    task_id: Option<&str>,
    status: SessionStatus,
    events: impl FnOnce(&str) -> Vec<SessionEvent>,
) -> String {
    let template_id = store.create_session(&request()).await.expect("create").pop().expect("id");
    let mut session = store.get_session(&template_id).await.expect("get").expect("session");
    let session_id = uuid::Uuid::new_v4().to_string();
    session.session.id = session_id.clone();
    session.session.status = status;
    store
        .insert_session(session, task_id.map(str::to_string), None)
        .await
        .expect("insert bound session");
    for event in events(&session_id) {
        store.add_session_event(&session_id, event).await.expect("add event");
    }
    session_id
}

fn everything_on() -> TelemetryBadgeConfig {
    TelemetryBadgeConfig {
        enabled: true,
        handle: Some("alice".to_string()),
        visibility: TelemetryBadgeVisibility {
            expose_project_and_repo_counts: true,
            expose_token_counts: true,
            expose_token_breakdown: true,
            expose_agent_families: true,
            expose_autonomous_sessions: true,
            expose_prevented_halts: true,
            expose_deep_research: true,
            expose_git_throughput: true,
            expose_codebase_totals: true,
        },
        ..TelemetryBadgeConfig::default()
    }
}

/// Which categories a public rollup shows, by the flag that governs each.
fn visible_categories(public: &PublicBadgeRollup) -> Vec<&'static str> {
    let window = public.window(BadgeWindow::Days7);
    let mut shown = Vec::new();
    for (name, present) in [
        (
            "expose_project_and_repo_counts",
            public.active_projects.is_some(),
        ),
        ("expose_token_counts", window.tokens_total.is_some()),
        ("expose_token_breakdown", window.token_breakdown.is_some()),
        ("expose_agent_families", window.agent_families.is_some()),
        (
            "expose_autonomous_sessions",
            window.autonomous_sessions.is_some(),
        ),
        ("expose_prevented_halts", window.prevented_halts.is_some()),
        (
            "expose_deep_research",
            window.deep_research_briefs.is_some(),
        ),
        ("expose_git_throughput", window.git.is_some()),
        ("expose_codebase_totals", public.codebase.is_some()),
    ] {
        if present {
            shown.push(name);
        }
    }
    shown
}

#[tokio::test]
async fn test_telemetry_badge_config_default_off_and_category_redaction() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut log = TestLog::new(
        dir.path(),
        "test_telemetry_badge_config_default_off_and_category_redaction",
    );
    let database = Arc::new(Database::open_in_memory().await.expect("database"));
    let store = DatabaseSessionStore::new(Arc::clone(&database));
    let tenant = TenantContext::default();
    let task_id = "task-badge-alice";
    TaskStore::new(database.pool(), &tenant)
        .create(&CreateTaskParams {
            id: Some(TaskId(task_id.to_string())),
            prompt: "badge privacy".to_string(),
            workspace_path: None,
            created_by_user_id: Some(ALICE.to_string()),
        })
        .await
        .expect("alice's task");

    let at = NOW - 3_600;
    let widgets = fingerprints('a');
    // Alice's first session: two commits, a request, tokens, a recovery, a
    // brief and the repository's inventory (with a reported test count).
    let first = session_with_events(&store, Some(task_id), SessionStatus::Completed, |id| {
        vec![
            commit_event(id, &widgets, &commit('1', 'd', (10, 2)), at),
            patch_id_event(id, &widgets, &commit('1', 'd', (10, 2)), at),
            commit_event(id, &widgets, &commit('2', 'e', (5, 0)), at),
            patch_id_event(id, &widgets, &commit('2', 'e', (5, 0)), at),
            pull_request_event(
                id,
                &PullRequestAttribution {
                    repo_fingerprint: widgets.repo.clone(),
                    forge_kind: BadgeForgeKind::Github,
                    number: 7,
                    head_sha: "2".repeat(40),
                    state: BadgePullRequestState::Opened,
                },
                at,
            ),
            llm(1_000, 200, 50, at),
            SessionEvent::anti_halting_resume_confirmed("i-1", "stall", at),
            SessionEvent::session_deep_research_completed(
                id,
                DeepResearchProvider::ClaudeResearch,
                "b".repeat(64),
                at,
            ),
            inventory_event(
                id,
                &widgets.repo,
                &Inventory {
                    code_loc: 4_000,
                    doc_loc: 300,
                    test_count: Some(120),
                },
                at,
            ),
        ]
    })
    .await;
    // Alice's second session rebased the first commit (new id, same patch)
    // and recorded the second again: nothing new counts.
    let second = session_with_events(&store, Some(task_id), SessionStatus::Running, |id| {
        vec![
            commit_event(id, &widgets, &commit('3', 'd', (10, 2)), at + 60),
            patch_id_event(id, &widgets, &commit('3', 'd', (10, 2)), at + 60),
            commit_event(id, &widgets, &commit('2', 'e', (5, 0)), at + 60),
            patch_id_event(id, &widgets, &commit('2', 'e', (5, 0)), at + 60),
        ]
    })
    .await;
    // Someone else's session (no owning user): counts for nobody.
    let foreign = session_with_events(&store, None, SessionStatus::Completed, |id| {
        vec![
            commit_event(id, &fingerprints('c'), &commit('9', 'c', (999, 999)), at),
            patch_id_event(id, &fingerprints('c'), &commit('9', 'c', (999, 999)), at),
            llm(77_777, 0, 0, at),
        ]
    })
    .await;
    log.line(format!(
        "sessions: first={first} second={second} foreign={foreign}"
    ));

    // ── default off: nothing is exposed, nothing is even computed ──
    assert_eq!(
        public_user_badge_rollup(&database, &store, &alice(), NOW)
            .await
            .expect("public"),
        None,
        "an unsaved config is disabled; {}",
        log.hint()
    );
    let rollups = BadgeUserRollupStore::new(database.pool());
    assert_eq!(
        rollups.get(ALICE).await.expect("get"),
        None,
        "a disabled badge materializes nothing"
    );

    // ── the unredacted rollup ──
    let rollup = user_badge_rollup(&database, &store, &alice(), NOW + 10).await.expect("rollup");
    log.line(format!("rollup: {rollup:#?}"));
    let week = rollup.window(BadgeWindow::Days7);
    assert_eq!(
        week.git.commits,
        2,
        "the rebased commit counted once; {}",
        log.hint()
    );
    assert_eq!((week.git.lines_added, week.git.lines_removed), (15, 2));
    assert_eq!(week.git.pull_requests_opened, 1);
    assert_eq!(
        (week.tokens.input, week.tokens.output, week.tokens.cached),
        (1_000, 200, 50)
    );
    assert_eq!(week.agent_families, vec!["Claude Code".to_string()]);
    assert_eq!(week.autonomous_sessions, 2, "one completed, one running");
    assert_eq!(week.prevented_halts, 1);
    assert_eq!(week.deep_research_briefs, 1);
    assert_eq!(rollup.codebase.code_loc, 4_000);
    assert_eq!(
        rollup.codebase.tests.map(|t| (t.count, t.partial)),
        Some((120, false))
    );
    assert_eq!((rollup.active_repos, rollup.active_projects), (1, 1));
    assert_eq!(rollup.evaluated_at, NOW, "evaluated at the bucket start");
    let stored = rollups.get(ALICE).await.expect("get").expect("materialized");
    assert_eq!((stored.bucket_start, stored.config_revision), (NOW, 0));

    // ── materialized per bucket, invalidated by a config save ──
    store
        .add_session_event(&second, llm(5, 0, 0, at + 120))
        .await
        .expect("late event");
    let cached = user_badge_rollup(&database, &store, &alice(), NOW + 200).await.expect("cached");
    assert_eq!(
        cached, rollup,
        "the same bucket is served from the materialized row"
    );
    let revision = save_telemetry_badge_config(&database, ALICE, &everything_on())
        .await
        .expect("save");
    assert_eq!(revision, 1);
    assert_eq!(
        rollups.get(ALICE).await.expect("get"),
        None,
        "the save invalidated it at once"
    );
    let fresh = user_badge_rollup(&database, &store, &alice(), NOW + 210).await.expect("fresh");
    assert_eq!(
        fresh.window(BadgeWindow::Days7).tokens.input,
        1_005,
        "recomputed after the save"
    );

    // ── everything on: every category is exposed ──
    let public = public_user_badge_rollup(&database, &store, &alice(), NOW + 220)
        .await
        .expect("public")
        .expect("enabled");
    let all_flags = visible_categories(&public);
    assert_eq!(all_flags.len(), 9, "every category; {}", log.hint());
    let json = serde_json::to_string(&public).expect("json");
    log.line(format!("public: {json}"));
    for secret in [
        widgets.repo.as_str(),
        widgets.project.as_str(),
        &"1".repeat(40),
        &"3".repeat(40),
        first.as_str(),
        second.as_str(),
        foreign.as_str(),
        ALICE,
    ] {
        assert!(
            !json.contains(secret),
            "the public rollup leaks {secret}; {}",
            log.hint()
        );
    }

    // ── each flag off alone masks exactly its category ──
    type Clear = fn(&mut TelemetryBadgeVisibility);
    let flags: [(&str, Clear); 9] = [
        ("expose_project_and_repo_counts", |v| {
            v.expose_project_and_repo_counts = false
        }),
        ("expose_token_counts", |v| v.expose_token_counts = false),
        ("expose_token_breakdown", |v| {
            v.expose_token_breakdown = false
        }),
        ("expose_agent_families", |v| v.expose_agent_families = false),
        ("expose_autonomous_sessions", |v| {
            v.expose_autonomous_sessions = false
        }),
        ("expose_prevented_halts", |v| {
            v.expose_prevented_halts = false
        }),
        ("expose_deep_research", |v| v.expose_deep_research = false),
        ("expose_git_throughput", |v| v.expose_git_throughput = false),
        ("expose_codebase_totals", |v| {
            v.expose_codebase_totals = false
        }),
    ];
    for (flag, clear) in flags {
        let mut config = everything_on();
        clear(&mut config.visibility);
        save_telemetry_badge_config(&database, ALICE, &config).await.expect("save");
        let public = public_user_badge_rollup(&database, &store, &alice(), NOW + 230)
            .await
            .expect("public")
            .expect("still enabled");
        let mut expected: Vec<&str> = all_flags.iter().copied().filter(|f| *f != flag).collect();
        // The token split sums to the total, so hiding the total hides it too.
        if flag == "expose_token_counts" {
            expected.retain(|f| *f != "expose_token_breakdown");
        }
        assert_eq!(
            visible_categories(&public),
            expected,
            "turning {flag} off; {}",
            log.hint()
        );
        // The categories still shown keep their numbers.
        if flag != "expose_git_throughput" {
            assert_eq!(public.days_7.git.map(|git| git.commits), Some(2), "{flag}");
        }
    }

    // ── disabling again hides everything ──
    save_telemetry_badge_config(
        &database,
        ALICE,
        &TelemetryBadgeConfig {
            enabled: false,
            ..everything_on()
        },
    )
    .await
    .expect("disable");
    assert_eq!(
        public_user_badge_rollup(&database, &store, &alice(), NOW + 240)
            .await
            .expect("public"),
        None
    );
}

/// The message rule end to end (`specs/Public-Telemetry-Badges.md` §
/// "Commit & PR Deduplication Ledger", "Commits without a patch id"), over
/// the production stores and real recorded events of alice's sessions:
///
/// * a legacy commit without a patch id or message digest (a build before
///   both recorded it) and its rebased re-creation, which carries the
///   message digest but no patch id, count twice until a later session
///   re-observes the legacy commit with its digest; from the next bucket on
///   they count once, at the legacy observation, with its lines;
/// * the same message 15 days apart in the same repository counts twice,
///   and in another repository it is another commit;
/// * no message digest reaches the materialized rollup or the public
///   rollup.
#[tokio::test]
async fn legacy_commits_without_a_patch_id_count_once_by_message() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut log = TestLog::new(
        dir.path(),
        "legacy_commits_without_a_patch_id_count_once_by_message",
    );
    let database = Arc::new(Database::open_in_memory().await.expect("database"));
    let store = DatabaseSessionStore::new(Arc::clone(&database));
    let task_id = "task-badge-messages";
    TaskStore::new(database.pool(), &TenantContext::default())
        .create(&CreateTaskParams {
            id: Some(TaskId(task_id.to_string())),
            prompt: "badge messages".to_string(),
            workspace_path: None,
            created_by_user_id: Some(ALICE.to_string()),
        })
        .await
        .expect("alice's task");
    let day = 86_400;
    let widgets = fingerprints('a');
    let gadgets = fingerprints('b');
    let merge_message = "Merge branch 'feature' into dev\n\nResolves the parser conflict.\n";
    let wip = "wip";
    let digests: Vec<String> = [merge_message, wip]
        .into_iter()
        .filter_map(ah_badge_attribution::commit_message_digest)
        .collect();

    // A build before patch ids and message digests: the commit event alone.
    session_with_events(&store, Some(task_id), SessionStatus::Completed, |id| {
        vec![commit_event(
            id,
            &widgets,
            &unpatched('1', None, (4, 1)),
            NOW - 20 * day,
        )]
    })
    .await;
    // Its re-creation by a rebase, 2 days later: no patch id, the digest of
    // the same message (CRLF line endings, as some tools write it). And
    // "wip" twice, 15 days apart, in one repository, and once in another.
    session_with_events(&store, Some(task_id), SessionStatus::Completed, |id| {
        let crlf = merge_message.replace('\n', "\r\n");
        [
            (
                &widgets,
                unpatched('2', Some(&crlf), (9, 9)),
                NOW - 18 * day,
            ),
            (&widgets, unpatched('3', Some(wip), (1, 0)), NOW - 40 * day),
            (&widgets, unpatched('4', Some(wip), (1, 0)), NOW - 25 * day),
            (&gadgets, unpatched('5', Some(wip), (1, 0)), NOW - 40 * day),
        ]
        .into_iter()
        .flat_map(|(repo, commit, at)| commit_events(id, repo, &commit, at))
        .collect()
    })
    .await;
    let before = user_badge_rollup(&database, &store, &alice(), NOW).await.expect("rollup");
    log.line(format!("before re-observation: {before:#?}"));

    // A later session re-observes the legacy commit, with its digest.
    session_with_events(&store, Some(task_id), SessionStatus::Completed, |id| {
        commit_events(
            id,
            &widgets,
            &unpatched('1', Some(merge_message), (4, 1)),
            NOW - 3_600,
        )
    })
    .await;
    let after = user_badge_rollup(&database, &store, &alice(), NOW + 300).await.expect("rollup");
    log.line(format!("after re-observation: {after:#?}"));
    let materialized = BadgeUserRollupStore::new(database.pool())
        .get(ALICE)
        .await
        .expect("get")
        .expect("materialized");
    save_telemetry_badge_config(&database, ALICE, &everything_on())
        .await
        .expect("enable");
    let public = public_user_badge_rollup(&database, &store, &alice(), NOW + 600)
        .await
        .expect("public")
        .expect("enabled");
    let public_json = serde_json::to_string(&public).expect("json");

    assert_eq!(
        before.days_90.git.commits,
        5,
        "the legacy row has no digest yet, so each row counts; {}",
        log.hint()
    );
    let quarter = &after.days_90.git;
    assert_eq!(
        quarter.commits,
        4,
        "the legacy commit and its rebase count once; \"wip\" 15 days apart twice, \
         in another repository once more; {}",
        log.hint()
    );
    assert_eq!(
        (quarter.lines_added, quarter.lines_removed),
        (4 + 1 + 1 + 1, 1),
        "the merged commit keeps the legacy observation's lines; {}",
        log.hint()
    );
    let week = &after.days_7.git;
    assert_eq!(
        week.commits, 0,
        "counted at the legacy observation, 20 days ago, not at the re-observation"
    );
    for digest in &digests {
        assert!(
            !materialized.rollup.contains(digest.as_str()),
            "{}",
            log.hint()
        );
        assert!(!public_json.contains(digest.as_str()), "{}", log.hint());
    }
    assert_eq!(public.days_90.git.map(|git| git.commits), Some(4));
}

/// `GET /api/v1/analytics` replays the badge derivations (M2 registers them):
/// over the real bound server (`RestHarness`, single-user SQLite), a session's
/// attributed commits, lines and briefs appear as its session-tier counters,
/// deduplicated within the session, and a frame attributed to another
/// session does not.
#[tokio::test]
async fn analytics_endpoint_counts_a_session_s_badge_attribution() {
    use ah_rest_server::test_harness::rest_harness::RestHarness;
    use ah_rest_server::test_harness::test_controller::TestTaskController;

    let dir = tempfile::tempdir().expect("tempdir");
    let mut log = TestLog::new(
        dir.path(),
        "analytics_endpoint_counts_a_session_s_badge_attribution",
    );
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let store = harness.session_store.as_ref();
    let widgets = fingerprints('a');
    let at = NOW - 60;
    let session_id = session_with_events(store, None, SessionStatus::Completed, |id| {
        vec![
            commit_event(id, &widgets, &commit('1', 'd', (10, 2)), at),
            patch_id_event(id, &widgets, &commit('1', 'd', (10, 2)), at),
            // The command trace and the finalization both recorded it.
            commit_event(id, &widgets, &commit('1', 'd', (10, 2)), at + 1),
            patch_id_event(id, &widgets, &commit('1', 'd', (10, 2)), at + 1),
            commit_event("another-session", &widgets, &commit('2', 'e', (99, 99)), at),
            patch_id_event("another-session", &widgets, &commit('2', 'e', (99, 99)), at),
            SessionEvent::session_deep_research_completed(
                id,
                DeepResearchProvider::Perplexity,
                "b".repeat(64),
                at,
            ),
        ]
    })
    .await;
    let response = reqwest::Client::new()
        .get(format!("{}/api/v1/analytics", harness.rest_url))
        .query(&[("scope", "session"), ("id", session_id.as_str())])
        .send()
        .await
        .expect("request");
    assert!(
        response.status().is_success(),
        "status {}",
        response.status()
    );
    let body: serde_json::Value = response.json().await.expect("json");
    log.line(format!("analytics: {body:#}"));
    let counter = |metric: &str| -> u64 {
        body["counters"]
            .as_array()
            .expect("counters")
            .iter()
            .filter(|c| c["metric"] == metric)
            .filter_map(|c| c["value"].as_u64())
            .sum()
    };
    assert_eq!(
        counter("session_commits"),
        1,
        "once per session; {}",
        log.hint()
    );
    assert_eq!(counter("lines_added"), 10, "{}", log.hint());
    assert_eq!(counter("lines_removed"), 2, "{}", log.hint());
    assert_eq!(counter("deep_research_briefs"), 1, "{}", log.hint());
    harness.shutdown();
}

/// Move `session_id` (and its task) into organization `org`, as a session of
/// that organization's tenant is stored.
async fn move_to_org(database: &Database, session_id: &str, task_id: &str, org: &str) {
    for (table, id) in [("sessions", session_id), ("tasks", task_id)] {
        let sql = ah_local_db::dialect::portable(
            database.pool(),
            &format!("UPDATE {table} SET org_id = ? WHERE id = ?"),
        )
        .await
        .expect("portable");
        sqlx::query(&sql)
            .bind(org)
            .bind(id)
            .execute(database.pool())
            .await
            .expect("move to org");
    }
}

/// Create a task with `creator` (or none) and return its id.
async fn task_of(database: &Database, task_id: &str, creator: Option<&str>) -> String {
    TaskStore::new(database.pool(), &TenantContext::default())
        .create(&CreateTaskParams {
            id: Some(TaskId(task_id.to_string())),
            prompt: "badge scope".to_string(),
            workspace_path: None,
            created_by_user_id: creator.map(str::to_string),
        })
        .await
        .expect("task");
    task_id.to_string()
}

/// **M2 follow-up** — whose sessions a badge counts, and which
/// organizations feed it (`specs/Public-Telemetry-Badges.md` §2 "Who the
/// user is" and § "Badge Scope Across Organizations"), over the production
/// stores and real recorded events, nothing mocked:
///
/// - the local owner of a single-user installation (the deployment owner the
///   CLI and WebUI sign in as) owns the sessions of tasks with no recorded
///   creator; another user does not, and a multi-tenant request without a
///   user has no badge;
/// - a user's badge spans every organization their sessions ran in;
/// - an organization's opt-out removes its sessions (tokens, commits) from
///   every badge and invalidates the materialized rollups at once, while a
///   commit that a feeding organization's session also observed keeps
///   counting;
/// - a user's hidden organizations are removed from their badge, and saving
///   them invalidates the rollup;
/// - the included-organizations list shows each organization's state, and no
///   organization id reaches the public rollup;
/// - an opt-out that commits while a rollup is being computed does not leave
///   that rollup materialized (a SQLite trigger reproduces the interleaving).
#[tokio::test]
async fn badge_scope_local_owner_org_opt_out_and_hidden_orgs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut log = TestLog::new(
        dir.path(),
        "badge_scope_local_owner_org_opt_out_and_hidden_orgs",
    );
    let database = Arc::new(Database::open_in_memory().await.expect("database"));
    let store = DatabaseSessionStore::new(Arc::clone(&database));
    let at = NOW - 3_600;
    let widgets = fingerprints('a');

    // ── the local owner of a single-user installation ──
    let unattributed = task_of(&database, "task-unattributed", None).await;
    let local_session = session_with_events(
        &store,
        Some(&unattributed),
        SessionStatus::Completed,
        |id| {
            vec![
                commit_event(id, &widgets, &commit('7', '7', (3, 1)), at),
                patch_id_event(id, &widgets, &commit('7', '7', (3, 1)), at),
                llm(42, 0, 0, at),
            ]
        },
    )
    .await;
    let owner = BadgeOwner::for_principal(DeploymentMode::SingleUser, None)
        .expect("a single-user installation always has its owner");
    assert!(owner.owns_unattributed_sessions);
    assert_eq!(
        BadgeOwner::for_principal(DeploymentMode::SingleUser, Some(&owner.user_id)),
        Some(owner.clone()),
        "the CLI's `ah login` session names the same owner"
    );
    assert_eq!(
        BadgeOwner::for_principal(DeploymentMode::MultiTenant, None),
        None,
        "a multi-tenant request without a user has no badge"
    );
    let local = user_badge_rollup(&database, &store, &owner, NOW).await.expect("owner rollup");
    log.line(format!("local owner {local_session}: {local:#?}"));
    let week = local.window(BadgeWindow::Days7);
    assert_eq!(
        (week.git.commits, week.tokens.input),
        (1, 42),
        "the unattributed session is the local owner's; {}",
        log.hint()
    );
    let not_owner = user_badge_rollup(&database, &store, &alice(), NOW).await.expect("alice");
    assert_eq!(
        not_owner.window(BadgeWindow::Days7).tokens.input,
        0,
        "another user does not own unattributed sessions"
    );

    // ── one user across three organizations ──
    let (org_a, org_b) = (
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    let task_a = task_of(&database, "task-alice-a", Some(ALICE)).await;
    let task_b = task_of(&database, "task-alice-b", Some(ALICE)).await;
    // Org A: commits 1 and 3, 100 input tokens. Org B: commit 2, commit 1
    // again (the same commit observed there too), 50 input tokens.
    let in_a = session_with_events(&store, Some(&task_a), SessionStatus::Completed, |id| {
        vec![
            commit_event(id, &widgets, &commit('1', 'd', (10, 0)), at),
            patch_id_event(id, &widgets, &commit('1', 'd', (10, 0)), at),
            commit_event(id, &widgets, &commit('3', 'f', (1, 0)), at),
            patch_id_event(id, &widgets, &commit('3', 'f', (1, 0)), at),
            llm(100, 0, 0, at),
        ]
    })
    .await;
    move_to_org(&database, &in_a, &task_a, &org_a).await;
    let in_b = session_with_events(&store, Some(&task_b), SessionStatus::Completed, |id| {
        vec![
            commit_event(id, &widgets, &commit('2', 'e', (5, 0)), at + 60),
            patch_id_event(id, &widgets, &commit('2', 'e', (5, 0)), at + 60),
            commit_event(id, &widgets, &commit('1', 'd', (10, 0)), at + 60),
            patch_id_event(id, &widgets, &commit('1', 'd', (10, 0)), at + 60),
            llm(50, 0, 0, at + 60),
        ]
    })
    .await;
    move_to_org(&database, &in_b, &task_b, &org_b).await;
    let bucket = NOW + 300;
    let everything = user_badge_rollup(&database, &store, &alice(), bucket).await.expect("all");
    let week = everything.window(BadgeWindow::Days7);
    log.line(format!("every organization: {week:#?}"));
    assert_eq!(
        (week.git.commits, week.git.lines_added, week.tokens.input),
        (3, 16, 150),
        "every organization feeds the badge, commit 1 once; {}",
        log.hint()
    );

    // ── org A opts out: invalidated at once; its sessions feed nothing, but
    // commit 1, which org B's session also observed, still counts ──
    let rollups = BadgeUserRollupStore::new(database.pool());
    assert!(rollups.get(ALICE).await.expect("get").is_some());
    save_org_badge_opt_out(&database, &org_a, true).await.expect("opt out");
    assert_eq!(
        rollups.get(ALICE).await.expect("get"),
        None,
        "the opt-out invalidated the materialized rollup"
    );
    let opted_out =
        user_badge_rollup(&database, &store, &alice(), bucket).await.expect("opted out");
    let week = opted_out.window(BadgeWindow::Days7);
    log.line(format!("org A opted out: {week:#?}"));
    assert_eq!(
        (week.git.commits, week.git.lines_added, week.tokens.input),
        (2, 15, 50),
        "org A's tokens and its own commit 3 are gone; commit 1 counts through org B; {}",
        log.hint()
    );
    let listed = badge_org_inclusions(&database, &alice()).await.expect("inclusions");
    log.line(format!("inclusions (A opted out): {listed:#?}"));
    let state = |org: &str| {
        listed
            .iter()
            .find(|entry| entry.org_id == org)
            .map(|entry| (entry.opted_out, entry.hidden, entry.included()))
    };
    assert_eq!(state(&org_a), Some((true, false, false)));
    assert_eq!(state(&org_b), Some((false, false, true)));

    // ── org A back in; alice hides org B: invalidated by the save ──
    save_org_badge_opt_out(&database, &org_a, false).await.expect("opt back in");
    let _ = user_badge_rollup(&database, &store, &alice(), bucket)
        .await
        .expect("rematerialize");
    let hide_b = TelemetryBadgeConfig {
        hidden_org_ids: vec![org_b.clone()],
        ..everything_on()
    };
    save_telemetry_badge_config(&database, ALICE, &hide_b).await.expect("hide B");
    assert_eq!(
        rollups.get(ALICE).await.expect("get"),
        None,
        "the save invalidated it"
    );
    let hidden = user_badge_rollup(&database, &store, &alice(), bucket).await.expect("hidden");
    let week = hidden.window(BadgeWindow::Days7);
    log.line(format!("org B hidden: {week:#?}"));
    assert_eq!(
        (week.git.commits, week.git.lines_added, week.tokens.input),
        (2, 11, 100),
        "org B's tokens and its own commit 2 are gone; commit 1 counts through org A; {}",
        log.hint()
    );
    let listed = badge_org_inclusions(&database, &alice()).await.expect("inclusions");
    log.line(format!("inclusions (B hidden): {listed:#?}"));
    assert!(listed.iter().any(|e| e.org_id == org_b && e.hidden && !e.included()));
    assert!(listed.iter().any(|e| e.org_id == org_a && e.included()));

    // ── no organization id in the public output ──
    let public = public_user_badge_rollup(&database, &store, &alice(), bucket)
        .await
        .expect("public")
        .expect("enabled");
    let json = serde_json::to_string(&public).expect("json");
    for secret in [org_a.as_str(), org_b.as_str()] {
        assert!(
            !json.contains(secret),
            "the public rollup leaks an organization id"
        );
    }

    // ── an opt-out that commits while a rollup is being computed ──
    // The opt-out's own delete has then already run, so the rollup stored
    // after it was computed under the old setting. A trigger stands in for
    // that interleaving deterministically: it opts org A out the moment the
    // rollup row is written, without deleting anything (the delete is the
    // part that already ran). A real database, a real trigger; nothing in
    // the service is replaced.
    rollups.invalidate(ALICE).await.expect("start from no rollup");
    sqlx::raw_sql(&format!(
        "CREATE TRIGGER opt_out_during_materialization AFTER INSERT ON badge_user_rollups \
         BEGIN UPDATE org_telemetry_badge_settings SET badges_opt_out = 1 \
         WHERE org_id = '{org_a}'; END"
    ))
    .execute(database.pool())
    .await
    .expect("install the interleaving trigger");
    let raced = user_badge_rollup(&database, &store, &alice(), bucket).await.expect("raced");
    log.line(format!(
        "served while the opt-out landed: {:#?}",
        raced.window(BadgeWindow::Days7)
    ));
    sqlx::raw_sql("DROP TRIGGER opt_out_during_materialization")
        .execute(database.pool())
        .await
        .expect("drop the trigger");
    // The rollup computed under the old opt-out is neither served nor kept
    // (M7): the materialization computed again under the new one, and a row
    // it stored is that rollup.
    assert_eq!(
        (
            raced.window(BadgeWindow::Days7).git.commits,
            raced.window(BadgeWindow::Days7).tokens.input
        ),
        (0, 0),
        "the response excludes org A, which opted out before it was served; {}",
        log.hint()
    );
    if let Some(row) = rollups.get(ALICE).await.expect("get") {
        let stored: ah_analytics::UserBadgeRollup =
            serde_json::from_str(&row.rollup).expect("stored rollup parses");
        assert_eq!(
            stored,
            raced,
            "a rollup computed under the old opt-out must not stay materialized; {}",
            log.hint()
        );
    }
    let after = user_badge_rollup(&database, &store, &alice(), bucket).await.expect("after");
    let week = after.window(BadgeWindow::Days7);
    log.line(format!("org A opted out, org B hidden: {week:#?}"));
    assert_eq!(
        (week.git.commits, week.tokens.input),
        (0, 0),
        "with org A opted out and org B hidden nothing feeds the badge; {}",
        log.hint()
    );
}

/// One public response, for the privacy checks.
struct PublicResponse {
    status: u16,
    /// Every header but the per-request ones (`date`, `x-request-id`), sorted.
    headers: Vec<(String, String)>,
    body: String,
}

async fn fetch_public(http: &reqwest::Client, url: &str) -> PublicResponse {
    let response = http.get(url).send().await.expect("public get");
    let status = response.status().as_u16();
    let mut headers: Vec<(String, String)> = response
        .headers()
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "date" | "x-request-id"))
        .map(|(name, value)| {
            (
                name.as_str().to_string(),
                value.to_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    headers.sort();
    PublicResponse {
        status,
        headers,
        body: response.text().await.expect("body"),
    }
}

/// **M4** — over the real bound server (in-memory SQLite, the real routes;
/// nothing mocked), a badge seeded with a session in a repository whose name,
/// commit ids, patch id, message digest, prompt and session id are all known
/// shows none of them, nor their fingerprints, nor any organization id, in
/// any public SVG or JSON body or response header; the organization ids the
/// owner's own settings list carry stay there. A disabled badge, a handle
/// nobody holds and a malformed handle get byte-identical 404 bodies with
/// identical headers, on both public routes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_public_telemetry_svg_never_leaks_private_names_or_disabled_handles() {
    use ah_badge_attribution::RepoIdentity;
    use ah_local_db::DEFAULT_TENANT_ID;
    use ah_rest_api_contract::telemetry_badge::TelemetryBadgeConfigResponse;
    use ah_rest_server::Server;
    use ah_rest_server::config::ServerConfig;
    use ah_rest_server::dependencies::DefaultServerDependencies;

    let dir = tempfile::tempdir().expect("tempdir");
    let mut log = TestLog::new(
        dir.path(),
        "test_public_telemetry_svg_never_leaks_private_names_or_disabled_handles",
    );
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone())
        .await
        .expect("dependencies")
        .into_state();

    // The private names: a repository, its commits and their message, the
    // prompt, and an organization alice hides.
    let remote = "github.com/acme-private/secret-widgets";
    let identity = RepoIdentity::Remote(remote.to_string());
    let widgets = RepoFingerprints {
        repo: identity.repo_fingerprint(),
        project: identity.project_fingerprint(),
    };
    let prompt = "PROMPT-classified rewrite of secret-widgets for acme-private";
    let message = "secret-widgets: rotate the acme-private signing keys";
    let hidden_org = "org-hidden-7f3a9c";
    let task_id = format!("task-{}", uuid::Uuid::new_v4());
    TaskStore::new(state.db.pool(), &TenantContext::default())
        .create(&CreateTaskParams {
            id: Some(TaskId(task_id.clone())),
            prompt: prompt.to_string(),
            workspace_path: None,
            created_by_user_id: Some(ALICE.to_string()),
        })
        .await
        .expect("alice's task");
    let store = DatabaseSessionStore::new(Arc::clone(&state.db));
    let at = ah_badge_attribution::unix_now() - 600;
    let first = CommitStats {
        sha: "c0ffee1234567890abcdef1234567890abcdef12".to_string(),
        message_digest_sha256: ah_badge_attribution::commit_message_digest(message),
        ..commit('1', 'd', (40, 4))
    };
    let second = CommitStats {
        sha: "deadbeef00112233445566778899aabbccddeeff".to_string(),
        ..commit('2', 'e', (9, 1))
    };
    let session_id = session_with_events(&store, Some(&task_id), SessionStatus::Completed, |id| {
        let mut events = commit_events(id, &widgets, &first, at);
        events.extend(commit_events(id, &widgets, &second, at));
        events.push(pull_request_event(
            id,
            &PullRequestAttribution {
                repo_fingerprint: widgets.repo.clone(),
                forge_kind: BadgeForgeKind::Github,
                number: 4242,
                head_sha: second.sha.clone(),
                state: BadgePullRequestState::Opened,
            },
            at,
        ));
        events.push(llm(5_000, 700, 100, at));
        events.push(inventory_event(
            id,
            &widgets.repo,
            &Inventory {
                code_loc: 12_000,
                doc_loc: 900,
                test_count: None,
            },
            at,
        ));
        events
    })
    .await;
    let mut private: Vec<String> = [
        "acme-private",
        "secret-widgets",
        "PROMPT-classified",
        "rotate the",
        hidden_org,
        DEFAULT_TENANT_ID,
        ALICE,
        "user-bob",
    ]
    .map(String::from)
    .to_vec();
    private.extend([
        widgets.repo.clone(),
        widgets.project.clone(),
        first.sha.clone(),
        second.sha.clone(),
        first.patch_id_sha256.clone().expect("patch id"),
        second.patch_id_sha256.clone().expect("patch id"),
        first.message_digest_sha256.clone().expect("message digest"),
        session_id.clone(),
        task_id.clone(),
    ]);
    log.line(format!("session {session_id}, task {task_id}"));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let http = reqwest::Client::new();
    let put = |user: &'static str, body: serde_json::Value| {
        let http = http.clone();
        let url = format!("{base}/api/v1/user/telemetry-badge-config");
        async move {
            let response =
                http.put(url).header("X-User-Id", user).json(&body).send().await.expect("put");
            (
                response.status().as_u16(),
                response.text().await.expect("body"),
            )
        }
    };
    let mut everything = serde_json::to_value(everything_on()).expect("config json");
    everything["hidden_org_ids"] = json!([hidden_org]);
    let (status, body) = put(ALICE, everything).await;
    log.line(format!("alice put: {status} {body}"));
    assert_eq!(status, 200, "{}", log.hint());
    let settings: TelemetryBadgeConfigResponse = serde_json::from_str(&body).expect("settings");
    // The owner's own list carries the organization ids.
    let listed: Vec<(&str, bool, bool)> = settings
        .organizations
        .iter()
        .map(|org| (org.org_id.as_str(), org.included, org.hidden))
        .collect();
    assert_eq!(
        listed,
        [(DEFAULT_TENANT_ID, true, false), (hidden_org, false, true)],
        "{}",
        log.hint()
    );
    // Bob keeps his badge disabled under a handle he holds.
    let (status, _) = put(
        "user-bob",
        json!({ "enabled": false, "handle": "bob", "visibility": everything_on().visibility }),
    )
    .await;
    assert_eq!(status, 200);

    // Every public rendering of alice's badge.
    let mut public = Vec::new();
    for query in [
        "",
        "?theme=light",
        "?window=30d",
        "?window=90d&compact=true",
        "?window=7d&theme=light&compact=true",
    ] {
        public.push(
            fetch_public(
                &http,
                &format!("{base}/badges/users/alice/telemetry.svg{query}"),
            )
            .await,
        );
    }
    public.push(
        fetch_public(
            &http,
            &format!("{base}/api/v1/users/alice/telemetry-badge.json"),
        )
        .await,
    );
    for response in &public {
        log.line(format!(
            "{} {:?}\n{}",
            response.status, response.headers, response.body
        ));
        assert_eq!(response.status, 200, "{}", log.hint());
        assert!(response.body.contains("2 commits") || response.body.contains("\"commits\":2"));
        let headers = format!("{:?}", response.headers);
        for secret in &private {
            assert!(
                !response.body.contains(secret.as_str()),
                "{secret} in a body; {}",
                log.hint()
            );
            assert!(
                !headers.contains(secret.as_str()),
                "{secret} in a header; {}",
                log.hint()
            );
        }
    }

    // Unavailable badges are indistinguishable.
    for (path, kind) in [
        ("/badges/users/{}/telemetry.svg", "svg"),
        ("/api/v1/users/{}/telemetry-badge.json", "json"),
    ] {
        let mut answers = Vec::new();
        for handle in ["bob", "nobody-holds-this", "bad.handle", "-x", "BOB"] {
            answers
                .push(fetch_public(&http, &format!("{base}{}", path.replace("{}", handle))).await);
        }
        for answer in &answers {
            log.line(format!(
                "{kind}: {} {:?} {}",
                answer.status, answer.headers, answer.body
            ));
            assert_eq!(answer.status, 404, "{}", log.hint());
            assert_eq!(
                (&answer.headers, &answer.body),
                (&answers[0].headers, &answers[0].body),
                "a disabled, unknown and malformed handle answer alike; {}",
                log.hint()
            );
            assert!(!answer.headers.iter().any(|(name, _)| name == "etag"));
        }
        if kind == "svg" {
            assert!(answers[0].body.contains("Telemetry badge unavailable"));
        }
    }
    serve.abort();
}

/// Apply the policy change `change` (one SQL statement, written so that it
/// changes something only the first time it runs, as one administrator or
/// owner action does) the moment a rollup row is written, without deleting anything, then compute `alice`'s rollup.
/// The change's own delete of the materialized rollups is the part that
/// already ran, so this is a materialization that read the policy before the
/// change committed and stores its rollup after it: the interleaving
/// `test_badge_opt_out_between_read_and_store_is_not_served` needs, made
/// deterministic by a real SQLite trigger. Nothing in the service is
/// replaced.
async fn rollup_with_change_landing_mid_materialization(
    database: &Database,
    store: &DatabaseSessionStore,
    change: &str,
    bucket: u64,
) -> ah_analytics::UserBadgeRollup {
    sqlx::raw_sql(&format!(
        "CREATE TRIGGER policy_change_mid_materialization AFTER INSERT ON badge_user_rollups \
         BEGIN {change}; END"
    ))
    .execute(database.pool())
    .await
    .expect("install the interleaving trigger");
    let served = user_badge_rollup(database, store, &alice(), bucket).await;
    sqlx::raw_sql("DROP TRIGGER policy_change_mid_materialization")
        .execute(database.pool())
        .await
        .expect("drop the trigger");
    served.expect("rollup")
}

/// **M7** — `specs/Public-Telemetry-Badges.md` § "Badge Scope Across
/// Organizations": a materialization that finds the opt-outs moved after
/// storing its rollup deletes the row and computes again, and never answers
/// with what it computed under the old setting, since a public cache may keep
/// that answer for 65 minutes. Over the production stores and real recorded
/// events, nothing mocked; the interleaving is a SQLite trigger
/// ([`rollup_with_change_landing_mid_materialization`]). The same holds for
/// the owner hiding the organization ("after an opt-out or a hide, the origin
/// serves no badge computed before it").
///
/// Control: with no change during the materialization, the computed rollup
/// is both served and stored.
#[tokio::test]
async fn test_badge_opt_out_between_read_and_store_is_not_served() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut log = TestLog::new(
        dir.path(),
        "test_badge_opt_out_between_read_and_store_is_not_served",
    );
    let database = Arc::new(Database::open_in_memory().await.expect("database"));
    let store = DatabaseSessionStore::new(Arc::clone(&database));
    let at = NOW - 3_600;
    let widgets = fingerprints('a');
    let org_a = uuid::Uuid::new_v4().to_string();
    let task_a = task_of(&database, "task-alice-a", Some(ALICE)).await;
    let in_a = session_with_events(&store, Some(&task_a), SessionStatus::Completed, |id| {
        vec![
            commit_event(id, &widgets, &commit('1', 'd', (10, 0)), at),
            patch_id_event(id, &widgets, &commit('1', 'd', (10, 0)), at),
            llm(100, 0, 0, at),
        ]
    })
    .await;
    move_to_org(&database, &in_a, &task_a, &org_a).await;
    // Org A has a settings row and takes part.
    save_org_badge_opt_out(&database, &org_a, false)
        .await
        .expect("org A takes part");
    let rollups = BadgeUserRollupStore::new(database.pool());
    let stored_rollup = |row: Option<ah_local_db::MaterializedBadgeRollup>| {
        row.map(|row| {
            serde_json::from_str::<ah_analytics::UserBadgeRollup>(&row.rollup)
                .expect("stored rollup parses")
        })
    };

    // ── control: nothing changes during the materialization ──
    let bucket = NOW;
    let served = user_badge_rollup(&database, &store, &alice(), bucket).await.expect("control");
    let week = served.window(BadgeWindow::Days7);
    log.line(format!("control, served: {week:#?}"));
    assert_eq!(
        (week.git.commits, week.tokens.input),
        (1, 100),
        "org A takes part, so its session counts; {}",
        log.hint()
    );
    assert_eq!(
        stored_rollup(rollups.get(ALICE).await.expect("get")).as_ref(),
        Some(&served),
        "with no change during the materialization the served rollup is the stored one; {}",
        log.hint()
    );

    // ── org A opts out between the read of the opt-outs and the store ──
    rollups.invalidate(ALICE).await.expect("start from no rollup");
    let bucket = NOW + 300;
    let served = rollup_with_change_landing_mid_materialization(
        &database,
        &store,
        &format!(
            "UPDATE org_telemetry_badge_settings SET badges_opt_out = 1 WHERE org_id = '{org_a}'"
        ),
        bucket,
    )
    .await;
    let week = served.window(BadgeWindow::Days7);
    log.line(format!(
        "opt-out landed mid-materialization, served: {week:#?}"
    ));
    assert_eq!(
        (week.git.commits, week.tokens.input),
        (0, 0),
        "the response must not carry the numbers of an organization that opted out before it \
         was served; {}",
        log.hint()
    );
    let stored = stored_rollup(rollups.get(ALICE).await.expect("get"));
    log.line(format!("stored after the race: {stored:#?}"));
    if let Some(stored) = &stored {
        assert_eq!(
            stored,
            &served,
            "a stored rollup is the one served, computed under the new opt-outs; {}",
            log.hint()
        );
    }
    let next = user_badge_rollup(&database, &store, &alice(), bucket).await.expect("next");
    assert_eq!(
        next.window(BadgeWindow::Days7).tokens.input,
        0,
        "the next request in the same bucket excludes org A too; {}",
        log.hint()
    );

    // ── the owner hides org A between the read of the settings and the store ──
    save_org_badge_opt_out(&database, &org_a, false)
        .await
        .expect("org A opts back in");
    save_telemetry_badge_config(&database, ALICE, &everything_on())
        .await
        .expect("settings");
    let bucket = NOW + 600;
    let back = user_badge_rollup(&database, &store, &alice(), bucket).await.expect("back in");
    assert_eq!(
        back.window(BadgeWindow::Days7).tokens.input,
        100,
        "org A feeds the badge again once it opts back in; {}",
        log.hint()
    );
    rollups.invalidate(ALICE).await.expect("start from no rollup");
    let served = rollup_with_change_landing_mid_materialization(
        &database,
        &store,
        &format!(
            "UPDATE user_telemetry_badge_configs SET hidden_org_ids = '[\"{org_a}\"]', \
             revision = revision + 1 WHERE user_id = '{ALICE}' \
             AND hidden_org_ids <> '[\"{org_a}\"]'"
        ),
        bucket,
    )
    .await;
    let week = served.window(BadgeWindow::Days7);
    log.line(format!(
        "hide landed mid-materialization, served: {week:#?}"
    ));
    assert_eq!(
        (week.git.commits, week.tokens.input),
        (0, 0),
        "the response must not carry the numbers of an organization the owner hid before it \
         was served; {}",
        log.hint()
    );
}

/// One day, in seconds.
const DAY: u64 = 86_400;

/// Record `events` of `session_id` (a session of `org`) as the recording
/// ingest does when an uploaded batch or `/finalize` reaches the server
/// (`specs/Public-Telemetry-Badges.md` §2 "Ledger timing"): the production
/// [`record_session_attribution`], the call the recording handlers make. The
/// events are not stored as session events, so no later materialization
/// replays them: the ledger is all that remembers them, as for any uploaded
/// session.
async fn ingest_uploaded(
    database: &Database,
    org: &str,
    session_id: &str,
    events: &[SessionEvent],
) {
    let outcome = record_session_attribution(
        BadgeIngest {
            db: database,
            badge_pool: database.pool(),
            mode: DeploymentMode::SingleUser,
        },
        org,
        session_id,
        events,
    )
    .await
    .expect("record the uploaded frames in the ledger");
    assert!(
        matches!(outcome, BadgeIngestOutcome::Recorded { .. }),
        "the upload of {session_id} reached alice's ledger: {outcome:?}"
    );
}

/// An uploaded session of `org` (a task of alice's moved into `org`, with no
/// stored events) whose recording frames carry `commits`, each observed at
/// its time.
async fn uploaded_session(
    database: &Database,
    store: &DatabaseSessionStore,
    task_id: &str,
    org: &str,
    commits: &[(RepoFingerprints, CommitStats, u64)],
) -> String {
    let task = task_of(database, task_id, Some(ALICE)).await;
    let session =
        session_with_events(store, Some(&task), SessionStatus::Completed, |_| Vec::new()).await;
    move_to_org(database, &session, &task, org).await;
    let mut events = Vec::new();
    for (fingerprints, stats, at) in commits {
        events.push(commit_event(&session, fingerprints, stats, *at));
        events.push(patch_id_event(&session, fingerprints, stats, *at));
    }
    ingest_uploaded(database, org, &session, &events).await;
    session
}

/// What a rollup counts of alice's commits, by which the test tells under
/// which organization's observation each commit counts: (commits in the last
/// 7 days, commits in the last 30 days, lines added and removed in the last
/// 30 days).
fn commit_counts(rollup: &ah_analytics::UserBadgeRollup) -> (u64, u64, u64, u64) {
    let week = rollup.window(BadgeWindow::Days7);
    let month = rollup.window(BadgeWindow::Days30);
    (
        week.git.commits,
        month.git.commits,
        month.git.lines_added,
        month.git.lines_removed,
    )
}

/// Materialize alice's rollup at `*bucket` (then move to the next 5-minute
/// bucket), log it as `what`, and return its [`commit_counts`].
async fn materialize(
    database: &Database,
    store: &DatabaseSessionStore,
    bucket: &mut u64,
    log: &mut TestLog,
    what: &str,
) -> (u64, u64, u64, u64) {
    let rollup = user_badge_rollup(database, store, &alice(), *bucket)
        .await
        .expect("materialize alice's rollup");
    *bucket += 300;
    let counts = commit_counts(&rollup);
    log.line(format!(
        "{what}: {counts:?} {:#?}",
        rollup.window(BadgeWindow::Days30)
    ));
    counts
}

/// **M8** — `specs/Public-Telemetry-Badges.md` §2 "Organization of a row":
/// the ledger keeps one observation per observing organization beside each
/// deduplicated row, and a materialization counts the row under the earliest
/// observation of an organization that feeds the badge, taking that
/// observation's time and line counts, decided from the opt-outs current at
/// the materialization. Uploaded sessions are not replayed (their frames are
/// not stored session events), so an opt-out with no further session
/// activity must not lose a commit another organization observed too.
///
/// Over the production stores, nothing mocked: a real migrated SQLite
/// database, alice's tasks and sessions stored as the task handler stores
/// them, their frames recorded through the production ingest
/// ([`ingest_uploaded`]) and the opt-outs saved through
/// [`save_org_badge_opt_out`]. Each organization's observation of a commit
/// differs in time and line counts, so the totals show whose observation a
/// commit counts under:
///
/// - commit X: organization A observes it 20 days ago (10 added, 1
///   removed), then B one hour ago (20, 2);
/// - commit Y, B first: B 20 days ago (40, 4), then A one hour ago (80, 8);
/// - control, commit Z: only A observes it, two hours ago (100, 10).
#[tokio::test]
async fn test_badge_commit_seen_by_two_orgs_survives_one_opt_out() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut log = TestLog::new(
        dir.path(),
        "test_badge_commit_seen_by_two_orgs_survives_one_opt_out",
    );
    let database = Arc::new(Database::open_in_memory().await.expect("database"));
    let store = DatabaseSessionStore::new(Arc::clone(&database));
    let widgets = fingerprints('a');
    let (org_a, org_b) = (
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    let (long_ago, recently, control_at) = (NOW - 20 * DAY, NOW - 3_600, NOW - 7_200);
    // The same commit (same id, same patch id) as each organization's
    // session measured it: the line counts differ only so that the totals
    // tell the observations apart.
    let x = |lines| commit('1', 'd', lines);
    let y = |lines| commit('2', 'e', lines);
    let z = commit('3', 'f', (100, 10));

    // Commit X: A, then B. Commit Y: B, then A. Commit Z: A alone.
    uploaded_session(
        &database,
        &store,
        "task-x-a",
        &org_a,
        &[
            (widgets.clone(), x((10, 1)), long_ago),
            (widgets.clone(), z.clone(), control_at),
        ],
    )
    .await;
    uploaded_session(
        &database,
        &store,
        "task-x-b",
        &org_b,
        &[(widgets.clone(), x((20, 2)), recently)],
    )
    .await;
    uploaded_session(
        &database,
        &store,
        "task-y-b",
        &org_b,
        &[(widgets.clone(), y((40, 4)), long_ago)],
    )
    .await;
    uploaded_session(
        &database,
        &store,
        "task-y-a",
        &org_a,
        &[(widgets.clone(), y((80, 8)), recently)],
    )
    .await;

    // Each materialization runs in a bucket of its own, after the opt-out
    // change before it dropped every materialized rollup.
    let mut bucket = NOW;
    // Both organizations feed the badge: X under A (20 days ago, 10/1), Y
    // under B (20 days ago, 40/4), Z under A (two hours ago, 100/10).
    let both_feed = (1, 3, 150, 15);

    let counted = materialize(&database, &store, &mut bucket, &mut log, "both feed").await;
    assert_eq!(
        counted,
        both_feed,
        "each commit counts once, under its earliest observation; {}",
        log.hint()
    );

    // ── A opts out, and no session runs afterwards ──
    save_org_badge_opt_out(&database, &org_a, true).await.expect("A opts out");
    let counted = materialize(&database, &store, &mut bucket, &mut log, "A opted out").await;
    assert_eq!(
        counted,
        // X under B (one hour ago, 20/2), Y under B (20 days ago, 40/4); Z,
        // which only A observed, stops counting.
        (1, 2, 60, 6),
        "X counts once under B with B's time and counts, Y stays B's, and Z (only A saw \
         it) no longer counts; {}",
        log.hint()
    );

    // ── A opts back in: X counts under A again ──
    save_org_badge_opt_out(&database, &org_a, false).await.expect("A opts back in");
    let counted = materialize(&database, &store, &mut bucket, &mut log, "A opted back in").await;
    assert_eq!(
        counted,
        both_feed,
        "X counts under A again, and Z counts again; {}",
        log.hint()
    );

    // ── The first observer of Y, B, opts out: Y counts under A ──
    save_org_badge_opt_out(&database, &org_b, true).await.expect("B opts out");
    let counted = materialize(&database, &store, &mut bucket, &mut log, "B opted out").await;
    assert_eq!(
        counted,
        // X under A (20 days ago, 10/1), Y under A (one hour ago, 80/8), Z
        // under A (two hours ago, 100/10).
        (2, 3, 190, 19),
        "Y, which B observed first, counts once under A with A's time and counts; {}",
        log.hint()
    );

    // ── B opts back in: Y counts under B again ──
    save_org_badge_opt_out(&database, &org_b, false).await.expect("B opts back in");
    let counted = materialize(&database, &store, &mut bucket, &mut log, "B opted back in").await;
    assert_eq!(counted, both_feed, "Y counts under B again; {}", log.hint());
}
