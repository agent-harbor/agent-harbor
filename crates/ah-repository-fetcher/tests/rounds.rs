// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RSF-M1: a round models what the remote did — pushes, force-pushes, new and
//! deleted branches, a default-branch change — and fetches only when the
//! probe shows a difference (`specs/Repository-State-Fetcher.md` § "A round").
//!
//! # Stand-ins
//!
//! Everything is real: local bare remotes, checkouts cloned from them, Git,
//! the daemon-owned mirrors and a migrated SQLite database. The one stand-in
//! is in `fetcher_probe_skips_fetch_when_nothing_changed`: the fetcher's Git
//! is a wrapper script that appends its arguments to a file and then runs the
//! real Git, because counting the `ls-remote` and `fetch` processes a round
//! starts is the property under test and nothing else observes it.

#![cfg(unix)]

mod common;

use ah_local_db::RemoteState;
use ah_repository_fetcher::{RepositoryEvent, RoundReport};
use common::{ORG, Remote, TestLog, base_environment, count_invocations, database, fetcher};
use tokio::sync::broadcast::error::TryRecvError;

fn recorded(report: RoundReport) -> (bool, Box<ah_local_db::RoundRecorded>) {
    match report {
        RoundReport::Recorded { fetched, recorded } => (fetched, recorded),
        RoundReport::Deferred(reason) => panic!("a daemon-owned mirror deferred: {reason}"),
    }
}

/// Pushes to the remote — an advance, a force-push, a new branch, a deleted
/// branch and `HEAD` moved to another branch — each appear in the model
/// after one round with the right tips, default branch and default tip;
/// `generation` increments once per changed round; an unchanged round
/// updates `confirmed_at` only and sends no notification.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetcher_models_push_new_branch_deletion_and_default_change() {
    let mut log = TestLog::new("fetcher_models_push_new_branch_deletion_and_default_change");
    let dir = tempfile::tempdir().expect("tempdir");
    let remote = Remote::new(dir.path(), "widget");
    let checkout = remote.clone_to(&dir.path().join("ws/widget"));
    let db = database(dir.path()).await;
    let environment = base_environment(&dir.path().join("home"), &[]);
    let fetcher = fetcher(db, dir.path(), environment, None);
    let mut events = fetcher.subscribe();

    let spec = fetcher
        .register_checkout(ORG, &checkout, "origin", Some(&dir.path().join("ws")), None)
        .await
        .expect("register the checkout");
    let id = spec.remote_id.clone();
    log.record(format_args!("remote {id}: {spec:?}"));

    // Each step: change the remote, run one round, and check the model.
    let mut generation = 0;
    let mut expect_round = |label: &str, fetched: bool, recorded: &ah_local_db::RoundRecorded| {
        log.record(format_args!("{label}: fetched={fetched} {recorded:?}"));
        generation += 1;
        assert!(fetched, "{label}: a changed remote is fetched");
        assert_eq!(
            recorded.record.generation, generation,
            "{label}: one increment"
        );
        assert_eq!(recorded.record.state, RemoteState::Ok, "{label}");
    };

    let first = remote.tip("main");
    let (fetched, round) = recorded(fetcher.run_round(ORG, &id).await.expect("first round"));
    expect_round("first", fetched, &round);
    assert_eq!(round.record.default_branch.as_deref(), Some("main"));
    assert_eq!(round.record.default_tip.as_deref(), Some(first.as_str()));
    let Ok(RepositoryEvent::RemoteChanged(changed)) = events.try_recv() else {
        panic!("the first round notifies a change");
    };
    assert_eq!(changed.generation, 1);
    assert_eq!(changed.default_branch.new.as_deref(), Some("main"));
    assert_eq!(changed.branches.len(), 1);

    // An advance.
    let advanced = remote.commit("second");
    remote.push("main");
    let (fetched, round) = recorded(fetcher.run_round(ORG, &id).await.expect("advance"));
    expect_round("advance", fetched, &round);
    assert_eq!(round.record.default_tip.as_deref(), Some(advanced.as_str()));
    assert_eq!(round.branches.len(), 1);
    assert_eq!(round.branches[0].old.as_deref(), Some(first.as_str()));

    // A force-push back over the advance.
    common::git(&remote.work, &["reset", "-q", "--hard", &first]);
    let forced = remote.commit("rewritten");
    remote.push("main");
    let (fetched, round) = recorded(fetcher.run_round(ORG, &id).await.expect("force-push"));
    expect_round("force-push", fetched, &round);
    assert_eq!(round.record.default_tip.as_deref(), Some(forced.as_str()));

    // A new branch.
    common::git(&remote.work, &["checkout", "-q", "-b", "feature"]);
    let feature = remote.commit("feature");
    remote.push("feature");
    let (fetched, round) = recorded(fetcher.run_round(ORG, &id).await.expect("new branch"));
    expect_round("new branch", fetched, &round);
    let branches = fetcher.branches(ORG, &id).await.expect("branches");
    assert_eq!(branches.get("feature"), Some(&feature));
    assert_eq!(branches.get("main"), Some(&forced));

    // A deleted branch.
    remote.delete("feature");
    let (fetched, round) = recorded(fetcher.run_round(ORG, &id).await.expect("deletion"));
    expect_round("deletion", fetched, &round);
    assert_eq!(round.branches[0].new, None);
    let branches = fetcher.branches(ORG, &id).await.expect("branches");
    assert_eq!(branches.keys().collect::<Vec<_>>(), ["main"]);

    // The default branch moved to another branch (pushed in the same round).
    common::git(&remote.work, &["checkout", "-q", "-b", "trunk"]);
    let trunk = remote.commit("trunk");
    remote.push("trunk");
    common::git(&remote.bare, &["symbolic-ref", "HEAD", "refs/heads/trunk"]);
    let (fetched, round) = recorded(fetcher.run_round(ORG, &id).await.expect("default change"));
    expect_round("default change", fetched, &round);
    assert_eq!(round.record.default_branch.as_deref(), Some("trunk"));
    assert_eq!(round.record.default_tip.as_deref(), Some(trunk.as_str()));
    assert_eq!(
        round.default_branch,
        Some((Some("main".into()), Some("trunk".into())))
    );

    // Drain the notifications of the changed rounds: one per round.
    let mut changes = 0;
    while let Ok(event) = events.try_recv() {
        assert!(
            matches!(event, RepositoryEvent::RemoteChanged(_)),
            "{event:?}"
        );
        changes += 1;
    }
    assert_eq!(
        changes, 5,
        "one notification per changed round after the first"
    );

    // An unchanged round: confirmed_at moves, nothing else, no notification.
    let before = fetcher.remote(ORG, &id).await.expect("read").expect("remote");
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let (fetched, round) = recorded(fetcher.run_round(ORG, &id).await.expect("unchanged"));
    log.record(format_args!("unchanged: {round:?}"));
    assert!(!fetched, "an unchanged remote is not fetched");
    assert!(!round.model_changed());
    assert_eq!(round.record.generation, before.generation);
    assert_eq!(round.record.changed_at, before.changed_at);
    assert!(
        round.record.confirmed_at > before.confirmed_at,
        "{:?} after {:?}",
        round.record.confirmed_at,
        before.confirmed_at
    );
    assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));
}

/// An unchanged remote costs one `ls-remote` and no `fetch`; a changed one
/// costs one `ls-remote` and one `fetch`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetcher_probe_skips_fetch_when_nothing_changed() {
    let mut log = TestLog::new("fetcher_probe_skips_fetch_when_nothing_changed");
    let dir = tempfile::tempdir().expect("tempdir");
    let remote = Remote::new(dir.path(), "widget");
    let checkout = remote.clone_to(&dir.path().join("ws/widget"));
    let invocations = dir.path().join("git-invocations.log");
    let wrapper = common::recording_git(dir.path(), &invocations);
    let db = database(dir.path()).await;
    let environment = base_environment(&dir.path().join("home"), &[]);
    let fetcher = fetcher(db, dir.path(), environment, Some(&wrapper));
    let id = fetcher
        .register_checkout(ORG, &checkout, "origin", None, None)
        .await
        .expect("register")
        .remote_id;

    let mut costs = Vec::new();
    for step in ["first", "unchanged", "pushed"] {
        if step == "pushed" {
            remote.commit("more");
            remote.push("main");
        }
        std::fs::write(&invocations, "").expect("reset the log");
        fetcher.run_round(ORG, &id).await.expect("round");
        let cost = (
            count_invocations(&invocations, "ls-remote", Some("--symref")),
            count_invocations(&invocations, "fetch", None),
        );
        log.record(format_args!(
            "{step}: {cost:?}\n{}",
            std::fs::read_to_string(&invocations).unwrap_or_default()
        ));
        costs.push(cost);
    }
    assert_eq!(
        costs,
        [(1, 1), (1, 0), (1, 1)],
        "see {}",
        log.path().display()
    );
    let model = fetcher.branches(ORG, &id).await.expect("branches");
    assert_eq!(model.get("main"), Some(&remote.tip("main")));
}

/// An organization's view of the model ([`RepositoryFetcher::state`],
/// `specs/Repository-State-Fetcher.md` § "Reading and subscribing") answers
/// what the rounds published for that organization: the remote's model, its
/// branches and their tips, and the remote a checkout's named remote maps
/// to; another organization's view answers none of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_organizations_view_reads_the_published_model() {
    let mut log = TestLog::new("an_organizations_view_reads_the_published_model");
    let dir = tempfile::tempdir().expect("tempdir");
    let remote = Remote::new(dir.path(), "widget");
    common::git(&remote.work, &["checkout", "-q", "-b", "feature"]);
    let feature = remote.commit("feature");
    remote.push("feature");
    common::git(&remote.work, &["checkout", "-q", "main"]);
    let main = remote.tip("main");
    let checkout = remote.clone_to(&dir.path().join("ws/widget"));
    let db = database(dir.path()).await;
    let environment = base_environment(&dir.path().join("home"), &[]);
    let fetcher = fetcher(db, dir.path(), environment, None);
    let spec = fetcher
        .register_checkout(ORG, &checkout, "origin", Some(&dir.path().join("ws")), None)
        .await
        .expect("register the checkout");
    let id = spec.remote_id.clone();
    let (_, round) = recorded(fetcher.run_round(ORG, &id).await.expect("round"));
    log.record(format_args!("round: {round:?}"));

    let state = fetcher.state(ORG);
    assert_eq!(state.org_id(), ORG);
    let branches = state.branches(&id).await.expect("branches");
    log.record(format_args!("branches: {branches:?}"));
    assert_eq!(
        branches,
        std::collections::BTreeMap::from([
            ("feature".to_string(), feature),
            ("main".to_string(), main.clone()),
        ])
    );
    assert_eq!(
        branches,
        fetcher.branches(ORG, &id).await.expect("the fetcher's branches")
    );
    let remotes = state.remotes().await.expect("remotes");
    assert_eq!(
        remotes.iter().map(|record| record.remote_id.as_str()).collect::<Vec<_>>(),
        [id.as_str()]
    );
    let record = state.remote(&id).await.expect("remote").expect("a model row");
    assert_eq!(record.default_tip.as_deref(), Some(main.as_str()));
    assert_eq!(record.generation, round.record.generation);
    let mapped = state
        .remote_for_checkout(&checkout, "origin")
        .await
        .expect("mapping")
        .expect("the checkout's remote");
    assert_eq!(mapped.remote_id, id);
    assert!(
        state
            .remote_for_checkout(&checkout, "upstream")
            .await
            .expect("mapping")
            .is_none(),
        "a remote name the checkout does not have maps to nothing"
    );

    let other = fetcher.state("org-b");
    assert!(other.remotes().await.expect("remotes").is_empty());
    assert!(other.remote(&id).await.expect("remote").is_none());
    assert!(other.branches(&id).await.expect("branches").is_empty());
    assert!(other.remote_for_checkout(&checkout, "origin").await.expect("mapping").is_none());
}
