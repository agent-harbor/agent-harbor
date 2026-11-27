// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAM-M2: the series bound (`specs/VCS-Activity-Metrics.md` VAM-AREQ6,
//! § "Cardinality"). With `max-series` small, whole `(repo, author)` pairs
//! are dropped, never single series, the least active first (by 90-day
//! lines, then 90-day commits, then `(repo, author)` in byte order), and
//! `ah_vcs_activity_series_dropped` equals the series missing from the
//! export. Two engines over the same mirrors drop the same pairs.
//!
//! Real Git, a real fetcher and a real engine (fixtures: `common`); the test
//! clock is the only substitution.

mod common;

use std::collections::BTreeSet;

use ah_vcs_activity::Report;
use ah_vcs_activity::report::{pair_of, render_prometheus};
use common::{ALICE, Author, BOB, DAY, World, repo, unix_now};

const CAROL: Author = Author {
    name: "Carol",
    email: "carol@example.com",
};

/// The pairs a report exports.
fn pairs(report: &Report) -> BTreeSet<(String, String)> {
    report
        .series
        .iter()
        .filter_map(pair_of)
        .map(|(repo, author)| (repo.to_string(), author.to_string()))
        .collect()
}

/// The per-author series of `pair` in `report`.
fn series_of(report: &Report, pair: &(String, String)) -> usize {
    report
        .series
        .iter()
        .filter(|series| {
            pair_of(series)
                .is_some_and(|(repo, author)| (repo, author) == (&pair.0[..], &pair.1[..]))
        })
        .count()
}

#[tokio::test(flavor = "multi_thread")]
async fn vam_series_bound_drops_the_least_active_pairs_and_counts_them() {
    let now = unix_now();
    let mut world = World::new().await;
    let forge = world.forge("acme", "bounded", now - 80 * DAY);
    // Activity, most first: Alice 6 lines in one file type, Bob and Carol 2
    // lines each in two file types (they tie on lines and commits; the byte
    // order of their labels decides), the seed 1 line in one file type (it is
    // in the 90-day window too), so the seed has fewer series than Carol.
    forge.commit(
        &ALICE,
        now - 3 * DAY,
        "alice",
        &[("a.rs", Some(b"1\n2\n3\n4\n5\n6\n"))],
    );
    forge.commit(
        &BOB,
        now - 2 * DAY,
        "bob",
        &[("b.rs", Some(b"1\n")), ("b.md", Some(b"1\n"))],
    );
    forge.commit(
        &CAROL,
        now - DAY,
        "carol",
        &[("c.rs", Some(b"1\n")), ("c.md", Some(b"1\n"))],
    );
    forge.push("main");
    world.track(&forge).await;
    let r = repo(&forge);
    let pair = |email: &str| (r.clone(), email.to_string());

    let unbounded = world.engine(|_| {}).pass(now).await.expect("pass");
    assert_eq!(unbounded.series_dropped, 0, "{unbounded:#?}");
    let all = pairs(&unbounded);
    assert_eq!(all.len(), 4, "{all:?}");
    // Per pair: commits and merges in 3 windows, and 3 windows per
    // (file_type, change) the pair has (`added` only here).
    let alice = series_of(&unbounded, &pair(ALICE.email));
    let bob = series_of(&unbounded, &pair(BOB.email));
    let carol = series_of(&unbounded, &pair(CAROL.email));
    let seed = series_of(&unbounded, &pair("seed@example.com"));
    assert_eq!((alice, bob, carol, seed), (9, 12, 12, 9));

    // Room for Alice, Bob and the seed's 9 series, not Carol's 12: Carol and
    // every pair after her are dropped whole, so the seed is dropped although
    // it alone would fit in what is left; a less active pair never takes the
    // place of a more active one.
    let bound = alice + bob + seed;
    assert!(carol > seed);
    let report = world
        .engine(|settings| settings.max_series = bound)
        .pass(now)
        .await
        .expect("pass");
    assert_eq!(
        pairs(&report),
        [pair(ALICE.email), pair(BOB.email)].into_iter().collect(),
        "{report:#?}"
    );
    assert_eq!(report.series_dropped, (carol + seed) as u64);
    assert_eq!(
        report.series.len() + report.series_dropped as usize,
        unbounded.series.len(),
        "series_dropped is exactly the series missing"
    );
    let dropped: Vec<(&str, &str, u64)> = report
        .dropped_pairs
        .iter()
        .map(|p| (p.author.as_str(), p.repo.as_str(), p.series))
        .collect();
    assert_eq!(
        dropped,
        vec![
            (CAROL.email, r.as_str(), carol as u64),
            ("seed@example.com", r.as_str(), seed as u64)
        ]
    );
    // Every kept pair is whole: its series are the unbounded report's.
    for kept in pairs(&report) {
        assert_eq!(series_of(&report, &kept), series_of(&unbounded, &kept));
    }
    // The exposition carries the count.
    assert!(render_prometheus(&report, None).contains(&format!(
        "ah_vcs_activity_series_dropped {}\n",
        carol + seed
    )),);

    // The tie between Bob and Carol on lines (2) and commits (1) goes by
    // byte order: Bob is kept and Carol dropped, on every engine.
    let again = world
        .engine(|settings| settings.max_series = bound)
        .pass(now)
        .await
        .expect("pass");
    assert_eq!(pairs(&again), pairs(&report));
    assert_eq!(again.dropped_pairs, report.dropped_pairs);

    // A bound smaller than the most active pair drops everything.
    let none = world
        .engine(|settings| settings.max_series = alice - 1)
        .pass(now)
        .await
        .expect("pass");
    assert!(pairs(&none).is_empty());
    assert_eq!(none.series_dropped as usize, unbounded.series.len());
}
