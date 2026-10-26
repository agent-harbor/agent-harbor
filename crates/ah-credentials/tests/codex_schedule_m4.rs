// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hermetic tests for the Codex refresh scheduler (CXR M4).
//!
//! Mock justification: the token endpoint is an external provider, so it is a
//! loopback `wiremock` server reached through `TokenEndpoint`, the override the Codex
//! CLI honours. The custody store is real (directory, file locks, sealing). Every
//! mock states how many requests it must receive, so a replayed token or a retry that
//! should have waited shows up as a failed expectation.

use ah_credentials::KdfParams;
use ah_credentials::codex_account::{
    CodexAccountRecord, CodexAccountState, CodexRecordStore, CodexTokens, PassphraseSeal,
    RECORD_SCHEMA,
};
use ah_credentials::codex_oauth::{TokenEndpoint, build_http_client};
use ah_credentials::codex_schedule::{CodexScheduler, SchedulePolicy, TickEvent};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "high-mem-server";
const ACCOUNT: &str = "codex-work";
const ACCOUNT_ID: &str = "acct-123";
const CLIENT_ID: &str = "app_test_client";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 27, 12, 0, 0).unwrap()
}

fn jwt(claims: Value) -> String {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
    format!("{header}.{payload}.sig")
}

fn id_token(plan: &str) -> String {
    jwt(json!({
        "exp": now().timestamp() + 3600,
        "iat": now().timestamp(),
        "https://api.openai.com/auth": {
            "chatgpt_account_id": ACCOUNT_ID,
            "chatgpt_plan_type": plan,
        }
    }))
}

fn store(dir: &std::path::Path, host: &str) -> CodexRecordStore {
    CodexRecordStore::open_files(
        dir,
        PassphraseSeal::new(
            "test-passphrase",
            Some(KdfParams {
                salt: vec![5u8; 16],
                memory_kib: 8,
                iterations: 1,
                parallelism: 1,
            }),
        ),
        host,
    )
    .unwrap()
}

/// A record whose access token expires in `expires_in`, so it is due or not.
fn record(refresher: &str, expires_in: Duration) -> CodexAccountRecord {
    CodexAccountRecord {
        schema: RECORD_SCHEMA.into(),
        account: ACCOUNT.into(),
        account_id: ACCOUNT_ID.into(),
        plan: Some("plus".into()),
        entitlement_checked_at: Some(now() - Duration::hours(1)),
        generation: 0,
        last_refresh: now() - Duration::hours(1),
        access_expires_at: Some(now() + expires_in),
        tokens: CodexTokens {
            id_token: id_token("plus"),
            access_token: "old-access".into(),
            refresh_token: "rt-1".into(),
        },
        state: CodexAccountState::Healthy,
        refresh_family: "family-1".into(),
        authorised_refresher: refresher.into(),
    }
}

fn endpoint(server: &MockServer) -> TokenEndpoint {
    TokenEndpoint::new(&format!("{}/oauth/token", server.uri()), CLIENT_ID).unwrap()
}

fn accounts() -> Vec<String> {
    vec![ACCOUNT.to_string()]
}

async fn mount(server: &MockServer, response: ResponseTemplate, times: u64) {
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(response)
        .expect(times)
        .mount(server)
        .await;
}

fn ok_rotated(plan: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "access_token": jwt(json!({ "exp": now().timestamp() + 3600 })),
        "token_type": "bearer",
        "id_token": id_token(plan),
        "refresh_token": "rt-2",
        "expires_in": 3600,
    }))
}

async fn tick(
    sched: &mut CodexScheduler,
    s: &CodexRecordStore,
    server: &MockServer,
    at: DateTime<Utc>,
) -> Vec<TickEvent> {
    sched
        .tick(
            s,
            &build_http_client().unwrap(),
            &endpoint(server),
            &accounts(),
            at,
        )
        .await
}

#[tokio::test]
async fn a_token_inside_the_thirty_minute_lead_is_refreshed_and_reports_the_plan() {
    let server = MockServer::start().await;
    mount(&server, ok_rotated("pro"), 1).await;
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path(), HOST);
    s.create(record(HOST, Duration::minutes(20))).unwrap();

    let mut sched = CodexScheduler::new(SchedulePolicy::default());
    let events = tick(&mut sched, &s, &server, now()).await;
    match &events[0] {
        TickEvent::Refreshed {
            plan, generation, ..
        } => {
            assert_eq!(plan.as_deref(), Some("pro"));
            assert_eq!(*generation, 2);
        }
        other => panic!("expected a refresh, got {other:?}"),
    }
}

#[tokio::test]
async fn a_token_outside_the_lead_window_sends_nothing() {
    let server = MockServer::start().await;
    mount(&server, ok_rotated("plus"), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path(), HOST);
    s.create(record(HOST, Duration::hours(2))).unwrap();

    let mut sched = CodexScheduler::new(SchedulePolicy::default());
    assert!(matches!(
        tick(&mut sched, &s, &server, now()).await[0],
        TickEvent::Fresh { .. }
    ));
}

#[tokio::test]
async fn transient_failures_back_off_exponentially_and_then_need_an_operator() {
    let server = MockServer::start().await;
    // Five attempts are made, each refused with a server error, and no more.
    mount(&server, ResponseTemplate::new(503), 5).await;
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path(), HOST);
    s.create(record(HOST, Duration::minutes(5))).unwrap();

    let mut sched = CodexScheduler::new(SchedulePolicy::default());
    let mut at = now();

    // First failure: retry after the base delay.
    match &tick(&mut sched, &s, &server, at).await[0] {
        TickEvent::Retry {
            failures, retry_at, ..
        } => {
            assert_eq!(*failures, 1);
            assert_eq!(*retry_at, at + Duration::seconds(60));
        }
        other => panic!("expected retry, got {other:?}"),
    }
    // Inside the backoff window nothing is sent (the mock would fail on a sixth call).
    assert!(matches!(
        tick(&mut sched, &s, &server, at + Duration::seconds(30)).await[0],
        TickEvent::Skipped { .. }
    ));

    // Second failure doubles the delay.
    at += Duration::seconds(60);
    match &tick(&mut sched, &s, &server, at).await[0] {
        TickEvent::Retry {
            failures, retry_at, ..
        } => {
            assert_eq!(*failures, 2);
            assert_eq!(*retry_at, at + Duration::seconds(120));
        }
        other => panic!("expected retry, got {other:?}"),
    }

    // Failures three and four keep retrying.
    for expected in 3..=4u32 {
        at = sched.backoff_for(ACCOUNT).next_attempt_at.unwrap();
        match &tick(&mut sched, &s, &server, at).await[0] {
            TickEvent::Retry { failures, .. } => assert_eq!(*failures, expected),
            other => panic!("expected retry, got {other:?}"),
        }
    }

    // The fifth consecutive failure stops automatic attempts.
    at = sched.backoff_for(ACCOUNT).next_attempt_at.unwrap();
    assert!(matches!(
        tick(&mut sched, &s, &server, at).await[0],
        TickEvent::NeedsAttention { .. }
    ));
    // Stopped: later ticks send nothing.
    assert!(matches!(
        tick(&mut sched, &s, &server, at + Duration::hours(6)).await[0],
        TickEvent::Skipped { .. }
    ));
    // The record itself is unchanged by transient failures.
    assert_eq!(s.load(ACCOUNT).unwrap().unwrap().generation, 1);
}

#[tokio::test]
async fn a_rejected_refresh_token_stops_the_account_for_good() {
    let server = MockServer::start().await;
    mount(
        &server,
        ResponseTemplate::new(400).set_body_json(json!({ "error": "invalid_grant" })),
        1,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path(), HOST);
    s.create(record(HOST, Duration::minutes(5))).unwrap();

    let mut sched = CodexScheduler::new(SchedulePolicy::default());
    assert!(matches!(
        tick(&mut sched, &s, &server, now()).await[0],
        TickEvent::NeedsReauth { .. }
    ));
    // Much later, still no request: the dead token is not replayed on a timer.
    assert!(matches!(
        tick(&mut sched, &s, &server, now() + Duration::days(1)).await[0],
        TickEvent::Skipped { .. }
    ));
    assert_eq!(
        s.load(ACCOUNT).unwrap().unwrap().state,
        CodexAccountState::NeedsReauth
    );
}

#[tokio::test]
async fn a_replica_host_skips_the_account_without_counting_a_failure() {
    let server = MockServer::start().await;
    mount(&server, ok_rotated("plus"), 0).await;
    let dir = tempfile::tempdir().unwrap();
    store(dir.path(), HOST).create(record(HOST, Duration::minutes(5))).unwrap();

    let replica = store(dir.path(), "laptop");
    let mut sched = CodexScheduler::new(SchedulePolicy::default());
    assert!(matches!(
        tick(&mut sched, &replica, &server, now()).await[0],
        TickEvent::Skipped { .. }
    ));
    assert_eq!(sched.backoff_for(ACCOUNT).failures, 0);
}

#[tokio::test]
async fn a_recovered_success_clears_the_backoff() {
    let server = MockServer::start().await;
    // First request fails transiently; the second succeeds.
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ok_rotated("plus"))
        .expect(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path(), HOST);
    s.create(record(HOST, Duration::minutes(5))).unwrap();

    let mut sched = CodexScheduler::new(SchedulePolicy::default());
    assert!(matches!(
        tick(&mut sched, &s, &server, now()).await[0],
        TickEvent::Retry { .. }
    ));
    let later = sched.backoff_for(ACCOUNT).next_attempt_at.unwrap();
    assert!(matches!(
        tick(&mut sched, &s, &server, later).await[0],
        TickEvent::Refreshed { .. }
    ));
    assert_eq!(sched.backoff_for(ACCOUNT).failures, 0);
}
