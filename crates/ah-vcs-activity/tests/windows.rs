// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAM-M1: rolling windows of authored dates (`specs/VCS-Activity-Metrics.md`
//! VAM-AREQ3, rule 7 of "Which commits"): a commit counts in each window
//! that contains its author date at the pass's `now`, so advancing the clock
//! slides it out of `7d` while it stays in `30d`; a date more than a day in
//! the future is not counted and is reported. The test clock is the only
//! substitution (fixtures: `common`).

mod common;

use common::{ALICE, BOB, DAY, World, commits, lines, repo, unix_now};

#[tokio::test(flavor = "multi_thread")]
async fn vam_windows_slide_with_the_clock() {
    let now = unix_now();
    let mut world = World::new().await;
    let forge = world.forge("acme", "clock", now - 60 * DAY);
    forge.commit(
        &ALICE,
        now - 5 * DAY,
        "five days ago",
        &[("a.rs", Some(b"a\n"))],
    );
    // Exactly on the 30-day boundary: inside `[now - 30d, now]`.
    forge.commit(
        &ALICE,
        now - 30 * DAY,
        "the boundary",
        &[("b.rs", Some(b"b\n"))],
    );
    forge.commit(
        &BOB,
        now + 3 * DAY,
        "from the future",
        &[("c.rs", Some(b"c\n"))],
    );
    forge.push("main");
    world.track(&forge).await;
    let engine = world.engine(|_| {});
    let r = repo(&forge);
    let (alice, bob) = ("alice@example.com", "bob@example.com");

    let report = engine.pass(now).await.expect("pass");
    assert_eq!(commits(&report, &r, alice, "7d"), Some(1), "{report:#?}");
    assert_eq!(commits(&report, &r, alice, "30d"), Some(2));
    assert_eq!(commits(&report, &r, alice, "90d"), Some(2));
    assert_eq!(lines(&report, &r, alice, "rust", "added", "7d"), Some(1));
    assert_eq!(
        commits(&report, &r, bob, "90d"),
        None,
        "a future date is not counted"
    );
    assert_eq!(report.skipped.get("future_date"), Some(&1));

    // Three days on: out of 7d, still in 30d; the boundary commit leaves
    // 30d; the future commit is now in the past and counts.
    let later = now + 3 * DAY;
    let report = engine.pass(later).await.expect("pass");
    assert_eq!(commits(&report, &r, alice, "7d"), Some(0), "{report:#?}");
    assert_eq!(commits(&report, &r, alice, "30d"), Some(1));
    assert_eq!(commits(&report, &r, alice, "90d"), Some(2));
    assert_eq!(lines(&report, &r, alice, "rust", "added", "7d"), Some(0));
    assert_eq!(lines(&report, &r, alice, "rust", "added", "30d"), Some(1));
    assert_eq!(commits(&report, &r, bob, "7d"), Some(1));
    assert_eq!(report.skipped.get("future_date"), Some(&0));
    assert_eq!(report.computed_at, later);
}
