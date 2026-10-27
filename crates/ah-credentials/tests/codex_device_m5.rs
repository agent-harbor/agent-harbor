// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hermetic tests for the device-code re-login (CXR M5).
//!
//! Mock justification: the provider's device endpoints and token endpoint are external
//! services, so they are a loopback `wiremock` server reached through `TokenEndpoint`.
//! The custody store is real (directory, locks, sealing). Each mock states the request
//! count it must receive, so a login that re-sends a dead token, or polls past its
//! deadline, fails the test. No test types a code into any page: the operator's approval
//! is represented only by the server answering the poll with a code.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ah_credentials::KdfParams;
use ah_credentials::codex_account::{
    CodexAccountRecord, CodexAccountState, CodexRecordError, CodexRecordStore, CodexTokens,
    PassphraseSeal, RECORD_SCHEMA,
};
use ah_credentials::codex_device::{DeviceReloginError, relogin_with_device_code};
use ah_credentials::codex_oauth::{CodexOAuthError, TokenEndpoint, build_http_client};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{Duration as ChronoDuration, TimeZone, Utc};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "high-mem-server";
const ACCOUNT: &str = "codex-work";
const ACCOUNT_ID: &str = "acct-123";
const CLIENT_ID: &str = "app_test_client";
const TEST_WAIT: Duration = Duration::from_millis(300);

fn now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 27, 12, 0, 0).unwrap()
}

fn jwt(claims: Value) -> String {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
    format!("{header}.{payload}.sig")
}

fn id_token(account: &str, plan: &str) -> String {
    jwt(json!({
        "iat": now().timestamp(),
        "exp": now().timestamp() + 3600,
        "https://api.openai.com/auth": {
            "chatgpt_account_id": account,
            "chatgpt_plan_type": plan,
        }
    }))
}

fn store(dir: &std::path::Path) -> CodexRecordStore {
    CodexRecordStore::open_files(
        dir,
        PassphraseSeal::new(
            "test-passphrase",
            Some(KdfParams {
                salt: vec![3u8; 16],
                memory_kib: 8,
                iterations: 1,
                parallelism: 1,
            }),
        ),
        HOST,
    )
    .unwrap()
}

fn dead_record() -> CodexAccountRecord {
    CodexAccountRecord {
        schema: RECORD_SCHEMA.into(),
        account: ACCOUNT.into(),
        account_id: ACCOUNT_ID.into(),
        plan: Some("plus".into()),
        entitlement_checked_at: Some(now() - ChronoDuration::hours(5)),
        generation: 0,
        last_refresh: now() - ChronoDuration::days(3),
        access_expires_at: Some(now() - ChronoDuration::days(2)),
        tokens: CodexTokens {
            id_token: id_token(ACCOUNT_ID, "plus"),
            access_token: "dead-access".into(),
            refresh_token: "rt-dead".into(),
        },
        state: CodexAccountState::NeedsReauth,
        refresh_family: "family-dead".into(),
        authorised_refresher: HOST.into(),
    }
}

fn endpoint(server: &MockServer) -> TokenEndpoint {
    TokenEndpoint::new(&format!("{}/oauth/token", server.uri()), CLIENT_ID).unwrap()
}

/// Mounts the usercode endpoint. Returns a code the operator would read.
async fn mount_usercode(server: &MockServer, times: u64) {
    Mock::given(method("POST"))
        .and(path("/api/accounts/deviceauth/usercode"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "device_auth_id": "dev-1",
            "user_code": "ABCD-1234",
            "interval": "0",
        })))
        .expect(times)
        .mount(server)
        .await;
}

/// Mounts the poll: pending (403) for `pending` polls, then approved.
async fn mount_poll(server: &MockServer, pending: u64, approved_times: u64) {
    if pending > 0 {
        Mock::given(method("POST"))
            .and(path("/api/accounts/deviceauth/token"))
            .respond_with(ResponseTemplate::new(403))
            .up_to_n_times(pending)
            .expect(pending)
            .mount(server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/api/accounts/deviceauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "authorization_code": "auth-code-1",
            "code_challenge": "challenge",
            "code_verifier": "verifier-1",
        })))
        .expect(approved_times)
        .mount(server)
        .await;
}

async fn mount_exchange(server: &MockServer, id_plan: &str, account: &str, times: u64) {
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .and(wiremock::matchers::body_string_contains(
            "grant_type=authorization_code",
        ))
        .and(wiremock::matchers::body_string_contains(
            "code_verifier=verifier-1",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": jwt(json!({ "exp": now().timestamp() + 3600 })),
            "token_type": "bearer",
            "id_token": id_token(account, id_plan),
            "refresh_token": "rt-new",
            "expires_in": 3600,
        })))
        .expect(times)
        .mount(server)
        .await;
}

#[tokio::test]
async fn an_approved_device_login_recovers_the_account_with_a_new_family() {
    let server = MockServer::start().await;
    mount_usercode(&server, 1).await;
    mount_poll(&server, 1, 1).await;
    mount_exchange(&server, "pro", ACCOUNT_ID, 1).await;

    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path());
    s.create(dead_record()).unwrap();
    let http = build_http_client().unwrap();

    let shown = AtomicBool::new(false);
    let outcome = relogin_with_device_code(
        &s,
        &http,
        &endpoint(&server),
        ACCOUNT,
        now(),
        TEST_WAIT,
        |code| {
            // The operator reads the code from here. It is shown, not typed by AH.
            assert_eq!(code.user_code, "ABCD-1234");
            assert!(code.verification_url.ends_with("/codex/device"));
            shown.store(true, Ordering::SeqCst);
        },
    )
    .await
    .expect("device login succeeds");

    assert!(
        shown.load(Ordering::SeqCst),
        "the code was shown to the operator"
    );
    assert_eq!(outcome.generation, 2);
    assert_eq!(outcome.plan.as_deref(), Some("pro"));

    let rec = s.load(ACCOUNT).unwrap().unwrap();
    assert_eq!(rec.state, CodexAccountState::Healthy);
    assert_eq!(rec.tokens.refresh_token, "rt-new");
    assert_ne!(
        rec.refresh_family, "family-dead",
        "a new login mints a new family"
    );
    assert_eq!(rec.authorised_refresher, HOST);
}

#[tokio::test]
async fn an_account_that_is_not_in_needs_reauth_is_never_sent_to_the_device_flow() {
    let server = MockServer::start().await;
    mount_usercode(&server, 0).await;
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path());
    let mut healthy = dead_record();
    healthy.state = CodexAccountState::Healthy;
    s.create(healthy).unwrap();
    let http = build_http_client().unwrap();

    let err = relogin_with_device_code(
        &s,
        &http,
        &endpoint(&server),
        ACCOUNT,
        now(),
        TEST_WAIT,
        |_| panic!("no code is shown for a healthy account"),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, DeviceReloginError::NotNeedsReauth("healthy")),
        "{err}"
    );
    assert_eq!(s.load(ACCOUNT).unwrap().unwrap().generation, 1);
}

#[tokio::test]
async fn a_replica_host_cannot_run_the_device_login() {
    let server = MockServer::start().await;
    mount_usercode(&server, 0).await;
    let dir = tempfile::tempdir().unwrap();
    store(dir.path()).create(dead_record()).unwrap();
    let replica = CodexRecordStore::open_files(
        dir.path(),
        PassphraseSeal::new("test-passphrase", None),
        "laptop",
    )
    .unwrap();
    let http = build_http_client().unwrap();

    let err = relogin_with_device_code(
        &replica,
        &http,
        &endpoint(&server),
        ACCOUNT,
        now(),
        TEST_WAIT,
        |_| panic!("a replica shows no code"),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        err,
        DeviceReloginError::Store(CodexRecordError::NotAuthorisedRefresher { .. })
    ));
}

#[tokio::test]
async fn an_approval_that_never_comes_expires_and_commits_nothing() {
    let server = MockServer::start().await;
    mount_usercode(&server, 1).await;
    // Pending for as long as the test waits.
    Mock::given(method("POST"))
        .and(path("/api/accounts/deviceauth/token"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path());
    let before = s.create(dead_record()).unwrap();
    let http = build_http_client().unwrap();

    let err = relogin_with_device_code(
        &s,
        &http,
        &endpoint(&server),
        ACCOUNT,
        now(),
        Duration::from_millis(100),
        |_| {},
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, DeviceReloginError::OAuth(CodexOAuthError::Expired)),
        "{err}"
    );
    assert_eq!(s.load(ACCOUNT).unwrap().unwrap(), before);
}

#[tokio::test]
async fn an_exchanged_token_for_another_account_is_refused_and_not_committed() {
    let server = MockServer::start().await;
    mount_usercode(&server, 1).await;
    mount_poll(&server, 0, 1).await;
    mount_exchange(&server, "pro", "acct-someone-else", 1).await;
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path());
    let before = s.create(dead_record()).unwrap();
    let http = build_http_client().unwrap();

    let err = relogin_with_device_code(
        &s,
        &http,
        &endpoint(&server),
        ACCOUNT,
        now(),
        TEST_WAIT,
        |_| {},
    )
    .await
    .unwrap_err();
    assert!(matches!(
        err,
        DeviceReloginError::OAuth(CodexOAuthError::AccountMismatch { .. })
    ));
    assert_eq!(s.load(ACCOUNT).unwrap().unwrap(), before);
}

#[tokio::test]
async fn a_record_that_moved_during_approval_is_not_overwritten() {
    let server = MockServer::start().await;
    mount_usercode(&server, 1).await;
    mount_poll(&server, 0, 1).await;
    mount_exchange(&server, "pro", ACCOUNT_ID, 1).await;
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path());
    s.create(dead_record()).unwrap();
    let http = build_http_client().unwrap();

    // While the operator is approving, another write lands on the record (here, the
    // same host recording a different state). The device login must not commit over it.
    let err = relogin_with_device_code(
        &s,
        &http,
        &endpoint(&server),
        ACCOUNT,
        now(),
        TEST_WAIT,
        |_| {
            let mut moved = dead_record();
            moved.tokens.access_token = "moved-access".into();
            s.commit(ACCOUNT, 1, moved).unwrap();
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, DeviceReloginError::Superseded), "{err}");
    let rec = s.load(ACCOUNT).unwrap().unwrap();
    assert_eq!(rec.tokens.access_token, "moved-access");
    assert_eq!(
        rec.tokens.refresh_token, "rt-dead",
        "the dead token is still recorded, not the new one"
    );
}
