// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared fixtures of the inbound-email integration tests
//! (`inbound_email_api.rs`, `inbound_email_dispatch.rs`): per-test logs, the
//! fixture DNS, DKIM-signed fixture messages, server start-up and signed
//! deliveries to `POST /api/v1/inbound-email/messages`.
//!
//! **DNS** is the one fake, for the reason both test files give: real DNS would
//! make the tests depend on the network and on third-party zones nobody can
//! publish test keys in. `FixtureDns` implements the verifier's own TXT-lookup
//! seam (`cfdkim::dns::Lookup`), maps unknown names to the error the production
//! resolver returns for NXDOMAIN, can simulate a transient resolver failure,
//! and records every query. The DKIM signatures are real (a fixed Ed25519 test
//! key, RFC 8463).

// Each test binary uses its own subset of these helpers.
#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use ah_bot_manager::{CreateChannelParams, CreateOrgInstallParams, EMAIL_CHANNEL_TYPE};
use ah_credentials::inbound_address::AddressTemplate;
use ah_local_db::{
    AuditEventFilter, AuditEventRecord, AuditEventStore, AuditEventType, DEFAULT_TENANT_ID,
    Database, TenantContext,
};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::inbound_email::audit::INBOUND_EMAIL_DISPATCH_EVENT;
use ah_rest_server::inbound_email::keyring::InboundEmailKeyring;
use ah_rest_server::inbound_email::signature::{
    SignedRequest, body_sha256_hex, compute_signature, format_signature_header,
};
use ah_rest_server::inbound_email::{INBOUND_MESSAGES_PATH, InboundEmailSettings};
use base64::Engine as _;
use cfdkim::DKIMError;
use cfdkim::DkimPrivateKey;
use futures::future::BoxFuture;
use reqwest::StatusCode;

pub const KEY_ID: &str = "cf-worker-2026";
pub const SECRET: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a6978";
pub const REVOKED_KEY_ID: &str = "cf-worker-2025";
pub const REVOKED_SECRET: &str = "revoked-secret-revoked-secret-revoked-secret";
pub const MAIL_DOMAIN: &str = "mail.agent-harbor.com";
pub const LOGIN_RCPT: &str = "alice.login-0123456789abcdefghijklmnoo@mail.agent-harbor.com";
pub const MANAGER_RCPT: &str = "alice.manager@mail.agent-harbor.com";
pub const DKIM_SELECTOR: &str = "ahtest";
pub const DKIM_SEED: [u8; 32] = [7u8; 32];

// ---------------------------------------------------------------------------
// Test log
// ---------------------------------------------------------------------------

pub struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    pub fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-rest-inbound-email-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create test log");
        Self { path, file }
    }

    pub fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Fixture DNS (see the module documentation for why DNS is a fixture)
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct FixtureDns {
    records: Mutex<HashMap<String, Vec<String>>>,
    failing: Mutex<HashSet<String>>,
    queries: Mutex<Vec<String>>,
}

impl FixtureDns {
    pub fn publish(&self, name: &str, record: &str) {
        self.records.lock().unwrap().insert(name.to_string(), vec![record.to_string()]);
    }

    pub fn fail(&self, name: &str, failing: bool) {
        let mut set = self.failing.lock().unwrap();
        if failing {
            set.insert(name.to_string());
        } else {
            set.remove(name);
        }
    }

    pub fn queries(&self) -> Vec<String> {
        self.queries.lock().unwrap().clone()
    }
}

impl cfdkim::dns::Lookup for FixtureDns {
    fn lookup_txt<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Vec<String>, DKIMError>> {
        self.queries.lock().unwrap().push(name.to_string());
        let result = if self.failing.lock().unwrap().contains(name) {
            Err(DKIMError::KeyUnavailable(format!(
                "fixture resolver failure for {name}"
            )))
        } else {
            // Unknown names behave like NXDOMAIN through the production
            // resolver (`cfdkim::dns::from_tokio_resolver`).
            self.records
                .lock()
                .unwrap()
                .get(name)
                .cloned()
                .ok_or(DKIMError::NoKeyForSignature)
        };
        Box::pin(async move { result })
    }
}

pub fn dkim_signing_key() -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&DKIM_SEED)
}

/// The `v=DKIM1` TXT record publishing the fixture key (RFC 8463 §4).
pub fn dkim_key_record() -> String {
    let public = dkim_signing_key().verifying_key().to_bytes();
    format!(
        "v=DKIM1; k=ed25519; p={}",
        base64::engine::general_purpose::STANDARD.encode(public)
    )
}

pub fn unsigned_message(from: &str, subject: &str, body: &str) -> String {
    format!(
        "From: Sender <{from}>\r\n\
         To: Alice <alice@gmail.com>\r\n\
         Subject: {subject}\r\n\
         Message-ID: <{}@example.com>\r\n\
         Date: Thu, 15 Oct 2026 12:00:00 +0000\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         \r\n\
         {body}\r\n",
        uuid::Uuid::new_v4().simple()
    )
}

/// A message signed by `signing_domain` with the fixture key.
pub fn dkim_signed_message(from: &str, signing_domain: &str, body: &str) -> String {
    dkim_sign(
        &unsigned_message(from, "Sign in to Claude", body),
        signing_domain,
    )
}

/// The header fields every fixture signature covers.
pub const SIGNED_HEADERS: [&str; 5] = ["from", "to", "subject", "date", "message-id"];

/// `raw` with a `DKIM-Signature` by `signing_domain` over its whole body,
/// made by `cfdkim`'s signer with the fixture key.
pub fn dkim_sign(raw: &str, signing_domain: &str) -> String {
    dkim_sign_over(raw, signing_domain, &SIGNED_HEADERS)
}

/// [`dkim_sign`] with a signature whose `h=` lists `signed_headers` (which
/// must include `from`) instead of [`SIGNED_HEADERS`].
pub fn dkim_sign_over(raw: &str, signing_domain: &str, signed_headers: &[&str]) -> String {
    let parsed = mailparse::parse_mail(raw.as_bytes()).expect("parse before signing");
    let logger = slog::Logger::root(slog::Discard, slog::o!());
    let signer = cfdkim::SignerBuilder::new()
        .with_signed_headers(signed_headers)
        .expect("signed headers")
        .with_selector(DKIM_SELECTOR)
        .with_signing_domain(signing_domain)
        .with_private_key(DkimPrivateKey::Ed25519(dkim_signing_key()))
        .with_logger(&logger)
        .build()
        .expect("build signer");
    let header = signer.sign(&parsed).expect("sign");
    format!("{header}\r\n{raw}")
}

/// `raw` with a `DKIM-Signature` by `signing_domain` that carries a
/// body-length tag: it covers only the first `signed_body_len` octets of the
/// body (`l=`, RFC 6376 §3.5). `cfdkim`'s signer cannot emit `l=`, so this
/// builds the signature by the RFC: `relaxed` header canonicalization
/// (§3.4.2), `simple` body canonicalization (§3.4.3), and an Ed25519 signature
/// over the SHA-256 of the canonicalized header data (RFC 8463 §3). The
/// verifier is still `cfdkim`'s.
pub fn dkim_sign_body_prefix(raw: &str, signing_domain: &str, signed_body_len: usize) -> String {
    use ed25519_dalek::Signer as _;
    use sha2::{Digest as _, Sha256};

    let (_, body) = raw.split_once("\r\n\r\n").expect("header/body separator");
    let mut canonical_body = body.as_bytes();
    while canonical_body.ends_with(b"\r\n\r\n") {
        canonical_body = &canonical_body[..canonical_body.len() - 2];
    }
    let signed_prefix = &canonical_body[..signed_body_len.min(canonical_body.len())];
    let body_hash = base64::engine::general_purpose::STANDARD.encode(Sha256::digest(signed_prefix));
    let tags = format!(
        "v=1; a=ed25519-sha256; d={signing_domain}; s={DKIM_SELECTOR}; c=relaxed/simple; \
         l={signed_body_len}; h={}; bh={body_hash}; b=",
        SIGNED_HEADERS.join(":")
    );

    let relaxed = |value: &str| value.split_whitespace().collect::<Vec<_>>().join(" ");
    let parsed = mailparse::parse_mail(raw.as_bytes()).expect("parse before signing");
    let mut header_data = String::new();
    for name in SIGNED_HEADERS {
        // A verifier takes the last instance of a signed field (RFC 6376
        // §5.4.2); the fixture messages have one of each.
        let field = parsed
            .headers
            .iter()
            .rev()
            .find(|h| h.get_key_ref().eq_ignore_ascii_case(name))
            .expect("signed header present");
        let value = String::from_utf8_lossy(field.get_value_raw());
        header_data.push_str(&format!("{name}:{}\r\n", relaxed(&value)));
    }
    // The signature's own field, with an empty b=, and no trailing CRLF.
    header_data.push_str(&format!("dkim-signature:{}", relaxed(&tags)));
    let signature = dkim_signing_key().sign(&Sha256::digest(header_data.as_bytes()));
    let b = base64::engine::general_purpose::STANDARD.encode(signature.to_bytes());
    format!("DKIM-Signature: {tags}{b}\r\n{raw}")
}

// ---------------------------------------------------------------------------
// Server fixture
// ---------------------------------------------------------------------------

/// Where a test server listens, and the client that talks to it.
pub struct Endpoint {
    pub base: String,
    pub client: reqwest::Client,
}

impl Endpoint {
    pub fn new(base: String) -> Self {
        Self {
            base,
            client: reqwest::Client::new(),
        }
    }
}

pub fn keyring() -> InboundEmailKeyring {
    InboundEmailKeyring::empty()
        .with_key(KEY_ID, SECRET)
        .with_key(REVOKED_KEY_ID, REVOKED_SECRET)
        .with_revoked(REVOKED_KEY_ID)
}

pub fn settings(max_message_bytes: usize) -> InboundEmailSettings {
    InboundEmailSettings {
        max_message_bytes,
        signature_window_secs: 300,
        address_template: Some(AddressTemplate::for_mail_domain(MAIL_DOMAIN).expect("template")),
        adapter_requests_per_minute:
            ah_config_types::inbound_email::DEFAULT_ADAPTER_REQUESTS_PER_MINUTE,
        ..InboundEmailSettings::default()
    }
}

pub async fn start_server(
    config: ServerConfig,
    customize: impl FnOnce(&mut ah_rest_server::state::AppState),
) -> (String, tokio::task::JoinHandle<()>) {
    let mut state = DefaultServerDependencies::new(config.clone())
        .await
        .expect("server dependencies")
        .into_state();
    customize(&mut state);
    serve_state(config, state).await
}

/// Serve `state` through the production router on a loopback port; returns
/// the base URL and the serving task.
pub async fn serve_state(
    config: ServerConfig,
    state: ah_rest_server::state::AppState,
) -> (String, tokio::task::JoinHandle<()>) {
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    (base, serve)
}

pub fn base_config() -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    }
}

// ---------------------------------------------------------------------------
// Signed deliveries
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct Delivery {
    pub key_id: String,
    pub secret: String,
    pub ts: i64,
    pub nonce: String,
    pub envelope_to: Vec<String>,
    pub envelope_from: String,
    pub received_at: String,
    pub body: Vec<u8>,
    pub content_type: String,
}

impl Delivery {
    pub fn new(body: impl Into<Vec<u8>>) -> Self {
        Self {
            key_id: KEY_ID.to_string(),
            secret: SECRET.to_string(),
            ts: chrono::Utc::now().timestamp(),
            nonce: fresh_nonce(),
            envelope_to: vec![LOGIN_RCPT.to_string()],
            envelope_from: "forwarder@gmail.com".to_string(),
            received_at: "2026-10-15T12:00:00Z".to_string(),
            body: body.into(),
            content_type: "message/rfc822".to_string(),
        }
    }

    pub fn signature_header(&self) -> String {
        let ts = self.ts.to_string();
        let body_hash = body_sha256_hex(&self.body);
        let signed = SignedRequest {
            method: "POST",
            path: INBOUND_MESSAGES_PATH,
            timestamp: &ts,
            nonce: &self.nonce,
            envelope_from: &self.envelope_from,
            received_at: &self.received_at,
            envelope_to: &self.envelope_to,
            body_sha256_hex: &body_hash,
        };
        let sig = compute_signature(self.secret.as_bytes(), &signed.canonical_string());
        format_signature_header(&self.key_id, &ts, &self.nonce, &sig)
    }

    /// The request without the signature header.
    pub fn unsigned_request(&self, endpoint: &Endpoint) -> reqwest::RequestBuilder {
        let mut request = endpoint
            .client
            .post(format!("{}{INBOUND_MESSAGES_PATH}", endpoint.base))
            .header("content-type", &self.content_type)
            .header("x-ah-envelope-from", &self.envelope_from)
            .header("x-ah-received-at", &self.received_at);
        for rcpt in &self.envelope_to {
            request = request.header("x-ah-envelope-to", rcpt);
        }
        request.body(self.body.clone())
    }

    pub async fn send(&self, endpoint: &Endpoint) -> Reply {
        let request = self
            .unsigned_request(endpoint)
            .header("x-ah-signature", self.signature_header());
        Reply::from_response(request.send().await.expect("request")).await
    }
}

pub struct Reply {
    pub status: StatusCode,
    pub retry_after: Option<String>,
    pub body: serde_json::Value,
}

impl Reply {
    pub async fn from_response(response: reqwest::Response) -> Self {
        let status = response.status();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = response.json().await.unwrap_or(serde_json::Value::Null);
        Self {
            status,
            retry_after,
            body,
        }
    }
}

pub fn fresh_nonce() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

// ---------------------------------------------------------------------------
// Email Channel installs and dispatch records
// ---------------------------------------------------------------------------

/// An Email Channel install whose bot mailbox is the agent mailbox `mailbox`.
/// Its transport is the inbound message API, so no IMAP poll loop starts.
pub async fn seed_email_install(state: &ah_rest_server::state::AppState, mailbox: &str) {
    let channel = state
        .channel_store
        .create(
            &TenantContext::default(),
            &CreateChannelParams {
                channel_type: EMAIL_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some("placeholder".to_string()),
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
        .expect("create channel");
    state
        .chat_org_installs
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: EMAIL_CHANNEL_TYPE.to_string(),
            platform_org_id: mailbox.to_string(),
            platform_base_url: None,
            access_token_enc: b"placeholder".to_vec(),
            org_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "bot_email_address": mailbox,
                "transport": "inbound-api",
            })),
            enterprise_id: None,
        })
        .await
        .expect("create email install");
}

/// Every dispatch record in the audit log, oldest first.
pub async fn dispatch_records(db: &Database) -> Vec<AuditEventRecord> {
    let tenant = TenantContext::default();
    let mut records = AuditEventStore::new(db.pool(), &tenant)
        .list(&AuditEventFilter {
            event_type: Some(AuditEventType::Other(
                INBOUND_EMAIL_DISPATCH_EVENT.to_string(),
            )),
            ..AuditEventFilter::default()
        })
        .await
        .expect("list audit events");
    // Ids grow with insertion; timestamps only have second resolution.
    records.sort_by_key(|r| r.id.0);
    records
}

pub async fn wait_for_records(db: &Database, count: usize) -> Vec<AuditEventRecord> {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let records = dispatch_records(db).await;
        if records.len() >= count {
            return records;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "expected {count} dispatch records, found {}",
            records.len()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// The outcome code of a record (`delivered`, a drop reason, `handler_failed`).
pub fn outcome(record: &AuditEventRecord) -> &str {
    record.reason.as_deref().unwrap_or_default()
}

pub fn details(record: &AuditEventRecord) -> &serde_json::Value {
    record.details.as_ref().expect("details")
}

/// A record carries metadata only: none of `secrets` appears anywhere in it.
pub fn assert_metadata_only(record: &AuditEventRecord, secrets: &[&str]) {
    let text = format!(
        "{} {} {}",
        record.path,
        record.reason.as_deref().unwrap_or_default(),
        details(record)
    );
    for secret in secrets {
        assert!(
            !text.to_ascii_lowercase().contains(&secret.to_ascii_lowercase()),
            "audit record leaks {secret:?}: {text}"
        );
    }
}
