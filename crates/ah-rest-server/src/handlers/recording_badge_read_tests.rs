// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HF0: the finalize's badge attribution read is bounded
//! ([`super::read_badge_attribution`]): one whole-recording decode at a time,
//! process-wide, and one per session, which a retried finalize joins.

use std::sync::atomic::Ordering;

use ah_recorder::format::{EVENT_TAG_AGENT_MESSAGE, EVENT_TAG_SESSION_INFO, RecAgentEvent, Record};
use ah_recorder::writer::{AhrWriter, WriterConfig, now_ns};
use ah_rest_api_contract::{SessionEvent, SessionGitCommitPatchIdEvent};

use super::badge_read_test_hooks::{DECODES, DELAY_MS, MOST_AT_ONCE, RUNNING};

/// A recording of `session_id` with `badges` badge attribution events
/// (commit patch ids) between other agent records.
fn recording_with_badges(
    dir: &std::path::Path,
    session_id: &str,
    badges: usize,
) -> (std::path::PathBuf, Vec<SessionEvent>) {
    let path = dir.join(format!("{session_id}.ahr"));
    let mut writer = AhrWriter::create(&path, WriterConfig::default()).expect("a writer");
    let mut expected = Vec::new();
    let mut idx = 0u32;
    for n in 0..badges {
        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                now_ns(),
                idx,
                EVENT_TAG_AGENT_MESSAGE,
                format!("message {n}").into_bytes(),
            )))
            .expect("a record");
        idx += 1;
        let badge = SessionEvent::SessionGitCommitPatchId(SessionGitCommitPatchIdEvent {
            session_id: session_id.as_bytes().to_vec(),
            repo_fingerprint: "a".repeat(64).into_bytes(),
            commit_sha: format!("{n:040x}").into_bytes(),
            patch_id_sha256: "b".repeat(64).into_bytes(),
            timestamp: 1_700_000_000 + n as u64,
        });
        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                now_ns(),
                idx,
                EVENT_TAG_SESSION_INFO,
                serde_json::to_vec(&badge).expect("json"),
            )))
            .expect("a record");
        idx += 1;
        expected.push(badge);
    }
    writer.finalize().expect("finalized");
    (path, expected)
}

fn reset_counters(delay_ms: u64) {
    RUNNING.store(0, Ordering::SeqCst);
    MOST_AT_ONCE.store(0, Ordering::SeqCst);
    DECODES.store(0, Ordering::SeqCst);
    DELAY_MS.store(delay_ms, Ordering::SeqCst);
}

/// HF0: finalizes of six different sessions arriving together decode one
/// recording at a time (the most at once is 1), each still once, and each
/// gets its own recording's events, as a direct read gives them.
/// Revert check: without the semaphore the six decodes overlap (most at
/// once > 1).
///
/// @tag ah-rest-server
/// @tag performance
/// @tag unit
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(hf0_badge_reads)]
async fn concurrent_finalizes_decode_one_recording_at_a_time() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let sessions: Vec<_> = (0..6)
        .map(|n| {
            let id = format!("hf0-many-{n}");
            let (path, expected) = recording_with_badges(tmp.path(), &id, n + 1);
            (id, path, expected)
        })
        .collect();
    for (_, path, expected) in &sessions {
        assert_eq!(
            &super::recorded_badge_attribution(path).expect("a direct read"),
            expected,
            "the fixture reads back"
        );
    }
    reset_counters(60);

    let reads = sessions.iter().map(|(id, path, _)| {
        let (id, path) = (id.clone(), path.clone());
        tokio::spawn(async move { super::read_badge_attribution(&id, path).await })
    });
    let results = futures::future::join_all(reads).await;
    for ((_, _, expected), result) in sessions.iter().zip(results) {
        let events = result.expect("joined").expect("read");
        assert_eq!(events.as_slice(), expected.as_slice(), "the same events");
    }
    assert_eq!(
        DECODES.load(Ordering::SeqCst),
        6,
        "each recording decoded once"
    );
    assert_eq!(
        MOST_AT_ONCE.load(Ordering::SeqCst),
        1,
        "never more than one whole-recording decode at a time"
    );
    DELAY_MS.store(0, Ordering::SeqCst);
}

/// HF0: eight finalizes of the SAME session arriving together (a client's
/// retries) share one decode, and all get its events. A finalize after it
/// completed reads again.
///
/// @tag ah-rest-server
/// @tag performance
/// @tag unit
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(hf0_badge_reads)]
async fn retried_finalizes_of_one_session_share_its_decode() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let id = "hf0-retried";
    let (path, expected) = recording_with_badges(tmp.path(), id, 3);
    reset_counters(100);

    let reads = (0..8).map(|_| {
        let path = path.clone();
        tokio::spawn(async move { super::read_badge_attribution(id, path).await })
    });
    for result in futures::future::join_all(reads).await {
        let events = result.expect("joined").expect("read");
        assert_eq!(events.as_slice(), expected.as_slice());
    }
    assert_eq!(
        DECODES.load(Ordering::SeqCst),
        1,
        "one decode for all eight"
    );

    DELAY_MS.store(0, Ordering::SeqCst);
    let again = super::read_badge_attribution(id, path).await.expect("read");
    assert_eq!(again.as_slice(), expected.as_slice());
    assert_eq!(
        DECODES.load(Ordering::SeqCst),
        2,
        "a later finalize reads again"
    );
}

/// HF0: a finalize whose client went away (its future dropped mid-read)
/// neither cancels the read nor keeps the permit: the next session's read
/// still completes.
///
/// @tag ah-rest-server
/// @tag unit
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(hf0_badge_reads)]
async fn a_dropped_finalize_leaves_no_permit_held() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let (first, _) = recording_with_badges(tmp.path(), "hf0-dropped", 2);
    let (second, expected) = recording_with_badges(tmp.path(), "hf0-after-drop", 2);
    reset_counters(100);

    let dropped = tokio::time::timeout(
        std::time::Duration::from_millis(20),
        super::read_badge_attribution("hf0-dropped", first),
    )
    .await;
    assert!(dropped.is_err(), "dropped while its decode runs");
    DELAY_MS.store(0, Ordering::SeqCst);
    let events = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        super::read_badge_attribution("hf0-after-drop", second),
    )
    .await
    .expect("the permit came back")
    .expect("read");
    assert_eq!(events.as_slice(), expected.as_slice());
}
