// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public-Telemetry-Badges **M1** verification: session-tier badge counters.
//!
//! `test_session_git_commit_and_pr_attribution_derivations` drives the real
//! producer and the real consumer end to end, with nothing mocked:
//!
//! 1. a real Git repository in a temporary directory gets pre-existing
//!    history and then the "session's" commits; the executor-side attribution
//!    (`ah_badge_attribution::finalize_repository`, the code `session_git`
//!    runs at finalization) turns its `start..end` range into
//!    `SessionGitCommitAttributed` events;
//! 2. the events travel the durable path — the canonical
//!    `durable_session_event` JSON the `session_events` log and `.ahr`
//!    payloads store — and are decoded back by `ah_analytics::decode_events`;
//! 3. the badge derivations on the real `MetricProcessor` derive the
//!    session-tier counters, which are asserted exactly.
//!
//! The stream also carries what must NOT count: the same commit recorded a
//! second time (command trace + finalization), commits attributed to another
//! session, a frame with a raw repository name where a fingerprint belongs,
//! an `updated` request, and a repeated research brief.
//!
//! `unknown_test_count_is_not_zero_from_payload_to_metric` follows an
//! inventory sample the same way and proves an unreported test count stays
//! unknown, distinct from a reported 0, from the payload to the metric.

use ah_analytics::{
    AnalyticsStore, DeepResearchDerivation, GitThroughputDerivation, Metric, MetricProcessor,
    RecordedEvent, Scope, SessionContext, decode_events,
};
use ah_badge_attribution::{
    PullRequestAttribution, RangeBaseline, RepoFingerprints, finalize_repository, git,
    pull_request_event,
};
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::{
    BadgeForgeKind, BadgePullRequestState, DeepResearchProvider, SessionEvent,
    durable_session_event,
};
use std::path::Path;
use std::process::Command;

const SESSION: &str = "ses-badge-m1";

/// Run git in `repo` with commits dated `at`; panics with the transcript log
/// path on failure.
fn git_at(log: &Path, repo: &Path, at: i64, args: &[&str]) -> String {
    let date = format!("@{at} +0000");
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=Agent",
            "-c",
            "user.email=agent@example.invalid",
        ])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .reliable_output()
        .expect("run git");
    let mut transcript = std::fs::read_to_string(log).unwrap_or_default();
    transcript.push_str(&format!(
        "$ git {}\n{}{}\n",
        args.join(" "),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    std::fs::write(log, transcript).expect("log");
    assert!(
        output.status.success(),
        "git {args:?} failed; log: {}",
        log.display()
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn commit(log: &Path, repo: &Path, at: i64, file: &str, contents: &str) -> String {
    std::fs::write(repo.join(file), contents).expect("write");
    git_at(log, repo, at, &["add", "-A"]);
    git_at(
        log,
        repo,
        at,
        &["commit", "-q", "-m", "private commit message"],
    );
    git_at(log, repo, at, &["rev-parse", "HEAD"])
}

/// The durable round trip every recorded event takes.
fn recorded(events: &[SessionEvent]) -> Vec<SessionEvent> {
    let rows: Vec<RecordedEvent> = events
        .iter()
        .map(|event| {
            let (kind, payload) = durable_session_event(event).expect("durable form");
            RecordedEvent { kind, payload }
        })
        .collect();
    decode_events(&rows)
}

/// The `SessionGitCommitAttributed` events among `events`, without the
/// `SessionGitCommitPatchId` and `SessionGitCommitMessageDigest` events that
/// follow them.
fn commit_events(events: &[SessionEvent]) -> Vec<SessionEvent> {
    events
        .iter()
        .filter(|event| matches!(event, SessionEvent::SessionGitCommitAttributed(_)))
        .cloned()
        .collect()
}

fn counters(store: &AnalyticsStore, metric: &Metric) -> u64 {
    let scope = Scope::Session(SESSION.to_string());
    store
        .counters()
        .filter(|c| c.scope == scope && &c.metric == metric)
        .map(|c| c.value)
        .sum()
}

#[test]
fn test_session_git_commit_and_pr_attribution_derivations() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = dir.path().join("test_session_git_commit_and_pr_attribution_derivations.log");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir");
    git_at(&log, &repo, 0, &["init", "-q"]);
    git_at(
        &log,
        &repo,
        0,
        &["remote", "add", "origin", "git@github.com:acme/widgets.git"],
    );

    // Pre-existing history: an external commit made before the session.
    let external = commit(&log, &repo, 1_700_000_000, "lib.rs", "a\nb\nc\n");
    let start_head = git::head(&repo).expect("start head");
    let start_tips = git::ref_tips(&repo).expect("tips");

    // The session's commits: +2 -1 (one line replaced, one added), then
    // +4 documentation lines.
    let c1 = commit(&log, &repo, 1_700_100_100, "lib.rs", "a\nB\nc\nd\n");
    let c2 = commit(&log, &repo, 1_700_100_200, "README.md", "# W\n\none\ntwo\n");
    let end_head = git::head(&repo).expect("end head");

    let baseline = RangeBaseline {
        start_head: Some(&start_head),
        start_tips: &start_tips,
        started_at: Some(1_700_100_000),
    };
    let finalized = finalize_repository(
        SESSION,
        &repo,
        None,
        Some(&baseline),
        Some(&end_head),
        None,
        1_700_100_300,
    )
    .expect("finalize");
    // Each commit, then its patch id and its message digest, each in an
    // event of its own (LU-AREQ7).
    let commits = commit_events(&finalized);
    assert_eq!(
        commits.len(),
        2,
        "two session commits; the external one is not attributed"
    );
    assert_eq!(
        finalized.len(),
        6,
        "each commit has a patch id and a message digest: {finalized:?}"
    );
    let fingerprints = RepoFingerprints::of(&repo, None).expect("fingerprints");

    let mut stream = finalized.clone();
    // The command-trace observer recorded the first commit too.
    stream.push(commits[0].clone());
    // A commit attributed to ANOTHER session (an unattributed external commit
    // from this session's point of view).
    let mut foreign = commits[1].clone();
    if let SessionEvent::SessionGitCommitAttributed(e) = &mut foreign {
        e.session_id = b"ses-someone-else".to_vec();
        e.commit_sha = external.as_bytes().to_vec();
        e.lines_added = 1000;
    }
    stream.push(foreign);
    // A malformed frame naming the repository instead of fingerprinting it.
    let mut leaky = commits[1].clone();
    if let SessionEvent::SessionGitCommitAttributed(e) = &mut leaky {
        e.repo_fingerprint = b"github.com/acme/widgets".to_vec();
        e.commit_sha = "f".repeat(40).into_bytes();
        e.lines_added = 999;
    }
    stream.push(leaky);
    // Requests: opened (twice), updated, merged; plus one for another session.
    let request = |state| PullRequestAttribution {
        repo_fingerprint: fingerprints.repo.clone(),
        forge_kind: BadgeForgeKind::Github,
        number: 7,
        head_sha: end_head.clone(),
        state,
    };
    stream.push(pull_request_event(
        SESSION,
        &request(BadgePullRequestState::Opened),
        1_700_100_400,
    ));
    stream.push(pull_request_event(
        SESSION,
        &request(BadgePullRequestState::Opened),
        1_700_100_401,
    ));
    stream.push(pull_request_event(
        SESSION,
        &request(BadgePullRequestState::Updated),
        1_700_100_402,
    ));
    stream.push(pull_request_event(
        SESSION,
        &request(BadgePullRequestState::Merged),
        1_700_100_403,
    ));
    stream.push(pull_request_event(
        "ses-other",
        &request(BadgePullRequestState::Opened),
        1,
    ));
    // Research briefs: two distinct, one repeated, one for another session —
    // built as the recorder builds them from `ah ask --deep-research`'s
    // notification: the provider `ah ask` maps the service to, and the brief's
    // blinded id.
    let brief = |session: &str, text: &str, provider| {
        SessionEvent::session_deep_research_completed(
            session,
            provider,
            ah_badge_attribution::research::brief_id(text),
            1_700_100_500,
        )
    };
    assert_eq!(
        ah_badge_attribution::research::provider_for("chatgpt"),
        DeepResearchProvider::ChatgptPro
    );
    stream.push(brief(SESSION, "brief-1", DeepResearchProvider::ChatgptPro));
    stream.push(brief(SESSION, "brief-1", DeepResearchProvider::ChatgptPro));
    stream.push(brief(
        SESSION,
        "brief-2",
        DeepResearchProvider::GeminiDeepResearch,
    ));
    stream.push(brief(
        "ses-other",
        "brief-3",
        DeepResearchProvider::Perplexity,
    ));

    let events = recorded(&stream);
    assert_eq!(
        events.len(),
        stream.len(),
        "every event survives the durable round trip"
    );
    assert_eq!(events, stream);

    let mut processor = MetricProcessor::empty();
    processor.register(Box::new(GitThroughputDerivation::new()));
    processor.register(Box::new(DeepResearchDerivation::new()));
    let mut store = AnalyticsStore::new();
    processor.process(&SessionContext::new(SESSION), &events, &mut store);

    let scope = Scope::Session(SESSION.to_string());
    let repo_bucket = format!("repo_fingerprint={}", fingerprints.repo);
    assert_eq!(counters(&store, &Metric::SessionCommits), 2);
    assert_eq!(
        store.counter(
            &scope,
            &Metric::SessionCommits,
            &format!("{repo_bucket};project_fingerprint={}", fingerprints.project)
        ),
        2
    );
    assert_eq!(
        store.counter(&scope, &Metric::LinesAdded, &repo_bucket),
        2 + 4
    );
    assert_eq!(
        store.counter(&scope, &Metric::LinesRemoved, &repo_bucket),
        1
    );
    assert_eq!(
        counters(&store, &Metric::LinesAdded),
        6,
        "foreign and malformed frames ignored"
    );
    assert_eq!(counters(&store, &Metric::SessionPullRequests), 2);
    assert_eq!(
        store.counter(
            &scope,
            &Metric::SessionPullRequests,
            &format!("{repo_bucket};state=opened")
        ),
        1
    );
    assert_eq!(
        store.counter(
            &scope,
            &Metric::SessionPullRequests,
            &format!("{repo_bucket};state=merged")
        ),
        1
    );
    assert_eq!(counters(&store, &Metric::DeepResearchBriefs), 2);
    assert_eq!(
        store.counter(&scope, &Metric::DeepResearchBriefs, "provider=chatgpt_pro"),
        1
    );
    assert_eq!(
        store.counter(
            &scope,
            &Metric::DeepResearchBriefs,
            "provider=gemini_deep_research"
        ),
        1
    );
    // Nothing at all was written for the other sessions.
    assert!(store.counters().all(|c| c.scope == scope));
    // The session commits are the ones created after the session started.
    let attributed: Vec<String> = finalized
        .iter()
        .filter_map(|event| match event {
            SessionEvent::SessionGitCommitAttributed(e) => {
                Some(String::from_utf8_lossy(&e.commit_sha).into_owned())
            }
            _ => None,
        })
        .collect();
    assert_eq!(attributed, vec![c1, c2]);
    assert!(!attributed.contains(&external));
}

#[test]
fn inventory_samples_keep_the_latest_value_per_repository() {
    let fingerprint = "c".repeat(64);
    let sample = |code, timestamp| {
        ah_badge_attribution::inventory_event(
            SESSION,
            &fingerprint,
            &ah_badge_attribution::Inventory {
                code_loc: code,
                doc_loc: 10,
                test_count: Some(3),
            },
            timestamp,
        )
    };
    let mut processor = MetricProcessor::empty();
    processor.register(Box::new(GitThroughputDerivation::new()));
    let mut store = AnalyticsStore::new();
    processor.process(
        &SessionContext::new(SESSION),
        &[sample(100, 10), sample(250, 30), sample(50, 20)],
        &mut store,
    );
    let code: Vec<f64> = store
        .samples()
        .filter(|s| s.bucket == format!("repo_fingerprint={fingerprint};field=code_loc"))
        .map(|s| s.value)
        .collect();
    assert_eq!(code, vec![250.0]);
    assert_eq!(store.samples().count(), 3, "one sample per field");
}

/// Decision 3 of 2026-11-04 (`specs/Public-Telemetry-Badges.md` § "Recorded
/// `.ahr` Event Payloads"): a test count nobody reported is unknown, and
/// unknown is not zero anywhere on the path from the producer to the metric.
///
/// A real repository whose tree declares tests is sampled by the real
/// producer (`git::inventory`), which no longer guesses a count from the
/// source text; a second repository's sample carries a count a test runner
/// reported as 0. Both travel the durable JSON round trip and the real
/// derivation: the unknown count leaves no `field=tests` point, the reported
/// 0 leaves a point whose value is 0.
#[test]
fn unknown_test_count_is_not_zero_from_payload_to_metric() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = dir.path().join("unknown_test_count_is_not_zero_from_payload_to_metric.log");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir");
    git_at(&log, &repo, 0, &["init", "-q"]);
    commit(
        &log,
        &repo,
        1_700_100_100,
        "lib.rs",
        "#[test]\nfn a() {}\n#[tokio::test]\nasync fn b() {}\n",
    );
    let tree = git_at(&log, &repo, 0, &["rev-parse", "HEAD^{tree}"]);
    let measured = git::inventory(&repo, &tree).expect("inventory");
    assert_eq!(measured.code_loc, 4, "log: {}", log.display());
    assert_eq!(
        measured.test_count, None,
        "no catalog or runner reported a count, so the producer reports none"
    );

    let unknown_repo = "a".repeat(64);
    let zero_repo = "b".repeat(64);
    let stream = vec![
        ah_badge_attribution::inventory_event(SESSION, &unknown_repo, &measured, 1_700_100_300),
        ah_badge_attribution::inventory_event(
            SESSION,
            &zero_repo,
            &ah_badge_attribution::Inventory {
                code_loc: 7,
                doc_loc: 1,
                test_count: Some(0),
            },
            1_700_100_300,
        ),
    ];

    // The durable payloads: unknown is absent, a reported 0 is the number 0.
    let payloads: Vec<serde_json::Value> = stream
        .iter()
        .map(|event| {
            let (_, payload) = durable_session_event(event).expect("durable form");
            serde_json::from_str(&payload).expect("payload json")
        })
        .collect();
    let field = |payload: &serde_json::Value| payload.get("tracked_test_count").cloned();
    assert_eq!(field(&payloads[0]), None, "unknown: {}", payloads[0]);
    assert_eq!(
        field(&payloads[1]),
        Some(serde_json::json!(0)),
        "reported zero: {}",
        payloads[1]
    );

    let events = recorded(&stream);
    assert_eq!(events, stream, "the distinction survives the round trip");

    let mut processor = MetricProcessor::empty();
    processor.register(Box::new(GitThroughputDerivation::new()));
    let mut store = AnalyticsStore::new();
    processor.process(&SessionContext::new(SESSION), &events, &mut store);
    let point = |repo: &str, field: &str| -> Option<f64> {
        let bucket = format!("repo_fingerprint={repo};field={field}");
        store
            .samples()
            .find(|s| s.metric == Metric::WorkspaceInventory && s.bucket == bucket)
            .map(|s| s.value)
    };
    assert_eq!(point(&unknown_repo, "code_loc"), Some(4.0));
    assert_eq!(
        point(&unknown_repo, "tests"),
        None,
        "unknown writes no point"
    );
    assert_eq!(
        point(&zero_repo, "tests"),
        Some(0.0),
        "a reported 0 is a point"
    );
}

/// Record every observation of one session in the user's real ledger.
async fn record_session(
    ledger: &ah_local_db::BadgeLedgerStore<'_>,
    user: &str,
    session: &str,
    events: &[SessionEvent],
) -> Vec<ah_local_db::CommitLedgerOutcome> {
    let observations = ah_analytics::ledger_observations(session, events);
    let exclusions = ah_domain_types::telemetry_badge::BadgeOrgExclusions::default();
    let observer = ah_local_db::BadgeObserver {
        user_id: user,
        org_id: ah_local_db::DEFAULT_TENANT_ID,
        exclusions: &exclusions,
    };
    let mut outcomes = Vec::new();
    for commit in &observations.commits {
        outcomes.push(ledger.record_commit(&observer, commit).await.expect("record commit"));
    }
    for request in &observations.pull_requests {
        ledger.record_pull_request(&observer, request).await.expect("record request");
    }
    outcomes
}

/// Public-Telemetry-Badges **M2** verification: cross-session deduplication.
///
/// Four real sessions over real Git repositories, every event through the
/// durable JSON round trip into the real per-user ledger on a migrated SQLite
/// database (`ah_local_db::BadgeLedgerStore`), then the real
/// `compute_user_badge_rollup`:
///
/// - session A creates two commits and opens a request;
/// - session B rebases A's branch onto a moved `main`: two commits with new
///   ids and the same patches, then merges the request;
/// - session C's recording carries B's commits again, same ids;
/// - session D cherry-picks A's first commit into a different repository.
///
/// A's two commits count once each, with their lines, however many sessions
/// recorded them under whichever id; D's copy lives in another repository and
/// counts there; the request counts once opened and once merged.
#[tokio::test]
async fn test_badge_commit_deduplication_across_sessions_and_rebases() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = dir
        .path()
        .join("test_badge_commit_deduplication_across_sessions_and_rebases.log");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir");
    git_at(&log, &repo, 0, &["init", "-q"]);
    git_at(
        &log,
        &repo,
        0,
        &["remote", "add", "origin", "git@github.com:acme/widgets.git"],
    );
    commit(&log, &repo, 1_700_000_000, "lib.rs", "a\nb\nc\n");
    git_at(
        &log,
        &repo,
        1_700_000_000,
        &["checkout", "-q", "-b", "feature"],
    );

    // ── session A: two commits (+2 -1, then +4 documentation lines) ──
    let a_start = git::head(&repo).expect("head");
    let a_tips = git::ref_tips(&repo).expect("tips");
    let a1 = commit(&log, &repo, 1_700_100_100, "lib.rs", "a\nB\nc\nd\n");
    let a2 = commit(&log, &repo, 1_700_100_200, "README.md", "# W\n\none\ntwo\n");
    let mut session_a = finalize_repository(
        "ses-a",
        &repo,
        None,
        Some(&RangeBaseline {
            start_head: Some(&a_start),
            start_tips: &a_tips,
            started_at: Some(1_700_100_000),
        }),
        Some(&a2),
        None,
        1_700_100_300,
    )
    .expect("finalize A");
    let fingerprints = RepoFingerprints::of(&repo, None).expect("fingerprints");
    let request = |state| PullRequestAttribution {
        repo_fingerprint: fingerprints.repo.clone(),
        forge_kind: BadgeForgeKind::Github,
        number: 7,
        head_sha: a2.clone(),
        state,
    };
    session_a.push(pull_request_event(
        "ses-a",
        &request(BadgePullRequestState::Opened),
        1_700_100_400,
    ));

    // `main` moves on before session B starts (another party's commit).
    git_at(&log, &repo, 1_700_150_000, &["checkout", "-q", "main"]);
    commit(&log, &repo, 1_700_150_000, "other.txt", "upstream\n");
    git_at(&log, &repo, 1_700_150_000, &["checkout", "-q", "feature"]);

    // ── session B: rebases the feature, then merges the request ──
    let b_start = git::head(&repo).expect("head");
    let b_tips = git::ref_tips(&repo).expect("tips");
    git_at(&log, &repo, 1_700_200_100, &["rebase", "-q", "main"]);
    let b_end = git::head(&repo).expect("rebased head");
    let mut session_b = finalize_repository(
        "ses-b",
        &repo,
        None,
        Some(&RangeBaseline {
            start_head: Some(&b_start),
            start_tips: &b_tips,
            started_at: Some(1_700_200_000),
        }),
        Some(&b_end),
        None,
        1_700_200_300,
    )
    .expect("finalize B");
    let rebased_ids: Vec<Vec<u8>> = session_b
        .iter()
        .filter_map(|event| match event {
            SessionEvent::SessionGitCommitAttributed(e) => Some(e.commit_sha.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        rebased_ids.len(),
        2,
        "B attributes the two rebased commits; log: {}",
        log.display()
    );
    assert!(
        !rebased_ids.contains(&a1.as_bytes().to_vec())
            && !rebased_ids.contains(&a2.as_bytes().to_vec()),
        "a rebase gives the commits new ids"
    );
    session_b.push(pull_request_event(
        "ses-b",
        &request(BadgePullRequestState::Merged),
        1_700_200_400,
    ));

    // ── session C: its recording carries B's commits again, same ids ──
    let session_c: Vec<SessionEvent> = session_b
        .iter()
        .filter(|event| matches!(event, SessionEvent::SessionGitCommitAttributed(_)))
        .cloned()
        .map(|mut event| {
            if let SessionEvent::SessionGitCommitAttributed(e) = &mut event {
                e.session_id = b"ses-c".to_vec();
                e.timestamp = 1_700_250_000;
            }
            event
        })
        .collect();

    // ── session D: cherry-picks the first commit (as the rebase left it)
    // into another repository ──
    let first_rebased = String::from_utf8(rebased_ids[0].clone()).expect("hex");
    let other = dir.path().join("other");
    std::fs::create_dir_all(&other).expect("mkdir");
    git_at(&log, &other, 0, &["init", "-q"]);
    git_at(
        &log,
        &other,
        0,
        &["remote", "add", "origin", "git@github.com:acme/gadgets.git"],
    );
    commit(&log, &other, 1_700_000_000, "lib.rs", "a\nb\nc\n");
    let d_start = git::head(&other).expect("head");
    let d_tips = git::ref_tips(&other).expect("tips");
    git_at(
        &log,
        &other,
        1_700_300_000,
        &["fetch", "-q", repo.to_str().expect("utf-8"), "feature"],
    );
    git_at(
        &log,
        &other,
        1_700_300_100,
        &["cherry-pick", &first_rebased],
    );
    let d_end = git::head(&other).expect("picked head");
    let session_d = finalize_repository(
        "ses-d",
        &other,
        None,
        Some(&RangeBaseline {
            start_head: Some(&d_start),
            start_tips: &d_tips,
            started_at: Some(1_700_300_000),
        }),
        Some(&d_end),
        None,
        1_700_300_200,
    )
    .expect("finalize D");
    assert_eq!(
        commit_events(&session_d).len(),
        1,
        "only the picked commit; fetched history is not D's"
    );

    // ── the user's ledger, through the durable round trip ──
    let database = ah_local_db::Database::open_in_memory().await.expect("database");
    let ledger = ah_local_db::BadgeLedgerStore::new(database.pool());
    use ah_local_db::CommitLedgerOutcome::{Counted, SameChange, SameCommit};
    let mut decoded = Vec::new();
    for (session, events) in [
        ("ses-a", &session_a),
        ("ses-b", &session_b),
        ("ses-c", &session_c),
        ("ses-d", &session_d),
    ] {
        let events = recorded(events);
        let outcomes = record_session(&ledger, "user-1", session, &events).await;
        let expected: &[ah_local_db::CommitLedgerOutcome] = match session {
            "ses-a" => &[Counted, Counted],
            "ses-b" => &[SameChange, SameChange],
            "ses-c" => &[SameCommit, SameCommit],
            _ => &[Counted],
        };
        assert_eq!(outcomes, expected, "{session}; log: {}", log.display());
        decoded.push((session, events));
    }
    // A replay of every session (the next materialization) changes nothing.
    for (session, events) in &decoded {
        for outcome in record_session(&ledger, "user-1", session, events).await {
            assert_ne!(outcome, Counted, "a replay never counts again");
        }
    }

    let commits = ledger.commits("user-1").await.expect("commits");
    let requests = ledger.pull_requests("user-1").await.expect("requests");
    let rollup = ah_analytics::compute_user_badge_rollup(&[], &commits, &requests, 1_700_400_000);
    let git = rollup.days_7.git;
    assert_eq!(
        git.commits, 3,
        "A's two commits once each, plus D's copy in its repository"
    );
    assert_eq!(git.lines_added, 2 + 4 + 2, "+LOC once per commit");
    assert_eq!(git.lines_removed, 1 + 1, "-LOC once per commit");
    assert_eq!((git.pull_requests_opened, git.pull_requests_merged), (1, 1));
    assert_eq!(rollup.active_repos, 2);
    assert_eq!(
        rollup.active_projects, 2,
        "each repository is its own project here"
    );
    let widgets: Vec<_> =
        commits.iter().filter(|c| c.repo_fingerprint == fingerprints.repo).collect();
    assert_eq!(widgets.len(), 2);
    assert!(
        widgets.iter().all(|c| rebased_ids.contains(&c.commit_sha.as_bytes().to_vec())),
        "the rows moved to the rebased ids, the most recently observed"
    );
    assert!(widgets.iter().all(|c| c.first_session_id == "ses-a"));
    // Session-tier counters still see each session alone (B made 2 commits).
    let mut processor = MetricProcessor::empty();
    processor.register(Box::new(GitThroughputDerivation::new()));
    let mut store = AnalyticsStore::new();
    processor.process(&SessionContext::new("ses-b"), &decoded[1].1, &mut store);
    assert_eq!(
        store
            .counters()
            .filter(|c| c.metric == Metric::SessionCommits)
            .map(|c| c.value)
            .sum::<u64>(),
        2
    );
}
