// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The in-memory index of the stored reports' outcomes (HHP-M3, L5): a real
//! directory, written as `ah session report` writes it, from outside the
//! index (as another process does).

use std::time::{Duration, Instant};

use super::*;

const ROWS: usize = 200;

fn id(index: usize) -> String {
    format!("ses-{index:03}")
}

/// Write `session_id`'s report stating `outcome`, as the CLI writes it.
fn write_report(dir: &Path, session_id: &str, outcome: &str) {
    std::fs::write(
        dir.join(format!("{session_id}.json")),
        serde_json::json!({"subjectId": session_id, "reportedOutcome": outcome}).to_string(),
    )
    .expect("write a report");
}

/// A reports directory holding [`ROWS`] reports, every tenth one `partial`,
/// the others `done`.
fn reports() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for index in 0..ROWS {
        let outcome = if index % 10 == 0 { "partial" } else { "done" };
        write_report(dir.path(), &id(index), outcome);
    }
    dir
}

/// Wait until `condition` holds, at most 10 s.
async fn eventually(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The outcomes of the [`ROWS`] sessions, as a list asks for them.
async fn poll(index: &ReportOutcomes) -> HashMap<String, String> {
    let ids = (0..ROWS).map(id).collect::<Vec<_>>();
    index.outcomes(&ids.iter().map(String::as_str).collect::<Vec<_>>()).await
}

/// (1) Once warm, a 200-row sidebar poll reads no report and states no file,
/// and answers every outcome. The revert check is the cold poll before the
/// scan: like the list before the index, one read per listed report.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_warm_poll_touches_no_report_file() {
    let dir = reports();
    // The old path: no entries yet, every row's file read.
    let cold = ReportOutcomes {
        dir: dir.path().to_path_buf(),
        entries: Mutex::new(HashMap::new()),
        trusted: AtomicBool::new(false),
        watcher: Mutex::new(None),
        reads: AtomicU64::new(0),
        stats: AtomicU64::new(0),
    };
    assert_eq!(poll(&cold).await.len(), ROWS);
    assert_eq!(
        cold.reads(),
        ROWS as u64,
        "the revert check: a read per row"
    );

    let index = ReportOutcomes::start(dir.path().to_path_buf(), true);
    eventually("the index is trusted", || index.is_trusted()).await;
    // The index's own reads of the reports must not come back as events:
    // once warm, it reads nothing on its own either.
    let settled = index.reads();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        index.reads(),
        settled,
        "the index's own reads cause no reads"
    );
    let (reads, stats) = (index.reads(), index.stats());
    let outcomes = poll(&index).await;
    assert_eq!(outcomes.len(), ROWS);
    assert_eq!(outcomes[&id(0)], "partial");
    assert_eq!(outcomes[&id(1)], "done");
    assert_eq!(index.reads() - reads, 0, "no report read by the poll");
    assert_eq!(index.stats() - stats, 0, "no file stated by the poll");
}

/// (2) A report written from outside the index (the CLI's own process) is
/// seen by a later poll, within a bounded wait; a removed report's outcome
/// goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_processs_report_is_seen_by_a_later_poll() {
    let dir = reports();
    let index = ReportOutcomes::start(dir.path().to_path_buf(), true);
    eventually("the index is trusted", || index.is_trusted()).await;
    write_report(dir.path(), "ses-new", "blocked");
    write_report(dir.path(), &id(1), "failed");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let seen = index.outcomes(&["ses-new", &id(1)]).await;
        if seen.get("ses-new").map(String::as_str) == Some("blocked")
            && seen.get(&id(1)).map(String::as_str) == Some("failed")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the new reports are seen: {seen:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    std::fs::remove_file(dir.path().join("ses-new.json")).expect("remove");
    let deadline = Instant::now() + Duration::from_secs(10);
    while index.outcomes(&["ses-new"]).await.contains_key("ses-new") {
        assert!(Instant::now() < deadline, "a removed report's outcome goes");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(index.is_trusted(), "and the lookups stayed in memory");
}

/// (3) Without the watcher, a poll checks each listed report: a `stat` per
/// row, and a read only for the one file that changed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_the_watcher_a_poll_states_each_row_and_reads_only_changes() {
    let dir = reports();
    let index = ReportOutcomes::start(dir.path().to_path_buf(), false);
    eventually("the scan read every report", || {
        index.reads() >= ROWS as u64
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!index.is_trusted(), "no watcher, no trust");

    let (reads, stats) = (index.reads(), index.stats());
    assert_eq!(poll(&index).await.len(), ROWS);
    assert_eq!(index.stats() - stats, ROWS as u64, "a stat per row");
    assert_eq!(index.reads() - reads, 0, "no read of an unchanged report");

    // A different size, so the change shows whatever the clock's resolution.
    write_report(dir.path(), &id(7), "blocked");
    let (reads, stats) = (index.reads(), index.stats());
    let outcomes = poll(&index).await;
    assert_eq!(outcomes[&id(7)], "blocked");
    assert_eq!(index.stats() - stats, ROWS as u64);
    assert_eq!(index.reads() - reads, 1, "the changed report alone is read");
}

/// (4) A report caught half-written, or truncated, keeps the outcome read
/// before; the complete file then replaces it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_partial_report_keeps_the_outcome_read_before() {
    for watch in [true, false] {
        let dir = reports();
        let index = ReportOutcomes::start(dir.path().to_path_buf(), watch);
        if watch {
            eventually("the index is trusted", || index.is_trusted()).await;
        } else {
            eventually("the scan read every report", || {
                index.reads() >= ROWS as u64
            })
            .await;
        }
        let target = id(3);
        std::fs::write(
            dir.path().join(format!("{target}.json")),
            b"{\"subjectId\": \"ses-0",
        )
        .expect("truncate");
        // Long enough for the watcher to have read the truncated file.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(
            index.outcomes(&[&target]).await.get(&target).map(String::as_str),
            Some("done"),
            "watch: {watch}: the good outcome stands"
        );
        write_report(dir.path(), &target, "partial");
        let deadline = Instant::now() + Duration::from_secs(10);
        while index.outcomes(&[&target]).await.get(&target).map(String::as_str) != Some("partial") {
            assert!(
                Instant::now() < deadline,
                "watch: {watch}: the complete report is read"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// Only the outcome's four words reach a listing, and an id that is not a
/// report's names no file.
#[tokio::test]
async fn only_a_valid_outcome_of_a_valid_id_is_listed() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_report(dir.path(), "ses-forged", "done; and more words");
    write_report(dir.path(), "ses-partial", "partial");
    let index = ReportOutcomes::start(dir.path().to_path_buf(), false);
    let outcomes = index
        .outcomes(&["ses-forged", "ses-partial", "../ses-partial", "ses-none"])
        .await;
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    assert_eq!(outcomes["ses-partial"], "partial");
}
