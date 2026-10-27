// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The unattended re-login driver protocol, AH side, against a scripted fake driver (CXR M7).
//!
//! Test double, justified: the real driver is out of band (CXR-AREQ8) and AH ships none. A
//! shell script stands on the process boundary the protocol defines, so the whole child-process
//! path runs for real: spawn, stdin, stdout, exit codes, deadline and scrubbed environment. The
//! script echoes the request's state back through a placeholder, so the state check is exercised
//! rather than assumed. The custody store and the token validation are real. No test drives any
//! provider UI or submits any credential; the fake only returns canned results.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_credentials::KdfParams;
use ah_credentials::codex_account::{
    CodexAccountRecord, CodexAccountState, CodexRecordStore, CodexTokens, PassphraseSeal,
    RECORD_SCHEMA,
};
use ah_credentials::codex_driver::{
    DriverError, DriverOutcome, FactorRef, check_driver_path, run_relogin_driver,
};
use ah_credentials::codex_oauth::TokenEndpoint;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{Duration as ChronoDuration, TimeZone, Utc};
use serde_json::{Value, json};

const HOST: &str = "high-mem-server";
const ACCOUNT: &str = "codex-work";
const ACCOUNT_ID: &str = "acct-123";
const TIMEOUT: Duration = Duration::from_secs(10);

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
        "https://api.openai.com/auth": { "chatgpt_account_id": account, "chatgpt_plan_type": plan }
    }))
}

fn store(dir: &Path, host: &str) -> CodexRecordStore {
    CodexRecordStore::open_files(
        dir,
        PassphraseSeal::new(
            "test-passphrase",
            Some(KdfParams {
                salt: vec![4u8; 16],
                memory_kib: 8,
                iterations: 1,
                parallelism: 1,
            }),
        ),
        host,
    )
    .unwrap()
}

fn needs_reauth(refresher: &str) -> CodexAccountRecord {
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
        authorised_refresher: refresher.into(),
    }
}

fn endpoint() -> TokenEndpoint {
    TokenEndpoint::new("https://auth.openai.com/oauth/token", "app_test_client").unwrap()
}

fn factors() -> Vec<FactorRef> {
    vec![FactorRef {
        label: "totp".into(),
        kind: "totp".into(),
    }]
}

/// A driver whose stdout is `response` (with `@STATE@` replaced by the request's state) and
/// whose exit code is `exit`. It also records its request and that it ran.
fn fake_driver(dir: &Path, exit: i32, response: Option<&str>) -> PathBuf {
    let d = dir.display();
    let script = format!(
        "#!/bin/sh\n\
         D='{d}'\n\
         touch \"$D/ran\"\n\
         cat > \"$D/request.json\"\n\
         STATE=$(sed -n 's/.*\"state\":\"\\([^\"]*\\)\".*/\\1/p' \"$D/request.json\")\n\
         if [ -f \"$D/response.json\" ]; then sed \"s/@STATE@/$STATE/\" \"$D/response.json\"; fi\n\
         exit {exit}\n"
    );
    if let Some(body) = response {
        std::fs::write(dir.join("response.json"), body).unwrap();
    }
    write_script(dir, &script)
}

fn write_script(dir: &Path, script: &str) -> PathBuf {
    let path = dir.join("driver.sh");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn good_response(account: &str, refresh: &str) -> String {
    json!({
        "protocol": "ah.codex-relogin.v1",
        "status": "ok",
        "state": "@STATE@",
        "tokens": {
            "id_token": id_token(account, "pro"),
            "access_token": jwt(json!({ "exp": now().timestamp() + 3600 })),
            "refresh_token": refresh,
            "account_id": account,
        }
    })
    .to_string()
}

fn setup(refresher: &str) -> (tempfile::TempDir, CodexRecordStore) {
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path(), HOST);
    s.create(needs_reauth(refresher)).unwrap();
    (dir, s)
}

async fn run_with(s: &CodexRecordStore, driver: &Path) -> Result<DriverOutcome, DriverError> {
    run_relogin_driver(s, &endpoint(), driver, ACCOUNT, &factors(), now(), TIMEOUT).await
}

#[tokio::test]
async fn a_validated_driver_result_is_committed_as_a_new_login() {
    let (dir, s) = setup(HOST);
    let driver = fake_driver(dir.path(), 0, Some(&good_response(ACCOUNT_ID, "rt-new")));
    let before = s.load(ACCOUNT).unwrap().unwrap();

    let outcome = run_with(&s, &driver).await.unwrap();
    assert_eq!(
        outcome,
        DriverOutcome::Relogged {
            generation: 2,
            plan: Some("pro".into())
        }
    );
    let rec = s.load(ACCOUNT).unwrap().unwrap();
    assert_eq!(rec.state, CodexAccountState::Healthy);
    assert_eq!(rec.tokens.refresh_token, "rt-new");
    assert_ne!(
        rec.refresh_family, before.refresh_family,
        "a driver login mints a new family"
    );
}

#[tokio::test]
async fn the_request_carries_identity_and_no_token_material() {
    let (dir, s) = setup(HOST);
    let driver = fake_driver(dir.path(), 0, Some(&good_response(ACCOUNT_ID, "rt-new")));
    run_with(&s, &driver).await.unwrap();

    let sent: Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("request.json")).unwrap()).unwrap();
    assert_eq!(sent["protocol"], "ah.codex-relogin.v1");
    assert_eq!(sent["account"], ACCOUNT);
    assert_eq!(sent["expected_account_id"], ACCOUNT_ID);
    assert_eq!(sent["expected_generation"], 1);
    assert_eq!(sent["client_id"], "app_test_client");
    assert!(
        sent["state"].as_str().unwrap().len() >= 32,
        "state is a fresh random value"
    );
    assert_eq!(sent["factors"][0]["label"], "totp");
    assert!(
        sent["factors"][0].get("handle").is_none(),
        "no factor handle is sent (NEEDS-DECISION)"
    );

    let raw = String::from_utf8(std::fs::read(dir.path().join("request.json")).unwrap()).unwrap();
    assert!(
        !raw.contains("rt-dead") && !raw.contains("dead-access"),
        "no token leaves AH"
    );
}

#[tokio::test]
async fn the_driver_runs_with_a_scrubbed_environment() {
    // A variable set in AH's environment must not reach the child.
    std::env::set_var("CXR_M7_PARENT_SECRET", "must-not-leak");
    let (dir, s) = setup(HOST);
    let body = format!(
        "#!/bin/sh\nD='{}'\nenv > \"$D/env.txt\"\ncat > /dev/null\nexit 12\n",
        dir.path().display()
    );
    let driver = write_script(dir.path(), &body);
    run_with(&s, &driver).await.unwrap();
    let env = std::fs::read_to_string(dir.path().join("env.txt")).unwrap();
    assert!(
        !env.contains("CXR_M7_PARENT_SECRET"),
        "the child saw the parent's environment: {env}"
    );
    std::env::remove_var("CXR_M7_PARENT_SECRET");
}

#[tokio::test]
async fn exit_ten_needs_a_human_and_commits_nothing() {
    let (dir, s) = setup(HOST);
    let before = s.load(ACCOUNT).unwrap().unwrap();
    let driver = fake_driver(dir.path(), 10, None);
    assert_eq!(
        run_with(&s, &driver).await.unwrap(),
        DriverOutcome::HumanStepNeeded
    );
    assert_eq!(s.load(ACCOUNT).unwrap().unwrap(), before);
}

#[tokio::test]
async fn exit_eleven_is_a_rejected_factor_and_commits_nothing() {
    let (dir, s) = setup(HOST);
    let before = s.load(ACCOUNT).unwrap().unwrap();
    let driver = fake_driver(dir.path(), 11, None);
    assert_eq!(
        run_with(&s, &driver).await.unwrap(),
        DriverOutcome::FactorRejected
    );
    assert_eq!(s.load(ACCOUNT).unwrap().unwrap(), before);
}

#[tokio::test]
async fn exit_twelve_is_transient_and_exit_thirteen_is_unsupported() {
    let (dir, s) = setup(HOST);
    let before = s.load(ACCOUNT).unwrap().unwrap();
    let transient = fake_driver(dir.path(), 12, None);
    assert!(matches!(
        run_with(&s, &transient).await.unwrap(),
        DriverOutcome::Transient(_)
    ));
    let unsupported = fake_driver(dir.path(), 13, None);
    assert_eq!(
        run_with(&s, &unsupported).await.unwrap(),
        DriverOutcome::Unsupported
    );
    assert_eq!(s.load(ACCOUNT).unwrap().unwrap(), before);
}

#[tokio::test]
async fn any_other_exit_code_is_transient() {
    let (dir, s) = setup(HOST);
    let driver = fake_driver(dir.path(), 77, None);
    assert!(matches!(
        run_with(&s, &driver).await.unwrap(),
        DriverOutcome::Transient(_)
    ));
}

#[tokio::test]
async fn a_result_that_is_not_json_is_rejected_and_commits_nothing() {
    let (dir, s) = setup(HOST);
    let before = s.load(ACCOUNT).unwrap().unwrap();
    let driver = fake_driver(dir.path(), 0, Some("not json at all"));
    assert!(matches!(
        run_with(&s, &driver).await.unwrap(),
        DriverOutcome::Rejected(_)
    ));
    assert_eq!(s.load(ACCOUNT).unwrap().unwrap(), before);
}

#[tokio::test]
async fn a_state_that_does_not_echo_the_request_is_rejected() {
    let (dir, s) = setup(HOST);
    let before = s.load(ACCOUNT).unwrap().unwrap();
    let body = good_response(ACCOUNT_ID, "rt-new").replace("@STATE@", "forged-state");
    let driver = fake_driver(dir.path(), 0, Some(&body));
    match run_with(&s, &driver).await.unwrap() {
        DriverOutcome::Rejected(why) => assert!(why.contains("state"), "{why}"),
        other => panic!("expected rejection, got {other:?}"),
    }
    assert_eq!(s.load(ACCOUNT).unwrap().unwrap(), before);
}

#[tokio::test]
async fn tokens_for_another_account_are_rejected_and_commit_nothing() {
    let (dir, s) = setup(HOST);
    let before = s.load(ACCOUNT).unwrap().unwrap();
    let driver = fake_driver(
        dir.path(),
        0,
        Some(&good_response("acct-someone-else", "rt-new")),
    );
    assert!(matches!(
        run_with(&s, &driver).await.unwrap(),
        DriverOutcome::Rejected(_)
    ));
    assert_eq!(s.load(ACCOUNT).unwrap().unwrap(), before);
}

#[tokio::test]
async fn a_result_with_an_unknown_field_is_refused() {
    let (dir, s) = setup(HOST);
    let before = s.load(ACCOUNT).unwrap().unwrap();
    let mut value: Value = serde_json::from_str(&good_response(ACCOUNT_ID, "rt-new")).unwrap();
    value["debug_trace"] = json!("extra");
    let driver = fake_driver(dir.path(), 0, Some(&value.to_string()));
    assert!(matches!(
        run_with(&s, &driver).await.unwrap(),
        DriverOutcome::Rejected(_)
    ));
    assert_eq!(s.load(ACCOUNT).unwrap().unwrap(), before);
}

#[tokio::test]
async fn an_oversized_result_is_refused_before_it_is_parsed() {
    let (dir, s) = setup(HOST);
    let before = s.load(ACCOUNT).unwrap().unwrap();
    let padding = "x".repeat(70 * 1024);
    let body = json!({ "protocol": "ah.codex-relogin.v1", "pad": padding }).to_string();
    let driver = fake_driver(dir.path(), 0, Some(&body));
    match run_with(&s, &driver).await.unwrap() {
        DriverOutcome::Rejected(why) => assert!(why.contains("size"), "{why}"),
        other => panic!("expected rejection, got {other:?}"),
    }
    assert_eq!(s.load(ACCOUNT).unwrap().unwrap(), before);
}

#[tokio::test]
async fn a_driver_that_hangs_is_killed_at_the_deadline() {
    let (dir, s) = setup(HOST);
    let body = "#!/bin/sh\ncat > /dev/null\nsleep 30\n";
    let driver = write_script(dir.path(), body);
    let started = Instant::now();
    let outcome = run_relogin_driver(
        &s,
        &endpoint(),
        &driver,
        ACCOUNT,
        &factors(),
        now(),
        Duration::from_millis(300),
    )
    .await
    .unwrap();
    assert!(matches!(outcome, DriverOutcome::Transient(ref why) if why.contains("timed out")));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the child was not killed promptly"
    );
}

#[tokio::test]
async fn a_relative_driver_path_is_refused_before_anything_runs() {
    let (dir, s) = setup(HOST);
    let _ = fake_driver(dir.path(), 0, Some(&good_response(ACCOUNT_ID, "rt-new")));
    let err = run_with(&s, Path::new("driver.sh")).await.unwrap_err();
    assert!(matches!(err, DriverError::DriverPath), "{err}");
    assert!(!dir.path().join("ran").exists(), "the driver was not run");
    assert!(check_driver_path(Path::new("relative/driver")).is_err());
}

#[tokio::test]
async fn a_missing_driver_file_is_refused() {
    let (_dir, s) = setup(HOST);
    let err = run_with(&s, Path::new("/nonexistent/ah-driver")).await.unwrap_err();
    assert!(matches!(err, DriverError::DriverPath));
}

#[tokio::test]
async fn an_account_not_in_needs_reauth_never_runs_the_driver() {
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path(), HOST);
    let mut healthy = needs_reauth(HOST);
    healthy.state = CodexAccountState::Healthy;
    s.create(healthy).unwrap();
    let driver = fake_driver(dir.path(), 0, Some(&good_response(ACCOUNT_ID, "rt-new")));
    assert!(matches!(
        run_with(&s, &driver).await.unwrap_err(),
        DriverError::NotNeedsReauth
    ));
    assert!(!dir.path().join("ran").exists());
}

#[tokio::test]
async fn a_replica_host_never_runs_the_driver() {
    let dir = tempfile::tempdir().unwrap();
    store(dir.path(), HOST).create(needs_reauth(HOST)).unwrap();
    let replica = store(dir.path(), "laptop");
    let driver = fake_driver(dir.path(), 0, Some(&good_response(ACCOUNT_ID, "rt-new")));
    let err = run_with(&replica, &driver).await.unwrap_err();
    assert!(matches!(err, DriverError::Store(_)), "{err}");
    assert!(!dir.path().join("ran").exists());
}
