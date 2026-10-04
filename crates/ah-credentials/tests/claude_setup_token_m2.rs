// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M2 verification — Claude `setup-token` browser login-flow automation.
//!
//! Every test here is HERMETIC against the M0 mock provider
//! (`ah-cred-test-server`, spawned in-process on loopback): no network, no real
//! provider. The login is driven through the M2 login-driver's
//! [`HttpLoginTransport`], which performs the exact navigate → submit →
//! follow-redirect → scrape a browser performs against the mock. The GUI
//! real-Chromium leg of the same navigate → submit → capture contract is
//! exercised separately by the Playwright cred-harness (Claude adapter spec).

use std::net::SocketAddr;

use ah_cred_test_server::{AppState, ServerConfig, serve};
use ah_credentials::config::CredentialsConfig;
use ah_credentials::login_driver::{
    CLAUDE_SETUP_TOKEN_ENV, DeferredChallengeHook, HttpLoginTransport, capture_setup_token,
    login_and_store, read_shared_setup_token, relogin_recover, shared_setup_token_path,
    store_shared_setup_token,
};
use ah_credentials::test_utils::TestLog;
use ah_credentials::{Error, ExecutorId};
use chrono::Utc;

/// Spawn the M0 mock on an ephemeral loopback port with `config` and return its
/// base URL plus the serving task handle (kept alive by the caller).
async fn spawn_mock(config: ServerConfig) -> (String, tokio::task::JoinHandle<()>) {
    let state = AppState::new(config);
    let addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let (local, handle) = serve(addr, state).await.expect("spawn mock provider");
    (format!("http://{local}"), handle)
}

/// Flip the mock's runtime toggles via its `/api/config` endpoint, exactly as
/// the Playwright harness does.
async fn set_config(client: &reqwest::Client, base: &str, config: ServerConfig) {
    let resp = client
        .post(format!("{base}/api/config"))
        .json(&config)
        .send()
        .await
        .expect("post /api/config");
    assert!(
        resp.status().is_success(),
        "set_config failed: {}",
        resp.status()
    );
}

fn test_config(dir: &std::path::Path) -> CredentialsConfig {
    CredentialsConfig {
        storage_path: Some(dir.to_path_buf()),
        ..Default::default()
    }
}

/// The core M2 test: complete a mock interactive login, capture
/// `CLAUDE_CODE_OAUTH_TOKEN`, store it as a shareable long-lived credential that
/// DECRYPTS ON A SECOND EXECUTOR (asserted as one identical shared object, not a
/// per-executor object), and re-mint when the mock marks the stored token
/// expired. Every leg is asserted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_claude_setup_token_minted_stored_and_shared() {
    let log = TestLog::new("e2e_claude_setup_token_minted_stored_and_shared");

    // Drift on so every mint yields a distinct token id — a genuine re-mint is
    // then observable as a *different* token, not a cached value.
    let drifting = ServerConfig {
        drift: true,
        ..Default::default()
    };
    let (base, _handle) = spawn_mock(drifting).await;
    let http = reqwest::Client::new();
    let transport = HttpLoginTransport::new().expect("build login transport");
    let hook = DeferredChallengeHook;

    let tmp = tempfile::tempdir().expect("tempdir");
    let config = test_config(tmp.path());
    let account = "claude-subscription";
    let passphrase = "fleet-vault-passphrase";

    // ---- Leg 1: complete a mock interactive login and capture the token. ----
    let captured = capture_setup_token(&transport, &base, &hook)
        .await
        .expect("interactive login mints a setup-token");
    assert_eq!(captured.provider, "claude");
    assert!(
        captured.access_token.contains("mock-password-token-"),
        "captured token came from the mock's interactive login: {}",
        captured.access_token
    );

    // ---- Leg 2: store as a SHARED long-lived object (one per fleet). ----
    let path = store_shared_setup_token(&config, account, &captured, passphrase)
        .await
        .expect("store shared setup-token");
    assert!(
        !path.to_string_lossy().contains("executors"),
        "a shared setup-token must NOT live under a per-executor subtree: {}",
        path.display()
    );
    // The shared path is identical for every executor and for no executor —
    // exactly one fleet-wide object.
    let exec_a = ExecutorId::new("executor-a").unwrap();
    let exec_b = ExecutorId::new("executor-b").unwrap();
    let p_a = shared_setup_token_path(&config, account, Some(&exec_a)).unwrap();
    let p_b = shared_setup_token_path(&config, account, Some(&exec_b)).unwrap();
    let p_none = shared_setup_token_path(&config, account, None).unwrap();
    assert_eq!(
        p_a, p_b,
        "the setup-token is one object shared by every executor"
    );
    assert_eq!(p_a, p_none);
    assert_eq!(p_a, path);

    // ---- Leg 3: it DECRYPTS ON A SECOND EXECUTOR — identical shared object. --
    let on_executor_b = read_shared_setup_token(&config, account, Some(&exec_b), passphrase)
        .await
        .expect("second executor decrypts the shared setup-token");
    assert_eq!(on_executor_b[CLAUDE_SETUP_TOKEN_ENV], captured.access_token);
    let on_executor_a = read_shared_setup_token(&config, account, Some(&exec_a), passphrase)
        .await
        .expect("first executor decrypts the shared setup-token");
    assert_eq!(
        on_executor_a, on_executor_b,
        "both executors resolve and decrypt the IDENTICAL shared object"
    );
    // Prove it is genuinely encrypted at rest: the raw bytes are not the token,
    // and a wrong passphrase cannot decrypt it.
    let raw = std::fs::read(&path).expect("read raw vault bytes");
    assert!(
        !String::from_utf8_lossy(&raw).contains(&captured.access_token),
        "the token must not be stored in cleartext"
    );
    assert!(
        read_shared_setup_token(&config, account, Some(&exec_b), "wrong-passphrase")
            .await
            .is_err(),
        "a wrong fleet passphrase must not decrypt the shared object"
    );

    // ---- Leg 4: re-mint when the mock marks the stored token expired. ----
    // Mint + store an EXPIRED token to simulate the stored credential expiring.
    set_config(
        &http,
        &base,
        ServerConfig {
            drift: true,
            expired: true,
            ..Default::default()
        },
    )
    .await;
    let (expired_path, expired_cap) =
        login_and_store(&transport, &base, &hook, &config, account, passphrase)
            .await
            .expect("mint + store an (expired) setup-token");
    assert!(
        expired_cap.is_expired(Utc::now()),
        "the mock marked the freshly minted token expired"
    );
    // Confirm expiry is observable from the STORED vault object (what a launcher
    // preflight would read before deciding to re-mint).
    let stored_expired = read_shared_setup_token(&config, account, Some(&exec_a), passphrase)
        .await
        .unwrap();
    let stored_expiry = stored_expired["expires_at"].as_str().expect("stored expiry");
    assert!(
        chrono::DateTime::parse_from_rfc3339(stored_expiry).unwrap().with_timezone(&Utc)
            <= Utc::now(),
        "the stored credential is observably expired"
    );

    // Re-mint on expiry: the identity session is live, so re-running the login
    // flow mints a fresh, non-expired credential with no human input.
    set_config(
        &http,
        &base,
        ServerConfig {
            drift: true,
            ..Default::default()
        },
    )
    .await;
    let (remint_path, fresh) =
        relogin_recover(&transport, &base, &hook, &config, account, passphrase)
            .await
            .expect("re-mint on expiry");
    assert!(
        !fresh.is_expired(Utc::now()),
        "the re-minted token is not expired"
    );
    assert_ne!(
        fresh.access_token, expired_cap.access_token,
        "re-mint produced a genuinely fresh token, not the expired one"
    );
    assert_eq!(
        remint_path, expired_path,
        "re-mint overwrites the SAME shared object in place"
    );
    let after_remint = read_shared_setup_token(&config, account, Some(&exec_b), passphrase)
        .await
        .unwrap();
    assert_eq!(
        after_remint[CLAUDE_SETUP_TOKEN_ENV], fresh.access_token,
        "the second executor now decrypts the re-minted shared token"
    );

    log.append("mock login captured a setup-token, stored it as one shared long-lived object that decrypted on a second executor, and re-minted on expiry");
}

/// Given an invalidated token but a live (mock) identity session, re-running the
/// login flow mints a fresh working credential with NO human input.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_relogin_recovers_from_invalidated_token() {
    let log = TestLog::new("test_relogin_recovers_from_invalidated_token");

    // Drift on so a genuine re-login yields a token distinct from the invalid one.
    let (base, _handle) = spawn_mock(ServerConfig {
        drift: true,
        ..Default::default()
    })
    .await;
    let transport = HttpLoginTransport::new().expect("build login transport");
    // The identity session is LIVE (no failure toggle) and no second factor is
    // required — so if the flow ever hit a challenge, this hook would fail the
    // test, proving recovery is fully unattended.
    let hook = DeferredChallengeHook;

    let tmp = tempfile::tempdir().expect("tempdir");
    let config = test_config(tmp.path());
    let account = "claude-subscription";
    let passphrase = "fleet-vault-passphrase";
    let exec_b = ExecutorId::new("executor-b").unwrap();

    // Initial mint + store; this is the credential that later gets invalidated
    // (e.g. a server-side revocation that would 401 on use). The bytes remain on
    // disk — invalidation is a property of the token, not of the vault.
    let (path, invalidated) =
        login_and_store(&transport, &base, &hook, &config, account, passphrase)
            .await
            .expect("initial login mints + stores a setup-token");

    // Recovery action: re-run the login flow against the durable identity
    // session. No prompts, no human input.
    let (recovered_path, recovered) =
        relogin_recover(&transport, &base, &hook, &config, account, passphrase)
            .await
            .expect("re-login recovers a working credential without human input");

    assert_ne!(
        recovered.access_token, invalidated.access_token,
        "re-login minted a FRESH credential, not the invalidated one"
    );
    assert!(
        !recovered.is_expired(Utc::now()),
        "the recovered credential works (not expired)"
    );
    assert_eq!(
        recovered_path, path,
        "recovery replaced the same shared object"
    );
    let read_back = read_shared_setup_token(&config, account, Some(&exec_b), passphrase)
        .await
        .unwrap();
    assert_eq!(
        read_back[CLAUDE_SETUP_TOKEN_ENV], recovered.access_token,
        "the fresh credential is the one now stored and shared"
    );

    log.append("re-login against the live identity session minted a fresh working credential with no human input");
}

/// The challenge hook is genuinely wired: a 2FA-required login is DETECTED and
/// handed to the hook, which for M2 fails closed ("deferred to M3") rather than
/// fabricating a factor. This pins the `navigate → login → challenge hook`
/// contract while keeping the M3 work honestly deferred.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_login_challenge_defers_second_factor_to_m3() {
    let log = TestLog::new("claude_login_challenge_defers_second_factor_to_m3");

    let (base, _handle) = spawn_mock(ServerConfig {
        require_2fa: true,
        ..Default::default()
    })
    .await;
    let transport = HttpLoginTransport::new().expect("build login transport");
    let hook = DeferredChallengeHook;

    let error = capture_setup_token(&transport, &base, &hook)
        .await
        .expect_err("a required second factor must not silently succeed in M2");
    match error {
        Error::LoginFlow(message) => assert!(
            message.contains("M3"),
            "the challenge must be reported as deferred to M3: {message}"
        ),
        other => panic!("unexpected error kind: {other}"),
    }

    log.append("a required second factor was detected and deferred to M3 (fail-closed)");
}
