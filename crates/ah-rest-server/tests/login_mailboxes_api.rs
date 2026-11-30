// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Inbound Email M3B: the production login-mailbox entry point, the
//! owner-scoped `/api/v1/login-mailboxes` routes
//! (`specs/Email-Login-Link-Forwarding.md` § "Production Login-Mailbox Entry
//! Point": "Identity, Uniqueness and Authorization", "REST API", "Audit",
//! "Security Properties").
//!
//! Every test runs real servers (`login_mailboxes_support`): the production
//! router, tenant middleware, handlers, login mailboxes, purpose dispatch and
//! audit log over a SQLite file — and, for the end-to-end test and the Tier-2
//! channel-state test, also over the shared PostgreSQL of
//! `scripts/with-ephemeral-postgres.sh` (`DATABASE_URL`, mandatory). Forwarded login mail goes end to end: a signed
//! `POST /api/v1/inbound-email/messages` over loopback HTTP, the real request
//! verification, DKIM verifier, queue and dispatcher.
//!
//! # Fakes
//!
//! * **DNS** (`FixtureDns`): real DNS would tie the tests to the network and
//!   to third-party zones nobody can publish test keys in. The DKIM
//!   signatures are real.
//!
//! Nothing else is faked. Every account, key, link and code is invented, and
//! no test prints a token, an address, a link or a code: a failed leak check
//! names only how many fixture values it checked.

mod inbound_email_support;
mod login_mailboxes_support;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use ah_config_types::inbound_email::{InboundEmailConfig, LoginSenderProfileConfig};
use ah_local_db::{TenantContext, login_token_sha256};
use ah_rest_server::config::DeploymentMode;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::inbound_email::InboundEmailSettings;
use ah_rest_server::recording_upload_auth::{RecordingUploadGrant, RecordingUploadTokens};
use inbound_email_support::{MAIL_DOMAIN, TestLog, dkim_sign, unsigned_message};
use jsonwebtoken::{EncodingKey, Header, encode};
use login_mailboxes_support::*;
use reqwest::{Method, StatusCode};
use serde_json::json;

const KEY_ALICE: &str = "lm-api-key-alice-6f1d2c";
const KEY_BOB: &str = "lm-api-key-bob-9a3e4b";

fn default_org() -> String {
    TenantContext::default().org_id().as_str().to_string()
}

/// A single-user server over a fresh SQLite file with Alice's and Bob's keys.
async fn single_user_server(customize: impl FnOnce(&mut ServerSetup)) -> (SharedDatabase, Replica) {
    let shared = SharedDatabase::sqlite();
    let mut setup = ServerSetup::single_user(
        &shared.database_path,
        &[(KEY_ALICE, "alice"), (KEY_BOB, "bob")],
    );
    customize(&mut setup);
    let server = Box::pin(Replica::start(&setup)).await;
    (shared, server)
}

/// The address is returned by setup and rotate only; the database holds only
/// the token's hash; a second setup is `409`; after a rotation the old
/// address is unknown and the new one holds mail.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_login_mailbox_setup_returns_address_once() {
    let mut log = TestLog::new("login-mailbox-setup-returns-address-once");
    let (_shared, server) = single_user_server(|_| {}).await;
    let alice = server.api_key(KEY_ALICE);
    let account = "claude-work";

    let created = alice.setup(account).await.expect(StatusCode::CREATED);
    assert_eq!(created.cache_control.as_deref(), Some("no-store"));
    let address = created.body["address"].as_str().expect("address").to_string();
    assert!(
        address.starts_with("claude-work.login-"),
        "slug defaults to the account"
    );
    assert!(address.ends_with(&format!("@{MAIL_DOMAIN}")));
    assert_eq!(created.body["account"], account);
    assert_eq!(created.body["slug"], "claude-work");
    assert!(created.body["registeredAt"].is_string());
    let token = token_of(&address);
    log.record(format!("setup: {} (address withheld)", created.status));

    // Never in list or get.
    let listed = alice.list().await.expect(StatusCode::OK);
    assert_eq!(listed.cache_control.as_deref(), Some("no-store"));
    assert_eq!(listed.body.as_array().map(Vec::len), Some(1));
    assert_eq!(listed.body[0]["account"], account);
    assert!(listed.body[0]["pendingLogin"].is_null());
    let got = alice.get(account).await.expect(StatusCode::OK);
    for answer in [&listed, &got] {
        assert_secret_free("list/get", &answer.text, &[&address, &token]);
        assert!(answer.body.get("address").is_none());
    }

    // The database holds the token's hash only.
    let mailbox = mailbox_id(&server.db, &default_org(), "alice", account)
        .await
        .expect("owner row");
    assert_eq!(
        registered_hashes(&server.db, &mailbox).await,
        [login_token_sha256(&token)]
    );
    assert_secret_free(
        "login tables",
        &dump_login_tables(&server.db).await,
        &[&address, &token],
    );

    // A second setup of the same account is refused.
    alice.setup(account).await.refused(StatusCode::CONFLICT, "login-mailbox-exists");

    // Rotation: a new address, shown once; the old one stops routing.
    let rotated = alice.rotate(account).await.expect(StatusCode::OK);
    assert_eq!(rotated.cache_control.as_deref(), Some("no-store"));
    let fresh = rotated.body["address"].as_str().expect("address").to_string();
    assert_ne!(fresh, address);
    let fresh_token = token_of(&fresh);
    assert_eq!(
        registered_hashes(&server.db, &mailbox).await,
        [login_token_sha256(&fresh_token)],
        "exactly the fresh address is registered"
    );
    let after = alice.get(account).await.expect(StatusCode::OK);
    assert!(after.body["rotatedAt"].is_string());
    assert_secret_free(
        "get after rotate",
        &after.text,
        &[&address, &fresh, &fresh_token],
    );
    assert_secret_free(
        "list after rotate",
        &alice.list().await.text,
        &[&fresh, &fresh_token],
    );

    alice.open_nonce(account, "claude").await;
    let link = fresh_link();
    let old = server.deliver(&login_mail(CLAUDE_SENDER, &link), &address).await;
    let new = server.deliver(&login_mail(CLAUDE_SENDER, &link), &fresh).await;
    log.record(format!("old address: {old}; new address: {new}"));
    assert_eq!(old, "unknown_login_address");
    assert_eq!(new, "delivered");
}

/// Two replicas over one database: setup and open through A, a signed
/// delivery to B, a take through A returns the link exactly once.
async fn end_to_end(log: &mut TestLog, shared: &SharedDatabase) {
    // Per-run users: the PostgreSQL database is shared by concurrent tests.
    let run = uuid::Uuid::new_v4().simple().to_string();
    let key = format!("lm-e2e-key-{run}");
    let user = format!("e2e-user-{run}");
    let setup = ServerSetup::single_user(&shared.database_path, &[(&key, &user)]);
    let a = Box::pin(Replica::start(&setup)).await;
    let b = Box::pin(Replica::start(&setup)).await;
    let owner = a.api_key(&key);
    let account = fresh_account("claude");

    let address = owner.setup_address(&account).await;
    let token = token_of(&address);
    let nonce = owner.open_nonce(&account, "claude").await;
    assert_eq!(
        owner.take(&account, &nonce).await.status,
        StatusCode::NO_CONTENT
    );

    let link = fresh_link();
    let mail = login_mail(CLAUDE_SENDER, &link);
    let outcome = b.deliver(&mail, &address).await;
    log.record(format!("{:?}: delivered to B: {outcome}", shared.backend));
    assert_eq!(outcome, "delivered");

    let taken = owner.take(&account, &nonce).await.expect(StatusCode::OK);
    assert_eq!(taken.cache_control.as_deref(), Some("no-store"));
    assert_eq!(taken.body["link"].as_str(), Some(link.as_str()));
    assert_eq!(taken.body["nonce"].as_str(), Some(nonce.as_str()));
    assert_eq!(taken.body["senderDomain"], CLAUDE_SENDER);
    assert!(taken.body.get("code").is_none());
    assert!(taken.body["consumedAt"].is_string());

    // Exactly once, through either replica.
    owner
        .take(&account, &nonce)
        .await
        .refused(StatusCode::GONE, "pending-login-gone");
    b.api_key(&key)
        .take(&account, &nonce)
        .await
        .refused(StatusCode::GONE, "pending-login-gone");
    let repeat = b.deliver(&mail, &address).await;
    log.record(format!("{:?}: repeat delivery: {repeat}", shared.backend));
    assert_ne!(repeat, "delivered", "a repeat delivery is dropped");
    assert!(owner.get(&account).await.body["pendingLogin"].is_null());

    // Audit rows exist under the owner's tenant and are secret-free.
    let mailbox = mailbox_id(&a.db, &default_org(), &user, &account).await.expect("owner row");
    let rows: Vec<_> = login_audit_rows(&a.db, &TenantContext::default())
        .await
        .into_iter()
        .filter(|row| audit_text(row).contains(&mailbox))
        .collect();
    let keys: Vec<_> = rows.iter().map(audit_key).collect();
    log.record(format!("{:?}: audit rows: {keys:?}", shared.backend));
    for expected in [
        ("inbound_login_mailbox", "register", "ok"),
        ("inbound_login_mailbox", "open", "ok"),
        ("inbound_login_mailbox", "take", "empty"),
        ("inbound_login_mailbox", "take", "ok"),
        ("inbound_login_mailbox", "take", "gone"),
        ("email_login_link_consumed", "consume", "ok"),
    ] {
        assert!(
            keys.iter().any(|(event, operation, outcome)| (
                event.as_str(),
                operation.as_str(),
                outcome.as_str()
            ) == expected),
            "missing audit row {expected:?}"
        );
    }
    for row in &rows {
        assert_secret_free(
            "audit row",
            &audit_text(row),
            &[&token, &address, &link, LOGIN_SUBJECT],
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_login_mailbox_end_to_end_consumed_once() {
    let mut log = TestLog::new("login-mailbox-end-to-end-consumed-once");
    Box::pin(end_to_end(&mut log, &SharedDatabase::sqlite())).await;
    Box::pin(end_to_end(&mut log, &SharedDatabase::postgres())).await;
}

// ---------------------------------------------------------------------------
// Owner isolation (multi-tenant)
// ---------------------------------------------------------------------------

const JWT_SECRET: &str = "login-mailboxes-owner-isolation-jwt-secret";
const ORG_A: &str = "11111111-1111-4111-8111-111111111111";
const ORG_B: &str = "22222222-2222-4222-8222-222222222222";

#[derive(serde::Serialize)]
struct Claims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

fn bearer(org: &str, user: &str, role: &str) -> String {
    let claims = Claims {
        sub: user.to_string(),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        org_id: Some(org.to_string()),
        project_id: None,
        roles: vec![role.to_string()],
    };
    let token = encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(JWT_SECRET.as_bytes()),
    )
    .expect("encode the JWT");
    format!("Bearer {token}")
}

/// Unauthenticated is `401`; another user or organization is `404` on every
/// route; equal account names get distinct mailbox ids and never share mail;
/// an operator or owner role grants nothing; SDK and executor credentials are
/// `403`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_login_mailbox_owner_isolation() {
    let mut log = TestLog::new("login-mailbox-owner-isolation");
    let shared = SharedDatabase::sqlite();
    let setup = ServerSetup {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(JWT_SECRET.to_string()),
        ..ServerSetup::single_user(&shared.database_path, &[])
    };
    let server = Box::pin(Replica::start(&setup)).await;
    let alice = server.client(Some(bearer(ORG_A, "alice", "member")));
    let account = "claude-work";
    let address = alice.setup_address(account).await;
    let nonce = alice.open_nonce(account, "claude").await;

    // No credential at all.
    let anonymous = server.client(None);
    for answer in [
        anonymous.list().await,
        anonymous.setup("anon-acct").await,
        anonymous.get(account).await,
        anonymous.take(account, &nonce).await,
    ] {
        assert_eq!(
            answer.status,
            StatusCode::UNAUTHORIZED,
            "{}",
            answer.safe_text()
        );
    }

    // Others: the same user id in another organization, another user of the
    // organization, and the organization's operator and owner.
    let others = [
        (
            "alice@B",
            server.client(Some(bearer(ORG_B, "alice", "owner"))),
        ),
        ("bob@A", server.client(Some(bearer(ORG_A, "bob", "member")))),
        (
            "operator@A",
            server.client(Some(bearer(ORG_A, "carol", "operator"))),
        ),
        (
            "owner@A",
            server.client(Some(bearer(ORG_A, "dave", "owner"))),
        ),
    ];
    for (label, other) in &others {
        for (route, answer) in [
            ("get", other.get(account).await),
            ("rotate", other.rotate(account).await),
            ("open", other.open(account, "claude").await),
            ("take", other.take(account, &nonce).await),
            ("close", other.close(account, &nonce).await),
            ("revoke", other.revoke(account).await),
        ] {
            log.record(format!("{label} {route}: {}", answer.status));
            answer.refused(StatusCode::NOT_FOUND, "login-mailbox-not-found");
            assert_secret_free("refusal", &answer.text, &[&address]);
        }
        let listed = other.list().await.expect(StatusCode::OK);
        assert_eq!(listed.body, json!([]), "{label} lists nothing of Alice's");
    }
    // Alice's mailbox and login are untouched by all of the above.
    let mine = alice.get(account).await.expect(StatusCode::OK);
    assert_eq!(
        mine.body["pendingLogin"]["nonce"].as_str(),
        Some(nonce.as_str())
    );

    // Equal account names: distinct mailbox ids, no shared mail.
    let (_, bob) = &others[1];
    let (_, alice_b) = &others[0];
    let bob_address = bob.setup_address(account).await;
    let alice_b_address = alice_b.setup_address(account).await;
    let ids: BTreeSet<_> = [
        mailbox_id(&server.db, ORG_A, "alice", account).await,
        mailbox_id(&server.db, ORG_A, "bob", account).await,
        mailbox_id(&server.db, ORG_B, "alice", account).await,
    ]
    .into_iter()
    .map(|id| id.expect("owner row"))
    .collect();
    assert_eq!(ids.len(), 3, "equal account names get distinct mailbox ids");
    assert_ne!(bob_address, address);
    assert_ne!(alice_b_address, address);
    let bob_nonce = bob.open_nonce(account, "claude").await;
    let alice_b_nonce = alice_b.open_nonce(account, "claude").await;
    let link = fresh_link();
    assert_eq!(
        server.deliver(&login_mail(CLAUDE_SENDER, &link), &address).await,
        "delivered"
    );
    assert_eq!(
        bob.take(account, &bob_nonce).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        alice_b.take(account, &alice_b_nonce).await.status,
        StatusCode::NO_CONTENT
    );
    let taken = alice.take(account, &nonce).await.expect(StatusCode::OK);
    assert_eq!(taken.body["link"].as_str(), Some(link.as_str()));

    // A task-scoped SDK token is not a user session.
    let sdk = server
        .state
        .sdk_tokens
        .mint_manager_token_for_tenant("task-lm-1", Some(ORG_A))
        .expect("sdk token");
    let sdk_client = server.client(Some(format!("AhSdkToken {sdk}")));
    assert_forbidden(&mut log, "sdk (multi-tenant)", &sdk_client, account).await;
    assert_eq!(alice.get("agent-acct").await.status, StatusCode::NOT_FOUND);

    // A multi-tenant server refuses an executor's recording-upload token
    // outright (`401`). A single-user server accepts it as a credential
    // confined to its recording routes; the login-mailbox routes are `403`
    // for it and for an SDK token alike.
    let single = SharedDatabase::sqlite();
    let single_setup = ServerSetup {
        jwt_secret: Some(JWT_SECRET.to_string()),
        ..ServerSetup::single_user(&single.database_path, &[(KEY_ALICE, "alice")])
    };
    let single_server = Box::pin(Replica::start(&single_setup)).await;
    single_server.api_key(KEY_ALICE).setup_address(account).await;
    let recording = RecordingUploadTokens::from_session_secret(JWT_SECRET)
        .mint(
            RecordingUploadGrant {
                session_id: "session-lm-1",
                executor_id: "executor-lm-1",
                org_id: &default_org(),
            },
            std::time::Duration::from_secs(600),
        )
        .expect("recording token");
    let on_multi = server.client(Some(format!("AhRecordingToken {recording}"))).list().await;
    assert_eq!(
        on_multi.status,
        StatusCode::UNAUTHORIZED,
        "{}",
        on_multi.safe_text()
    );
    let sdk = single_server
        .state
        .sdk_tokens
        .mint_manager_token("task-lm-2")
        .expect("sdk token");
    for (label, client) in [
        (
            "recording (single-user)",
            single_server.client(Some(format!("AhRecordingToken {recording}"))),
        ),
        (
            "sdk (single-user)",
            single_server.client(Some(format!("AhSdkToken {sdk}"))),
        ),
    ] {
        assert_forbidden(&mut log, label, &client, account).await;
    }
    let untouched = single_server.api_key(KEY_ALICE).get(account).await.expect(StatusCode::OK);
    assert!(
        untouched.body["pendingLogin"].is_null(),
        "no forbidden call opened a login"
    );
}

/// Every route refuses `client` with `403`.
async fn assert_forbidden(log: &mut TestLog, label: &str, client: &Api, account: &str) {
    let nonce = uuid::Uuid::new_v4().to_string();
    for (route, answer) in [
        ("list", client.list().await),
        ("setup", client.setup("agent-acct").await),
        ("get", client.get(account).await),
        ("rotate", client.rotate(account).await),
        ("open", client.open(account, "claude").await),
        ("take", client.take(account, &nonce).await),
        ("close", client.close(account, &nonce).await),
        ("revoke", client.revoke(account).await),
    ] {
        log.record(format!("{label} {route}: {}", answer.status));
        assert_eq!(
            answer.status,
            StatusCode::FORBIDDEN,
            "{label} {route}: {}",
            answer.safe_text()
        );
    }
}

// ---------------------------------------------------------------------------
// Sender profiles
// ---------------------------------------------------------------------------

fn acceptance_profile() -> LoginSenderProfileConfig {
    LoginSenderProfileConfig {
        name: "acceptance".to_string(),
        sender_domains: vec![ACCEPTANCE_SENDER.to_string()],
        subject_contains: None,
    }
}

/// Unknown profiles are `400`; a deployment-defined profile correlates;
/// built-in names cannot be redefined; no route accepts raw sender domains.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_login_mailbox_sender_profiles() {
    let mut log = TestLog::new("login-mailbox-sender-profiles");
    let (_shared, server) =
        single_user_server(|setup| setup.profiles = vec![acceptance_profile()]).await;
    let alice = server.api_key(KEY_ALICE);
    let account = "acceptance-acct";
    let address = alice.setup_address(account).await;

    alice
        .open(account, "no-such-profile")
        .await
        .refused(StatusCode::BAD_REQUEST, "unknown-sender-profile");
    for body in [
        json!({ "profile": "claude", "senderDomains": ["attacker.example"] }),
        json!({ "profile": "claude", "allowedSenderDomains": ["attacker.example"] }),
        json!({ "senderDomains": ["attacker.example"] }),
    ] {
        alice
            .open_with(account, body)
            .await
            .refused(StatusCode::BAD_REQUEST, "invalid-request");
    }
    alice
        .call(
            Method::POST,
            "",
            Some(json!({ "account": "other-acct", "senderDomains": ["attacker.example"] })),
        )
        .await
        .refused(StatusCode::BAD_REQUEST, "invalid-request");

    // The Gmail forwarding confirmation is a built-in profile (Decision 1).
    let google = alice
        .open(account, "google-forwarding-confirmation")
        .await
        .expect(StatusCode::CREATED);
    assert_eq!(google.body["senderDomains"], json!([GOOGLE_SENDER]));

    // The deployment-defined profile correlates its own sender only.
    let opened = alice.open(account, "acceptance").await.expect(StatusCode::CREATED);
    assert_eq!(opened.body["profile"], "acceptance");
    assert_eq!(opened.body["senderDomains"], json!([ACCEPTANCE_SENDER]));
    let nonce = opened.body["nonce"].as_str().expect("nonce").to_string();
    let listed = alice.get(account).await.expect(StatusCode::OK);
    assert_eq!(listed.body["pendingLogin"]["profile"], "acceptance");
    let wrong = server.deliver(&login_mail(CLAUDE_SENDER, &fresh_link()), &address).await;
    log.record(format!("claude mail on an acceptance login: {wrong}"));
    assert_ne!(
        wrong, "delivered",
        "a sender outside the profile does not correlate"
    );
    let link = fresh_link();
    assert_eq!(
        server.deliver(&login_mail(ACCEPTANCE_SENDER, &link), &address).await,
        "delivered"
    );
    let taken = alice.take(account, &nonce).await.expect(StatusCode::OK);
    assert_eq!(taken.body["link"].as_str(), Some(link.as_str()));
    assert_eq!(taken.body["senderDomain"], ACCEPTANCE_SENDER);

    // Built-in names cannot be redefined: the configuration is refused.
    for name in [
        "claude",
        "openai",
        "cursor",
        "google-forwarding-confirmation",
    ] {
        let config = InboundEmailConfig {
            mail_domain: Some(MAIL_DOMAIN.to_string()),
            login_sender_profiles: Some(vec![LoginSenderProfileConfig {
                name: name.to_string(),
                sender_domains: vec![ACCEPTANCE_SENDER.to_string()],
                subject_contains: None,
            }]),
            ..InboundEmailConfig::default()
        };
        let refused = InboundEmailSettings::from_config(&config).expect_err("redefinition refused");
        assert!(refused.contains("built in"), "{refused}");
    }
    let shared = SharedDatabase::sqlite();
    let mut redefining = ServerSetup::single_user(&shared.database_path, &[(KEY_ALICE, "alice")]);
    redefining.profiles = vec![LoginSenderProfileConfig {
        name: "claude".to_string(),
        sender_domains: vec![ACCEPTANCE_SENDER.to_string()],
        subject_contains: None,
    }];
    assert!(
        Box::pin(DefaultServerDependencies::new(redefining.config())).await.is_err(),
        "a server whose configuration redefines a built-in profile does not start"
    );
}

/// A second open closes the first login and deletes its held mail; taking
/// the first is `410`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_login_mailbox_open_supersedes_previous() {
    let mut log = TestLog::new("login-mailbox-open-supersedes-previous");
    let (_shared, server) = single_user_server(|_| {}).await;
    let alice = server.api_key(KEY_ALICE);
    let account = "claude-supersede";
    let address = alice.setup_address(account).await;
    let mailbox = mailbox_id(&server.db, &default_org(), "alice", account)
        .await
        .expect("owner row");

    let first = alice.open_nonce(account, "claude").await;
    let first_link = fresh_link();
    assert_eq!(
        server.deliver(&login_mail(CLAUDE_SENDER, &first_link), &address).await,
        "delivered"
    );
    assert_eq!(
        pending_rows(&server.db, &mailbox).await,
        [(first.clone(), true)]
    );

    let second = alice.open_nonce(account, "claude").await;
    assert_ne!(first, second);
    assert_eq!(
        pending_rows(&server.db, &mailbox).await,
        [(second.clone(), false)],
        "the first login and its held mail are deleted"
    );
    alice
        .take(account, &first)
        .await
        .refused(StatusCode::GONE, "pending-login-gone");
    alice
        .close(account, &first)
        .await
        .refused(StatusCode::GONE, "pending-login-gone");
    assert_eq!(
        alice.take(account, &second).await.status,
        StatusCode::NO_CONTENT
    );
    let viewed = alice.get(account).await.expect(StatusCode::OK);
    assert_eq!(
        viewed.body["pendingLogin"]["nonce"].as_str(),
        Some(second.as_str())
    );

    let second_link = fresh_link();
    assert_eq!(
        server.deliver(&login_mail(CLAUDE_SENDER, &second_link), &address).await,
        "delivered"
    );
    let taken = alice.take(account, &second).await.expect(StatusCode::OK);
    assert_eq!(taken.body["link"].as_str(), Some(second_link.as_str()));

    let keys: Vec<_> = login_audit_rows(&server.db, &TenantContext::default())
        .await
        .iter()
        .filter(|row| audit_text(row).contains(&first))
        .map(audit_key)
        .collect();
    log.record(format!("audit rows of the first login: {keys:?}"));
    assert!(keys.contains(&(
        "inbound_login_mailbox".to_string(),
        "superseded".to_string(),
        "ok".to_string()
    )));
}

/// Revoke unregisters the address, closes the pending login, deletes its held
/// mail and the owner row.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_login_mailbox_revoke_unregisters_and_closes() {
    let mut log = TestLog::new("login-mailbox-revoke-unregisters-and-closes");
    let (_shared, server) = single_user_server(|_| {}).await;
    let alice = server.api_key(KEY_ALICE);
    let account = "claude-revoke";
    let address = alice.setup_address(account).await;
    let mailbox = mailbox_id(&server.db, &default_org(), "alice", account)
        .await
        .expect("owner row");
    let nonce = alice.open_nonce(account, "claude").await;
    assert_eq!(
        server.deliver(&login_mail(CLAUDE_SENDER, &fresh_link()), &address).await,
        "delivered"
    );
    assert_eq!(
        pending_rows(&server.db, &mailbox).await,
        [(nonce.clone(), true)]
    );
    assert_eq!(registered_hashes(&server.db, &mailbox).await.len(), 1);

    let revoked = alice.revoke(account).await.expect(StatusCode::NO_CONTENT);
    assert_eq!(revoked.cache_control.as_deref(), Some("no-store"));
    assert!(
        mailbox_id(&server.db, &default_org(), "alice", account).await.is_none(),
        "owner row deleted"
    );
    assert!(
        registered_hashes(&server.db, &mailbox).await.is_empty(),
        "address unregistered"
    );
    assert!(
        pending_rows(&server.db, &mailbox).await.is_empty(),
        "login and held mail deleted"
    );

    alice
        .get(account)
        .await
        .refused(StatusCode::NOT_FOUND, "login-mailbox-not-found");
    alice
        .take(account, &nonce)
        .await
        .refused(StatusCode::NOT_FOUND, "login-mailbox-not-found");
    alice
        .revoke(account)
        .await
        .refused(StatusCode::NOT_FOUND, "login-mailbox-not-found");
    let after = server.deliver(&login_mail(CLAUDE_SENDER, &fresh_link()), &address).await;
    log.record(format!("delivery after revoke: {after}"));
    assert_eq!(after, "unknown_login_address");

    // The account can be set up again, under a new mailbox id.
    alice.setup_address(account).await;
    let renewed = mailbox_id(&server.db, &default_org(), "alice", account)
        .await
        .expect("owner row");
    assert_ne!(renewed, mailbox);
}

/// The per-user cap, the TTL range, the slug rules (`slug-too-long`
/// included), and `404 inbound-mailboxes-not-configured` on a server without
/// `[inbound-email]`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_login_mailbox_limits_and_validation() {
    let mut log = TestLog::new("login-mailbox-limits-and-validation");
    let (_shared, server) = single_user_server(|setup| setup.max_per_user = Some(2)).await;
    let alice = server.api_key(KEY_ALICE);

    // The cap, sequentially...
    alice.setup_address("cap-one").await;
    alice.setup_address("cap-two").await;
    alice
        .setup("cap-three")
        .await
        .refused(StatusCode::CONFLICT, "login-mailbox-limit");
    // ...and under concurrent setups by another user: exactly two succeed.
    let bob = server.api_key(KEY_BOB);
    let mut setups = Vec::new();
    for index in 0..6 {
        let bob = bob.clone();
        setups.push(tokio::spawn(async move {
            bob.setup(&format!("race-{index}")).await
        }));
    }
    let mut created = 0;
    for setup in setups {
        let answer = setup.await.expect("join");
        match answer.status {
            StatusCode::CREATED => created += 1,
            StatusCode::CONFLICT => assert_eq!(answer.code(), "login-mailbox-limit"),
            other => panic!("unexpected setup answer {other}: {}", answer.safe_text()),
        }
    }
    log.record(format!("concurrent setups created: {created}"));
    assert_eq!(created, 2, "the cap holds under concurrent setups");
    assert_eq!(bob.list().await.body.as_array().map(Vec::len), Some(2));
    // Revoking frees a slot.
    alice.revoke("cap-one").await.expect(StatusCode::NO_CONTENT);
    alice.setup_address("cap-three").await;

    // TTL range: 60..=900 seconds, default 300.
    for (ttl, status) in [
        (59, StatusCode::BAD_REQUEST),
        (901, StatusCode::BAD_REQUEST),
        (60, StatusCode::CREATED),
        (900, StatusCode::CREATED),
    ] {
        let answer = alice
            .open_with("cap-two", json!({ "profile": "claude", "ttlSeconds": ttl }))
            .await;
        assert_eq!(answer.status, status, "ttl {ttl}: {}", answer.safe_text());
        if status == StatusCode::BAD_REQUEST {
            assert_eq!(answer.code(), "invalid-ttl");
        }
    }
    let default_window = alice.open("cap-two", "claude").await.expect(StatusCode::CREATED);
    let expires = chrono::DateTime::parse_from_rfc3339(
        default_window.body["expiresAt"].as_str().expect("expiry"),
    )
    .expect("rfc3339");
    let window = expires.signed_duration_since(chrono::Utc::now()).num_seconds();
    assert!(
        (290..=300).contains(&window),
        "default window is 300s, got {window}"
    );

    // Slugs and account names.
    alice.revoke("cap-two").await.expect(StatusCode::NO_CONTENT);
    alice.revoke("cap-three").await.expect(StatusCode::NO_CONTENT);
    let defaulted = alice.setup("Claude_Work").await.expect(StatusCode::CREATED);
    assert_eq!(defaulted.body["slug"], "claude-work");
    assert!(
        defaulted.body["address"]
            .as_str()
            .expect("address")
            .starts_with("claude-work.login-")
    );
    let custom = alice
        .call(
            Method::POST,
            "",
            Some(json!({ "account": "slugged", "slug": "my-slug" })),
        )
        .await
        .expect(StatusCode::CREATED);
    assert_eq!(custom.body["slug"], "my-slug");
    alice.revoke("Claude_Work").await.expect(StatusCode::NO_CONTENT);
    alice.revoke("slugged").await.expect(StatusCode::NO_CONTENT);
    for (body, code) in [
        (
            json!({ "account": "bad-slug", "slug": "Bad Slug" }),
            "invalid-slug",
        ),
        (
            json!({ "account": "long-slug", "slug": "a".repeat(60) }),
            "slug-too-long",
        ),
        (json!({ "account": "bad name!" }), "invalid-account"),
        (json!({ "account": "" }), "invalid-account"),
        (json!({ "account": "a".repeat(65) }), "invalid-account"),
        (json!({ "account": "x--y" }), "invalid-account"),
        (json!({}), "invalid-request"),
    ] {
        let answer = alice.call(Method::POST, "", Some(body)).await;
        answer.refused(StatusCode::BAD_REQUEST, code);
    }
    assert_eq!(
        alice.list().await.body,
        json!([]),
        "no refused setup left a mailbox"
    );
    alice
        .call(Method::POST, "/acct/pending-logins/not-a-uuid/take", None)
        .await
        .refused(StatusCode::BAD_REQUEST, "invalid-request");

    // An out-of-range cap is a configuration error.
    for cap in [0, 1001] {
        let config = InboundEmailConfig {
            mail_domain: Some(MAIL_DOMAIN.to_string()),
            max_login_mailboxes_per_user: Some(cap),
            ..InboundEmailConfig::default()
        };
        assert!(
            InboundEmailSettings::from_config(&config).is_err(),
            "cap {cap} is refused"
        );
    }

    // A server without [inbound-email]: every route is 404 not-configured.
    let (_bare_db, bare) = single_user_server(|setup| setup.inbound = false).await;
    let on_bare = bare.api_key(KEY_ALICE);
    let nonce = uuid::Uuid::new_v4().to_string();
    for (route, answer) in [
        ("setup", on_bare.setup("acct").await),
        ("list", on_bare.list().await),
        ("get", on_bare.get("acct").await),
        ("rotate", on_bare.rotate("acct").await),
        ("revoke", on_bare.revoke("acct").await),
        ("open", on_bare.open("acct", "claude").await),
        ("take", on_bare.take("acct", &nonce).await),
        ("close", on_bare.close("acct", &nonce).await),
    ] {
        log.record(format!("unconfigured {route}: {}", answer.status));
        answer.refused(StatusCode::NOT_FOUND, "inbound-mailboxes-not-configured");
        assert_eq!(answer.cache_control.as_deref(), Some("no-store"));
    }
}

// ---------------------------------------------------------------------------
// Secrets never logged
// ---------------------------------------------------------------------------

/// Collects every formatted tracing event of the process.
#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for CapturedLogs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("captured logs").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
    type Writer = CapturedLogs;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl CapturedLogs {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("captured logs")).into_owned()
    }
}

/// Captured tracing output (every level) and audit rows across the whole
/// flow — setup, rotate, open, delivery, take of a link and of a code,
/// supersede, close, revoke — carry no token, address, link or code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_login_mailbox_secrets_never_logged() {
    let mut log = TestLog::new("login-mailbox-secrets-never-logged");
    let captured = CapturedLogs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(captured.clone())
        .finish();
    tracing::subscriber::set_global_default(subscriber)
        .expect("the test owns its process's subscriber");

    let (_shared, server) = single_user_server(|_| {}).await;
    let alice = server.api_key(KEY_ALICE);
    let account = "claude-secrets";
    let first_address = alice.setup_address(account).await;
    let rotated = alice.rotate(account).await.expect(StatusCode::OK);
    let address = rotated.body["address"].as_str().expect("address").to_string();

    let link = fresh_link();
    let nonce = alice.open_nonce(account, "claude").await;
    assert_eq!(
        server.deliver(&login_mail(CLAUDE_SENDER, &link), &address).await,
        "delivered"
    );
    let taken = alice.take(account, &nonce).await.expect(StatusCode::OK);
    assert_eq!(taken.body["link"].as_str(), Some(link.as_str()));

    let code = "48213907";
    let nonce = alice.open_nonce(account, "claude").await;
    assert_eq!(
        server.deliver(&code_mail(CLAUDE_SENDER, code), &address).await,
        "delivered"
    );
    let taken = alice.take(account, &nonce).await.expect(StatusCode::OK);
    assert_eq!(taken.body["code"].as_str(), Some(code));

    let superseded_link = fresh_link();
    let superseded = alice.open_nonce(account, "claude").await;
    assert_eq!(
        server.deliver(&login_mail(CLAUDE_SENDER, &superseded_link), &address).await,
        "delivered"
    );
    let last = alice.open_nonce(account, "claude").await;
    alice
        .take(account, &superseded)
        .await
        .refused(StatusCode::GONE, "pending-login-gone");
    alice.close(account, &last).await.expect(StatusCode::NO_CONTENT);
    alice.revoke(account).await.expect(StatusCode::NO_CONTENT);
    // Mail to a revoked address is dropped and logged as such.
    assert_eq!(
        server.deliver(&login_mail(CLAUDE_SENDER, &fresh_link()), &address).await,
        "unknown_login_address"
    );

    let secrets = [
        first_address.as_str(),
        &token_of(&first_address),
        address.as_str(),
        &token_of(&address),
        link.as_str(),
        superseded_link.as_str(),
        code,
    ];
    let logs = captured.text();
    log.record(format!("captured {} bytes of tracing output", logs.len()));
    assert!(
        logs.contains("login mailbox set up") && logs.contains("pending login consumed"),
        "the capture saw the routes' own log lines (vacuity guard)"
    );
    assert_secret_free("tracing output", &logs, &secrets);
    let rows = login_audit_rows(&server.db, &TenantContext::default()).await;
    log.record(format!("audit rows: {}", rows.len()));
    assert!(
        rows.len() >= 10,
        "the flow was audited ({} rows)",
        rows.len()
    );
    for row in &rows {
        assert_secret_free("audit row", &audit_text(row), &secrets);
    }
}

// ---------------------------------------------------------------------------
// Channel state and activation (Credential-Automation M23 part T2A)
// ---------------------------------------------------------------------------

/// A verification record of a gate that passed, with `probe` as the positive
/// probe's nonce and the negative window starting at `sent_at`.
fn verification_record(probe: &str, sent_at: chrono::DateTime<chrono::Utc>) -> serde_json::Value {
    let now = chrono::Utc::now();
    json!({
        "mode": "agent-interactive",
        "senderProfiles": ["claude"],
        "confirmationSenderDomain": CUSTOM_CONFIRMATION_SENDER,
        "ruleDigest": "a".repeat(64),
        "operatorConfirmed": true,
        "positiveProbe": {
            "nonce": probe,
            "outcome": "passed",
            "openedAt": sent_at - chrono::Duration::seconds(30),
            "completedAt": sent_at - chrono::Duration::seconds(5),
        },
        "negativeProbe": {
            "checkNonce": "0f3a9c2e7b11",
            "sentBy": "operator",
            "sentAt": sent_at,
            "confirmedAt": sent_at,
            "windowEndedAt": now,
            "outcome": "passed",
        },
        "startedAt": sent_at - chrono::Duration::seconds(60),
        "completedAt": now,
    })
}

/// The scenario of `test_login_mailbox_channel_state_and_activation` on one
/// database.
async fn channel_state_scenario(log: &mut TestLog, shared: &SharedDatabase) {
    let suffix = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
    let (owner_key, stranger_key) = (
        format!("lm-t2a-owner-{suffix}"),
        format!("lm-t2a-other-{suffix}"),
    );
    let (owner_user, stranger_user) =
        (format!("t2a-owner-{suffix}"), format!("t2a-other-{suffix}"));
    let server = Box::pin(Replica::start(&ServerSetup::single_user(
        &shared.database_path,
        &[(&owner_key, &owner_user), (&stranger_key, &stranger_user)],
    )))
    .await;
    let owner = server.api_key(&owner_key);
    let stranger = server.api_key(&stranger_key);

    // A manual (M3B) registration is active, as before.
    let m3b = fresh_account("t2a-m3b");
    owner.setup(&m3b).await.expect(StatusCode::CREATED);
    assert_eq!(owner.get(&m3b).await.body["channelState"], "active");

    // A Tier-2 registration starts pending verification.
    owner
        .call(
            Method::POST,
            "",
            Some(json!({ "account": fresh_account("t2a-bad"), "channelState": "verified" })),
        )
        .await
        .refused(StatusCode::BAD_REQUEST, "invalid-request");
    let account = fresh_account("t2a");
    let created = owner
        .call(
            Method::POST,
            "",
            Some(json!({ "account": account, "channelState": "pending-verification" })),
        )
        .await
        .expect(StatusCode::CREATED);
    let address = created.body["address"].as_str().expect("address").to_string();
    let view = owner.get(&account).await.expect(StatusCode::OK);
    assert_eq!(view.body["channelState"], "pending-verification");
    assert!(view.body.get("activatedAt").is_none());

    // No login mail is consumed: a login is refused, probes and forwarding
    // confirmations are opened.
    owner
        .open(&account, "claude")
        .await
        .refused(StatusCode::CONFLICT, "channel-not-active");
    owner
        .open(&account, "google-forwarding-confirmation")
        .await
        .expect(StatusCode::CREATED);
    for (body, status, code) in [
        (
            json!({ "profile": "custom-forwarding-confirmation" }),
            StatusCode::BAD_REQUEST,
            "invalid-request",
        ),
        (
            json!({ "profile": "custom-forwarding-confirmation", "confirmationSenderDomain": "anthropic.com" }),
            StatusCode::BAD_REQUEST,
            "confirmation-domain-refused",
        ),
        (
            json!({ "profile": "custom-forwarding-confirmation", "confirmationSenderDomain": format!("x.{MAIL_DOMAIN}") }),
            StatusCode::BAD_REQUEST,
            "confirmation-domain-refused",
        ),
        (
            json!({ "profile": "claude", "confirmationSenderDomain": CUSTOM_CONFIRMATION_SENDER }),
            StatusCode::BAD_REQUEST,
            "invalid-request",
        ),
        (
            json!({ "profile": "google-forwarding-confirmation", "purpose": "probe" }),
            StatusCode::BAD_REQUEST,
            "invalid-request",
        ),
        (
            json!({ "profile": "claude", "purpose": "everything" }),
            StatusCode::BAD_REQUEST,
            "invalid-request",
        ),
    ] {
        owner.open_with(&account, body).await.refused(status, code);
    }
    let custom = owner
        .open_with(
            &account,
            json!({
                "profile": "custom-forwarding-confirmation",
                "confirmationSenderDomain": CUSTOM_CONFIRMATION_SENDER.to_uppercase(),
            }),
        )
        .await
        .expect(StatusCode::CREATED);
    assert_eq!(
        custom.body["senderDomains"],
        json!([CUSTOM_CONFIRMATION_SENDER])
    );
    // The confirmation code mailed from the custom domain is taken.
    let code_nonce = custom.body["nonce"].as_str().unwrap().to_string();
    assert_eq!(
        server.deliver(&code_mail(CUSTOM_CONFIRMATION_SENDER, "482913"), &address).await,
        "delivered"
    );
    let taken = owner.take(&account, &code_nonce).await.expect(StatusCode::OK);
    assert_eq!(taken.body["code"], "482913");

    // The positive probe: the link is wiped at the take, never returned.
    let probe = owner
        .open_with(&account, json!({ "profile": "claude", "purpose": "probe" }))
        .await
        .expect(StatusCode::CREATED);
    let probe_nonce = probe.body["nonce"].as_str().unwrap().to_string();
    let link = fresh_link();
    assert_eq!(
        server.deliver(&login_mail(CLAUDE_SENDER, &link), &address).await,
        "delivered"
    );
    let wiped = owner.take(&account, &probe_nonce).await.expect(StatusCode::OK);
    assert!(wiped.body.get("link").is_none() && wiped.body.get("code").is_none());
    assert!(!wiped.text.contains(&link));
    assert_eq!(wiped.body["senderDomain"], CLAUDE_SENDER);

    // Activation checks the record and the server's own records.
    let activate = |body: serde_json::Value| {
        let owner = &owner;
        let account = account.clone();
        async move { owner.call(Method::POST, &format!("/{account}/activate"), Some(body)).await }
    };
    let sent_at = chrono::Utc::now();
    owner
        .call(
            Method::POST,
            &format!("/{account}/activate"),
            Some(json!({})),
        )
        .await
        .refused(StatusCode::BAD_REQUEST, "invalid-request");
    for (field, value) in [
        ("operatorConfirmed", json!(false)),
        ("mode", json!("manual")),
        ("ruleDigest", json!("not-hex")),
        ("senderProfiles", json!(["google-forwarding-confirmation"])),
        ("senderProfiles", json!([])),
    ] {
        let mut record = verification_record(&probe_nonce, sent_at);
        record[field] = value;
        activate(record)
            .await
            .refused(StatusCode::BAD_REQUEST, "verification-incomplete");
    }
    let mut failed_probe = verification_record(&probe_nonce, sent_at);
    failed_probe["negativeProbe"]["outcome"] = json!("negative-probe-arrived");
    activate(failed_probe)
        .await
        .refused(StatusCode::BAD_REQUEST, "verification-incomplete");
    let mut failed_positive = verification_record(&probe_nonce, sent_at);
    failed_positive["positiveProbe"]["outcome"] = json!("delivery-probe-failed");
    activate(failed_positive)
        .await
        .refused(StatusCode::BAD_REQUEST, "verification-incomplete");
    activate(verification_record(
        &uuid::Uuid::now_v7().to_string(),
        sent_at,
    ))
    .await
    .refused(StatusCode::CONFLICT, "verification-failed");
    // A nonce the server saw taken as a login, not as a probe, proves no
    // delivery probe.
    activate(verification_record(&code_nonce, sent_at))
        .await
        .refused(StatusCode::CONFLICT, "verification-failed");
    // A probe that was opened but never taken proves no delivery either.
    let untaken = owner
        .open_with(&account, json!({ "profile": "claude", "purpose": "probe" }))
        .await
        .expect(StatusCode::CREATED);
    let untaken_nonce = untaken.body["nonce"].as_str().unwrap().to_string();
    activate(verification_record(&untaken_nonce, sent_at))
        .await
        .refused(StatusCode::CONFLICT, "verification-failed");
    owner
        .call(
            Method::DELETE,
            &format!("/{account}/pending-logins/{untaken_nonce}"),
            None,
        )
        .await
        .expect(StatusCode::NO_CONTENT);
    stranger
        .call(
            Method::POST,
            &format!("/{account}/activate"),
            Some(verification_record(&probe_nonce, sent_at)),
        )
        .await
        .refused(StatusCode::NOT_FOUND, "login-mailbox-not-found");
    // Mail from a sender on no requested profile arrived after the check mail
    // was sent: the forwarding is not sender-scoped.
    let before_foreign = chrono::Utc::now();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    assert_eq!(
        server
            .deliver(
                &dkim_sign(
                    &unsigned_message(
                        &format!("someone@{CHECK_SENDER}"),
                        "Agent Harbor forwarding check 1: mail.anthropic.com sign-in",
                        "It should stay in this inbox.",
                    ),
                    CHECK_SENDER,
                ),
                &address,
            )
            .await,
        "uncorrelated"
    );
    let refused = activate(verification_record(&probe_nonce, before_foreign)).await;
    refused.refused(StatusCode::CONFLICT, "verification-failed");
    assert!(refused.safe_text().contains(CHECK_SENDER));
    assert_eq!(
        owner.get(&account).await.body["channelState"],
        "pending-verification"
    );
    // The arrival record shows it, metadata only.
    let arrivals = owner
        .call(Method::GET, &format!("/{account}/arrivals"), None)
        .await
        .expect(StatusCode::OK);
    log.record(format!("arrivals: {}", arrivals.body));
    let rows = arrivals.body.as_array().unwrap();
    assert!(
        rows.iter()
            .any(|r| r["senderDomain"] == CHECK_SENDER && r["outcome"] == "uncorrelated")
    );
    assert!(!arrivals.text.contains(&link) && !arrivals.text.contains("482913"));
    owner
        .call(
            Method::GET,
            &format!("/{account}/arrivals?since=yesterday"),
            None,
        )
        .await
        .refused(StatusCode::BAD_REQUEST, "invalid-request");

    // A record whose window starts after that arrival activates the mailbox.
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let activated = activate(verification_record(&probe_nonce, chrono::Utc::now()))
        .await
        .expect(StatusCode::OK);
    assert_eq!(activated.body["channelState"], "active");
    assert!(activated.body["activatedAt"].is_string());
    activate(verification_record(&probe_nonce, chrono::Utc::now()))
        .await
        .refused(StatusCode::CONFLICT, "login-mailbox-active");
    owner
        .call(
            Method::POST,
            &format!("/{m3b}/activate"),
            Some(verification_record(&probe_nonce, chrono::Utc::now())),
        )
        .await
        .refused(StatusCode::CONFLICT, "login-mailbox-active");
    // Now login mail is consumed.
    owner.open(&account, "claude").await.expect(StatusCode::CREATED);

    // M23 part T2C: `ah credentials email-forwarding verify` activates with
    // record mode `verify`, without a setup-scoped confirmation domain.
    let verified = fresh_account("t2c-verify");
    let created = owner
        .call(
            Method::POST,
            "",
            Some(json!({ "account": verified, "channelState": "pending-verification" })),
        )
        .await
        .expect(StatusCode::CREATED);
    let verified_address = created.body["address"].as_str().expect("address").to_string();
    let probe = owner
        .open_with(
            &verified,
            json!({ "profile": "claude", "purpose": "probe" }),
        )
        .await
        .expect(StatusCode::CREATED);
    let verify_nonce = probe.body["nonce"].as_str().unwrap().to_string();
    assert_eq!(
        server
            .deliver(&login_mail(CLAUDE_SENDER, &fresh_link()), &verified_address)
            .await,
        "delivered"
    );
    owner.take(&verified, &verify_nonce).await.expect(StatusCode::OK);
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let mut record = verification_record(&verify_nonce, chrono::Utc::now());
    record["mode"] = json!("verify");
    record["confirmationSenderDomain"] = serde_json::Value::Null;
    let activated = owner
        .call(Method::POST, &format!("/{verified}/activate"), Some(record))
        .await
        .expect(StatusCode::OK);
    assert_eq!(activated.body["channelState"], "active");

    // Audited without a secret.
    let rows = login_audit_rows(&server.db, &TenantContext::default()).await;
    let keys: Vec<(String, String, String)> = rows.iter().map(audit_key).collect();
    assert!(
        keys.iter().any(|(_, op, outcome)| op == "activate" && outcome == "ok"),
        "{keys:?}"
    );
    assert!(
        keys.iter()
            .any(|(_, op, outcome)| op == "activate" && outcome == "foreign-arrival")
    );
    assert!(keys.iter().any(|(_, op, outcome)| op == "take" && outcome == "probe"));
    for row in &rows {
        assert_secret_free(
            "audit row",
            &audit_text(row),
            &[&address, &token_of(&address), &link, "482913"],
        );
    }
}

/// M23 part T2A (`specs/Email-Login-Link-Forwarding.md` § 5, "Activation"
/// and "Arrival record"): a Tier-2 mailbox starts `pending-verification`; a
/// `purpose: login` open is `409 channel-not-active` while probes and
/// forwarding confirmations (including the setup-scoped custom profile, whose
/// domain may not overlap a login sender or the mail domain) are opened; a
/// probe's link is wiped at the take; `activate` refuses an incomplete record
/// (`400`), another owner (`404`), a probe nonce the server did not see taken
/// or a foreign arrival in the negative window (`409 verification-failed`),
/// and an active mailbox (`409 login-mailbox-active`); an M3B registration is
/// active; a record of mode `verify` (part T2C, no confirmation domain)
/// activates a mailbox too. SQLite and PostgreSQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_login_mailbox_channel_state_and_activation() {
    let mut log = TestLog::new("login-mailbox-channel-state-and-activation");
    Box::pin(channel_state_scenario(&mut log, &SharedDatabase::sqlite())).await;
    Box::pin(channel_state_scenario(
        &mut log,
        &SharedDatabase::postgres(),
    ))
    .await;
}

/// specs/State-Persistence.md, "A transaction that will write must write
/// first": opening a pending login checks the mailbox's state before it
/// writes, so its transaction takes the SQLite writer first. A concurrent
/// writer that commits while the open waits delays it instead of failing it
/// with `503` (a deferred transaction that read first fails at once with
/// SQLITE_BUSY once that commit lands, which the busy timeout cannot wait
/// out; observed while the server's start-up tasks were writing).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_login_mailbox_open_waits_for_a_concurrent_sqlite_writer() {
    let mut log = TestLog::new("login-mailbox-open-waits-for-a-concurrent-sqlite-writer");
    let (_shared, server) = single_user_server(|_| {}).await;
    let alice = server.api_key(KEY_ALICE);
    let account = "claude-writer";
    alice.setup_address(account).await;

    let mut blocker = server.db.pool().acquire().await.expect("acquire writer connection");
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *blocker)
        .await
        .expect("take the SQLite writer");
    sqlx::query("CREATE TABLE writer_first_probe (x INTEGER)")
        .execute(&mut *blocker)
        .await
        .expect("stage a concurrent write");
    let release = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        sqlx::query("COMMIT")
            .execute(&mut *blocker)
            .await
            .expect("commit the concurrent writer");
    };
    let (opened, ()) = tokio::join!(alice.open(account, "claude"), release);
    log.record(format!(
        "open while a writer held the lock: {}",
        opened.status
    ));
    opened.expect(StatusCode::CREATED);
}
