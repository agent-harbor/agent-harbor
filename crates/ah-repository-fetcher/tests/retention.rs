// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RSF-M1 stage 2: retained commits and `MirrorReader`
//! (`specs/Repository-State-Fetcher.md` § "Reading and subscribing").
//! A kept commit survives deletion of its branch on the remote, the round's
//! prune and the mirror's maintenance; a commit only in a checkout is copied
//! into the mirror by `keep` (the checkout unchanged) and is then readable
//! through `MirrorReader`; `release` lets maintenance drop it once no key
//! holds it; a transient checkout alternate reads the checkout's objects for
//! one command and leaves nothing behind.
//!
//! # Stand-ins
//!
//! None for Git: real remotes, checkouts, mirrors, rounds and Git's own
//! maintenance. Two settings make the test observable in seconds: the
//! mirrors are maintained after every round (a day in production), and the
//! mirror's object files are dated a month back before a round, because Git
//! drops an unreachable object only once it is older than `gc.pruneExpire`
//! (two weeks by default; <https://git-scm.com/docs/git-gc#_configuration>).
//! The ageing is what makes "survives maintenance" mean something: without
//! the keep, Git would drop the object. Each case runs on a full mirror,
//! where reachability alone decides, and on the daemon's default blob-less
//! one.

#![cfg(unix)]

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ah_repository_fetcher::{FetcherConfig, KeepOutcome, MirrorFilter, RoundReport};
use common::{ORG, Remote, TestLog, base_environment, configured_fetcher, database, git};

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
                let status = std::process::Command::new("touch")
                    .args(["-t", &stamp])
                    .arg(&path)
                    .status()
                    .expect("touch");
                assert!(status.success());
            }
        }
    }
}

/// The checkout's refs and configuration, to show `keep` reads it only.
fn checkout_state(checkout: &Path) -> String {
    let refs = git(checkout, &["for-each-ref"]);
    let config = std::fs::read_to_string(checkout.join(".git/config")).expect("config");
    let alternates = checkout.join(".git/objects/info/alternates").exists();
    format!("{refs}\n{config}\nalternates={alternates}")
}

async fn round(fetcher: &ah_repository_fetcher::RepositoryFetcher, id: &str) {
    match fetcher.run_round(ORG, id).await.expect("round") {
        RoundReport::Recorded { recorded, .. } => {
            assert_eq!(
                recorded.record.state,
                ah_local_db::RemoteState::Ok,
                "{recorded:?}"
            );
        }
        RoundReport::Deferred(reason) => panic!("deferred: {reason}"),
    }
}

async fn exercise(log: &mut TestLog, filter: MirrorFilter) {
    let dir = tempfile::tempdir().expect("tempdir");
    let remote = Remote::new(dir.path(), "widget");
    // A branch the remote will delete, as a forge deletes a merged head.
    git(&remote.work, &["checkout", "-q", "-b", "feature"]);
    let head = remote.commit("feature-work");
    remote.push("feature");
    git(&remote.work, &["checkout", "-q", "main"]);
    let checkout = remote.clone_to(&dir.path().join("ws/widget"));

    let config = FetcherConfig {
        filter,
        ..FetcherConfig::daemon()
    };
    let db = database(dir.path()).await;
    // Maintenance after every round.
    let fetcher = configured_fetcher(
        Arc::clone(&db),
        dir.path(),
        base_environment(&dir.path().join("home"), &[]),
        None,
        &config,
        Duration::ZERO,
    );
    let spec = fetcher
        .register_checkout(ORG, &checkout, "origin", None, None)
        .await
        .expect("register");
    let id = spec.remote_id.clone();
    round(&fetcher, &id).await;
    let mirror = fetcher.mirror(ORG, &id).expect("mirror").path;

    // Keep the head; delete its branch on the remote; prune and maintain.
    assert_eq!(
        fetcher.keep(ORG, &id, "badges", &head, "pr-1", None).await.expect("keep"),
        KeepOutcome::Pinned
    );
    remote.delete("feature");
    age_objects(&mirror);
    round(&fetcher, &id).await;
    let reader = fetcher.mirror_reader(ORG, &id).expect("reader");
    log.record(format_args!(
        "{filter:?} after prune: {}",
        reader.text(&["for-each-ref"]).expect("refs")
    ));
    assert!(
        !fetcher.branches(ORG, &id).await.expect("branches").contains_key("feature"),
        "the model no longer has the deleted branch"
    );
    assert!(
        reader
            .text(&["show-ref"])
            .expect("refs")
            .contains(&format!("refs/rsf/keep/badges/{head}")),
        "the head stays pinned"
    );
    assert!(
        reader.has_commit(&head),
        "{filter:?}: the kept head survives prune and maintenance"
    );

    // A commit only in the checkout: copied by keep, the checkout unchanged.
    git(&checkout, &["checkout", "-q", "-b", "local-only"]);
    std::fs::write(checkout.join("local.txt"), "local\n").expect("write");
    git(&checkout, &["add", "-A"]);
    git(
        &checkout,
        &[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-q",
            "-m",
            "local only",
        ],
    );
    let local = git(&checkout, &["rev-parse", "HEAD"]);
    let before = checkout_state(&checkout);
    assert!(!reader.has_commit(&local));
    assert!(
        fetcher.keep(ORG, &id, "badges", &local, "pr-2", None).await.is_err(),
        "a commit the mirror lacks needs a checkout to copy it from"
    );
    assert_eq!(
        fetcher
            .keep(ORG, &id, "badges", &local, "pr-2", Some(&checkout))
            .await
            .expect("keep from the checkout"),
        KeepOutcome::CopiedFromCheckout
    );
    // A second key holds the same commit.
    assert_eq!(
        fetcher
            .keep(ORG, &id, "badges", &local, "pr-3", Some(&checkout))
            .await
            .expect("again"),
        KeepOutcome::Pinned
    );
    assert_eq!(
        checkout_state(&checkout),
        before,
        "keep only reads the checkout"
    );
    assert!(reader.has_commit(&local), "readable through MirrorReader");
    assert_eq!(
        reader.text(&["rev-list", "--count", &local]).expect("rev-list"),
        "2",
        "the remote's first commit and the checkout's own"
    );
    assert!(reader.is_ancestor(&spec_main(&fetcher, &id).await, &local).expect("ancestry"));
    assert!(
        !reader.text(&["for-each-ref"]).expect("refs").contains("refs/rsf/staging/"),
        "the staging ref is gone"
    );
    assert!(
        reader.bytes(&["update-ref", "refs/x", &local]).is_err(),
        "readers only read"
    );
    let written = dir.path().join("written-by-a-reader");
    let output = format!("--output={}", written.display());
    assert!(
        reader.bytes(&["log", "-p", &output, &local]).is_err() && !written.exists(),
        "a read-only command cannot be made to write a file"
    );

    // Maintenance with the copied commit pinned. In the blob-less mirror its
    // parents are promisor objects, outside the pack Git's repack writes, so
    // a reachability bitmap of that pack cannot be written; maintenance runs
    // without one (`repack.writeBitmaps=false`) and succeeds. It writes its
    // stamp only when `git maintenance` succeeds, and a failure would only be
    // logged by the round.
    let stamp = mirror.join("rsf-maintained-at");
    std::fs::remove_file(&stamp).expect("every round so far maintained the mirror");
    round(&fetcher, &id).await;
    assert!(
        stamp.is_file(),
        "{filter:?}: maintenance succeeds with a commit copied from a checkout pinned"
    );
    assert!(
        reader.has_commit(&local),
        "the pinned copy survives maintenance"
    );

    // A transient alternate reads a checkout's commit for one command and
    // leaves no lasting dependency.
    std::fs::write(checkout.join("unkept.txt"), "unkept\n").expect("write");
    git(&checkout, &["add", "-A"]);
    git(
        &checkout,
        &[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-q",
            "-m",
            "unkept",
        ],
    );
    let unkept = git(&checkout, &["rev-parse", "HEAD"]);
    let with_checkout = fetcher
        .mirror_reader(ORG, &id)
        .expect("reader")
        .with_checkout_alternate(&checkout)
        .expect("alternate");
    assert!(
        with_checkout.has_commit(&unkept),
        "the alternate supplies the checkout's commit"
    );
    assert!(with_checkout.is_ancestor(&local, &unkept).expect("ancestry"));
    assert!(
        !reader.has_commit(&unkept),
        "only for the reader that names the checkout"
    );
    assert!(
        !mirror.join("objects/info/alternates").exists(),
        "no alternate is written to the mirror"
    );

    // Releasing one key keeps the commit; releasing the last unpins it, and
    // the next maintenance drops it.
    assert!(fetcher.release(ORG, &id, "badges", "pr-2").await.expect("release").is_empty());
    assert!(reader.has_commit(&local));
    assert_eq!(
        fetcher.release(ORG, &id, "badges", "pr-3").await.expect("release"),
        vec![local.clone()]
    );
    age_objects(&mirror);
    round(&fetcher, &id).await;
    log.record(format_args!(
        "{filter:?} after release: {}",
        reader.text(&["for-each-ref"]).expect("refs")
    ));
    assert!(
        !reader.has_commit(&local),
        "{filter:?}: the released commit is dropped"
    );
    assert!(reader.has_commit(&head), "the head another key keeps stays");
    let keeps = ah_local_db::RepositoryFetcherStore::new(db.pool())
        .keeps(ORG, &id)
        .await
        .expect("keeps");
    assert_eq!(keeps.len(), 1, "{keeps:?}");
}

/// The remote's `main` tip in the model.
async fn spec_main(fetcher: &ah_repository_fetcher::RepositoryFetcher, id: &str) -> String {
    fetcher.branches(ORG, id).await.expect("branches")["main"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keep_retains_a_head_deleted_on_the_remote_and_copies_from_a_checkout() {
    let mut log =
        TestLog::new("keep_retains_a_head_deleted_on_the_remote_and_copies_from_a_checkout");
    exercise(&mut log, MirrorFilter::None).await;
    exercise(&mut log, MirrorFilter::BlobNone).await;
}

/// A `keep` of a commit under one key racing a `release` of the same commit
/// under another (stage 2 review item): without the per-remote keep guard the
/// release could find no other key holding the commit, the keep pin it and
/// record its row, and the release then delete the pin, leaving a kept
/// commit with no ref behind it. After every race the store and the mirror
/// agree: the commit is recorded as kept exactly when it is pinned.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_keep_racing_a_release_of_the_same_commit_never_leaves_a_row_without_its_pin() {
    let mut log = TestLog::new("a_keep_racing_a_release_of_the_same_commit");
    let dir = tempfile::tempdir().expect("tempdir");
    let remote = Remote::new(dir.path(), "widget");
    let checkout = remote.clone_to(&dir.path().join("ws/widget"));
    let db = database(dir.path()).await;
    let fetcher = configured_fetcher(
        Arc::clone(&db),
        dir.path(),
        base_environment(&dir.path().join("home"), &[]),
        None,
        &FetcherConfig {
            low_priority: false,
            ..FetcherConfig::daemon()
        },
        Duration::from_secs(24 * 60 * 60),
    );
    let id = fetcher
        .register_checkout(ORG, &checkout, "origin", None, None)
        .await
        .expect("register")
        .remote_id;
    round(&fetcher, &id).await;
    let commit = remote.tip("main");
    let pin = format!("refs/rsf/keep/badges/{commit}");
    let store = ah_local_db::RepositoryFetcherStore::new(db.pool());
    for attempt in 0..25 {
        fetcher.keep(ORG, &id, "badges", &commit, "old", None).await.expect("keep old");
        let (kept, released) = tokio::join!(
            fetcher.keep(ORG, &id, "badges", &commit, "new", None),
            fetcher.release(ORG, &id, "badges", "old"),
        );
        kept.expect("keep new");
        released.expect("release old");
        let rows = store.keeps(ORG, &id).await.expect("keeps");
        let pinned = fetcher
            .mirror_reader(ORG, &id)
            .expect("reader")
            .text(&["for-each-ref", "--format=%(refname)", &pin])
            .expect("refs");
        log.record(format_args!(
            "attempt {attempt}: rows {rows:?}, pin {pinned:?}"
        ));
        assert_eq!(rows.len(), 1, "attempt {attempt}: {rows:?}");
        assert_eq!(pinned, pin, "attempt {attempt}: a kept commit lost its pin");
        assert_eq!(
            fetcher.release(ORG, &id, "badges", "new").await.expect("release new"),
            vec![commit.clone()]
        );
    }
}
