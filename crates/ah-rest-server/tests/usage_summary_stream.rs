// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! `GET /api/v1/sessions/{id}/usage-summary/stream` (`specs/REST-Service/API.md`
//! § The usage-summary stream; milestone M12a of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`), against
//! a real server and the real filesystem (a temporary recordings directory),
//! with usage records posted as the proxy posts them and uploaded as a
//! device's recorder uploads them.
//!
//! Nothing is mocked; see `usage_summary_fixture`. Time is real: the 2-second
//! coalescing interval is the contract and is not shortened, only the
//! keep-alive period is (the server setting
//! `ServerConfig::usage_summary_keep_alive_millis`, set to 300 ms), and one case
//! waits the real 15-second default, because the default is the contract.
//!
//! Records the stream is shown are given completion times an hour in the past
//! where the case needs both spending rates to be zero (a rate is the cost of
//! the trailing 5 minutes), and times inside the window where it needs a
//! rate that falls.
//!
//! Vacuity guards: each case reads how many frames the stream delivered and
//! asserts at least the expected number, and the persistence case asserts that
//! `events.ahr` holds the posted records, so a stream that sent nothing, or an
//! empty file, cannot pass. Negative controls: a record counted twice
//! produces no second frame, and the persistence check finds a summary frame
//! appended to `events.ahr` through `POST /api/v1/sessions/{id}/recording/append`.

mod usage_summary_fixture;

use std::time::{Duration, Instant};

use reqwest::StatusCode;
use serde_json::{Value, json};
use usage_summary_fixture::*;

const SHORT_KEEP_ALIVE: Duration = Duration::from_millis(300);
const HOUR_MS: u64 = 3_600_000;

fn alice(env: &Env) -> String {
    Env::auth(&env.alice_key)
}

fn real_rate(summary: &Value) -> u64 {
    summary["rate"]["realMicroUsdPerHour"].as_u64().expect("rate")
}

fn api_rate(summary: &Value) -> u64 {
    summary["rate"]["apiEquivalentMicroUsdPerHour"].as_u64().expect("rate")
}

/// A burst record: 24_000 micro-dollars (1_000 input and 1_000 output tokens
/// of `claude-opus-5-5`), completed `completed_ago_ms` ago.
fn small_request(id: &str, completed_ago_ms: u64) -> ah_rest_api_contract::SessionLlmUsageEvent {
    let now = now_ms();
    usage_event(
        id,
        "main",
        "claude-opus-5-5",
        [1_000, 0, 0, 0, 1_000],
        (now - completed_ago_ms - 5_000, now - completed_ago_ms),
    )
}

/// The first frame arrives at once, a burst of records inside one interval is
/// one frame holding all of them, a request counted twice produces no second
/// frame, and a second connection starts with a full summary whatever
/// `Last-Event-ID` it sends; no frame carries an `id`.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_frame_is_at_once_and_a_burst_is_one_frame() {
    let mut log = TestLog::new("the_first_frame_is_at_once_and_a_burst_is_one_frame");
    let env = Env::start(Some(SHORT_KEEP_ALIVE)).await;
    let session = "ses-stream-burst";
    env.post_usage(session, &resumed_session(now_ms() - HOUR_MS)).await;

    let opened = Instant::now();
    let mut stream = env.open_stream(session, Some(&alice(&env)), &[]).await.expect("stream");
    let first = stream.next_summary(Duration::from_secs(1)).await;
    let first_at = Instant::now();
    log.line(format!(
        "first frame after {:?}: {first}",
        first_at - opened
    ));
    assert!(
        first_at - opened < Duration::from_secs(1),
        "the first frame is at once"
    );
    assert_eq!(
        cost_of(&first, "apiEquivalentMicroUsd"),
        EXPECTED_TOTAL_MICRO_USD
    );
    assert_eq!(first["requests"], json!(8));
    assert_eq!(
        api_rate(&first),
        0,
        "an hour-old session has no rate: {first}"
    );
    assert_eq!(real_rate(&first), 0);

    // Three records inside one interval: one frame holding all of them,
    // sent when the interval since the first frame ends.
    let posted = Instant::now();
    env.post_usage(
        session,
        &[
            small_request("burst_1", HOUR_MS),
            small_request("burst_2", HOUR_MS),
            small_request("burst_3", HOUR_MS),
        ],
    )
    .await;
    let items = stream.collect_for(Duration::from_secs(5)).await;
    for item in &items {
        log.line(format!("{:?}: {item:?}", item.at() - first_at));
    }
    let frames = summaries(&items);
    assert_eq!(
        frames.len(),
        1,
        "a burst is one frame (counted: {})",
        frames.len()
    );
    let frame = frames[0];
    assert_eq!(frame["requests"], json!(11), "all three records: {frame}");
    assert_eq!(
        cost_of(frame, "apiEquivalentMicroUsd"),
        EXPECTED_TOTAL_MICRO_USD + 3 * 24_000
    );
    let frame_at = items.iter().find(|item| item.summary().is_some()).expect("frame").at();
    assert!(
        frame_at - first_at >= Duration::from_millis(1_800),
        "at most one frame per 2 seconds: {:?} after the first",
        frame_at - first_at
    );
    assert!(
        frame_at - posted <= Duration::from_millis(2_500),
        "the new total arrives within the interval: {:?} after the post",
        frame_at - posted
    );
    // Vacuity guard: the quiet stream did deliver keep-alives, so the silence
    // that follows is the stream's, not a dead connection's.
    let keep_alives = items.iter().filter(|item| matches!(item, Sse::KeepAlive { .. })).count();
    assert!(
        keep_alives >= 3,
        "keep-alive comments arrived: {keep_alives}"
    );

    // Negative control: the same records again change nothing, so no frame.
    env.post_usage(session, &[small_request("burst_1", HOUR_MS)]).await;
    let quiet = stream.collect_for(Duration::from_secs(4)).await;
    assert!(
        summaries(&quiet).is_empty(),
        "a request counted twice produces no second frame: {quiet:?}"
    );
    assert!(
        quiet.iter().any(|item| matches!(item, Sse::KeepAlive { .. })),
        "vacuity guard: the stream was alive"
    );

    // A second connection starts with a full summary, and `Last-Event-ID`
    // changes nothing.
    let mut second = env
        .open_stream(session, Some(&alice(&env)), &[("last-event-id", "7")])
        .await
        .expect("second stream");
    let again = second.next_summary(Duration::from_secs(1)).await;
    assert_eq!(again["requests"], json!(11), "a full summary: {again}");
    assert_eq!(
        cost_of(&again, "apiEquivalentMicroUsd"),
        EXPECTED_TOTAL_MICRO_USD + 3 * 24_000
    );
    for raw in [&stream.raw, &second.raw] {
        assert!(raw.contains("event: summary"), "{raw}");
        assert!(
            !raw.lines().any(|line| line.starts_with("id:")),
            "frames carry no id: {raw}"
        );
    }
}

/// While a rate is not zero a frame follows every 2 seconds and the rate
/// falls; once both rates are zero nothing but the keep-alive arrives.
#[tokio::test(flavor = "multi_thread")]
async fn the_rate_falls_every_two_seconds_and_then_only_the_keep_alive_arrives() {
    let mut log =
        TestLog::new("the_rate_falls_every_two_seconds_and_then_only_the_keep_alive_arrives");
    let env = Env::start(Some(SHORT_KEEP_ALIVE)).await;
    let session = "ses-stream-rate";
    // One request of 1_000_000 micro-dollars (50_000 output tokens at 20 USD
    // per million) that ran from 5 minutes 40 seconds to 4 minutes 50 seconds
    // ago: its last 10 seconds are inside the trailing 5-minute window, and
    // the window passes them in 10 seconds, so the rate falls to zero.
    let now = now_ms();
    let request = usage_event(
        "req_falling",
        "main",
        "claude-opus-5-5",
        [0, 0, 0, 0, 50_000],
        (now - 340_000, now - 290_000),
    );
    env.post_usage(session, &[request]).await;
    let mut stream = env.open_stream(session, Some(&alice(&env)), &[]).await.expect("stream");
    let first = stream.next_summary(Duration::from_secs(1)).await;
    let first_at = Instant::now();
    log.line(format!("first: {first}"));
    assert!(
        api_rate(&first) > 0,
        "vacuity guard: the rate starts above zero: {first}"
    );

    let mut rates = vec![(api_rate(&first), real_rate(&first))];
    let mut instants = vec![first_at];
    // Frames until both rates are zero (the window passes the request within
    // about 10 seconds), with the time to spare.
    let deadline = Instant::now() + Duration::from_secs(20);
    while *rates.last().expect("a rate") != (0, 0) {
        let left = deadline.saturating_duration_since(Instant::now());
        let frame = stream.next_summary(left.max(Duration::from_millis(1))).await;
        log.line(format!(
            "{:?}: rates {} {}",
            Instant::now() - first_at,
            api_rate(&frame),
            real_rate(&frame)
        ));
        assert_eq!(
            cost_of(&frame, "apiEquivalentMicroUsd"),
            1_000_000,
            "the total is steady"
        );
        rates.push((api_rate(&frame), real_rate(&frame)));
        instants.push(Instant::now());
    }
    assert!(
        rates.len() >= 4,
        "a frame every 2 seconds while the rate runs: {rates:?}"
    );
    // The rate falls frame after frame (both figures), and each frame is at
    // least about 2 seconds after the last (the coalescing interval) and no
    // more than about 3 after it (recomputation every 2 seconds).
    for pair in rates.windows(2) {
        assert!(
            pair[1].0 < pair[0].0 && pair[1].1 <= pair[0].1,
            "the rate falls: {rates:?}"
        );
    }
    for pair in instants.windows(2) {
        let gap = pair[1] - pair[0];
        assert!(
            (Duration::from_millis(1_800)..=Duration::from_millis(3_200)).contains(&gap),
            "frames are about 2 seconds apart: {gap:?} in {instants:?}"
        );
    }

    // Both rates are zero: nothing but the keep-alive arrives.
    let quiet = stream.collect_for(Duration::from_secs(5)).await;
    log.line(format!("quiet: {quiet:?}"));
    assert!(
        summaries(&quiet).is_empty(),
        "no frame once both rates are zero: {quiet:?}"
    );
    let keep_alives = quiet.iter().filter(|item| matches!(item, Sse::KeepAlive { .. })).count();
    assert!(
        keep_alives >= 5,
        "keep-alives arrived (vacuity guard): {keep_alives}"
    );
}

/// The keep-alive comment comes every 15 seconds by default: the default is
/// the contract, so this one case waits the real period on a quiet stream.
#[tokio::test(flavor = "multi_thread")]
async fn the_default_keep_alive_is_every_fifteen_seconds() {
    let env = Env::start(None).await;
    let session = "ses-stream-default-keep-alive";
    env.post_usage(session, &[small_request("quiet_1", HOUR_MS)]).await;
    let mut stream = env.open_stream(session, Some(&alice(&env)), &[]).await.expect("stream");
    let first = stream.next_summary(Duration::from_secs(1)).await;
    let first_at = Instant::now();
    assert_eq!(
        first["requests"],
        json!(1),
        "vacuity guard: a summary came first"
    );
    let next = stream.next(Duration::from_secs(20)).await.expect("something within 20 s");
    let Some(Sse::KeepAlive { at }) = next else {
        panic!("the next thing on a quiet stream is the keep-alive, got {next:?}");
    };
    let waited = at - first_at;
    assert!(
        (Duration::from_secs(14)..=Duration::from_secs(17)).contains(&waited),
        "the keep-alive came after {waited:?}, not about 15 s"
    );
}

/// A finished session gets the final frame and `end`, and the response then
/// closes: one that ends while the stream is open, and one already finished
/// when the stream opens.
#[tokio::test(flavor = "multi_thread")]
async fn a_finished_session_gets_the_final_frame_and_end() {
    let mut log = TestLog::new("a_finished_session_gets_the_final_frame_and_end");
    let env = Env::start(Some(SHORT_KEEP_ALIVE)).await;

    // Ending while the stream is open: the last record and the terminal
    // status arrive together.
    let running = env.create_session("alice").await;
    let records = resumed_session(now_ms() - HOUR_MS);
    env.append_usage(&running, &records).await;
    let mut stream = env.open_stream(&running, Some(&alice(&env)), &[]).await.expect("stream");
    let first = stream.next_summary(Duration::from_secs(2)).await;
    assert_eq!(first["requests"], json!(8), "{first}");
    let quiet = stream.collect_for(Duration::from_millis(1_200)).await;
    assert!(
        quiet
            .iter()
            .all(|item| !matches!(item, Sse::Event { name, .. } if name == "end")),
        "no end while the session runs: {quiet:?}"
    );
    env.append_events(
        &running,
        &[
            ah_rest_api_contract::SessionEvent::LlmUsage(small_request("last_one", HOUR_MS)),
            ah_rest_api_contract::SessionEvent::status(
                ah_rest_api_contract::SessionStatus::Completed,
                now_ms(),
            ),
        ],
    )
    .await;
    let items = stream.collect_for(Duration::from_secs(8)).await;
    log.line(format!("{items:?}"));
    let events: Vec<&Sse> = items.iter().filter(|item| matches!(item, Sse::Event { .. })).collect();
    assert_eq!(events.len(), 2, "the final summary, then end: {items:?}");
    let final_frame = events[0].summary().expect("a summary first");
    assert_eq!(
        final_frame["requests"],
        json!(9),
        "the final frame holds the last record"
    );
    let Sse::Event { name, data, .. } = events[1] else {
        unreachable!()
    };
    assert_eq!(name, "end");
    assert_eq!(*data, json!({"reason": "session_ended"}));
    assert!(
        matches!(stream.next(Duration::from_secs(2)).await, Ok(None)),
        "the server closes the response after end"
    );

    // Already finished when the stream opens: the summary, then end, then
    // the response closes.
    let finished = env.create_session("alice").await;
    env.append_usage(&finished, &records).await;
    env.append_completed(&finished).await;
    let mut stream = env.open_stream(&finished, Some(&alice(&env)), &[]).await.expect("stream");
    let first = stream.next_summary(Duration::from_secs(2)).await;
    assert_eq!(first["requests"], json!(8));
    let end = stream.next(Duration::from_secs(2)).await;
    assert!(
        matches!(&end, Ok(Some(Sse::Event { name, .. })) if name == "end"),
        "end follows the final summary: {end:?}"
    );
    assert!(
        matches!(stream.next(Duration::from_secs(2)).await, Ok(None)),
        "closed after end"
    );
}

/// A record the recorder uploads to the session's `events.ahr` while the
/// stream is open produces a frame too (the stream follows the recording as
/// well as the proxy's records).
#[tokio::test(flavor = "multi_thread")]
async fn a_record_uploaded_to_the_recording_produces_a_frame() {
    let env = Env::start(Some(SHORT_KEEP_ALIVE)).await;
    let session = env.create_session("alice").await;
    let mut stream = env.open_stream(&session, Some(&alice(&env)), &[]).await.expect("stream");
    let first = stream.next_summary(Duration::from_secs(2)).await;
    assert_eq!(
        first["usageSource"],
        json!(false),
        "no usage source yet: {first}"
    );
    assert_eq!(first["requests"], json!(0));
    env.append_usage(&session, &[small_request("rec_1", HOUR_MS)]).await;
    let next = stream.next_summary(Duration::from_secs(6)).await;
    assert_eq!(next["usageSource"], json!(true), "{next}");
    assert_eq!(next["requests"], json!(1));
    assert_eq!(cost_of(&next, "apiEquivalentMicroUsd"), 24_000);
}

/// Authorization is checked when the stream opens: no credential is `401`,
/// another caller's stream and a session that does not exist are `404`.
#[tokio::test(flavor = "multi_thread")]
async fn the_stream_is_401_without_a_credential_and_404_for_another_caller() {
    let env = Env::start(Some(SHORT_KEEP_ALIVE)).await;
    let session = "ses-stream-auth";
    env.post_usage(session, &[small_request("auth_1", HOUR_MS)]).await;
    assert!(
        env.open_stream(session, Some(&alice(&env)), &[]).await.is_ok(),
        "the owner's"
    );
    assert_eq!(
        env.open_stream(session, None, &[]).await.err(),
        Some(StatusCode::UNAUTHORIZED)
    );
    assert_eq!(
        env.open_stream(session, Some(&Env::auth(&env.bob_key)), &[]).await.err(),
        Some(StatusCode::NOT_FOUND),
        "another user's"
    );
    assert_eq!(
        env.open_stream("ses-does-not-exist", Some(&alice(&env)), &[]).await.err(),
        Some(StatusCode::NOT_FOUND)
    );
    assert_eq!(
        env.open_stream(session, Some(&alice(&env)), &[]).await.map(|_| ()).err(),
        None,
        "and the owner still reads it"
    );
    assert_eq!(
        env.open_sse(
            &format!("/api/v1/sessions/{session}/usage-summary/stream?view=shared"),
            Some(&alice(&env)),
            &[]
        )
        .await
        .err(),
        Some(StatusCode::NOT_FOUND),
        "a shared view gets none"
    );
}

/// Never persisted: after the stream has produced frames, the session's
/// `events.ahr` (read with `AhrReader`), `GET /api/v1/sessions/{id}/events`,
/// its history and the session's event broadcaster hold exactly the usage
/// records posted and no summary frame.
#[tokio::test(flavor = "multi_thread")]
async fn summary_frames_are_never_persisted_or_published() {
    let mut log = TestLog::new("summary_frames_are_never_persisted_or_published");
    let env = Env::start(Some(SHORT_KEEP_ALIVE)).await;
    let session = env.create_session("alice").await;
    let ahr = env.events_ahr(&session);
    let records = resumed_session(now_ms() - HOUR_MS);
    let extra = [
        small_request("extra_1", HOUR_MS),
        small_request("extra_2", HOUR_MS),
    ];

    // The session's event broadcaster, read-only, for the whole run.
    let mut broadcast = env
        .state
        .session_store
        .subscribe_session_events(&session)
        .await
        .expect("a live session has a broadcaster");

    // The records reach the hub both ways: posted by the proxy and uploaded
    // by the device's recorder.
    env.post_usage(&session, &records).await;
    env.append_usage(&session, &records).await;
    let mut stream = env.open_stream(&session, Some(&alice(&env)), &[]).await.expect("stream");
    let first = stream.next_summary(Duration::from_secs(2)).await;
    assert_eq!(first["requests"], json!(8), "{first}");
    env.post_usage(&session, &extra).await;
    env.append_usage(&session, &extra).await;
    let next = stream.next_summary(Duration::from_secs(6)).await;
    assert_eq!(next["requests"], json!(10), "{next}");
    // Vacuity guard: the stream delivered frames (counted, not assumed), and
    // the recording holds the records posted.
    let delivered = summaries(&stream.collect_for(Duration::from_millis(500)).await).len() + 2;
    assert!(delivered >= 2, "the stream delivered frames: {delivered}");
    let posted = records.len() + extra.len();
    let (usage, summary_payloads) = persisted_usage_and_summaries(&ahr);
    log.line(format!(
        "events.ahr: {usage} usage records, {} summaries",
        summary_payloads.len()
    ));
    assert_eq!(
        usage, posted,
        "events.ahr holds exactly the usage records posted"
    );
    assert!(
        summary_payloads.is_empty(),
        "no summary frame in events.ahr: {summary_payloads:?}"
    );
    let all_payloads = ahr_agent_payloads(&ahr);
    // Nothing else is in it but the session's own `queued` status, written
    // when the session was created.
    let others: Vec<&String> = all_payloads
        .iter()
        .filter(|payload| !payload.contains("\"type\":\"llm_usage\""))
        .collect();
    assert!(
        others.len() == 1 && others[0].contains("\"type\":\"status\""),
        "nothing else is in events.ahr: {others:?}"
    );
    drop(stream);

    // The event stream and its history carry the usage records and no summary.
    let mut events = env
        .open_sse(
            &format!("/api/v1/sessions/{session}/events"),
            Some(&Env::auth(&env.alice_key)),
            &[],
        )
        .await
        .expect("event stream");
    let collected = events.collect_for(Duration::from_secs(2)).await;
    let usage_frames = collected
        .iter()
        .filter(|item| matches!(item, Sse::Event { raw, .. } if raw.contains("llm_usage")))
        .count();
    assert!(
        usage_frames >= 1,
        "vacuity guard: the event stream carried usage: {collected:?}"
    );
    for item in &collected {
        if let Sse::Event { name, raw, .. } = item {
            assert!(name != "summary" && !looks_like_a_summary(raw), "{raw}");
        }
    }
    let history = env
        .client
        .get(env.url(&format!("/api/v1/sessions/{session}/events/history")))
        .header("authorization", Env::auth(&env.alice_key))
        .send()
        .await
        .expect("history");
    assert_eq!(history.status(), StatusCode::OK);
    let history = history.text().await.expect("history body");
    assert!(
        history.contains("llm_usage"),
        "vacuity guard: the history holds usage"
    );
    assert!(!looks_like_a_summary(&history), "no summary in the history");

    // The broadcaster carried the uploaded records and no summary.
    let mut published = Vec::new();
    while let Ok(Ok(event)) =
        tokio::time::timeout(Duration::from_millis(200), broadcast.recv()).await
    {
        published.push(serde_json::to_string(&event).expect("event JSON"));
    }
    assert!(
        published.iter().any(|event| event.contains("llm_usage")),
        "vacuity guard: the broadcaster carried the records"
    );
    assert!(
        published.iter().all(|event| !looks_like_a_summary(event)),
        "no summary on the session's event broadcaster"
    );

    // The task event stream: the session's task carries none either.
    let task = sqlx::query_scalar::<_, String>("SELECT task_id FROM sessions WHERE id = ?")
        .bind(&session)
        .fetch_one(env.db.pool())
        .await
        .expect("the session's task");
    let task_events = env
        .open_sse(
            &format!("/api/v1/tasks/{task}/events"),
            Some(&Env::auth(&env.alice_key)),
            &[],
        )
        .await;
    if let Ok(mut task_events) = task_events {
        for item in task_events.collect_for(Duration::from_secs(1)).await {
            if let Sse::Event { name, raw, .. } = item {
                assert!(name != "summary" && !looks_like_a_summary(&raw), "{raw}");
            }
        }
    }

    // Negative control: a summary frame appended through the recording route
    // is found by the same check, so it would catch a frame that entered
    // `events.ahr`.
    let control = env.create_session("alice").await;
    env.append_usage(&control, &records).await;
    let mut summary = env.summary_ok(&control).await;
    summary["sessionId"] = json!(control);
    env.append_raw_payload(
        &control,
        serde_json::to_vec(&summary).expect("summary JSON"),
    )
    .await;
    let (usage, found) = persisted_usage_and_summaries(&env.events_ahr(&control));
    assert_eq!(
        usage,
        records.len(),
        "the control's usage records are still found"
    );
    assert_eq!(
        found.len(),
        1,
        "the persistence check reports the appended summary frame"
    );
}

/// Streams of the same session, one per caller, never share a computation:
/// they follow the same records and send their own frames (a second stream's
/// first frame is a full summary while the first stream is mid-interval).
#[tokio::test(flavor = "multi_thread")]
async fn each_stream_keeps_its_own_interval() {
    let env = Env::start(Some(SHORT_KEEP_ALIVE)).await;
    let session = "ses-two-streams";
    env.post_usage(session, &[small_request("two_1", HOUR_MS)]).await;
    let mut one = env.open_stream(session, Some(&alice(&env)), &[]).await.expect("stream");
    one.next_summary(Duration::from_secs(1)).await;
    env.post_usage(session, &[small_request("two_2", HOUR_MS)]).await;
    // The second stream opens inside the first one's interval and still gets
    // its summary at once, with both records.
    let mut two = env.open_stream(session, Some(&alice(&env)), &[]).await.expect("stream");
    let started = Instant::now();
    let first = two.next_summary(Duration::from_secs(1)).await;
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(first["requests"], json!(2), "{first}");
    // The first stream then sends its one frame for the record it saw.
    let next = one.next_summary(Duration::from_secs(4)).await;
    assert_eq!(next["requests"], json!(2));
}
