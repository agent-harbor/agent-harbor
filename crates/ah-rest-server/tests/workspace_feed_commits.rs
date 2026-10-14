// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EP17: the workspace feed's commit producer (`specs/Coordinator-Agent.md`
//! § "What it is fed").
//!
//! Real Git: a bare remote and a working clone from
//! `ah_repo::test_helpers::create_git_repo_with_remote`, changed with the
//! `git` CLI exactly as a developer would (commit, push, branch, merge,
//! force-push, delete). The producer fetches the remote by path into its own
//! cache and records into the real database layer, on a SQLite file and on
//! PostgreSQL (`DATABASE_URL`, mandatory: provided by the `just test-*`
//! recipes' ephemeral cluster).
//!
//! # Mocks
//!
//! None. "Restart" is the producer and its database closed and reopened over
//! the same database and the same fetch cache — everything the producer keeps
//! across a server restart; it holds no other state.

#[path = "common/failure_log.rs"]
mod failure_log;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use ah_local_db::workspace_feed::kinds;
use ah_local_db::{
    Database, FeedClass, FeedEvent, PoolConfig, PostgresConfig, SslMode, WorkspaceFeedStore,
};
use ah_rest_server::workspace_feed::{CommitProducer, RepositorySweep, TrackedRepository};
use failure_log::FailureLog;

const ORG: &str = "00000000-0000-0000-0000-000000000000";

fn workspace_uid() -> String {
    format!(
        "ws_{}",
        uuid::Uuid::new_v4().simple().to_string().to_uppercase()
    )
}

/// Run `git` in `dir`, isolated from the user's configuration and hooks.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Feed Test",
            "-c",
            "user.email=feed@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "gc.auto=0",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn write(dir: &Path, path: &str, content: &str) {
    let full = dir.join(path);
    std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
    std::fs::write(full, content).expect("write");
}

fn commit_all(dir: &Path, message: &str) -> String {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", message]);
    git(dir, &["rev-parse", "HEAD"])
}

struct Fixture {
    _repo: ah_repo::test_helpers::GitTestRepo,
    local: PathBuf,
    remote: PathBuf,
    cache: tempfile::TempDir,
}

async fn fixture() -> Fixture {
    let repo = ah_repo::test_helpers::create_git_repo_with_remote(None)
        .await
        .expect("git repository with a bare remote");
    let local = repo.local_path.clone();
    let remote = repo.remote_path.clone();
    git(&local, &["push", "-q", "origin", "main"]);
    Fixture {
        _repo: repo,
        local,
        remote,
        cache: tempfile::tempdir().expect("cache dir"),
    }
}

fn tracked(fixture: &Fixture, workspace: &str, branches: &[&str]) -> TrackedRepository {
    TrackedRepository {
        org_id: ORG.to_string(),
        workspace_uid: workspace.to_string(),
        repository: "product".to_string(),
        url: fixture.remote.display().to_string(),
        branches: branches.iter().map(|b| b.to_string()).collect(),
    }
}

/// A database "server instance": SQLite on a file, or the shared PostgreSQL.
#[derive(Clone)]
enum Backend {
    Sqlite(PathBuf),
    Postgres,
}

impl Backend {
    fn name(&self) -> &'static str {
        match self {
            Backend::Sqlite(_) => "sqlite",
            Backend::Postgres => "postgres",
        }
    }

    async fn open(&self) -> Arc<Database> {
        let db = match self {
            Backend::Sqlite(path) => Database::open_sqlite_path(path, &PoolConfig::default())
                .await
                .expect("open SQLite"),
            Backend::Postgres => {
                let url = std::env::var("DATABASE_URL").expect(
                    "DATABASE_URL must name the ephemeral PostgreSQL the `just test-*` recipes \
                     provide; refusing a vacuous pass",
                );
                assert!(
                    url.starts_with("postgres"),
                    "DATABASE_URL must be PostgreSQL: {url}"
                );
                let config = PostgresConfig {
                    pool: PoolConfig {
                        min_connections: 1,
                        max_connections: 4,
                        connect_timeout: 10,
                        ..Default::default()
                    },
                    ssl_mode: SslMode::Prefer,
                    require_ssl: false,
                    ..Default::default()
                };
                Database::open_postgres(&url, &config)
                    .await
                    .expect("postgres opens and migrates")
            }
        };
        Arc::new(db)
    }
}

fn backends(dir: &Path) -> Vec<Backend> {
    vec![Backend::Sqlite(dir.join("feed.sqlite")), Backend::Postgres]
}

async fn sweep(
    log: &mut FailureLog,
    producer: &CommitProducer,
    repository: &TrackedRepository,
) -> RepositorySweep {
    let reports = producer.sweep(std::slice::from_ref(repository)).await;
    let report = reports.into_iter().next().expect("one report");
    let outcome = report.outcome.expect("the sweep succeeds");
    log.record(format_args!("sweep: {outcome:?}"));
    outcome
}

async fn events_after(db: &Database, workspace: &str, after: i64) -> Vec<FeedEvent> {
    WorkspaceFeedStore::new(db.pool())
        .read_after(workspace, after, 10_000)
        .await
        .expect("read")
}

/// One event, reduced to what the assertions compare.
#[derive(Debug, PartialEq, Eq, Clone)]
struct Seen {
    class: FeedClass,
    kind: String,
    commit: Option<String>,
    path: Option<String>,
    milestone: Option<String>,
}

fn seen(events: &[FeedEvent]) -> Vec<Seen> {
    events
        .iter()
        .map(|event| Seen {
            class: event.class,
            kind: event.kind.clone(),
            commit: event.artifact.commit_sha.clone(),
            path: event.artifact.path.clone(),
            milestone: event.artifact.milestone_id.clone(),
        })
        .collect()
}

fn vc(kind: &str, commit: &str) -> Seen {
    Seen {
        class: FeedClass::VersionControl,
        kind: kind.to_string(),
        commit: Some(commit.to_string()),
        path: None,
        milestone: None,
    }
}

fn derived(
    class: FeedClass,
    kind: &str,
    commit: &str,
    path: &str,
    milestone: Option<&str>,
) -> Seen {
    Seen {
        class,
        kind: kind.to_string(),
        commit: Some(commit.to_string()),
        path: Some(path.to_string()),
        milestone: milestone.map(str::to_string),
    }
}

const MILESTONES: &str = "milestones/2026-10-14-Plan.milestones.org";

fn milestone_file(status: &str, summary: &str) -> String {
    format!(
        "#+TITLE: Plan Milestones\n\n* Document\n  :PROPERTIES:\n  :next_steps: ship\n  \
         :executive_summary: {summary}\n  :END:\n\n* Milestones\n\n** EP1: First\n   \
         :PROPERTIES:\n   :status: {status}\n   :END:\n\n** EP2: Second\n   :PROPERTIES:\n   \
         :status: planned\n   :END:\n"
    )
}

const GLOSSARY: &str = "# Glossary\n\n## Terms\n\n**Session**\n\n- **Definition**: a run.\n";

async fn commit_derived_events_on(log: &mut FailureLog, fixture: &Fixture, backend: &Backend) {
    let local = &fixture.local;
    let workspace = workspace_uid();
    write(
        local,
        MILESTONES,
        &milestone_file("planned", "Nothing yet."),
    );
    write(local, "specs/Glossary.md", GLOSSARY);
    commit_all(local, "seed plan and glossary");
    git(local, &["push", "-q", "origin", "main"]);

    let db = backend.open().await;
    let producer = CommitProducer::new(db.clone(), fixture.cache.path().join(backend.name()));
    let repository = tracked(fixture, &workspace, &["main"]);
    let baseline = sweep(log, &producer, &repository).await;
    assert!(baseline.baselined, "the first sweep takes a baseline");
    assert!(
        events_after(&db, &workspace, 0).await.is_empty(),
        "a baseline appends nothing"
    );

    write(local, "issues/2026-10-14-feed-bug.md", "# A bug\n");
    let add_issue = commit_all(local, "record an issue");
    write(
        local,
        MILESTONES,
        &milestone_file("completed", "Nothing yet."),
    );
    let status = commit_all(local, "EP1 is complete");
    write(
        local,
        MILESTONES,
        &milestone_file("completed", "EP1 shipped."),
    );
    let summary = commit_all(local, "update the summary");
    write(
        local,
        "specs/Glossary.md",
        &format!("{GLOSSARY}\n**Workspace Feed**\n\n- **Definition**: the log.\n"),
    );
    let glossary = commit_all(local, "define the feed");
    write(local, "specs/Workspace-Feed.md", "# Workspace Feed\n");
    let spec = commit_all(local, "add a spec");
    git(local, &["rm", "-q", "issues/2026-10-14-feed-bug.md"]);
    let close_issue = commit_all(local, "close the issue");
    write(local, "README.md", "Changed content\n");
    let plain = commit_all(local, "touch the readme");
    git(local, &["push", "-q", "origin", "main"]);

    let outcome = sweep(log, &producer, &repository).await;
    assert_eq!(outcome.ref_updates, 1);
    let events = events_after(&db, &workspace, 0).await;
    log.record(format_args!("{}: {events:#?}", backend.name()));
    let expected = vec![
        vc(kinds::COMMIT, &add_issue),
        derived(
            FeedClass::Issue,
            kinds::ISSUE_OPENED,
            &add_issue,
            "issues/2026-10-14-feed-bug.md",
            None,
        ),
        vc(kinds::COMMIT, &status),
        derived(
            FeedClass::Plan,
            kinds::MILESTONE_STATUS,
            &status,
            MILESTONES,
            Some("EP1"),
        ),
        vc(kinds::COMMIT, &summary),
        derived(
            FeedClass::Plan,
            kinds::EXECUTIVE_SUMMARY,
            &summary,
            MILESTONES,
            None,
        ),
        vc(kinds::COMMIT, &glossary),
        derived(
            FeedClass::Decision,
            kinds::GLOSSARY_ENTRY,
            &glossary,
            "specs/Glossary.md",
            None,
        ),
        vc(kinds::COMMIT, &spec),
        derived(
            FeedClass::Decision,
            kinds::SPEC_ADDED,
            &spec,
            "specs/Workspace-Feed.md",
            None,
        ),
        vc(kinds::COMMIT, &close_issue),
        derived(
            FeedClass::Issue,
            kinds::ISSUE_CLOSED,
            &close_issue,
            "issues/2026-10-14-feed-bug.md",
            None,
        ),
        vc(kinds::COMMIT, &plain),
        vc(kinds::BRANCH_ADVANCED, &plain),
    ];
    assert_eq!(seen(&events), expected, "{}", backend.name());

    // The derived events carry what changed.
    let by_kind = |kind: &str| events.iter().find(|e| e.kind == kind).expect(kind).clone();
    assert_eq!(
        by_kind(kinds::MILESTONE_STATUS).payload,
        Some(serde_json::json!({"from": "planned", "to": "completed"}))
    );
    assert_eq!(
        by_kind(kinds::EXECUTIVE_SUMMARY).payload,
        Some(serde_json::json!({"from": "Nothing yet.", "to": "EP1 shipped."}))
    );
    assert_eq!(
        by_kind(kinds::GLOSSARY_ENTRY).payload,
        Some(serde_json::json!({"term": "Workspace Feed"}))
    );
    assert!(events.iter().all(|e| e.artifact.repository.as_deref() == Some("product")));
    assert_eq!(
        events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        (1..=14).collect::<Vec<_>>()
    );

    // Negative control: an uncommitted change is never an event, and a sweep
    // with nothing new appends nothing.
    write(local, "issues/uncommitted.md", "# not committed\n");
    let idle = sweep(log, &producer, &repository).await;
    assert_eq!(idle, RepositorySweep::default());
    assert_eq!(events_after(&db, &workspace, 14).await, Vec::new());
    std::fs::remove_file(local.join("issues/uncommitted.md")).expect("clean up");
}

/// Commits that add and delete an `issues/` file, change a milestone's
/// `:status:` and `:executive_summary:`, add a Glossary entry and add a spec
/// each produce exactly the expected classed events naming their artifacts; a
/// commit touching none produces only its version-control event.
#[tokio::test]
async fn e2e_feed_commit_derived_events() {
    let mut log = FailureLog::new("workspace-feed", "e2e_feed_commit_derived_events");
    let dir = tempfile::tempdir().expect("tempdir");
    for backend in backends(dir.path()) {
        let fixture = fixture().await;
        commit_derived_events_on(&mut log, &fixture, &backend).await;
    }
}

fn count(events: &[FeedEvent], kind: &str, commit: &str) -> usize {
    events
        .iter()
        .filter(|e| e.kind == kind && e.artifact.commit_sha.as_deref() == Some(commit))
        .count()
}

fn ref_events(events: &[FeedEvent]) -> Vec<(String, String, serde_json::Value)> {
    events
        .iter()
        .filter(|e| e.kind.starts_with("branch."))
        .map(|e| {
            (
                e.kind.clone(),
                e.artifact.ref_name.clone().unwrap_or_default(),
                e.payload.clone().unwrap_or_default(),
            )
        })
        .collect()
}

async fn ref_updates_once_on(log: &mut FailureLog, fixture: &Fixture, backend: &Backend) {
    let local = &fixture.local;
    let workspace = workspace_uid();
    let repository = tracked(fixture, &workspace, &["main", "feature/*"]);
    let cache = fixture.cache.path().join(backend.name());
    let base = git(local, &["rev-parse", "HEAD"]);

    let db = backend.open().await;
    let producer = CommitProducer::new(db.clone(), &cache);
    assert!(sweep(log, &producer, &repository).await.baselined);

    // A branch is created with a commit of its own, and main receives a push.
    git(local, &["checkout", "-q", "-b", "feature/x"]);
    write(local, "feature.txt", "x\n");
    let feature = commit_all(local, "feature work");
    git(local, &["push", "-q", "origin", "feature/x"]);
    git(local, &["checkout", "-q", "main"]);
    write(local, "main.txt", "m\n");
    let pushed = commit_all(local, "main work");
    git(local, &["push", "-q", "origin", "main"]);

    let first = sweep(log, &producer, &repository).await;
    assert_eq!(first.ref_updates, 2);
    let second = sweep(log, &producer, &repository).await;
    assert_eq!(
        second,
        RepositorySweep::default(),
        "a second sweep records nothing again"
    );
    let before_restart = WorkspaceFeedStore::new(db.pool()).head(&workspace).await.unwrap();

    // Restart: a new producer over a reopened database and the same cache.
    drop(producer);
    match Arc::try_unwrap(db) {
        Ok(db) => db.close().await,
        Err(_) => panic!("the database is still shared"),
    }
    let db = backend.open().await;
    let producer = CommitProducer::new(db.clone(), &cache);
    assert_eq!(
        sweep(log, &producer, &repository).await,
        RepositorySweep::default(),
        "after a restart nothing already recorded is recorded again"
    );

    // The branch is merged (a merge commit) and deleted.
    git(
        local,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge feature/x",
            "feature/x",
        ],
    );
    let merge = git(local, &["rev-parse", "HEAD"]);
    git(local, &["push", "-q", "origin", "main"]);
    git(local, &["push", "-q", "origin", "--delete", "feature/x"]);
    let third = sweep(log, &producer, &repository).await;
    assert_eq!(third.ref_updates, 2);
    assert_eq!(
        sweep(log, &producer, &repository).await,
        RepositorySweep::default()
    );

    // A force-push rewinds main over recorded commits, then moves it forward
    // again: two ref updates, no commit recorded twice.
    git(
        local,
        &[
            "push",
            "-q",
            "--force",
            "origin",
            &format!("{pushed}:refs/heads/main"),
        ],
    );
    let rewind = sweep(log, &producer, &repository).await;
    assert_eq!(
        (rewind.ref_updates, rewind.appended),
        (1, 1),
        "only the ref update"
    );
    git(
        local,
        &[
            "push",
            "-q",
            "--force",
            "origin",
            &format!("{merge}:refs/heads/main"),
        ],
    );
    let forward = sweep(log, &producer, &repository).await;
    assert_eq!(
        (forward.ref_updates, forward.appended),
        (1, 1),
        "only the ref update"
    );

    let events = events_after(&db, &workspace, 0).await;
    log.record(format_args!("{}: {events:#?}", backend.name()));
    assert!(
        before_restart >= 4,
        "vacuity: the first sweep recorded its events"
    );
    for commit in [&feature, &pushed] {
        assert_eq!(
            count(&events, kinds::COMMIT, commit),
            1,
            "{commit} recorded once"
        );
    }
    assert_eq!(
        count(&events, kinds::MERGE, &merge),
        1,
        "the merge recorded once, as a merge"
    );
    assert_eq!(
        count(&events, kinds::COMMIT, &merge),
        0,
        "a merge is not a plain commit"
    );
    assert_eq!(
        count(&events, kinds::COMMIT, &base),
        0,
        "baseline history is not news"
    );
    let refs = ref_events(&events);
    let json = |from: &str, to: Option<&str>, forced: bool| serde_json::json!({ "from": from, "to": to, "forced": forced });
    let feature_created = serde_json::json!({ "from": null, "to": feature, "forced": false });
    let mut expected_refs = vec![
        (
            kinds::BRANCH_CREATED.to_string(),
            "feature/x".to_string(),
            feature_created,
        ),
        (
            kinds::BRANCH_ADVANCED.to_string(),
            "main".to_string(),
            json(&base, Some(&pushed), false),
        ),
        (
            kinds::BRANCH_DELETED.to_string(),
            "feature/x".to_string(),
            json(&feature, None, false),
        ),
        (
            kinds::BRANCH_ADVANCED.to_string(),
            "main".to_string(),
            json(&pushed, Some(&merge), false),
        ),
        (
            kinds::BRANCH_ADVANCED.to_string(),
            "main".to_string(),
            json(&merge, Some(&pushed), true),
        ),
        (
            kinds::BRANCH_ADVANCED.to_string(),
            "main".to_string(),
            json(&pushed, Some(&merge), false),
        ),
    ];
    let mut actual_refs = refs;
    // Within one sweep the branches are visited by name; compare as multisets
    // per sweep by sorting both lists.
    expected_refs.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
    actual_refs.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
    assert_eq!(
        actual_refs,
        expected_refs,
        "{}: every ref update recorded once",
        backend.name()
    );
    // The forced flag belongs to the rewind, which follows the merge.
    let rewind = events
        .iter()
        .find(|e| e.payload.as_ref().is_some_and(|p| p["forced"] == true))
        .expect("the rewind");
    let merged = events.iter().find(|e| e.kind == kinds::MERGE).expect("the merge");
    assert!(
        merged.seq < rewind.seq,
        "the log keeps the order the updates happened in"
    );
    assert!(events.iter().all(|e| e.class == FeedClass::VersionControl));
}

/// Branch creation, a push, a merge and a branch deletion are each recorded
/// once across two sweeps and a restart; a force-push records the ref update
/// without re-recording reachable commits.
#[tokio::test]
async fn e2e_feed_ref_updates_once() {
    let mut log = FailureLog::new("workspace-feed", "e2e_feed_ref_updates_once");
    let dir = tempfile::tempdir().expect("tempdir");
    for backend in backends(dir.path()) {
        let fixture = fixture().await;
        ref_updates_once_on(&mut log, &fixture, &backend).await;
    }
}

/// A repository that cannot be fetched is reported and does not stop the
/// sweep of the others; a malformed branch declaration is refused.
#[tokio::test]
async fn an_unreachable_repository_does_not_stop_the_sweep() {
    let mut log = FailureLog::new("workspace-feed", "unreachable_repository");
    let fixture = fixture().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Backend::Sqlite(dir.path().join("feed.sqlite")).open().await;
    let producer = CommitProducer::new(db.clone(), fixture.cache.path());
    let workspace = workspace_uid();
    let good = tracked(&fixture, &workspace, &["main"]);
    let mut missing = tracked(&fixture, &workspace, &["main"]);
    missing.repository = "missing".into();
    missing.url = dir.path().join("does-not-exist.git").display().to_string();
    let mut malformed = tracked(&fixture, &workspace, &["bad..name"]);
    malformed.repository = "malformed".into();
    let reports = producer.sweep(&[missing, malformed, good]).await;
    log.record(format_args!("{reports:?}"));
    assert!(reports[0].outcome.is_err());
    assert!(
        reports[1]
            .outcome
            .as_ref()
            .is_err_and(|e| e.to_string().contains("invalid branch"))
    );
    assert!(reports[2].outcome.as_ref().is_ok_and(|o| o.baselined));
}

/// The periodic sweep (`spawn_commit_sweep`) records a push without being
/// called: it baselines the repository on its first tick and records the
/// commit on a later one.
#[tokio::test]
async fn the_periodic_sweep_records_a_push() {
    use ah_rest_server::workspace_feed::{StaticTrackedRepositories, spawn_commit_sweep};
    let mut log = FailureLog::new("workspace-feed", "periodic_sweep");
    let fixture = fixture().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Backend::Sqlite(dir.path().join("feed.sqlite")).open().await;
    let store = || WorkspaceFeedStore::new(db.pool());
    let workspace = workspace_uid();
    let repository = tracked(&fixture, &workspace, &["main"]);
    let producer = Arc::new(CommitProducer::new(db.clone(), fixture.cache.path()));
    let sweeper = spawn_commit_sweep(
        producer,
        Arc::new(StaticTrackedRepositories(vec![repository])),
        std::time::Duration::from_millis(50),
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !store().is_baselined(&workspace, "product").await.expect("baseline state") {
        assert!(
            std::time::Instant::now() < deadline,
            "the sweep never took a baseline"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    write(&fixture.local, "late.txt", "late\n");
    let late = commit_all(&fixture.local, "late work");
    git(&fixture.local, &["push", "-q", "origin", "main"]);
    let events = loop {
        let events = events_after(&db, &workspace, 0).await;
        if events.iter().any(|e| e.kind == kinds::BRANCH_ADVANCED) {
            break events;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the sweep never recorded the push"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    sweeper.abort();
    let _ = sweeper.await;
    log.record(format_args!("{events:#?}"));
    assert_eq!(count(&events, kinds::COMMIT, &late), 1);
}
