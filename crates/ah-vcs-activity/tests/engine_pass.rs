// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAM-M1: what one pass of the counting engine counts, reads and reports
//! (`specs/VCS-Activity-Metrics.md` § "Which commits" rule 1,
//! § "Deduplication", § "Computation and cost", § "Configuration"):
//!
//! - `vam_selected_repositories_are_counted_and_reported_per_remote`:
//!   `exclude-repos` and `include-repos` narrow the counted remotes (an
//!   excluded one has no series, `Engine::counts` is false for it and its
//!   `RemoteChanged` calls for no pass), and each counted remote's status
//!   (`Report::remotes`, stored for `ah vcs-activity status`) names its
//!   canonical form, organization, remote id and mirror kind, its branches
//!   and commits in the window, and the size of its daemon-owned mirror's
//!   object store.
//! - `vam_a_commit_cached_under_an_older_version_is_read_again`: the cache is
//!   keyed by the file-type map and counting rules versions; a row read under
//!   an older version of either is read again, never counted as it is.
//! - `vam_the_patch_id_read_from_the_mirror_decides_what_is_one_change`: the
//!   same patch under two messages is one change, and two patches under one
//!   message within 14 days are two (a commit with a patch id is never
//!   absorbed by the message rule).
//! - `vam_unreadable_commits_are_pending_and_read_at_the_next_pass`: with the
//!   forge unreachable and no checkout to lend the blobs, the commits whose
//!   blobs are missing are `blob_unavailable` and the rest of their batch is
//!   counted; the next pass, with the forge back, reads them.
//!
//! Fixtures: `common` (module documentation).
//!
//! # Mocks
//!
//! None: real Git repositories, the real fetcher with blob-less mirrors, a
//! real migrated SQLite database and the real engine; the test clock is the
//! only substitution. The unreachable forge is the fixture's bare repository
//! moved away (with the working clone, the checkout that would otherwise lend
//! its blobs), and one test rewrites cache rows through `VcsActivityStore` as
//! a build with older versions would have written them.

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ah_local_db::VcsActivityStore;
use ah_vcs_activity::report::{KindCounts, LineCounts, RemoteStatus};
use ah_vcs_activity::{COUNTING_RULES_VERSION, FILE_TYPE_MAP_VERSION, Report};
use common::{ALICE, BOB, DAY, ORG, World, commits, lines, lines_of, repo, unix_now};

/// The bytes of every file under `dir`, no link followed: the size of an
/// object store as `RemoteStatus::objects_bytes` documents it.
fn tree_bytes(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .expect("read the directory")
        .map(|entry| {
            let path = entry.expect("a directory entry").path();
            let meta = std::fs::symlink_metadata(&path).expect("its metadata");
            if meta.is_dir() {
                tree_bytes(&path)
            } else if meta.is_file() {
                meta.len()
            } else {
                0
            }
        })
        .sum()
}

/// `path` with `.offline` appended to its file name: where a test moves a
/// fixture repository to make it unreachable.
fn offline(path: &Path) -> PathBuf {
    let mut name = path.file_name().expect("a file name").to_os_string();
    name.push(".offline");
    path.with_file_name(name)
}

/// Rule 1 of "Which commits" and § "Configuration": `exclude-repos` removes a
/// repository from the counted set and `include-repos` limits the set to what
/// it names (canonical forms). A remote the last pass considered and did not
/// count calls for no pass on its `RemoteChanged`; a counted one, or one the
/// last pass did not see, does. The report holds one status per counted
/// remote (§ "Computation and cost", "Blobs": what `ah vcs-activity status`
/// shows from the stored report), with the size of a daemon-owned mirror's
/// object store, every byte of it.
#[tokio::test(flavor = "multi_thread")]
async fn vam_selected_repositories_are_counted_and_reported_per_remote() {
    let now = unix_now();
    let mut world = World::new().await;
    // Seeds at different dates: two unrelated repositories (two families).
    let alpha = world.forge("acme", "alpha", now - 10 * DAY);
    let beta = world.forge("acme", "beta", now - 11 * DAY);
    alpha.commit(
        &ALICE,
        now - 2 * DAY,
        "alpha work",
        &[("src/a.rs", Some(b"a\n"))],
    );
    alpha.push("main");
    beta.commit(&BOB, now - DAY, "beta work", &[("src/b.rs", Some(b"b\n"))]);
    beta.push("main");
    let alpha_id = world.track(&alpha).await;
    let beta_id = world.track(&beta).await;
    let (a, b) = (repo(&alpha), repo(&beta));

    let engine = world.engine(|settings| settings.exclude_repos = vec![b.clone()]);
    assert!(
        !engine.counts(ORG, &alpha_id).await,
        "nothing is counted before a pass"
    );
    assert!(
        engine.wants_pass_for(ORG, &beta_id).await,
        "a remote no pass considered may be one to count"
    );

    let report = engine.pass(now).await.expect("pass");
    assert_eq!(
        commits(&report, &a, ALICE.email, "7d"),
        Some(1),
        "{report:#?}"
    );
    let excluded: Vec<_> = report
        .series
        .iter()
        .filter(|series| series.labels.get("repo") == Some(&b))
        .collect();
    assert!(
        excluded.is_empty(),
        "the excluded repository has series: {excluded:#?}"
    );
    assert!(engine.counts(ORG, &alpha_id).await, "{report:#?}");
    assert!(
        !engine.counts(ORG, &beta_id).await,
        "the excluded remote is counted: {report:#?}"
    );
    assert!(engine.wants_pass_for(ORG, &alpha_id).await);
    assert!(
        !engine.wants_pass_for(ORG, &beta_id).await,
        "a change of the excluded remote calls for a pass"
    );
    assert!(engine.wants_pass_for(ORG, "a-remote-new-to-the-model").await);

    // One status, the counted remote's; its mirror is the daemon's.
    assert_eq!(report.remotes.len(), 1, "{:#?}", report.remotes);
    let status = &report.remotes[0];
    assert_eq!(
        status,
        &RemoteStatus {
            repo: a.clone(),
            org_id: ORG.to_string(),
            remote_id: alpha_id.clone(),
            mirror_kind: "daemon".to_string(),
            branches: 1,
            commits_in_window: 2,
            objects_bytes: status.objects_bytes,
            error: None,
        }
    );
    assert!(
        status.objects_bytes.is_some_and(|bytes| bytes > 0),
        "a daemon-owned mirror's object store is not empty: {status:?}"
    );
    let (_, stored) = VcsActivityStore::new(world.db.pool())
        .report()
        .await
        .expect("read the stored report")
        .expect("the pass stored its report");
    let stored: Report = serde_json::from_value(stored).expect("a stored report");
    assert_eq!(stored, report, "the stored report is the pass's");

    // A pass that walks and reads nothing new reports the same status, and
    // the object store's size as it is now.
    let objects = world
        .fetcher
        .mirror_reader(ORG, &alpha_id)
        .expect("the mirror's reader")
        .path()
        .join("objects");
    let again = engine.pass(now).await.expect("pass");
    let bytes = tree_bytes(&objects);
    assert_eq!(
        again.remotes,
        vec![RemoteStatus {
            objects_bytes: Some(bytes),
            ..status.clone()
        }],
        "{} holds {bytes} bytes",
        objects.display()
    );

    // `include-repos` narrows the same set from the other side.
    let only_beta = world.engine(|settings| {
        settings.include_repos = vec!["github.com/acme/b*".to_string()];
    });
    let report = only_beta.pass(now).await.expect("pass");
    let counted: Vec<&str> = report.remotes.iter().map(|s| s.repo.as_str()).collect();
    assert_eq!(counted, [b.as_str()], "{report:#?}");
    assert_eq!(commits(&report, &b, BOB.email, "7d"), Some(1));
    assert_eq!(commits(&report, &a, ALICE.email, "7d"), None);
    assert!(only_beta.counts(ORG, &beta_id).await);
    assert!(!only_beta.counts(ORG, &alpha_id).await);
}

/// § "Computation and cost", "Incremental": the cache is keyed by commit id
/// and the two versions of `ah_vcs_activity_info`, so a commit cached under
/// an older file-type map, or under older counting rules, is read again at
/// the next pass and counted as read now, never as the old row says.
#[tokio::test(flavor = "multi_thread")]
async fn vam_a_commit_cached_under_an_older_version_is_read_again() {
    let now = unix_now();
    let mut world = World::new().await;
    // The seed is older than the walk reaches: the one cached commit is
    // Alice's.
    let forge = world.forge("acme", "versions", now - 120 * DAY);
    forge.commit(
        &ALICE,
        now - 2 * DAY,
        "the library",
        &[("src/lib.rs", Some(b"1\n2\n3\n"))],
    );
    forge.push("main");
    world.track(&forge).await;
    let engine = world.engine(|_| {});
    let r = repo(&forge);
    let alice = ALICE.email;
    let first = engine.pass(now).await.expect("pass");
    let read = lines_of(&first, &r, alice, "7d");
    let expected: BTreeMap<(String, String), u64> =
        [(("rust".to_string(), "added".to_string()), 3)].into_iter().collect();
    assert_eq!(read, expected, "{first:#?}");

    // What an older build would have cached: other lines, under an older
    // version of one key or the other.
    let stale = serde_json::to_value(LineCounts(
        [(
            "text".to_string(),
            KindCounts {
                added: 9,
                removed: 0,
                edited: 0,
            },
        )]
        .into_iter()
        .collect(),
    ))
    .expect("encode the lines");
    let cache = VcsActivityStore::new(world.db.pool());
    for (file_type_map, counting_rules) in [
        (FILE_TYPE_MAP_VERSION - 1, COUNTING_RULES_VERSION),
        (FILE_TYPE_MAP_VERSION, COUNTING_RULES_VERSION - 1),
    ] {
        let mut rows = cache.commits(ORG).await.expect("the cached commits");
        assert_eq!(rows.len(), 1, "{rows:#?}");
        for row in &mut rows {
            row.file_type_map = file_type_map;
            row.counting_rules = counting_rules;
            row.lines = stale.clone();
        }
        cache.upsert_commits(&rows).await.expect("rewrite the rows");

        let report = engine.pass(now).await.expect("pass");
        assert_eq!(
            lines_of(&report, &r, alice, "7d"),
            expected,
            "a row of file-type map {file_type_map} and counting rules \
             {counting_rules} was counted as cached: {report:#?}"
        );
        assert_eq!(commits(&report, &r, alice, "7d"), Some(1));
        let rows = cache.commits(ORG).await.expect("the cached commits");
        assert!(
            rows.iter().all(|row| row.file_type_map == FILE_TYPE_MAP_VERSION
                && row.counting_rules == COUNTING_RULES_VERSION),
            "the row was not read again: {rows:#?}"
        );
    }
}

/// § "Deduplication": commits of one family with the same blinded patch id
/// (read from the mirror with the periodic merge detector's options) are one
/// change, whatever their messages; the message rule matches only commits
/// without a patch id, so two different patches under one message, a day
/// apart, are two changes.
#[tokio::test(flavor = "multi_thread")]
async fn vam_the_patch_id_read_from_the_mirror_decides_what_is_one_change() {
    let now = unix_now();
    let mut world = World::new().await;
    let forge = world.forge("acme", "patches", now - 120 * DAY);
    // Bob's fix on a topic branch, and the same patch made again on main
    // under another message.
    forge.git(&["checkout", "-q", "-b", "topic"]);
    forge.commit(
        &BOB,
        now - 5 * DAY,
        "fix: the parser",
        &[("src/parse.rs", Some(b"p\n"))],
    );
    forge.push("topic");
    forge.git(&["checkout", "-q", "main"]);
    forge.commit(
        &BOB,
        now - 4 * DAY,
        "backport the parser fix",
        &[("src/parse.rs", Some(b"p\n"))],
    );
    // Alice: two different patches under one message.
    forge.commit(&ALICE, now - 3 * DAY, "wip", &[("src/a.rs", Some(b"a\n"))]);
    forge.commit(
        &ALICE,
        now - 2 * DAY,
        "wip",
        &[("src/b.rs", Some(b"b\nb\n"))],
    );
    forge.push("main");
    world.track(&forge).await;
    let report = world.engine(|_| {}).pass(now).await.expect("pass");
    let r = repo(&forge);
    assert_eq!(
        commits(&report, &r, BOB.email, "7d"),
        Some(1),
        "the same patch under two messages: {report:#?}"
    );
    assert_eq!(
        lines(&report, &r, BOB.email, "rust", "added", "7d"),
        Some(1)
    );
    assert_eq!(
        commits(&report, &r, ALICE.email, "7d"),
        Some(2),
        "two patches under one message: {report:#?}"
    );
    assert_eq!(
        lines(&report, &r, ALICE.email, "rust", "added", "7d"),
        Some(3)
    );
}

/// § "Computation and cost", "Blobs": a commit whose blobs cannot be read
/// (the forge unreachable, no checkout holding them) is
/// `reason="blob_unavailable"`, not counted, and retried at the next pass;
/// the batch it was read in is split until it is alone, so the other commits
/// of the batch are counted (an empty commit needs no blob).
#[tokio::test(flavor = "multi_thread")]
async fn vam_unreadable_commits_are_pending_and_read_at_the_next_pass() {
    let now = unix_now();
    let mut world = World::new().await;
    let forge = world.forge("acme", "offline", now - 120 * DAY);
    forge.commit(
        &ALICE,
        now - 3 * DAY,
        "first",
        &[("src/a.rs", Some(b"a\n"))],
    );
    forge.commit(&ALICE, now - 2 * DAY, "release", &[]);
    forge.commit(&BOB, now - DAY, "second", &[("src/b.rs", Some(b"b\nb\n"))]);
    forge.push("main");
    world.track(&forge).await;
    let r = repo(&forge);
    let (alice, bob) = (ALICE.email, BOB.email);

    // The blob-less mirror holds the commits and trees; the blobs are in the
    // forge and in the working clone only, and both are gone.
    let moved = [forge.bare.clone(), forge.work.clone()];
    for path in &moved {
        std::fs::rename(path, offline(path)).expect("move the repository away");
    }
    let engine = world.engine(|_| {});
    let report = engine.pass(now).await.expect("pass");
    assert_eq!(
        report.pending.get("blob_unavailable"),
        Some(&2),
        "{report:#?}"
    );
    assert_eq!(report.pending.get("backlog"), Some(&0));
    assert_eq!(
        commits(&report, &r, alice, "7d"),
        Some(1),
        "the empty commit of the batch is counted: {report:#?}"
    );
    assert_eq!(lines(&report, &r, alice, "rust", "added", "7d"), None);
    assert_eq!(commits(&report, &r, bob, "7d"), None);

    // Back online: the next pass reads what it could not.
    for path in &moved {
        std::fs::rename(offline(path), path).expect("move the repository back");
    }
    let report = engine.pass(now).await.expect("pass");
    assert_eq!(
        report.pending.get("blob_unavailable"),
        Some(&0),
        "{report:#?}"
    );
    assert_eq!(commits(&report, &r, alice, "7d"), Some(2));
    assert_eq!(lines(&report, &r, alice, "rust", "added", "7d"), Some(1));
    assert_eq!(commits(&report, &r, bob, "7d"), Some(1));
    assert_eq!(lines(&report, &r, bob, "rust", "added", "7d"), Some(2));
}
