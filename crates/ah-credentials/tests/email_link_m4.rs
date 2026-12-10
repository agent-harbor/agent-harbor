// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M4 verification — scoped email one-time-link forwarding.
//!
//! Hermetic against the M0 mock provider (`ah-cred-test-server`) spawned in
//! process: the mock's `email` provider-class serves the passwordless sign-in
//! flow whose success page mints a token behind a one-time verify link. AH never
//! reads a mailbox — a forwarded, DKIM/SPF-authenticated email is delivered to a
//! brokered inbound surface, correlated to an AH-initiated login, consumed once,
//! and followed to complete the sign-in. The threat-model controls (sender
//! allowlist, correlation, single-use, timing, isolation, metadata-only audit)
//! are exercised end to end.

use std::net::SocketAddr;

use ah_cred_test_server::{AppState, ServerConfig, serve};
use ah_credentials::config::CredentialsConfig;
use ah_credentials::email_link::{
    EmailLinkAuthenticator, EmailLinkError, InboundAddress, InboundEmail, PendingLinkStore,
    PolledLinkInbox, RecordingEmailLinkAudit, RecordingInboundSource,
};
use ah_credentials::inbound_address::{AddressTemplate, UserSlug};
use ah_credentials::login_driver::{HttpLoginTransport, LoginTransport};
use ah_credentials::two_factor::{AutonomyLevel, AutonomyPolicy, RecordingLoginRequestSink};
use chrono::{Duration, Utc};

/// The mock provider's sender domain. Not `mail.anthropic.com`: mail
/// authenticated for Claude's real sender yields only Claude's
/// `/magic-link` shape (`login_sender_profiles::CLAUDE_MAGIC_LINK`), and
/// this mock mails a generic `/email/verify` link, so these provider-neutral
/// tests use a sender with no known shape.
const CLAUDE_SENDER: &str = "mail.mock-provider.example";

async fn spawn_mock(config: ServerConfig) -> (String, tokio::task::JoinHandle<()>) {
    let state = AppState::new(config);
    let addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let (local, handle) = serve(addr, state).await.expect("spawn mock provider");
    (format!("http://{local}"), handle)
}

fn test_config(dir: &std::path::Path) -> CredentialsConfig {
    CredentialsConfig {
        storage_path: Some(dir.to_path_buf()),
        ..Default::default()
    }
}

/// Initiate the provider's email sign-in and learn the one-time verify link the
/// provider would EMAIL. This models the provider generating + sending the link;
/// AH's authenticator never scrapes this page — the test wraps the link in a
/// forwarded email and feeds only that to the inbound surface.
async fn provider_emits_login_link(transport: &HttpLoginTransport, base: &str) -> String {
    // POST the email-class login; the mock redirects to the "check your email"
    // page carrying the one-time verify link.
    let sent = transport
        .submit_form(
            &format!("{base}/email/login"),
            &[("username", "subscriber@example.com")],
        )
        .await
        .expect("initiate email login");
    assert!(
        sent.has_testid("email-sent"),
        "provider shows the check-email page"
    );
    assert!(
        sent.has_testid("verify-link"),
        "the check-email page carries the one-time link"
    );
    // The mock's one-time verify link (what the provider would email). We build
    // the absolute URL the forwarded email would contain.
    format!("{base}/email/verify?token=mock-email-token")
}

/// Build a forwarded, DKIM/SPF-authenticated login email carrying `link`.
fn forwarded_email(link: &str) -> InboundEmail {
    InboundEmail {
        authenticated_domain: Some(CLAUDE_SENDER.to_string()),
        from: format!("no-reply@{CLAUDE_SENDER}"),
        subject: "Sign in to Claude".to_string(),
        body: format!("Click {link} to finish signing in. This link expires soon."),
        received_at: Utc::now(),
        recipients: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Test 1 — the happy path completes the login; unsolicited / unauthenticated
// links are rejected.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_email_magic_link_completes_login_against_mock() {
    let (base, _handle) = spawn_mock(ServerConfig::default()).await;
    let transport = HttpLoginTransport::new().expect("transport");

    let tmp = tempfile::tempdir().expect("tempdir");
    let _config = test_config(tmp.path());
    let account = "claude-subscription";

    // A secret, per-account inbound address the user forwards login mail to.
    let template = AddressTemplate::for_mail_domain("mail.agent-harbor.test").expect("template");
    let addr = InboundAddress::mint(account, UserSlug::new("alice").ok(), &template)
        .expect("mint inbound address");
    assert!(
        addr.address().starts_with("alice.login-"),
        "{}",
        addr.address()
    );

    // Autonomy must be at +Email for AH to consume a link unattended.
    let mut policy = AutonomyPolicy::new(AutonomyLevel::StoredFactors);
    policy.set_account(account, AutonomyLevel::PlusEmail);

    let source = RecordingInboundSource::new();
    let store = PendingLinkStore::new();
    let requests = RecordingLoginRequestSink::new();
    let audit = RecordingEmailLinkAudit::new();

    // AH initiates the login and records a pending-link request (correlation).
    let link = provider_emits_login_link(&transport, &base).await;
    let now = Utc::now();
    let nonce = store.open(
        account,
        vec![CLAUDE_SENDER.to_string()],
        Some("Sign in".to_string()),
        Duration::minutes(5),
        now,
    );
    assert!(store.is_open(nonce));

    // The forwarded, DKIM-valid, correlated email arrives on the inbound surface.
    source.deliver(forwarded_email(&link));

    let inbox = PolledLinkInbox::new(&source, &store);
    let auth = EmailLinkAuthenticator::new(account, &inbox, &policy, &requests, &audit);
    let captured = auth
        .complete_login(&transport, now)
        .await
        .expect("correlated email link completes the login end to end");
    assert!(
        captured.access_token.contains("mock-email-token"),
        "the provider minted a credential via the followed link: {}",
        captured.access_token
    );

    // Single-use: the pending request is consumed.
    assert!(!store.is_open(nonce), "the pending request was consumed");
    // Exactly one metadata-only audit row; it cannot carry the link/code.
    assert_eq!(audit.len(), 1);
    let ev = &audit.events()[0];
    assert_eq!(ev.action, "email_login_link_consumed");
    assert_eq!(ev.account, account);
    assert_eq!(ev.sender_domain, CLAUDE_SENDER);
    let serialized = serde_json::to_string(ev).expect("serialize audit");
    assert!(
        !serialized.contains("mock-email-token"),
        "audit must not leak the link/token"
    );
    assert!(requests.is_empty(), "no human escalation was needed");

    // --- Unauthenticated link (DKIM/SPF failed) is rejected. ---
    let now2 = Utc::now();
    let _n2 = store.open(
        account,
        vec![CLAUDE_SENDER.to_string()],
        None,
        Duration::minutes(5),
        now2,
    );
    let mut unauth = forwarded_email(&link);
    unauth.authenticated_domain = None; // authentication failed
    source.deliver(unauth);
    let err = auth
        .complete_login(&transport, now2)
        .await
        .expect_err("unauthenticated is refused");
    assert!(format!("{err}").contains("refused"), "got: {err}");

    // --- Unsolicited link from a NON-allowlisted domain is rejected. ---
    let now3 = Utc::now();
    let _n3 = store.open(
        account,
        vec![CLAUDE_SENDER.to_string()],
        None,
        Duration::minutes(5),
        now3,
    );
    let mut evil = forwarded_email(&link);
    evil.authenticated_domain = Some("attacker.example".to_string());
    source.deliver(evil);
    let err = auth
        .complete_login(&transport, now3)
        .await
        .expect_err("non-allowlisted sender refused");
    assert!(format!("{err}").contains("refused"), "got: {err}");
}

// ---------------------------------------------------------------------------
// Test 2 — uncorrelated, replayed, and expired links are refused.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_email_link_rejects_uncorrelated_and_replayed() {
    let (base, _handle) = spawn_mock(ServerConfig::default()).await;
    let transport = HttpLoginTransport::new().expect("transport");
    let link = provider_emits_login_link(&transport, &base).await;
    let account = "claude-subscription";

    let store = PendingLinkStore::new();
    let now = Utc::now();

    // --- Uncorrelated: a valid, authenticated, allowlisted link with NO open
    //     AH-initiated request is refused (defeats attacker-initiated login). ---
    let email = forwarded_email(&link);
    let err = store.consume_matching(&email, now).expect_err("uncorrelated link refused");
    assert_eq!(err, EmailLinkError::Uncorrelated);

    // --- Expired: a correlating request past its window is refused. ---
    let n_exp = store.open(
        account,
        vec![CLAUDE_SENDER.to_string()],
        None,
        Duration::minutes(5),
        now,
    );
    let later = now + Duration::minutes(10);
    let err = store
        .consume_matching(&forwarded_email(&link), later)
        .expect_err("expired link refused");
    assert_eq!(err, EmailLinkError::Expired);
    assert!(
        !store.is_open(n_exp),
        "expired request is dropped from the open set"
    );

    // --- Single-use / replay: consume once succeeds, a replay is refused. ---
    let n_ok = store.open(
        account,
        vec![CLAUDE_SENDER.to_string()],
        None,
        Duration::minutes(5),
        now,
    );
    let resolved = store
        .consume_matching(&forwarded_email(&link), now)
        .expect("first consume succeeds");
    assert_eq!(resolved.nonce, n_ok);
    assert!(resolved.url.is_some(), "the magic link was extracted");
    // The same forwarded link delivered again has nothing to correlate to.
    let err = store
        .consume_matching(&forwarded_email(&link), now)
        .expect_err("replayed link refused (single-use pending request)");
    assert_eq!(err, EmailLinkError::Uncorrelated);
}

// ---------------------------------------------------------------------------
// Autonomy gate: below +Email, AH refuses to consume the link and raises a
// durable LoginRequest instead.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_email_link_gated_by_autonomy_raises_login_request() {
    let (base, _handle) = spawn_mock(ServerConfig::default()).await;
    let transport = HttpLoginTransport::new().expect("transport");
    let link = provider_emits_login_link(&transport, &base).await;
    let account = "stored-only";

    // Stored-factors account: NOT granted the email channel.
    let policy = AutonomyPolicy::new(AutonomyLevel::StoredFactors);
    let source = RecordingInboundSource::new();
    let store = PendingLinkStore::new();
    let requests = RecordingLoginRequestSink::new();
    let audit = RecordingEmailLinkAudit::new();
    let now = Utc::now();
    store.open(
        account,
        vec![CLAUDE_SENDER.to_string()],
        None,
        Duration::minutes(5),
        now,
    );
    source.deliver(forwarded_email(&link));

    let inbox = PolledLinkInbox::new(&source, &store);
    let auth = EmailLinkAuthenticator::new(account, &inbox, &policy, &requests, &audit);
    assert!(!auth.autonomy_permits());
    let err = auth.resolve(now).await.expect_err("email channel not granted");
    assert!(format!("{err}").contains("autonomy policy"), "got: {err}");
    assert_eq!(
        requests.requests().len(),
        1,
        "a durable LoginRequest was raised"
    );
    assert_eq!(requests.requests()[0].account, account);
    assert!(audit.is_empty(), "nothing consumed, nothing audited");
}
