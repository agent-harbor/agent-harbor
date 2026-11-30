// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RSF-M2: the workspace feed's commit producer is a consumer of the
//! repository state fetcher (`specs/Workspace-Feed.md` § "What the feed
//! carries"; `specs/Repository-State-Fetcher.md` § "Workspace feed commit
//! producer", RSF-AREQ2).
//!
//! * Every `git ls-remote` and `git fetch` is the fetcher's: each runs in a
//!   mirror the fetcher owns, one per round the test runs, and the feed's
//!   consumer (`spawn_commit_sweep`, woken by the fetcher's change
//!   notifications) adds none while it baselines and records a push.
//! * A push to a tracked branch reaches the feed log once.
//! * A force-push's abandoned tip is still a `--not` boundary after the
//!   mirror's maintenance has run: the feed keeps every tip it records, so
//!   the rewrite records the new commit alone and flags the update forced,
//!   instead of re-recording history it baselined.
//! * The producer's own `workspace-feed/` cache directory is removed when the
//!   server starts the feed on the fetcher.
//!
//! # Stand-ins
//!
//! The fetcher's Git program is a shell wrapper that appends its arguments
//! to a log and runs the real Git: the only way to see which process ran
//! which Git command, and in which repository (`-C`). The test plays the
//! fetcher's scheduler by running each round itself, so the rounds it counts
//! are exactly the rounds it ran. Everything else is real: a local bare
//! remote, the fetcher's mirrors and maintenance, the database and the
//! producer. Mirror maintenance runs after every round (a day in
//! production), and the mirror's object files are dated a month back before
//! the rewrite's round, because Git drops an unreachable object only once it
//! is older than `gc.pruneExpire` (two weeks by default;
//! <https://git-scm.com/docs/git-gc#_configuration>): without the feed's
//! keep, the abandoned tip would be dropped.

#![cfg(unix)]

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/feed_fetcher.rs"]
mod feed_fetcher;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_local_db::workspace_feed::kinds;
use ah_local_db::{Database, FeedEvent, PoolConfig, WorkspaceFeedStore};
use ah_process_output::ReliableOutput;
use ah_repository_fetcher::{Exclusions, RepositoryFetcher, RoundReport};
use ah_rest_server::workspace_feed::{
    CommitProducer, StaticTrackedRepositories, TrackedRepository, spawn_commit_sweep,
};
use failure_log::FailureLog;
use feed_fetcher::FeedFetcher;

const ORG: &str = "00000000-0000-0000-0000-000000000000";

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
            "init.defaultBranch=main",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn commit(work: &Path, file: &str) -> String {
    std::fs::write(work.join(file), format!("{file}\n")).expect("write");
    git(work, &["add", "-A"]);
    git(work, &["commit", "-q", "-m", file]);
    git(work, &["rev-parse", "HEAD"])
}

/// The absolute path of the `git` this process would run.
fn real_git() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").expect("PATH"))
        .map(|dir| dir.join("git"))
        .find(|candidate| candidate.is_file())
        .expect("git on PATH")
}

/// A `git` that appends its arguments, one invocation per line, to `log`,
/// then runs the real Git.
fn recording_git(dir: &Path, log: &Path) -> PathBuf {
    let wrapper = dir.join("recording-git");
    ah_test_process_tree::write_executable(
        &wrapper,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
            log.display(),
            real_git().display()
        ),
    )
    .expect("wrapper");
    wrapper
}

/// The logged invocations whose arguments contain the whole word `word`.
fn invocations(log: &Path, word: &str) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.split(' ').any(|w| w == word))
        .map(str::to_string)
        .collect()
}

/// Every network command logged so far runs in the fetcher's mirror of the
/// remote (its `-C`), and there are exactly `rounds` probes; answers the
/// fetch count.
fn assert_network_commands_are_the_fetchers(log: &Path, mirror: &Path, rounds: usize) -> usize {
    let probes = invocations(log, "ls-remote");
    let fetches = invocations(log, "fetch");
    let prefix = format!("-C {} ", mirror.display());
    for line in probes.iter().chain(&fetches) {
        assert!(
            line.starts_with(&prefix),
            "a network command ran outside the fetcher's mirror: {line}"
        );
    }
    assert_eq!(
        probes.len(),
        rounds,
        "one probe per fetcher round and none else: {probes:#?}"
    );
    assert!(
        fetches.len() <= rounds,
        "at most one fetch per fetcher round: {fetches:#?}"
    );
    fetches.len()
}

/// Date every file under the mirror's object directory a month back.
fn age_objects(mirror: &Path) {
    let month_ago = chrono::Local::now() - chrono::Duration::days(31);
    let stamp = month_ago.format("%Y%m%d%H%M").to_string();
    let mut stack = vec![mirror.join("objects")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("objects") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let status =
                    Command::new("touch").args(["-t", &stamp]).arg(&path).status().expect("touch");
                assert!(status.success());
            }
        }
    }
}

async fn round(fetcher: &RepositoryFetcher, id: &str) {
    match fetcher.run_round(ORG, id).await.expect("round") {
        RoundReport::Recorded { recorded, .. } => assert_eq!(
            recorded.record.state,
            ah_local_db::RemoteState::Ok,
            "{recorded:?}"
        ),
        RoundReport::Deferred(reason) => panic!("deferred: {reason}"),
    }
}

async fn events(db: &Database, workspace: &str) -> Vec<FeedEvent> {
    WorkspaceFeedStore::new(db.pool())
        .read_after(ORG, workspace, 0, 10_000)
        .await
        .expect("read")
}

fn commit_events<'a>(events: &'a [FeedEvent], sha: &str) -> Vec<&'a FeedEvent> {
    events
        .iter()
        .filter(|e| e.kind == kinds::COMMIT && e.artifact.commit_sha.as_deref() == Some(sha))
        .collect()
}

/// Wait until `events` of `workspace` hold a `branch.advanced` to `tip`.
async fn wait_for_advance(db: &Database, workspace: &str, tip: &str) -> Vec<FeedEvent> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let events = events(db, workspace).await;
        if events.iter().any(|e| {
            e.kind == kinds::BRANCH_ADVANCED && e.artifact.commit_sha.as_deref() == Some(tip)
        }) {
            return events;
        }
        assert!(
            Instant::now() < deadline,
            "the feed never recorded the move to {tip}: {events:#?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn feed_runs_no_git_network_command_of_its_own() {
    let mut log = FailureLog::new("workspace-feed", "feed_on_fetcher");
    let dir = tempfile::tempdir().expect("tempdir");
    let bare = dir.path().join("product.git");
    let work = dir.path().join("work");
    git(
        dir.path(),
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            &bare.display().to_string(),
        ],
    );
    git(
        dir.path(),
        &["init", "-q", "-b", "main", &work.display().to_string()],
    );
    let base = commit(&work, "first.txt");
    let push = |refspec: &str| {
        git(
            &work,
            &[
                "push",
                "-q",
                "--force",
                &bare.display().to_string(),
                refspec,
            ],
        )
    };
    push("main:main");

    let db = Arc::new(
        Database::open_sqlite_path(&dir.path().join("feed.sqlite"), &PoolConfig::default())
            .await
            .expect("open SQLite"),
    );
    let git_log = dir.path().join("git.log");
    let wrapper = recording_git(dir.path(), &git_log);
    let fetcher_root = dir.path().join("fetcher");
    let fetcher = FeedFetcher::new(&db, &fetcher_root)
        .git_program(&wrapper)
        .maintained_every_round()
        .build();
    let workspace = format!(
        "ws_{}",
        uuid::Uuid::new_v4().simple().to_string().to_uppercase()
    );
    let url = bare.display().to_string();
    let repository = TrackedRepository {
        org_id: ORG.to_string(),
        workspace_uid: workspace.clone(),
        repository: "product".to_string(),
        url: url.clone(),
        branches: vec!["main".to_string()],
    };

    // The remote is in the fetcher's set (an enrolled workspace's
    // repository), and the fetcher's first round models it.
    let id = fetcher
        .register_remote_url(ORG, &url, &Exclusions::default())
        .await
        .expect("register")
        .expect("not excluded")
        .remote_id;
    let mut rounds = 0;
    round(&fetcher, &id).await;
    rounds += 1;
    let mirror = fetcher.mirror(ORG, &id).expect("mirror").path;
    assert!(
        mirror.starts_with(&fetcher_root),
        "the fetcher's own mirror: {}",
        mirror.display()
    );

    // The feed's consumer: a pass at once, then on the fetcher's change
    // notifications (its own periodic pass is an hour away).
    let producer = Arc::new(CommitProducer::new(db.clone(), Arc::clone(&fetcher)));
    let consumer = spawn_commit_sweep(
        producer,
        Arc::new(StaticTrackedRepositories(vec![repository])),
        Duration::from_secs(3600),
    );
    let store = WorkspaceFeedStore::new(db.pool());
    let deadline = Instant::now() + Duration::from_secs(60);
    while !store.is_baselined(ORG, &workspace, "product").await.expect("baseline state") {
        assert!(Instant::now() < deadline, "the feed never took a baseline");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    log.record(format_args!(
        "after baseline:\n{}",
        std::fs::read_to_string(&git_log).unwrap_or_default()
    ));
    assert_network_commands_are_the_fetchers(&git_log, &mirror, rounds);
    assert_eq!(
        store.ref_tips(ORG, &workspace, "product").await.expect("tips").get("main"),
        Some(&base)
    );

    // A push to the tracked branch; the fetcher's round sees it, and the
    // feed records it from the fetcher's model and mirror.
    let pushed = commit(&work, "second.txt");
    push("main:main");
    round(&fetcher, &id).await;
    rounds += 1;
    wait_for_advance(&db, &workspace, &pushed).await;
    // Long enough for a duplicate to show.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let recorded = events(&db, &workspace).await;
    log.record(format_args!(
        "after the push: {recorded:#?}\n{}",
        std::fs::read_to_string(&git_log).unwrap_or_default()
    ));
    assert_eq!(
        commit_events(&recorded, &pushed).len(),
        1,
        "the push is recorded once"
    );
    assert_network_commands_are_the_fetchers(&git_log, &mirror, rounds);

    // A force-push abandons the recorded tip; the mirror is maintained (with
    // its objects aged past `gc.pruneExpire`) in the round that sees it.
    git(&work, &["reset", "-q", "--hard", &base]);
    let rewrite = commit(&work, "rewrite.txt");
    push("main:main");
    age_objects(&mirror);
    round(&fetcher, &id).await;
    rounds += 1;
    let recorded = wait_for_advance(&db, &workspace, &rewrite).await;
    log.record(format_args!(
        "after the rewrite: {recorded:#?}\n{}",
        std::fs::read_to_string(&git_log).unwrap_or_default()
    ));
    let reader = fetcher.mirror_reader(ORG, &id).expect("reader");
    assert!(
        reader.has_commit(&pushed),
        "the abandoned tip survived the mirror's maintenance"
    );
    let advance = recorded
        .iter()
        .find(|e| {
            e.kind == kinds::BRANCH_ADVANCED && e.artifact.commit_sha.as_deref() == Some(&rewrite)
        })
        .expect("the rewrite's ref event");
    assert_eq!(
        advance.payload.as_ref().and_then(|p| p.get("forced")).and_then(|f| f.as_bool()),
        Some(true),
        "the abandoned tip was a boundary, so the update is known to be forced: {advance:?}"
    );
    assert_eq!(commit_events(&recorded, &rewrite).len(), 1);
    assert!(
        commit_events(&recorded, &base).is_empty(),
        "baselined history is not recorded again: the abandoned tip bounded the walk"
    );
    assert_network_commands_are_the_fetchers(&git_log, &mirror, rounds);

    consumer.abort();
    let _ = consumer.await;
}

/// The producer's own fetch cache (`<project materializer dir>/workspace-feed/`,
/// where it kept a bare repository per tracked repository before RSF-M2) is
/// retired: the server that starts the feed on the fetcher removes it, and
/// nothing else of the project materializer directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_feeds_own_cache_is_removed_at_first_start() {
    use ah_rest_server::config::ServerConfig;
    use ah_rest_server::dependencies::DefaultServerDependencies;
    use ah_rest_server::server::Server;

    let dir = tempfile::tempdir().expect("tempdir");
    let materializer_dir = dir.path().join("project-materializer");
    let cache = materializer_dir.join("workspace-feed");
    let old_mirror = cache.join("0123456789abcdef0123456789abcdef.git");
    std::fs::create_dir_all(old_mirror.join("objects")).expect("old cache");
    std::fs::write(old_mirror.join("HEAD"), "ref: refs/heads/main\n").expect("HEAD");
    let kept = materializer_dir.join("state").join("keep.txt");
    std::fs::create_dir_all(kept.parent().expect("parent")).expect("state dir");
    std::fs::write(&kept, "not the feed's\n").expect("state file");

    let mut config = ServerConfig {
        database_path: dir.path().join("server.sqlite").display().to_string(),
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        ..Default::default()
    };
    config.execution.project_materializer_dir = Some(materializer_dir.clone());
    let state = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies")
        .into_state();
    let server = Server::with_state(config, state).await.expect("server");
    let deadline = Instant::now() + Duration::from_secs(30);
    while std::fs::symlink_metadata(&cache).is_ok() {
        assert!(
            Instant::now() < deadline,
            "the feed's old cache {} is still there",
            cache.display()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(kept.is_file(), "nothing else of the directory is removed");
    drop(server);
}
