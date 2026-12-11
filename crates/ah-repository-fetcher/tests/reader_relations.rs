// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RSF-M2: the reader relations `MirrorReader::ahead_behind` and
//! `MirrorReader::contains` (`specs/Repository-State-Fetcher.md` § "Reading
//! and subscribing").
//!
//! Over a real mirror a round fetched from a real local bare remote:
//! `ahead_behind(a, b)` answers what `git rev-list --left-right --count
//! a...b` prints (computed independently, in the remote itself) for a
//! diverged, an equal and a fast-forward pair; `contains(tip, commit)` is
//! true for an ancestor and false for a sibling; and both answer *unknown*,
//! not an error, for a commit the mirror does not hold (a commit only in a
//! checkout, never pushed), so a consumer can tell "not fetched yet" from
//! "not contained". A malformed revision is still an error. `compare`
//! (RSF-M4) answers many heads against one base as Git does, unknown for a
//! head or base the mirror lacks.
//!
//! # Stand-ins
//!
//! None: real remotes, checkouts, rounds and mirrors, and the test's own
//! Git for the expected counts.

#![cfg(unix)]

mod common;

use std::sync::Arc;

use ah_repository_fetcher::{HeadComparison, RoundReport};
use common::{ORG, Remote, TestLog, base_environment, database, fetcher, git};

/// `git rev-list --left-right --count a...b` in `repo`, as two numbers.
fn expected_counts(repo: &std::path::Path, a: &str, b: &str) -> (u64, u64) {
    let text = git(
        repo,
        &["rev-list", "--left-right", "--count", &format!("{a}...{b}")],
    );
    let mut numbers = text.split_whitespace().map(|n| n.parse::<u64>().expect("count"));
    (
        numbers.next().expect("left"),
        numbers.next().expect("right"),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ahead_behind_and_contains_answer_unknown_for_a_missing_commit() {
    let mut log = TestLog::new("ahead_behind_and_contains_answer_unknown_for_a_missing_commit");
    let dir = tempfile::tempdir().expect("tempdir");
    let remote = Remote::new(dir.path(), "widget");
    let base = remote.tip("main");
    // main moves two commits past the base; a feature branch leaves the base
    // with one commit of its own: a diverged pair, and a fast-forward pair
    // (base .. main).
    git(&remote.work, &["checkout", "-q", "-b", "feature"]);
    let feature = remote.commit("feature-1");
    remote.push("feature");
    git(&remote.work, &["checkout", "-q", "main"]);
    remote.commit("main-1");
    let main = remote.commit("main-2");
    remote.push("main");
    // A commit that exists only in a checkout: never pushed, so never in the
    // mirror.
    let checkout = remote.clone_to(&dir.path().join("ws/widget"));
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
            "local",
        ],
    );
    let unpushed = git(&checkout, &["rev-parse", "HEAD"]);

    let db = database(dir.path()).await;
    let fetcher = Arc::new(fetcher(
        Arc::clone(&db),
        dir.path(),
        base_environment(&dir.path().join("home"), &[]),
        None,
    ));
    let spec = fetcher
        .register_checkout(ORG, &checkout, "origin", None, None)
        .await
        .expect("register");
    match fetcher.run_round(ORG, &spec.remote_id).await.expect("round") {
        RoundReport::Recorded { recorded, .. } => {
            assert_eq!(recorded.record.state, ah_local_db::RemoteState::Ok)
        }
        RoundReport::Deferred(reason) => panic!("deferred: {reason}"),
    }
    let reader = fetcher.mirror_reader(ORG, &spec.remote_id).expect("reader");

    // Counts match Git's own, computed in the remote.
    for (a, b, what) in [
        (&feature, &main, "diverged"),
        (&main, &main, "equal"),
        (&base, &main, "fast-forward"),
        (&main, &base, "reversed fast-forward"),
    ] {
        let answered = reader.ahead_behind(a, b).expect("ahead_behind");
        let expected = expected_counts(&remote.bare, a, b);
        log.record(format_args!("{what}: {answered:?} expected {expected:?}"));
        assert_eq!(answered, Some(expected), "{what}");
    }
    // Containment: the base is in main's history; the feature commit is not.
    assert_eq!(reader.contains(&main, &base).expect("contains"), Some(true));
    assert_eq!(reader.contains(&main, &main).expect("contains"), Some(true));
    assert_eq!(
        reader.contains(&main, &feature).expect("contains"),
        Some(false),
        "a sibling is not contained"
    );
    assert_eq!(
        reader.contains(&base, &main).expect("contains"),
        Some(false),
        "a descendant is not contained in its ancestor"
    );

    // RSF-M4: many heads compared with one base in one call, each as Git
    // answers it in the remote and in the order asked; a head the mirror
    // lacks is unknown, and every head is unknown when the base is missing.
    let committed = |commit: &str| git(&remote.bare, &["log", "-1", "--format=%cI", commit]);
    let expected = |head: &str| {
        let (ahead, behind) = expected_counts(&remote.bare, head, &main);
        Some(HeadComparison {
            ahead,
            behind,
            committed_at: committed(head),
        })
    };
    let compared = reader
        .compare(&main, &[&feature, &base, &unpushed, &main, &feature])
        .expect("compare");
    log.record(format_args!("compare with main: {compared:?}"));
    assert_eq!(
        compared,
        vec![
            expected(&feature),
            expected(&base),
            None,
            expected(&main),
            expected(&feature)
        ]
    );
    assert_eq!(
        reader.compare(&unpushed, &[&main, &feature]).expect("compare"),
        vec![None, None],
        "a base the mirror lacks"
    );
    assert!(
        reader.compare(&main, &["--all"]).is_err(),
        "an option is refused"
    );

    // A commit the mirror lacks: unknown, not an error, whichever side it is.
    for (a, b) in [(&unpushed, &main), (&main, &unpushed)] {
        let answered = reader.ahead_behind(a, b);
        log.record(format_args!("ahead_behind({a}, {b}) = {answered:?}"));
        assert!(
            matches!(answered, Ok(None)),
            "ahead_behind with a missing commit is unknown: {answered:?}"
        );
        let answered = reader.contains(a, b);
        log.record(format_args!("contains({a}, {b}) = {answered:?}"));
        assert!(
            matches!(answered, Ok(None)),
            "contains with a missing commit is unknown: {answered:?}"
        );
    }
    // Control: through the checkout as a transient alternate the commit is
    // found, so "unknown" above was about the mirror, not the commit.
    let through_checkout = reader.clone().with_checkout_alternate(&checkout).expect("alternate");
    assert_eq!(
        through_checkout.contains(&unpushed, &main).expect("contains"),
        Some(true),
        "main is in the unpushed commit's history"
    );
    assert_eq!(
        through_checkout.ahead_behind(&main, &unpushed).expect("ahead_behind"),
        Some((0, 1))
    );

    // A revision that is not one (an option) is an error, never unknown.
    for bad in ["--output=/tmp/x", "-n1", ""] {
        assert!(
            reader.ahead_behind(bad, &main).is_err(),
            "{bad:?} is refused"
        );
        assert!(reader.contains(&main, bad).is_err(), "{bad:?} is refused");
    }
}
