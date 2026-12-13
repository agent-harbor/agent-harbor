// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Email-Channel M2 integration tests.
//!
//! Six verification entries from the spec land here:
//! 1. `email_install_validates_imap_smtp_creds` — POST `/chat/email/install`
//!    validates IMAP LOGIN + SMTP NOOP before persisting the row.
//! 2. `email_user_bind_via_reply_token` — `/bind <token>` slash command
//!    in a subject line inserts a `chat_user_bindings` row and sends a
//!    confirmation reply.
//! 3. `email_user_bind_rejects_replayed_token` — replaying the same
//!    `/bind <token>` does NOT insert a second row and does NOT send a
//!    confirmation reply.
//! 4. `email_unbound_sender_dropped_silently` — emails from unbound
//!    senders are dropped (no agent invocation, no reply).
//! 5. `email_project_bind_via_distribution_list` — `/bind-project <token>`
//!    inserts a `chat_project_bindings` row keyed by the sender; a
//!    subsequent regular email from the same address routes to the
//!    bound workspace (project-binding path).
//! 6. `email_hard_bounce_suppresses_outbound` — a DSN bounce sets
//!    `chat_user_bindings.delivery_failed_at`; subsequent agent replies
//!    to that recipient are suppressed.
//!
//! All tests run against a real Mailpit subprocess (SMTP + HTTP API).
//! Test 1 also runs against the embedded `FakeImapServer` listener so
//! the IMAP LOGIN handshake exercises the real production code path
//! (Mailpit has no IMAP listener).  See
//! `email_fixtures/fake_imap.rs` for the listener implementation.

mod email_fixtures;
mod inbound_email_support;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ah_bot_manager::{
    CHAT_PROJECT_BIND_SCOPE, CHAT_USER_BIND_SCOPE, ChannelStore, ChatOrgInstallStore,
    CreateChannelParams, CreateOrgInstallParams, EMAIL_CHANNEL_TYPE, MailpitHttpEmailApiClient,
    StartTokenClaims, StaticDkimResolver,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::email_inbound::{ProductionEmailDispatcher, ScriptedEmailDispatcher};
use ah_rest_server::state::AppState;
use email_fixtures::{FakeImapServer, MailpitFixture};

const BOT_EMAIL: &str = "bot@acme.com";

/// Boot a REST server WITHOUT wiring the email dispatcher (the test
/// will spawn its own MailboxPollLoop manually so it can use the
/// `ProductionEmailDispatcher` which the boot path doesn't know
/// how to construct).  Returns the wired state + a server task handle.
async fn boot_without_dispatcher(
    mailpit: &MailpitFixture,
) -> (AppState, tokio::task::JoinHandle<()>) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_email_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        &mailpit.smtp_host,
        mailpit.smtp_port,
    )
    .await;

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    (state, serve)
}

/// Spawn the M2 production poll-loop against the seeded install.
fn spawn_prod_loop(
    state: &AppState,
    mailpit: &MailpitFixture,
    inner: Arc<dyn ah_rest_server::email_inbound::EmailInboundDispatcher>,
    install: ah_bot_manager::ChatOrgInstall,
) -> tokio::task::JoinHandle<()> {
    let prod = build_production_dispatcher(state, inner);
    let client = Arc::new(MailpitHttpEmailApiClient::new(
        mailpit.http_api.clone(),
        fixture_resolver(),
    )) as Arc<dyn ah_bot_manager::EmailApiClient>;
    ah_rest_server::email_inbound::spawn_mailbox_poll_loop(
        install,
        client,
        prod as Arc<dyn ah_rest_server::email_inbound::EmailInboundDispatcher>,
        state.chat_webhook_deliveries.clone(),
        Duration::from_millis(250),
    )
}

async fn seed_email_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    smtp_host: &str,
    smtp_port: u16,
) {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: EMAIL_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some(String::from_utf8_lossy(b"placeholder").into_owned()),
                agent: None,
                workspace_path: None,
                model: None,
                config: HashMap::new(),
                purpose: None,
                transport: None,
                production: false,
                id: None,
            },
        )
        .await
        .expect("create channels row");

    install_store
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: EMAIL_CHANNEL_TYPE.to_string(),
            platform_org_id: BOT_EMAIL.to_string(),
            platform_base_url: None,
            access_token_enc: b"placeholder".to_vec(),
            org_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "bot_email_address": BOT_EMAIL,
                "imap_host": "127.0.0.1",
                "imap_port": 1143,
                "imap_username": "ah-test",
                "imap_password": "ah-test",
                "smtp_host": smtp_host,
                "smtp_port": smtp_port,
                "smtp_plaintext": true,
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
}

/// The DNS fixture: publishes the fixture DKIM key of [`inject_signed`]'s
/// signatures for the senders' domains. Real DNS would tie the tests to the
/// network and to zones nobody can publish test keys in; the signatures and
/// their verification are real.
fn fixture_resolver() -> Arc<StaticDkimResolver> {
    let mut resolver = StaticDkimResolver::new();
    for domain in ["example.com", "acme.com", "mta.example.com"] {
        resolver = resolver.with_record(
            format!(
                "{}._domainkey.{domain}",
                inbound_email_support::DKIM_SELECTOR
            ),
            vec![inbound_email_support::dkim_key_record()],
        );
    }
    Arc::new(resolver)
}

/// Deliver a message from `from` to the bot through Mailpit's SMTP listener,
/// DKIM-signed by the sender's domain with the fixture key: the Email
/// Channel runs `/bind`, `/bind-project` and `/unbind`, and dispatches a
/// bound sender's mail, only with a DKIM pass
/// (`specs/Communication-Channels.md` § "Inbound authentication").
async fn inject_signed(mailpit: &MailpitFixture, from: &str, subject: &str, body: &str) {
    let raw = inbound_email_support::unsigned_message(from, subject, body)
        .replace("To: Alice <alice@gmail.com>", &format!("To: {BOT_EMAIL}"));
    let domain = from.rsplit_once('@').map(|(_, domain)| domain).expect("sender domain");
    mailpit
        .inject_raw(
            from,
            BOT_EMAIL,
            inbound_email_support::dkim_sign(&raw, domain).as_bytes(),
        )
        .await
        .expect("inject signed mail");
}

fn build_production_dispatcher(
    state: &AppState,
    inner: Arc<dyn ah_rest_server::email_inbound::EmailInboundDispatcher>,
) -> Arc<ProductionEmailDispatcher> {
    ProductionEmailDispatcher::new(
        inner,
        state.start_token_signer.clone(),
        state.start_token_seen.clone(),
        state.chat_bindings.clone(),
        state.chat_project_bindings.clone(),
        state.chat_org_installs.clone(),
    )
}

/// Wait up to `dur` for `cond` to become true, polling every 100 ms.
async fn wait_until<F, Fut>(dur: Duration, mut cond: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = std::time::Instant::now() + dur;
    while std::time::Instant::now() < deadline {
        if cond().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

// ---------------------------------------------------------------------------
// 1. email_install_validates_imap_smtp_creds
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn email_install_validates_imap_smtp_creds() {
    let _ = tracing_subscriber::fmt::try_init();

    let mailpit = MailpitFixture::start().await;
    let fake_imap = FakeImapServer::start("ah-imap-user", "ah-imap-pass").await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::new();
    let url = format!("http://{addr}/api/v1/chat/email/install");

    // 1. Happy path: valid IMAP creds + plaintext Mailpit SMTP.
    let body = serde_json::json!({
        "org_id": DEFAULT_TENANT_ID,
        "bot_email_address": BOT_EMAIL,
        "imap_host": "127.0.0.1",
        "imap_port": fake_imap.port,
        "imap_username": "ah-imap-user",
        "imap_password": "ah-imap-pass",
        "smtp_host": mailpit.smtp_host,
        "smtp_port": mailpit.smtp_port,
        "smtp_username": "ignored",
        "smtp_password": "ignored",
        "smtp_plaintext": true,
    });
    let resp = http.post(&url).json(&body).send().await.expect("install POST");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::OK,
        "happy path returns 200"
    );
    let resp_body: serde_json::Value = resp.json().await.expect("install json");
    assert!(
        resp_body.get("install_id").and_then(|v| v.as_i64()).is_some(),
        "install_id present in response: {resp_body}"
    );

    // The row must exist with bot_email_address as platform_org_id.
    let rows = state
        .chat_org_installs
        .list_active_for_tenant("email", DEFAULT_TENANT_ID)
        .await
        .expect("list installs");
    assert_eq!(rows.len(), 1, "exactly one email install row inserted");
    let install_row = &rows[0];
    assert_eq!(install_row.platform_org_id, BOT_EMAIL);
    let metadata = install_row.metadata_json();
    assert!(
        metadata.get("imap_password_enc_ciphertext").is_some(),
        "IMAP password encrypted in install_metadata"
    );
    assert!(
        metadata.get("smtp_password_enc_ciphertext").is_some(),
        "SMTP password encrypted in install_metadata"
    );
    // Encrypted material must NOT equal the plaintext password.
    let enc_b64 = metadata
        .get("imap_password_enc_ciphertext")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(
        !enc_b64.contains("ah-imap-pass"),
        "encrypted IMAP password must not contain plaintext"
    );

    // 2. Bad IMAP password → 400 + "IMAP LOGIN failed".  No new row.
    let bad_imap_body = serde_json::json!({
        "org_id": DEFAULT_TENANT_ID,
        "bot_email_address": "bot2@acme.com",
        "imap_host": "127.0.0.1",
        "imap_port": fake_imap.port,
        "imap_username": "ah-imap-user",
        "imap_password": "WRONG-PASSWORD",
        "smtp_host": mailpit.smtp_host,
        "smtp_port": mailpit.smtp_port,
        "smtp_username": "ignored",
        "smtp_password": "ignored",
        "smtp_plaintext": true,
    });
    let resp = http.post(&url).json(&bad_imap_body).send().await.expect("bad-IMAP POST");
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    assert!(
        status.is_client_error(),
        "bad IMAP must return 4xx; got {status} body={text}"
    );
    assert!(
        text.to_ascii_lowercase().contains("imap login failed")
            || text.to_ascii_lowercase().contains("imap")
                && text.to_ascii_lowercase().contains("login"),
        "diagnostic must mention IMAP LOGIN failure; got {text}"
    );
    let rows_after_imap_fail = state
        .chat_org_installs
        .list_active_for_tenant("email", DEFAULT_TENANT_ID)
        .await
        .expect("list installs");
    assert_eq!(
        rows_after_imap_fail.len(),
        1,
        "no additional row inserted on bad IMAP"
    );

    // 3. Bad SMTP port (point at a non-listening port) → 400 + "SMTP".
    let bad_smtp_port = 1; // ports 1 are typically unbound
    let bad_smtp_body = serde_json::json!({
        "org_id": DEFAULT_TENANT_ID,
        "bot_email_address": "bot3@acme.com",
        "imap_host": "127.0.0.1",
        "imap_port": fake_imap.port,
        "imap_username": "ah-imap-user",
        "imap_password": "ah-imap-pass",
        "smtp_host": "127.0.0.1",
        "smtp_port": bad_smtp_port,
        "smtp_username": "ignored",
        "smtp_password": "ignored",
        "smtp_plaintext": true,
    });
    let resp = http.post(&url).json(&bad_smtp_body).send().await.expect("bad-SMTP POST");
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    assert!(
        status.is_client_error(),
        "bad SMTP must return 4xx; got {status} body={text}"
    );
    assert!(
        text.to_ascii_lowercase().contains("smtp"),
        "diagnostic must mention SMTP; got {text}"
    );
    let rows_after_smtp_fail = state
        .chat_org_installs
        .list_active_for_tenant("email", DEFAULT_TENANT_ID)
        .await
        .expect("list installs");
    assert_eq!(
        rows_after_smtp_fail.len(),
        1,
        "no additional row inserted on bad SMTP"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// 2. email_user_bind_via_reply_token
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn email_user_bind_via_reply_token() {
    let _ = tracing_subscriber::fmt::try_init();

    let mailpit = MailpitFixture::start().await;
    let (state, _serve) = boot_without_dispatcher(&mailpit).await;
    let inner = ScriptedEmailDispatcher::new("agent reply");
    let installs = state
        .chat_org_installs
        .list_active_for_tenant("email", DEFAULT_TENANT_ID)
        .await
        .expect("list");
    let install = installs.into_iter().next().expect("install");
    let _loop = spawn_prod_loop(&state, &mailpit, inner.clone(), install);

    // Mint a user-bind token.
    let token = mint_user_bind_token(&state, "alice@example.com").await;

    // Inject an email From alice with Subject `/bind <token>`.
    let subject = format!("/bind {token}");
    inject_signed(&mailpit, "alice@example.com", &subject, "bind me please").await;

    // Wait for the binding row to land.
    let chat_bindings = state.chat_bindings.clone();
    let bound = wait_until(Duration::from_secs(10), || {
        let store = chat_bindings.clone();
        async move { store.get_active("email", "alice@example.com").await.ok().flatten().is_some() }
    })
    .await;
    assert!(
        bound,
        "expected chat_user_bindings row for alice@example.com"
    );

    // Confirmation reply lands in Mailpit.
    let confirmation = wait_until(Duration::from_secs(10), || {
        let mp = mailpit.http_api.clone();
        async move {
            // Re-fetch list and look for an outbound to alice with a
            // Re: subject.
            let url = format!("{mp}/api/v1/messages?limit=200");
            if let Ok(resp) = reqwest::get(&url).await {
                if let Ok(value) = resp.json::<serde_json::Value>().await {
                    let messages = value
                        .get("messages")
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    for m in messages {
                        let to_list =
                            m.get("To").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                        for entry in to_list {
                            let addr = entry
                                .get("Address")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_ascii_lowercase();
                            if addr == "alice@example.com" {
                                let from_addr = m
                                    .pointer("/From/Address")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("");
                                if from_addr == BOT_EMAIL {
                                    return true;
                                }
                            }
                        }
                    }
                }
            }
            false
        }
    })
    .await;
    assert!(
        confirmation,
        "expected confirmation reply from {BOT_EMAIL} to alice@example.com"
    );

    // Scripted inner dispatcher MUST NOT have been invoked — `/bind`
    // is a command, not a regular agent invocation.
    assert_eq!(
        inner.seen().len(),
        0,
        "inner dispatcher must not see /bind commands"
    );
}

async fn mint_user_bind_token(state: &AppState, _sender_email: &str) -> String {
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: "email".to_string(),
        org_id: DEFAULT_TENANT_ID.to_string(),
        ah_user_id: "user-alice".to_string(),
        scope: CHAT_USER_BIND_SCOPE.to_string(),
        exp: now + 600,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id: None,
        workspace_id: None,
    };
    state.start_token_signer.sign(&claims).expect("sign user-bind token")
}

async fn mint_project_bind_token(state: &AppState, workspace_id: &str) -> String {
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: "email".to_string(),
        org_id: DEFAULT_TENANT_ID.to_string(),
        ah_user_id: "user-admin".to_string(),
        scope: CHAT_PROJECT_BIND_SCOPE.to_string(),
        exp: now + 600,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id: None,
        workspace_id: Some(workspace_id.to_string()),
    };
    state.start_token_signer.sign(&claims).expect("sign project-bind token")
}

// ---------------------------------------------------------------------------
// 3. email_user_bind_rejects_replayed_token
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn email_user_bind_rejects_replayed_token() {
    let _ = tracing_subscriber::fmt::try_init();

    let mailpit = MailpitFixture::start().await;
    let (state, _serve) = boot_without_dispatcher(&mailpit).await;
    let inner = ScriptedEmailDispatcher::new("agent reply");
    let installs = state
        .chat_org_installs
        .list_active_for_tenant("email", DEFAULT_TENANT_ID)
        .await
        .expect("list");
    let install = installs.into_iter().next().expect("install");
    let _loop = spawn_prod_loop(&state, &mailpit, inner.clone(), install);

    let token = mint_user_bind_token(&state, "alice@example.com").await;

    let subject_1 = format!("/bind {token}");
    inject_signed(&mailpit, "alice@example.com", &subject_1, "bind me #1").await;

    let chat_bindings = state.chat_bindings.clone();
    let bound = wait_until(Duration::from_secs(10), || {
        let store = chat_bindings.clone();
        async move { store.get_active("email", "alice@example.com").await.ok().flatten().is_some() }
    })
    .await;
    assert!(bound, "first /bind must succeed");

    // Re-inject the SAME token via a second email.  Use a different
    // Message-ID so the dedup table doesn't block it; we want the
    // JTI seen-set to be the gate.
    let subject_2 = format!("/bind {token}");
    inject_signed(
        &mailpit,
        "alice@example.com",
        &subject_2,
        "bind me #2 (replay)",
    )
    .await;

    // Wait long enough for the poll loop to consume + classify as
    // replay (no row mutation, no confirmation reply).
    tokio::time::sleep(Duration::from_secs(2)).await;

    // Count confirmation replies in Mailpit — should be exactly ONE.
    let url = format!("{}/api/v1/messages?limit=200", mailpit.http_api);
    let value = reqwest::get(&url)
        .await
        .expect("list")
        .json::<serde_json::Value>()
        .await
        .expect("json");
    let messages = value.get("messages").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let mut confirmations_to_alice = 0;
    for m in &messages {
        let from_addr = m.pointer("/From/Address").and_then(|v| v.as_str()).unwrap_or("");
        if from_addr != BOT_EMAIL {
            continue;
        }
        let to_list = m.get("To").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        for entry in to_list {
            if entry.get("Address").and_then(|v| v.as_str()).map(|s| s.to_ascii_lowercase())
                == Some("alice@example.com".to_string())
            {
                confirmations_to_alice += 1;
            }
        }
    }
    assert_eq!(
        confirmations_to_alice, 1,
        "replay must NOT trigger a second confirmation reply"
    );

    // And there should still be exactly ONE active binding row.
    let listed = state
        .chat_bindings
        .list_for_user("user-alice", Some("email"), None)
        .await
        .expect("list");
    let active_count = listed.iter().filter(|b| b.is_active()).count();
    assert_eq!(
        active_count, 1,
        "exactly one active binding after the replay attempt"
    );
}

// ---------------------------------------------------------------------------
// 4. email_unbound_sender_dropped_silently
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn email_unbound_sender_dropped_silently() {
    let _ = tracing_subscriber::fmt::try_init();

    let mailpit = MailpitFixture::start().await;
    let (state, _serve) = boot_without_dispatcher(&mailpit).await;
    let inner = ScriptedEmailDispatcher::new("agent reply");
    let installs = state
        .chat_org_installs
        .list_active_for_tenant("email", DEFAULT_TENANT_ID)
        .await
        .expect("list");
    let install = installs.into_iter().next().expect("install");
    let _loop = spawn_prod_loop(&state, &mailpit, inner.clone(), install);

    mailpit
        .inject(
            "charlie@nowhere.com",
            BOT_EMAIL,
            "hello agent",
            "I have not bound my address",
        )
        .await
        .expect("inject unbound");

    // Give the poll loop time to consume + drop.
    tokio::time::sleep(Duration::from_secs(2)).await;

    // No inner dispatch.
    assert_eq!(
        inner.seen().len(),
        0,
        "inner dispatcher must not be invoked for unbound sender"
    );

    // No binding row inserted.
    let listed = state
        .chat_bindings
        .get_active("email", "charlie@nowhere.com")
        .await
        .expect("get_active");
    assert!(listed.is_none(), "no binding for unbound sender");

    // No outbound reply to charlie.
    let url = format!("{}/api/v1/messages?limit=200", mailpit.http_api);
    let value = reqwest::get(&url)
        .await
        .expect("list")
        .json::<serde_json::Value>()
        .await
        .expect("json");
    let messages = value.get("messages").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let outbound_to_charlie = messages.iter().any(|m| {
        let from_addr = m.pointer("/From/Address").and_then(|v| v.as_str()).unwrap_or("");
        if from_addr != BOT_EMAIL {
            return false;
        }
        m.get("To")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter().any(|e| {
                    e.get("Address").and_then(|v| v.as_str()).map(|s| s.to_ascii_lowercase())
                        == Some("charlie@nowhere.com".to_string())
                })
            })
            .unwrap_or(false)
    });
    assert!(!outbound_to_charlie, "no outbound to unbound sender");
}

// ---------------------------------------------------------------------------
// 5. email_project_bind_via_distribution_list
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn email_project_bind_via_distribution_list() {
    let _ = tracing_subscriber::fmt::try_init();

    let mailpit = MailpitFixture::start().await;
    let (state, _serve) = boot_without_dispatcher(&mailpit).await;
    let inner = ScriptedEmailDispatcher::new("agent reply");
    let installs = state
        .chat_org_installs
        .list_active_for_tenant("email", DEFAULT_TENANT_ID)
        .await
        .expect("list");
    let install = installs.into_iter().next().expect("install");
    let _loop = spawn_prod_loop(&state, &mailpit, inner.clone(), install);

    let workspace_id = "ws-A";
    let token = mint_project_bind_token(&state, workspace_id).await;

    let subject = format!("/bind-project {token}");
    inject_signed(
        &mailpit,
        "team-eng@acme.com",
        &subject,
        "bind us as a project",
    )
    .await;

    let chat_project_bindings = state.chat_project_bindings.clone();
    let bound = wait_until(Duration::from_secs(10), || {
        let store = chat_project_bindings.clone();
        async move { store.get_active("email", "team-eng@acme.com").await.ok().flatten().is_some() }
    })
    .await;
    assert!(bound, "expected chat_project_bindings row");

    let pb = state
        .chat_project_bindings
        .get_active("email", "team-eng@acme.com")
        .await
        .expect("get_active")
        .expect("present");
    assert_eq!(pb.workspace_id, workspace_id);
    assert_eq!(pb.platform_project_id, "team-eng@acme.com");

    // Now inject a normal email from team-eng — it should route to the
    // project-binding path (inner dispatcher invoked).
    let inner_count_before = inner.seen().len();
    inject_signed(
        &mailpit,
        "team-eng@acme.com",
        "release update",
        "please summarize this thread",
    )
    .await;

    let inner_clone = inner.clone();
    let dispatched = wait_until(Duration::from_secs(10), || {
        let inner = inner_clone.clone();
        async move { inner.seen().len() > inner_count_before }
    })
    .await;
    assert!(
        dispatched,
        "regular email from project-bound distribution list must reach inner dispatcher"
    );
}

// ---------------------------------------------------------------------------
// 6. email_hard_bounce_suppresses_outbound
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn email_hard_bounce_suppresses_outbound() {
    let _ = tracing_subscriber::fmt::try_init();

    let mailpit = MailpitFixture::start().await;
    let (state, _serve) = boot_without_dispatcher(&mailpit).await;
    let inner = ScriptedEmailDispatcher::new("agent reply");
    let installs = state
        .chat_org_installs
        .list_active_for_tenant("email", DEFAULT_TENANT_ID)
        .await
        .expect("list");
    let install = installs.into_iter().next().expect("install");
    let _loop = spawn_prod_loop(&state, &mailpit, inner.clone(), install);

    // Pre-bind alice so we can test outbound suppression after the
    // bounce arrives.
    state
        .chat_bindings
        .upsert(
            "email",
            "alice@example.com",
            "alice@example.com",
            DEFAULT_TENANT_ID,
            "user-alice",
        )
        .await
        .expect("pre-bind alice");

    // Inject a synthetic DSN bounce into Mailpit, DKIM-signed by the
    // reporting MTA's domain: only an authenticated bounce marks a binding
    // delivery-failed.  The DSN's text body carries the canonical
    // `Action: failed` + `Status: 5.1.1` +
    // `Final-Recipient: rfc822; alice@example.com` lines.
    let dsn_body = "This is the mail system at host mta.example.com.\r\n\r\n\
                    Your message could not be delivered.\r\n\r\n\
                    --- DSN ---\r\n\
                    Final-Recipient: rfc822; alice@example.com\r\n\
                    Action: failed\r\n\
                    Status: 5.1.1\r\n\
                    Diagnostic-Code: smtp; 550 5.1.1 User unknown";
    inject_signed(
        &mailpit,
        "MAILER-DAEMON@mta.example.com",
        "Undelivered Mail Returned to Sender",
        dsn_body,
    )
    .await;

    // Wait for the bounce parser to mark alice's binding.
    let chat_bindings = state.chat_bindings.clone();
    let marked = wait_until(Duration::from_secs(10), || {
        let store = chat_bindings.clone();
        async move {
            store
                .get_active("email", "alice@example.com")
                .await
                .ok()
                .flatten()
                .map(|b| b.delivery_failed_at.is_some())
                .unwrap_or(false)
        }
    })
    .await;
    assert!(marked, "DSN must mark alice's binding delivery_failed_at");

    // Now send alice a regular inbound — she's still bound, but
    // outbound is suppressed.  Use the ProductionEmailDispatcher's
    // send_reply path by emailing a /help command from alice.  Help
    // should normally produce a reply; suppression must skip it.
    let outbox_before = count_outbound_to(&mailpit, "alice@example.com").await;
    mailpit
        .inject("alice@example.com", BOT_EMAIL, "/help", "what can I do?")
        .await
        .expect("inject help");

    tokio::time::sleep(Duration::from_secs(2)).await;
    let outbox_after = count_outbound_to(&mailpit, "alice@example.com").await;
    assert_eq!(
        outbox_after, outbox_before,
        "outbound replies to alice must be suppressed after hard bounce"
    );
}

async fn count_outbound_to(mailpit: &MailpitFixture, recipient: &str) -> usize {
    let url = format!("{}/api/v1/messages?limit=200", mailpit.http_api);
    let Ok(resp) = reqwest::get(&url).await else {
        return 0;
    };
    let Ok(value) = resp.json::<serde_json::Value>().await else {
        return 0;
    };
    let messages = value.get("messages").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let lower_recipient = recipient.to_ascii_lowercase();
    messages
        .iter()
        .filter(|m| {
            let from_addr = m.pointer("/From/Address").and_then(|v| v.as_str()).unwrap_or("");
            if from_addr != BOT_EMAIL {
                return false;
            }
            m.get("To")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter().any(|e| {
                        e.get("Address").and_then(|v| v.as_str()).map(|s| s.to_ascii_lowercase())
                            == Some(lower_recipient.clone())
                    })
                })
                .unwrap_or(false)
        })
        .count()
}
