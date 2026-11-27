// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAM-M1: every fetched branch, each change counted once
//! (`specs/VCS-Activity-Metrics.md` VAM-AREQ4, § "Deduplication"): rebased,
//! cherry-picked and forked copies of a change are one change, by the
//! badges' blinded patch id; commits without a patch id (empty commits) by
//! the badges' message rule within 14 days; and the counted set is the
//! commits reachable now, so an amended predecessor that a force-push
//! replaced is not counted. Fixtures: `common` (module documentation).

mod common;

use common::{ALICE, BOB, DAY, World, commits, lines, repo, unix_now};

#[tokio::test(flavor = "multi_thread")]
async fn vam_rebased_and_cherry_picked_changes_count_once() {
    let now = unix_now();
    let mut world = World::new().await;
    // The fork's canonical form sorts first, so a change counted under the
    // upstream is counted there because the upstream's default branch
    // reaches it, not by the tie-break.
    let upstream = world.forge("zzz", "widgets", now - 30 * DAY);
    let fork = world.fork(&upstream, "aaa", "widgets-fork");

    // A feature on the fork, rebased onto a newer upstream main and merged
    // upstream as rebased copies: the fork keeps the original commits.
    fork.git(&["checkout", "-q", "-b", "feature"]);
    let f1 = fork.commit(
        &ALICE,
        now - 6 * DAY,
        "feature: parser",
        &[("src/parse.rs", Some(b"p1\np2\n"))],
    );
    fork.commit(
        &ALICE,
        now - 6 * DAY + 60,
        "feature: lexer",
        &[("src/lex.rs", Some(b"l1\n"))],
    );
    fork.push("feature");
    upstream.git(&["pull", "-q", "origin", "main"]);
    upstream.commit(
        &BOB,
        now - 5 * DAY,
        "main moves on",
        &[("src/main.rs", Some(b"m\n"))],
    );
    upstream.push("main");
    fork.git(&["fetch", "-q", "upstream"]);
    fork.git_as(&ALICE, now - 4 * DAY, &["rebase", "-q", "upstream/main"]);
    let rebased = fork.head();
    assert_ne!(rebased, f1);
    fork.git(&["push", "-q", "--force", "upstream", "HEAD:main"]);

    // A cherry-pick: a fix on a topic branch picked onto main.
    upstream.git(&["pull", "-q", "origin", "main"]);
    upstream.git(&["checkout", "-q", "-b", "topic"]);
    let fix = upstream.commit(
        &BOB,
        now - 3 * DAY,
        "fix: off by one",
        &[("src/fix.rs", Some(b"f\n"))],
    );
    upstream.push("topic");
    upstream.git(&["checkout", "-q", "main"]);
    upstream.git_as(&BOB, now - 2 * DAY, &["cherry-pick", fix.as_str()]);

    // Empty commits have no patch id: the same message re-created within
    // 14 days is one change, 22 days apart two.
    upstream.commit(&BOB, now - 25 * DAY, "release: hotfix", &[]);
    upstream.commit(&BOB, now - 20 * DAY, "release: cut", &[]);
    upstream.commit(&BOB, now - 10 * DAY, "release: cut", &[]);
    upstream.commit(&BOB, now - 3 * DAY + 10, "release: hotfix", &[]);
    upstream.push("main");

    // A change only on the fork.
    fork.git(&["checkout", "-q", "-b", "solo", "feature"]);
    fork.commit(
        &ALICE,
        now - DAY,
        "solo work",
        &[("src/solo.rs", Some(b"s\n"))],
    );
    fork.push("solo");

    world.track(&upstream).await;
    world.track(&fork).await;
    let report = world.engine(|_| {}).pass(now).await.expect("pass");
    let (up, fk) = (repo(&upstream), repo(&fork));
    let (alice, bob) = ("alice@example.com", "bob@example.com");

    // Alice's two feature changes count once each, under the upstream; her
    // fork-only change under the fork.
    assert_eq!(commits(&report, &up, alice, "7d"), Some(2), "{report:#?}");
    assert_eq!(lines(&report, &up, alice, "rust", "added", "7d"), Some(3));
    assert_eq!(commits(&report, &fk, alice, "7d"), Some(1));
    assert_eq!(lines(&report, &fk, alice, "rust", "added", "7d"), Some(1));
    // Bob: main moves on, the fix (picked once) and the release commits:
    // the two cuts 10 days apart are one, the two hotfixes 22 days apart
    // are two.
    assert_eq!(commits(&report, &up, bob, "7d"), Some(3));
    assert_eq!(commits(&report, &up, bob, "30d"), Some(5));
    assert_eq!(lines(&report, &up, bob, "rust", "added", "30d"), Some(2));
    // The seed is on both default branches: counted once, the tie going to
    // the smallest canonical form.
    let seed = "seed@example.com";
    assert_eq!(commits(&report, &fk, seed, "90d"), Some(1));
    assert_eq!(commits(&report, &up, seed, "90d"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn vam_amended_predecessor_is_not_counted() {
    let now = unix_now();
    let mut world = World::new().await;
    let forge = world.forge("acme", "amends", now - 30 * DAY);
    forge.git(&["checkout", "-q", "-b", "feature"]);
    let first = forge.commit(
        &ALICE,
        now - 2 * DAY,
        "wip",
        &[("src/a.rs", Some(b"1\n2\n3\n"))],
    );
    forge.push("feature");
    world.track(&forge).await;
    let engine = world.engine(|_| {});
    let r = repo(&forge);
    let alice = "alice@example.com";
    let report = engine.pass(now).await.expect("pass");
    assert_eq!(commits(&report, &r, alice, "7d"), Some(1), "{report:#?}");
    assert_eq!(lines(&report, &r, alice, "rust", "added", "7d"), Some(3));

    // Amend (a different patch, so no patch id matches) and force-push.
    std::fs::write(forge.work.join("src/a.rs"), "1\n2\n3\n4\n5\n").expect("write");
    forge.git(&["add", "-A"]);
    forge.git_as(
        &ALICE,
        now - DAY,
        &["commit", "-q", "--amend", "-m", "feature a"],
    );
    assert_ne!(forge.head(), first);
    forge.push("feature");
    world.round(&forge).await;
    let report = engine.pass(now).await.expect("pass");
    assert_eq!(commits(&report, &r, alice, "7d"), Some(1), "{report:#?}");
    assert_eq!(lines(&report, &r, alice, "rust", "added", "7d"), Some(5));
}
