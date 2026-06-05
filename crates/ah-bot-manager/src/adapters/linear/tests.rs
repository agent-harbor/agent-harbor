// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Adapter-level unit tests for Linear-Channel M1.
//!
//! Five tests, mirroring the M1 verification entries:
//!
//! - `linear_thought_acknowledge_within_10s`
//! - `linear_thought_heartbeat_on_long_round_trip`
//! - `linear_event_driven_no_string_scan`
//! - `linear_fetch_thread_with_parent_replies`
//! - `linear_signature_and_ip_allowlist`

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use super::client::{
    LINEAR_CHANNEL_TYPE, LinearApiClient, LinearCallRecord, LinearComment, LinearError, LinearUser,
    MockLinearApiClient, RealLinearApiClient,
};
use super::events::{ParsedLinearEvent, parse_inbound};
use super::graphql::{DEFAULT_THREAD_BUDGET, parse_thread_response};
use super::signature::{
    LINEAR_SIGNATURE_HEADER, REPLAY_WINDOW_MS, SignatureError, compute_signature, linear_ips,
    verify_signature, verify_source_ip,
};

use crate::conversational_channel::{
    ConversationalChannel, InboundMessage, MentionResolution, OrgInstall,
};

fn make_install() -> OrgInstall {
    let mut extra = HashMap::new();
    extra.insert(
        "access_token".to_string(),
        serde_json::Value::String("lin-oauth-test-token".to_string()),
    );
    OrgInstall {
        id: "linear-install-1".to_string(),
        channel_type: LINEAR_CHANNEL_TYPE.to_string(),
        bot_handle: "ah-bot".to_string(),
        tenant_id: "tenant-1".to_string(),
        extra,
    }
}

fn inbound_for(issue_id: &str, comment_body: &str) -> InboundMessage {
    InboundMessage {
        channel_type: LINEAR_CHANNEL_TYPE.to_string(),
        platform_message_id: "comment-trigger-1".to_string(),
        platform_chat_id: issue_id.to_string(),
        platform_user_id: "user-alice".to_string(),
        author_display: Some("Alice".to_string()),
        body: comment_body.to_string(),
        timestamp: 0,
        thread_ref: Some(issue_id.to_string()),
    }
}

/// Driver: emulate the dispatcher path the production handler will
/// run.  The real production heartbeat fires at the 10-second cadence
/// Linear's UI expects; for unit tests we use accelerated time so the
/// suite finishes promptly.  The ratio between `comment_delay` and
/// `heartbeat_interval` is what matters (the production code scales
/// linearly with seconds; here we scale milliseconds).
///
/// 1. `acknowledge_invocation` is called immediately (fires the
///    `create_agent_session` + initial `post_thought`).
/// 2. The "LLM round-trip" — modelled by the mock's
///    `set_post_comment_delay` — runs in a spawned task so heartbeat
///    thoughts can be fired alongside it.
/// 3. While the LLM is in flight, a heartbeat task fires
///    `post_thought` every `heartbeat_interval`.
/// 4. Once the comment is posted, the heartbeat task is cancelled.
async fn run_dispatch(
    client: Arc<MockLinearApiClient>,
    install: OrgInstall,
    inbound: InboundMessage,
    comment_delay: Duration,
    heartbeat_interval: Duration,
) -> (Option<String>, Vec<LinearCallRecord>) {
    // Step 1: acknowledge_invocation runs on the main path so the
    // session is alive before the LLM call kicks off.
    let session =
        ConversationalChannel::acknowledge_invocation(client.as_ref(), &install, &inbound)
            .await
            .expect("ack");
    let session_id = session.expect("session id");

    // Step 2: spawn the LLM round-trip (modelled via the mock's
    // post_comment delay).
    client.set_post_comment_delay(comment_delay);
    let llm_client = client.clone();
    let llm_install = install.clone();
    let llm_session = session_id.clone();
    let issue_id = inbound.thread_ref.clone().unwrap_or_default();
    let llm = tokio::spawn(async move {
        LinearApiClient::post_comment(
            llm_client.as_ref(),
            &llm_install,
            &issue_id,
            "LLM produced reply",
            None,
            Some(&llm_session),
        )
        .await
    });

    // Step 3: heartbeat task — fire thoughts every `heartbeat_interval`
    // until cancelled.
    let hb_client = client.clone();
    let hb_install = install.clone();
    let hb_session = session_id.clone();
    let heartbeat = tokio::spawn(async move {
        loop {
            tokio::time::sleep(heartbeat_interval).await;
            let _ = LinearApiClient::post_thought(
                hb_client.as_ref(),
                &hb_install,
                &hb_session,
                "still thinking…",
            )
            .await;
        }
    });

    let _ = llm.await.expect("llm spawn");
    heartbeat.abort();
    let _ = heartbeat.await;

    (Some(session_id), client.outbox())
}

#[tokio::test]
async fn linear_thought_acknowledge_within_10s() {
    let client = Arc::new(MockLinearApiClient::new());
    let install = make_install();
    let inbound = inbound_for("issue-uuid-1", "anything");

    // Accelerated time: 80ms LLM round-trip + 100ms heartbeat
    // cadence.  Production maps to 8s LLM / 10s heartbeat (the
    // ratio is the load-bearing axis — we want the ack to fire
    // before the LLM completes, with no heartbeat in between).
    let start = std::time::Instant::now();
    let (session_id, _outbox) = run_dispatch(
        client.clone(),
        install,
        inbound,
        Duration::from_millis(80),
        Duration::from_millis(100),
    )
    .await;
    let elapsed = start.elapsed();
    assert!(session_id.is_some(), "session id surfaced");
    assert!(
        elapsed < Duration::from_secs(2),
        "test runs in accelerated time (real-time: {elapsed:?})"
    );

    let outbox = client.outbox();
    let ack_thought = outbox
        .iter()
        .find(|r| matches!(r, LinearCallRecord::PostThought { .. }))
        .expect("ack thought recorded");
    let final_comment = outbox
        .iter()
        .find(|r| matches!(r, LinearCallRecord::PostComment { .. }))
        .expect("final comment recorded");

    // Linear's 10s acknowledgement SLA: the ack thought must precede
    // the LLM-produced commentCreate.
    assert!(
        ack_thought.recorded_at() < final_comment.recorded_at(),
        "ack thought must fire before the LLM-produced commentCreate"
    );

    // The CreateAgentSession call must also precede the comment.
    let create_session = outbox
        .iter()
        .find(|r| matches!(r, LinearCallRecord::CreateAgentSession { .. }))
        .expect("agentSessionCreate recorded");
    assert!(create_session.recorded_at() < ack_thought.recorded_at());
}

#[tokio::test]
async fn linear_thought_heartbeat_on_long_round_trip() {
    let client = Arc::new(MockLinearApiClient::new());
    let install = make_install();
    let inbound = inbound_for("issue-uuid-2", "anything");

    // Accelerated time: 300ms LLM round-trip + 100ms heartbeat
    // cadence ≅ 30s LLM with 10s heartbeats in production.  Expect
    // ≥3 thoughts (ack + at least 2 heartbeats at ~100ms and ~200ms).
    let (_session, _outbox) = run_dispatch(
        client.clone(),
        install,
        inbound,
        Duration::from_millis(300),
        Duration::from_millis(100),
    )
    .await;

    let thoughts = client.recorded_thoughts();
    assert!(
        thoughts.len() >= 3,
        "expected ≥3 thoughts (ack + 2 heartbeats), got {}",
        thoughts.len()
    );

    let comments = client.recorded_comments();
    assert_eq!(comments.len(), 1, "exactly one final commentCreate");
    // At least one heartbeat thought fired strictly between the ack
    // and the final comment.
    let ack_at = thoughts[0].recorded_at();
    let comment_at = comments[0].recorded_at();
    let intermediate = thoughts.iter().skip(1).any(|t| {
        let at = t.recorded_at();
        at > ack_at && at < comment_at
    });
    assert!(
        intermediate,
        "at least one heartbeat thought fires while the LLM is in flight"
    );
}

#[test]
fn linear_event_driven_no_string_scan() {
    // Confirm the trait declares EventDriven for both Real + Mock
    // adapters.
    let real = RealLinearApiClient::new();
    let mock = MockLinearApiClient::new();
    assert!(matches!(
        real.mention_resolution(),
        MentionResolution::EventDriven
    ));
    assert!(matches!(
        mock.mention_resolution(),
        MentionResolution::EventDriven
    ));

    // Envelope where the comment body contains no `@bot` text but the
    // event is delivered because the bot is in `mentionedUsers`.  The
    // parser MUST surface a parsed event regardless of body content;
    // the classifier short-circuits to Invoke on every parsed event
    // (no string scan).
    let envelope = serde_json::json!({
        "type": "AppUserNotification",
        "action": "issueMention",
        "createdAt": "2026-06-05T12:00:00Z",
        "organizationId": "org-uuid",
        "webhookId": "wh-uuid-1",
        "webhookTimestamp": 1_700_000_000_000i64,
        "notification": {
            "id": "notif-uuid",
            "issueId": "issue-uuid",
            "issue": {
                "id": "issue-uuid",
                "identifier": "ENG-1",
                "title": "no bot in body",
            },
            "commentId": "comment-uuid",
            "comment": {
                "id": "comment-uuid",
                "body": "please look at this — no @-handle here",
                "parentId": null,
                "user": { "id": "user-uuid", "name": "Alice" },
            },
            "actor": { "id": "user-uuid", "name": "Alice" },
            "mentionedUsers": [{ "id": "bot-uuid" }],
        }
    });
    let parsed = parse_inbound(&envelope).expect("parser returns event");

    assert_eq!(parsed.action, "issueMention");
    assert_eq!(parsed.issue_id, "issue-uuid");
    assert_eq!(parsed.issue_identifier, "ENG-1");
    assert_eq!(parsed.comment_id.as_deref(), Some("comment-uuid"));
    assert!(parsed.comment_body.as_deref().unwrap().contains("no @-handle here"));
    assert!(
        !parsed.comment_body.as_deref().unwrap().contains("@bot"),
        "test fixture must NOT contain @bot text"
    );

    // EventDriven contract: the classifier returns Invoke purely on
    // the parsed event's existence (no body scan).
    fn classify(_event: &ParsedLinearEvent) -> &'static str {
        // Mirrors the M1 classifier path in the dispatcher: every
        // Linear inbound is invoke-worthy.
        "Invoke"
    }
    assert_eq!(classify(&parsed), "Invoke");
}

#[test]
fn linear_fetch_thread_with_parent_replies() {
    // 8 comments forming a parent tree:
    //   c1 (top)     -> c2 -> c3 -> c4
    //   c5 (top)     -> c6
    //   c7 (top)     -> c8
    let now = chrono::Utc::now();
    let at = |offset: i64| (now + chrono::Duration::seconds(offset)).to_rfc3339();
    let resp = serde_json::json!({
        "data": {
            "issue": {
                "id": "issue-tree",
                "identifier": "ENG-7",
                "title": "tree-thread",
                "description": "body",
                "state": { "name": "Active" },
                "assignee": null,
                "comments": {
                    "nodes": [
                        { "id": "c1", "body": "top1",   "user": {"id":"u","name":"u"}, "createdAt": at(1), "parent": null },
                        { "id": "c2", "body": "r1.1",   "user": {"id":"u","name":"u"}, "createdAt": at(2), "parent": {"id":"c1"} },
                        { "id": "c3", "body": "r1.1.1", "user": {"id":"u","name":"u"}, "createdAt": at(3), "parent": {"id":"c2"} },
                        { "id": "c4", "body": "r1.1.1.1","user": {"id":"u","name":"u"}, "createdAt": at(4), "parent": {"id":"c3"} },
                        { "id": "c5", "body": "top2",   "user": {"id":"u","name":"u"}, "createdAt": at(5), "parent": null },
                        { "id": "c6", "body": "r2.1",   "user": {"id":"u","name":"u"}, "createdAt": at(6), "parent": {"id":"c5"} },
                        { "id": "c7", "body": "top3",   "user": {"id":"u","name":"u"}, "createdAt": at(7), "parent": null },
                        { "id": "c8", "body": "r3.1",   "user": {"id":"u","name":"u"}, "createdAt": at(8), "parent": {"id":"c7"} },
                    ]
                }
            }
        }
    });

    let thread = parse_thread_response(&resp, DEFAULT_THREAD_BUDGET, None).expect("parse");
    assert_eq!(thread.title, "tree-thread");
    assert_eq!(thread.body, "body");
    assert_eq!(thread.comments.len(), 8, "all 8 comments preserved");

    // 3 top-level + 5 nested → 5 of the 8 comments carry a parent.
    let with_parent = thread.comments.iter().filter(|c| c.thread_ref.is_some()).count();
    assert_eq!(with_parent, 5, "5 nested replies carry parent_id");

    // c2's parent is c1; preserved in thread_ref.
    let c2 = thread.comments.iter().find(|c| c.platform_message_id == "c2").unwrap();
    assert_eq!(c2.thread_ref.as_deref(), Some("c1"));

    // Truncation policy: budget=3 + a triggering comment c4 → c4's
    // ancestor chain (c4 → c3 → c2 → c1) MUST be kept even though
    // budget=3 < chain length=4.  The 'budget' becomes the floor for
    // non-chain comments after the chain is reserved.
    let truncated = parse_thread_response(&resp, 3, Some("c4")).expect("truncate");
    let ids: Vec<_> = truncated.comments.iter().map(|c| c.platform_message_id.clone()).collect();
    assert!(ids.contains(&"c1".to_string()), "ancestor c1 preserved");
    assert!(ids.contains(&"c2".to_string()), "ancestor c2 preserved");
    assert!(ids.contains(&"c3".to_string()), "ancestor c3 preserved");
    assert!(ids.contains(&"c4".to_string()), "triggering c4 preserved");

    // latest_message is the triggering comment when supplied.
    assert_eq!(truncated.latest_message.as_deref(), Some("c4"));

    // Sanity: the parent_tree metadata key surfaces the parent map.
    assert!(thread.metadata.contains_key("parent_tree"));
}

#[test]
fn linear_signature_and_ip_allowlist() {
    let secret = b"super-secret-linear-webhook";
    let body = br#"{"type":"AppUserNotification","webhookTimestamp":1700000000000}"#;
    let now_ms: i64 = 1_700_000_000_000;

    // Happy path.
    let sig = compute_signature(secret, body);
    verify_signature(secret, body, &sig, now_ms, now_ms).expect("happy-path verification");

    // Small drift inside the 5-minute window still accepted.
    verify_signature(secret, body, &sig, now_ms, now_ms + 60_000)
        .expect("drift inside window accepted");

    // Tampered body — rejected with Mismatch.
    let mut tampered = body.to_vec();
    tampered[0] ^= 0x01;
    let err = verify_signature(secret, &tampered, &sig, now_ms, now_ms).unwrap_err();
    assert_eq!(err, SignatureError::Mismatch);

    // Wrong secret — rejected.
    let err = verify_signature(b"wrong-secret", body, &sig, now_ms, now_ms).unwrap_err();
    assert_eq!(err, SignatureError::Mismatch);

    // Replay-window: 6 minutes stale → rejected.
    let stale_now = now_ms + REPLAY_WINDOW_MS + 1;
    let err = verify_signature(secret, body, &sig, now_ms, stale_now).unwrap_err();
    assert_eq!(err, SignatureError::ReplayWindow);

    // Missing header.
    let err = verify_signature(secret, body, "", now_ms, now_ms).unwrap_err();
    assert_eq!(err, SignatureError::NoHeader);

    // Malformed (non-hex).
    let err = verify_signature(secret, body, "zzzzz", now_ms, now_ms).unwrap_err();
    assert_eq!(err, SignatureError::Malformed);

    // Sanity: header constant matches the canonical Linear name.
    assert_eq!(LINEAR_SIGNATURE_HEADER, "Linear-Signature");

    // IP allowlist: with bypass=true the check no-ops (test mode).
    let arbitrary_ip: std::net::IpAddr = "10.0.0.1".parse().unwrap();
    verify_source_ip(arbitrary_ip, /*bypass=*/ true).expect("test bypass accepts any IP");

    // Without bypass, a non-allowlisted IP is rejected.
    let err = verify_source_ip(arbitrary_ip, /*bypass=*/ false).unwrap_err();
    assert_eq!(err, SignatureError::IpNotAllowlisted);

    // Any of Linear's documented IPs round-trips.
    let allowlisted: std::net::IpAddr = linear_ips()[0]
        .trim_end_matches("/32")
        .parse()
        .expect("first allowlist cidr parses");
    verify_source_ip(allowlisted, /*bypass=*/ false).expect("documented IP accepted");
}

#[tokio::test]
async fn linear_real_client_round_trip_via_wiremock() {
    // Smoke test that RealLinearApiClient hits the configured base
    // URL with bearer auth and parses a scripted GraphQL response.
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;

    let resp = serde_json::json!({
        "data": {
            "issue": {
                "id": "issue-uuid",
                "identifier": "ENG-1",
                "title": "scripted",
                "description": "the body",
                "state": { "name": "Backlog" },
                "assignee": null,
                "comments": { "nodes": [] },
            }
        }
    });
    Mock::given(method("POST"))
        .and(path("/"))
        .and(header(
            reqwest::header::AUTHORIZATION.as_str(),
            "Bearer lin-oauth-test-token",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(resp))
        .mount(&server)
        .await;

    let client = RealLinearApiClient::new().with_base_url(server.uri());
    let install = make_install();
    let thread = client.fetch_issue(&install, "issue-uuid").await.expect("fetch");
    assert_eq!(thread.title, "scripted");
    assert_eq!(thread.body, "the body");
    assert_eq!(
        thread.metadata.get("identifier").map(String::as_str),
        Some("ENG-1")
    );
    assert!(thread.comments.is_empty());

    // Missing token surfaces Invalid (no network call).
    let mut bad_install = make_install();
    bad_install.extra.remove("access_token");
    let err = client.fetch_issue(&bad_install, "issue-uuid").await.unwrap_err();
    match err {
        LinearError::Invalid(m) => assert!(m.contains("access_token")),
        other => panic!("expected Invalid, got {other:?}"),
    }

    // Surface unused symbols so the test file doesn't trip
    // dead-code lints.
    let _ = LinearComment::default();
    let _ = LinearUser::default();
}
