// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! `GET /api/v1/sessions/{id}/watch` (`specs/REST-Service/API.md` § Session
//! watch streams; `GET /api/v1/sessions` `cost`; milestone M12a of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`), against a
//! real server and the real filesystem, with usage records appended to the
//! session's `events.ahr` as the device's recorder uploads them.
//!
//! No mock: the server, its stores, the recordings directory and the HTTP
//! client are the real ones (see `usage_summary_fixture`). Time is real: the
//! 2-second coalescing interval is the contract and is not shortened. Only the
//! keep-alive period is set short (300 ms) so a quiet stream's keep-alive is
//! seen within a test's window.
//!
//! Vacuity guards: each frame case counts the frames it received and asserts
//! the expected number (a stream that sent nothing cannot pass), and the
//! figures are compared with the usage summary's own figures for the same
//! records. Negative controls: the no-persistence case checks that a frame
//! written to `events.ahr` would be found, and the coalescing case counts the
//! frames a burst produced.

mod usage_summary_fixture;

use std::time::Duration;

use reqwest::StatusCode;
use serde_json::{Value, json};
use usage_summary_fixture::*;

const SHORT_KEEP_ALIVE: Duration = Duration::from_millis(300);

fn watch_path(session: &str, level: &str) -> String {
    format!("/api/v1/sessions/{session}/watch?level={level}")
}

/// A burst record of `claude-opus-5-5` completed `ago_ms` before now.
fn record(id: &str, ago_ms: u64) -> ah_rest_api_contract::SessionLlmUsageEvent {
    let now = now_ms();
    usage_event(
        id,
        "main",
        "claude-opus-5-5",
        [1_000, 0, 0, 0, 1_000],
        (now - ago_ms - 5_000, now - ago_ms),
    )
}

/// The `data` of the first `snapshot` block of `reader` within 5 s.
async fn snapshot_of(reader: &mut SseReader) -> Value {
    loop {
        match reader.next(Duration::from_secs(5)).await {
            Ok(Some(Sse::Event { name, data, .. })) if name == "snapshot" => return data,
            Ok(Some(_)) => continue,
            other => panic!("no snapshot within 5s: {other:?}"),
        }
    }
}

/// The `change` frames `reader` delivers within `window`.
async fn changes_within(reader: &mut SseReader, window: Duration) -> Vec<Value> {
    reader
        .collect_for(window)
        .await
        .into_iter()
        .filter_map(|item| match item {
            Sse::Event { name, data, .. } if name == "change" => Some(data),
            _ => None,
        })
        .collect()
}

/// `cost` of `data` as the list and card carry it, for comparison with the
/// usage summary's `cost`.
fn same_list_cost(card_cost: &Value, summary: &Value) -> bool {
    card_cost["apiEquivalentMicroUsd"] == summary["cost"]["apiEquivalentMicroUsd"]
        && card_cost["realMicroUsd"] == summary["cost"]["realMicroUsd"]
        && card_cost["realApproximate"] == summary["cost"]["realApproximate"]
}

/// The snapshot of a card carries the figures of the usage summary, has no
/// `summary` and has the `sessionId` and `level` of the stream.
#[tokio::test(flavor = "multi_thread")]
async fn the_card_snapshot_carries_the_summary_figures_and_no_summary() {
    let mut log = TestLog::new("the_card_snapshot_carries_the_summary_figures_and_no_summary");
    let env = Env::start(Some(SHORT_KEEP_ALIVE)).await;
    let auth = Env::auth(&env.alice_key);
    let session = env.create_session("alice").await;
    env.append_usage(&session, &resumed_session(now_ms() - 3_600_000)).await;

    let mut card = env
        .open_sse(&watch_path(&session, "card"), Some(&auth), &[])
        .await
        .expect("card stream");
    let data = snapshot_of(&mut card).await;
    log.line(format!("card snapshot: {data}"));
    let summary = env.summary_ok(&session).await;
    assert_eq!(data["sessionId"], json!(session));
    assert_eq!(data["level"], json!("card"));
    assert!(
        data.get("summary").is_none(),
        "a card has no summary: {data}"
    );
    assert!(
        same_list_cost(&data["cost"], &summary),
        "card cost {} vs summary cost {}",
        data["cost"],
        summary["cost"]
    );
    assert!(data["cost"]["apiEquivalentMicroUsd"].as_u64().unwrap_or(0) > 0);
}

/// The detail snapshot carries the card and the complete usage summary.
#[tokio::test(flavor = "multi_thread")]
async fn the_detail_snapshot_carries_the_card_and_the_summary() {
    let mut log = TestLog::new("the_detail_snapshot_carries_the_card_and_the_summary");
    let env = Env::start(Some(SHORT_KEEP_ALIVE)).await;
    let auth = Env::auth(&env.alice_key);
    let session = env.create_session("alice").await;
    env.append_usage(&session, &resumed_session(now_ms() - 3_600_000)).await;

    let mut detail = env
        .open_sse(&watch_path(&session, "detail"), Some(&auth), &[])
        .await
        .expect("detail stream");
    let data = snapshot_of(&mut detail).await;
    log.line(format!(
        "detail snapshot keys: {:?}",
        data.as_object().map(|o| o.keys().collect::<Vec<_>>())
    ));
    assert_eq!(data["level"], json!("detail"));
    assert_eq!(data["summary"]["sessionId"], json!(session));
    assert_eq!(data["summary"]["usageSource"], json!(true));
    assert!(
        data["summary"]["cost"].is_object(),
        "the summary is complete: {data}"
    );
    assert!(
        data["cost"].is_object(),
        "a detail carries the card cost too: {data}"
    );
}

/// A change is sent only when a displayed figure changes: a new record changes
/// the displayed cost; the same record replayed changes nothing; keep-alives
/// arrive in the meantime.
#[tokio::test(flavor = "multi_thread")]
async fn a_card_changes_only_when_a_displayed_figure_changes() {
    let mut log = TestLog::new("a_card_changes_only_when_a_displayed_figure_changes");
    let env = Env::start(Some(SHORT_KEEP_ALIVE)).await;
    let auth = Env::auth(&env.alice_key);
    let session = env.create_session("alice").await;
    env.append_usage(&session, &[record("req_watch_1", 60_000)]).await;

    let mut card = env
        .open_sse(&watch_path(&session, "card"), Some(&auth), &[])
        .await
        .expect("card stream");
    let before = snapshot_of(&mut card).await;

    env.append_usage(&session, &[record("req_watch_2", 60_000)]).await;
    let changes = changes_within(&mut card, Duration::from_secs(5)).await;
    let after_summary = env.summary_ok(&session).await;
    log.line(format!("changes after a record: {changes:?}"));
    assert!(!changes.is_empty(), "a counted record sends a change");
    let last = changes.last().expect("a change");
    assert!(
        same_list_cost(&last["cost"], &after_summary),
        "the change carries the new figures"
    );
    assert!(
        last.get("summary").is_none(),
        "a card change has no summary"
    );
    assert_ne!(before["cost"], last["cost"], "the displayed figure moved");

    // The same request replayed (the recorder re-sends it): no displayed figure
    // changes, so nothing is sent but keep-alives.
    env.append_usage(&session, &[record("req_watch_2", 60_000)]).await;
    let quiet = card.collect_for(Duration::from_secs(3)).await;
    assert!(
        quiet
            .iter()
            .all(|item| !matches!(item, Sse::Event { name, .. } if name == "change")),
        "a replayed record sends no change: {quiet:?}"
    );
    assert!(
        quiet.iter().any(|item| matches!(item, Sse::KeepAlive { .. })),
        "keep-alives arrive while the stream is quiet"
    );
}

/// A burst of records inside one interval is one change holding the latest
/// figures (the coalescing rule).
#[tokio::test(flavor = "multi_thread")]
async fn a_burst_is_one_change_with_the_latest_figures() {
    let mut log = TestLog::new("a_burst_is_one_change_with_the_latest_figures");
    let env = Env::start(Some(SHORT_KEEP_ALIVE)).await;
    let auth = Env::auth(&env.alice_key);
    let session = env.create_session("alice").await;
    let mut card = env
        .open_sse(&watch_path(&session, "card"), Some(&auth), &[])
        .await
        .expect("card stream");
    snapshot_of(&mut card).await;

    env.append_usage(
        &session,
        &[
            record("req_burst_1", 60_000),
            record("req_burst_2", 60_000),
            record("req_burst_3", 60_000),
        ],
    )
    .await;
    let changes = changes_within(&mut card, Duration::from_secs(4)).await;
    let summary = env.summary_ok(&session).await;
    log.line(format!("burst changes: {}", changes.len()));
    assert_eq!(changes.len(), 1, "one change for the burst: {changes:?}");
    assert!(
        same_list_cost(&changes[0]["cost"], &summary),
        "the latest figures"
    );
}

/// A detail change names only the summary fields that changed, `asOfMs`
/// always, and carries each one whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_detail_change_carries_only_the_changed_summary_fields() {
    let mut log = TestLog::new("a_detail_change_carries_only_the_changed_summary_fields");
    let env = Env::start(Some(SHORT_KEEP_ALIVE)).await;
    let auth = Env::auth(&env.alice_key);
    let session = env.create_session("alice").await;
    env.append_usage(&session, &[record("req_detail_1", 60_000)]).await;
    let mut detail = env
        .open_sse(&watch_path(&session, "detail"), Some(&auth), &[])
        .await
        .expect("detail stream");
    snapshot_of(&mut detail).await;

    env.append_usage(&session, &[record("req_detail_2", 60_000)]).await;
    let changes = changes_within(&mut detail, Duration::from_secs(5)).await;
    log.line(format!("detail changes: {changes:?}"));
    assert!(
        !changes.is_empty(),
        "a counted record sends a detail change"
    );
    // The change that counts the record carries the cost; a later change that
    // only moves the rate does not repeat it.
    let change = changes
        .iter()
        .find(|change| change["summary"]["cost"].is_object())
        .expect("a change carries the changed cost");
    assert_eq!(change["level"], json!("detail"));
    assert!(change["summary"]["asOfMs"].is_u64());
    assert!(
        change["summary"].get("usageSource").is_none(),
        "an unchanged field is not sent: {change}"
    );
}

/// Authorization: no credential is 401; another user's session and a missing
/// session are both 404; a level other than card or detail, or none, is 400.
#[tokio::test(flavor = "multi_thread")]
async fn authorization_and_the_level_are_checked() {
    let mut log = TestLog::new("authorization_and_the_level_are_checked");
    let env = Env::start(Some(SHORT_KEEP_ALIVE)).await;
    let session = env.create_session("alice").await;
    env.append_usage(&session, &[record("req_auth_1", 60_000)]).await;
    let alice_auth = Env::auth(&env.alice_key);
    let bob_auth = Env::auth(&env.bob_key);

    let no_credential = env.open_sse(&watch_path(&session, "card"), None, &[]).await;
    assert_eq!(no_credential.err(), Some(StatusCode::UNAUTHORIZED));
    // A session with no row here, bound by its remote proxy to Alice: Bob is
    // refused, exactly as the usage summary refuses him.
    let proxy_bound = "ses-watch-bound-to-alice";
    env.post_usage(proxy_bound, &[record("req_auth_proxy", 60_000)]).await;
    let other_user = env.open_sse(&watch_path(proxy_bound, "card"), Some(&bob_auth), &[]).await;
    assert_eq!(other_user.err(), Some(StatusCode::NOT_FOUND));
    // A session with a row: the watch answers Bob exactly as the usage summary
    // does (both follow the event stream's rule for the caller).
    let (summary_status, _) = env.summary(&session, Some(&bob_auth)).await;
    let row_watch = env.open_sse(&watch_path(&session, "card"), Some(&bob_auth), &[]).await;
    assert_eq!(row_watch.err().unwrap_or(StatusCode::OK), summary_status);
    let missing = env
        .open_sse(
            &watch_path("ses-does-not-exist", "card"),
            Some(&alice_auth),
            &[],
        )
        .await;
    assert_eq!(missing.err(), Some(StatusCode::NOT_FOUND));
    let bad_level = env.open_sse(&watch_path(&session, "full"), Some(&alice_auth), &[]).await;
    assert_eq!(bad_level.err(), Some(StatusCode::BAD_REQUEST));
    let no_level = env
        .open_sse(
            &format!("/api/v1/sessions/{session}/watch"),
            Some(&alice_auth),
            &[],
        )
        .await;
    assert_eq!(no_level.err(), Some(StatusCode::BAD_REQUEST));
    log.line("401, 404 (two cases), 400 (two cases) checked");
}

/// Eight open streams per session; the ninth is refused with 429 and a
/// `Retry-After`, and a closed stream gives its count back.
#[tokio::test(flavor = "multi_thread")]
async fn the_eighth_stream_of_a_session_is_the_last() {
    let mut log = TestLog::new("the_eighth_stream_of_a_session_is_the_last");
    let env = Env::start(Some(SHORT_KEEP_ALIVE)).await;
    let auth = Env::auth(&env.alice_key);
    let session = env.create_session("alice").await;
    let path = watch_path(&session, "card");
    let mut open = Vec::new();
    for _ in 0..8 {
        open.push(env.open_sse(&path, Some(&auth), &[]).await.expect("admitted"));
    }
    let refused = env
        .client
        .get(env.url(&path))
        .header("authorization", &auth)
        .send()
        .await
        .expect("refused request");
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry_after = refused.headers().get("retry-after").cloned();
    log.line(format!("ninth stream refused, retry-after {retry_after:?}"));
    assert!(retry_after.is_some(), "Retry-After is set");

    // Close one; within a few keep-alives the server releases its count.
    open.pop();
    let mut admitted = false;
    for _ in 0..30 {
        match env.open_sse(&path, Some(&auth), &[]).await {
            Ok(reader) => {
                open.push(reader);
                admitted = true;
                break;
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
        }
    }
    assert!(admitted, "a closed stream gives its count back");
}

/// The watch frames are never persisted: `events.ahr` holds the records the
/// recorder appended and nothing the stream sent.
#[tokio::test(flavor = "multi_thread")]
async fn no_frame_is_persisted() {
    let mut log = TestLog::new("no_frame_is_persisted");
    let env = Env::start(Some(SHORT_KEEP_ALIVE)).await;
    let auth = Env::auth(&env.alice_key);
    let session = env.create_session("alice").await;
    env.append_usage(&session, &[record("req_persist_1", 60_000)]).await;
    let path = env.events_ahr(&session);
    let before = std::fs::read(&path).expect("events.ahr exists");
    assert!(!before.is_empty());

    let mut card = env
        .open_sse(&watch_path(&session, "card"), Some(&auth), &[])
        .await
        .expect("card");
    let mut detail = env
        .open_sse(&watch_path(&session, "detail"), Some(&auth), &[])
        .await
        .expect("detail");
    snapshot_of(&mut card).await;
    snapshot_of(&mut detail).await;
    env.append_usage(&session, &[record("req_persist_2", 60_000)]).await;
    let delivered = changes_within(&mut card, Duration::from_secs(5)).await.len();
    assert!(delivered >= 1, "the stream delivered its change");

    let (usage, summaries) = persisted_usage_and_summaries(&path);
    let text = String::from_utf8_lossy(&std::fs::read(&path).expect("events.ahr")).to_string();
    log.line(format!(
        "usage records persisted: {usage}, summary-like payloads: {}",
        summaries.len()
    ));
    assert_eq!(usage, 2, "exactly the two appended records are persisted");
    assert!(summaries.is_empty(), "no summary frame is persisted");
    assert!(
        !text.contains("\"level\":\"card\""),
        "no card frame is persisted"
    );
    assert!(
        !text.contains("\"level\":\"detail\""),
        "no detail frame is persisted"
    );
}

/// Each item of `GET /api/v1/sessions` carries the summary's cost when the
/// session has a usage source, and carries no `cost` when it has none.
#[tokio::test(flavor = "multi_thread")]
async fn the_list_carries_the_cost_only_for_a_session_with_usage() {
    let mut log = TestLog::new("the_list_carries_the_cost_only_for_a_session_with_usage");
    let env = Env::start(Some(SHORT_KEEP_ALIVE)).await;
    let auth = Env::auth(&env.alice_key);
    let with_usage = env.create_session("alice").await;
    env.append_usage(&with_usage, &[record("req_list_1", 60_000)]).await;
    let without_usage = env.create_session("alice").await;

    let list: Value = env
        .client
        .get(env.url("/api/v1/sessions"))
        .header("authorization", &auth)
        .send()
        .await
        .expect("list")
        .json()
        .await
        .expect("list JSON");
    let items = list["items"].as_array().expect("items");
    let find = |id: &str| items.iter().find(|item| item["id"] == json!(id)).cloned();
    let listed = find(&with_usage).expect("the session is listed");
    let summary = env.summary_ok(&with_usage).await;
    log.line(format!("list item cost: {}", listed["cost"]));
    assert!(
        same_list_cost(&listed["cost"], &summary),
        "the list cost is the summary's"
    );
    let plain = find(&without_usage).expect("the plain session is listed");
    assert!(
        plain.get("cost").is_none(),
        "no usage source, no cost: {plain}"
    );
}

/// HHP-M4 F8: an active session's card is read from what the hub keeps
/// current, with no history load: the open, a counted record (the cost), a
/// question (awaits-input, from the wait row), and the session's end (the
/// status, from its topic). Each figure reaches the card as a change.
#[tokio::test(flavor = "multi_thread")]
async fn a_card_follows_its_session_without_loading_history() {
    let mut log = TestLog::new("a_card_follows_its_session_without_loading_history");
    let env = Env::start(Some(SHORT_KEEP_ALIVE)).await;
    let auth = Env::auth(&env.alice_key);
    let session = env.create_session("alice").await;
    env.append_usage(&session, &[record("req_f8_1", 60_000)]).await;
    // A session's first live event loads its history elsewhere in the
    // server (the cache-warmth tracker's hydration, not a card): count it
    // on a session with no card open, whose first event is the question.
    let control = env.create_session("alice").await;
    let question = || {
        ah_rest_api_contract::SessionEvent::agent_question(
            "q-f8",
            ah_rest_api_contract::SessionAgentQuestionKind::FreeForm,
            "Which branch?",
            &[],
            now_ms(),
        )
    };
    let control_before = ah_rest_server::handlers::sessions::history_loads();
    env.append_events(&control, &[question()]).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let question_loads = ah_rest_server::handlers::sessions::history_loads() - control_before;
    log.line(format!("a question alone loads {question_loads}"));
    let topics = env.state.session_store.active_sessions().expect("topics");
    assert!(
        topics.get(&session).is_some(),
        "the active session has a topic"
    );

    let loads = ah_rest_server::handlers::sessions::history_loads();
    let mut card = env
        .open_sse(&watch_path(&session, "card"), Some(&auth), &[])
        .await
        .expect("card stream");
    let before = snapshot_of(&mut card).await;
    log.line(format!(
        "snapshot: {before}; loads {}",
        ah_rest_server::handlers::sessions::history_loads() - loads
    ));
    assert_eq!(before["awaitsInput"], json!(false));
    assert!(before["cost"]["apiEquivalentMicroUsd"].as_u64().unwrap_or(0) > 0);

    env.append_usage(&session, &[record("req_f8_2", 60_000)]).await;
    let changes = changes_within(&mut card, Duration::from_secs(5)).await;
    log.line(format!(
        "after a record: {changes:?}; loads {}",
        ah_rest_server::handlers::sessions::history_loads() - loads
    ));
    let costed = changes.last().expect("a counted record sends a change");
    assert_ne!(before["cost"], costed["cost"], "the displayed cost moved");

    env.append_events(&session, &[question()]).await;
    let changes = changes_within(&mut card, Duration::from_secs(5)).await;
    log.line(format!(
        "after a question: {changes:?}; loads {}",
        ah_rest_server::handlers::sessions::history_loads() - loads
    ));
    assert!(
        changes.iter().any(|change| change["awaitsInput"] == json!(true)),
        "the question parks the session: {changes:?}"
    );

    env.append_completed(&session).await;
    let changes = changes_within(&mut card, Duration::from_secs(5)).await;
    log.line(format!(
        "after the end: {changes:?}; loads {}",
        ah_rest_server::handlers::sessions::history_loads() - loads
    ));
    assert!(
        changes.iter().any(|change| change["status"] == json!("completed")),
        "the end reaches the card: {changes:?}"
    );
    assert_eq!(
        ah_rest_server::handlers::sessions::history_loads() - loads,
        question_loads,
        "the card loaded no history (only the question's own loads)"
    );
    // The figures are the usage summary's own (read after: it loads history).
    let summary = env.summary_ok(&session).await;
    assert!(
        same_list_cost(&costed["cost"], &summary),
        "the card cost is the summary's"
    );
}

/// HHP-M4 F8: an ended session's card is read once from its lingering
/// topic, with no history load: its figures are final. After the topic is
/// evicted the card keeps the folding stream, with the same cost.
#[tokio::test(flavor = "multi_thread")]
async fn an_ended_cards_figures_are_read_once() {
    let env = Env::start(Some(SHORT_KEEP_ALIVE)).await;
    let auth = Env::auth(&env.alice_key);
    let session = env.create_session("alice").await;
    env.append_usage(&session, &[record("req_f8_end", 60_000)]).await;
    env.append_completed(&session).await;
    let topics = env.state.session_store.active_sessions().expect("topics");
    let topic = topics.get(&session).expect("the ended session's topic lingers");
    for _ in 0..50 {
        if topic.meta().ended.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        topic.meta().ended.is_some(),
        "the topic knows the session ended"
    );

    let loads = ah_rest_server::handlers::sessions::history_loads();
    let mut card = env
        .open_sse(&watch_path(&session, "card"), Some(&auth), &[])
        .await
        .expect("card stream");
    let data = snapshot_of(&mut card).await;
    assert_eq!(data["status"], json!("completed"), "{data}");
    assert!(
        data["cost"]["apiEquivalentMicroUsd"].as_u64().unwrap_or(0) > 0,
        "{data}"
    );
    assert_eq!(
        ah_rest_server::handlers::sessions::history_loads(),
        loads,
        "an ended card loads no history"
    );

    // Evicted: the folding stream, with the same cost.
    topics.remove(&session);
    let mut folded = env
        .open_sse(&watch_path(&session, "card"), Some(&auth), &[])
        .await
        .expect("card stream");
    let again = snapshot_of(&mut folded).await;
    assert_eq!(again["cost"], data["cost"], "{again}");
    let summary = env.summary_ok(&session).await;
    assert!(same_list_cost(&data["cost"], &summary));
}

/// GET `path` as `auth`, as JSON.
async fn get_json(env: &Env, path: &str, auth: &str) -> Value {
    env.client
        .get(env.url(path))
        .header("authorization", auth)
        .send()
        .await
        .expect("request")
        .json()
        .await
        .expect("JSON")
}

/// HHP-M6: a card opened right after a restart, before its session has a
/// topic (the roster's seed or the session's next event enters one), reads no
/// history: on a session of 10,000 events, the snapshot comes from the row,
/// the wait row and the usage fold, with the figures the folding stream gives
/// (the usage summary's cost, the session's status). Once the session's next
/// upload enters its topic, the card follows the topic.
#[tokio::test(flavor = "multi_thread")]
async fn a_card_opened_before_its_session_has_a_topic_reads_no_history() {
    let mut log = TestLog::new("a_card_opened_before_its_session_has_a_topic_reads_no_history");
    let env = Env::start(Some(SHORT_KEEP_ALIVE)).await;
    let auth = Env::auth(&env.alice_key);
    let session = env.create_session("alice").await;
    // 10,000 events: activity, with a usage record every 100th.
    for batch in 0..20 {
        let events: Vec<ah_rest_api_contract::SessionEvent> = (0..500)
            .map(|offset| {
                let n = batch * 500 + offset;
                if n % 100 == 0 {
                    ah_rest_api_contract::SessionEvent::LlmUsage(record(
                        &format!("req_long_{n}"),
                        60_000,
                    ))
                } else {
                    ah_rest_api_contract::SessionEvent::thought(
                        format!("step {n}"),
                        None,
                        now_ms() - 120_000 + u64::try_from(n).unwrap(),
                    )
                }
            })
            .collect();
        env.append_events(&session, &events).await;
    }
    // The usage fold is current once the list's cost (read from it) is the
    // usage summary's.
    let summary = env.summary_ok(&session).await;
    let mut listed = Value::Null;
    for _ in 0..100 {
        let list = get_json(&env, "/api/v1/sessions", &auth).await;
        listed = list["items"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["id"] == json!(session)).cloned())
            .map(|item| item["cost"].clone())
            .unwrap_or(Value::Null);
        if same_list_cost(&listed, &summary) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        same_list_cost(&listed, &summary),
        "the usage fold is current: {listed}"
    );
    let detail = get_json(&env, &format!("/api/v1/sessions/{session}"), &auth).await;

    // A restart: the session has no topic yet.
    let topics = env.state.session_store.active_sessions().expect("topics");
    topics.remove(&session);
    let loads = ah_rest_server::handlers::sessions::history_loads();
    let mut card = env
        .open_sse(&watch_path(&session, "card"), Some(&auth), &[])
        .await
        .expect("card stream");
    let snapshot = snapshot_of(&mut card).await;
    log.line(format!("snapshot: {snapshot}"));
    assert_eq!(
        ah_rest_server::handlers::sessions::history_loads(),
        loads,
        "the card read no history"
    );
    assert!(
        same_list_cost(&snapshot["cost"], &summary),
        "the summary's cost: {snapshot}"
    );
    assert_eq!(snapshot["status"], detail["status"], "the session's status");
    assert_eq!(snapshot["awaitsInput"], json!(false));

    // The next upload enters the session's topic; the card follows it.
    env.append_usage(&session, &[record("req_after_restart", 60_000)]).await;
    let changes = changes_within(&mut card, Duration::from_secs(6)).await;
    log.line(format!("after the next upload: {changes:?}"));
    assert!(
        topics.get(&session).is_some(),
        "the upload entered the topic"
    );
    let moved = changes.last().expect("the new record reaches the card");
    assert_ne!(moved["cost"], snapshot["cost"], "the displayed cost moved");
    assert_eq!(
        ah_rest_server::handlers::sessions::history_loads(),
        loads,
        "the card read no history after the topic appeared either"
    );
}
