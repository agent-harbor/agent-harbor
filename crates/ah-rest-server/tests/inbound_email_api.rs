// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Inbound Email M2: the provider-neutral inbound message API
//! (`POST /api/v1/inbound-email/messages`, `specs/Communication-Channels.md`
//! § "The inbound message API").
//!
//! Every test drives the endpoint through the real server: the production
//! router and middleware stack bound to a loopback port, real HTTP from
//! `reqwest` (and, for a chunked upload, a raw TCP client), the real request
//! verification, the real replay store over the server's SQLite database, the
//! real DKIM / DMARC verifier (`cfdkim`) and the real in-process dispatch
//! queue, whose receiving end the test holds in place of the M3 dispatcher.
//!
//! # Mocks
//!
//! One, justified: **DNS** is answered by `FixtureDns`, an implementation of
//! the verifier's own TXT-lookup seam (`cfdkim::dns::Lookup`) serving fixture
//! DKIM key and DMARC policy records. Real DNS would make the tests depend on
//! the network and on third-party zones we cannot publish test keys in. The
//! fixture maps unknown names to the same error the production resolver
//! returns for NXDOMAIN, can simulate a transient resolver failure, and records
//! every query so a test can prove a refused request never reached sender
//! verification. The DKIM signatures themselves are real: messages are signed
//! with a fixed Ed25519 test key (RFC 8463) by `cfdkim`'s signer.
//!
//! One test (`test_inbound_message_api_store_unavailable_is_retryable`) also
//! injects a replay store whose claims fail, because a real database outage
//! cannot be produced on demand; it asserts the `503` contract only.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ah_bot_manager::{
    DmarcVerdict, InboundMailAuthenticator, MailAuthVerdict, UnauthenticatedReason,
};
use ah_config_types::inbound_email::InboundEmailConfig;
use ah_credentials::inbound_address::AddressTemplate;
use ah_local_db::NonceClaim;
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::inbound_email::envelope::RecipientRoute;
use ah_rest_server::inbound_email::keyring::InboundEmailKeyring;
use ah_rest_server::inbound_email::nonce::{DbInboundNonceStore, InboundNonceStore};
use ah_rest_server::inbound_email::signature::{
    SignedRequest, body_sha256_hex, compute_signature, format_signature_header,
};
use ah_rest_server::inbound_email::sink::{
    AcceptedInboundMessage, InboundMessageQueue, InboundMessageReceiver,
};
use ah_rest_server::inbound_email::{INBOUND_MESSAGES_PATH, InboundEmailApi, InboundEmailSettings};
use base64::Engine as _;
use cfdkim::DKIMError;
use cfdkim::DkimPrivateKey;
use futures::future::BoxFuture;
use reqwest::StatusCode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const KEY_ID: &str = "cf-worker-2026";
const SECRET: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a6978";
const REVOKED_KEY_ID: &str = "cf-worker-2025";
const REVOKED_SECRET: &str = "revoked-secret-revoked-secret-revoked-secret";
const MAIL_DOMAIN: &str = "mail.agent-harbor.com";
const LOGIN_RCPT: &str = "alice.login-0123456789abcdefghijklmnoo@mail.agent-harbor.com";
const MANAGER_RCPT: &str = "alice.manager@mail.agent-harbor.com";
const DKIM_SELECTOR: &str = "ahtest";
const DKIM_SEED: [u8; 32] = [7u8; 32];

// ---------------------------------------------------------------------------
// Test log
// ---------------------------------------------------------------------------

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-rest-inbound-email-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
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
struct FixtureDns {
    records: Mutex<HashMap<String, Vec<String>>>,
    failing: Mutex<HashSet<String>>,
    queries: Mutex<Vec<String>>,
}

impl FixtureDns {
    fn publish(&self, name: &str, record: &str) {
        self.records.lock().unwrap().insert(name.to_string(), vec![record.to_string()]);
    }

    fn fail(&self, name: &str, failing: bool) {
        let mut set = self.failing.lock().unwrap();
        if failing {
            set.insert(name.to_string());
        } else {
            set.remove(name);
        }
    }

    fn queries(&self) -> Vec<String> {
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

fn dkim_signing_key() -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&DKIM_SEED)
}

/// The `v=DKIM1` TXT record publishing the fixture key (RFC 8463 §4).
fn dkim_key_record() -> String {
    let public = dkim_signing_key().verifying_key().to_bytes();
    format!(
        "v=DKIM1; k=ed25519; p={}",
        base64::engine::general_purpose::STANDARD.encode(public)
    )
}

fn unsigned_message(from: &str, subject: &str, body: &str) -> String {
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
fn dkim_signed_message(from: &str, signing_domain: &str, body: &str) -> String {
    let raw = unsigned_message(from, "Sign in to Claude", body);
    let parsed = mailparse::parse_mail(raw.as_bytes()).expect("parse before signing");
    let logger = slog::Logger::root(slog::Discard, slog::o!());
    let signer = cfdkim::SignerBuilder::new()
        .with_signed_headers(&["from", "to", "subject", "date", "message-id"])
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

// ---------------------------------------------------------------------------
// Server fixture
// ---------------------------------------------------------------------------

struct Fixture {
    base: String,
    client: reqwest::Client,
    receiver: InboundMessageReceiver,
    dns: Arc<FixtureDns>,
    _serve: tokio::task::JoinHandle<()>,
}

fn keyring() -> InboundEmailKeyring {
    InboundEmailKeyring::empty()
        .with_key(KEY_ID, SECRET)
        .with_key(REVOKED_KEY_ID, REVOKED_SECRET)
        .with_revoked(REVOKED_KEY_ID)
}

fn settings(max_message_bytes: usize) -> InboundEmailSettings {
    InboundEmailSettings {
        max_message_bytes,
        signature_window_secs: 300,
        address_template: Some(AddressTemplate::for_mail_domain(MAIL_DOMAIN).expect("template")),
    }
}

async fn start_server(
    config: ServerConfig,
    customize: impl FnOnce(&mut ah_rest_server::state::AppState),
) -> (String, tokio::task::JoinHandle<()>) {
    let mut state = DefaultServerDependencies::new(config.clone())
        .await
        .expect("server dependencies")
        .into_state();
    customize(&mut state);
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    (base, serve)
}

fn base_config() -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    }
}

/// A server whose inbound message API uses the fixture keyring, fixture DNS
/// and a queue of `queue_capacity`; `nonces` overrides the database store.
async fn start(
    max_message_bytes: usize,
    queue_capacity: usize,
    nonces: Option<Arc<dyn InboundNonceStore>>,
) -> Fixture {
    let dns = Arc::new(FixtureDns::default());
    let (queue, receiver) = InboundMessageQueue::new(queue_capacity);
    let dns_for_state = Arc::clone(&dns);
    let (base, serve) = start_server(base_config(), move |state| {
        let nonces =
            nonces.unwrap_or_else(|| Arc::new(DbInboundNonceStore::new(Arc::clone(&state.db))));
        state.inbound_email = Arc::new(InboundEmailApi::new(
            settings(max_message_bytes),
            keyring(),
            nonces,
            InboundMailAuthenticator::new(dns_for_state),
            Arc::new(queue),
        ));
    })
    .await;
    Fixture {
        base,
        client: reqwest::Client::new(),
        receiver,
        dns,
        _serve: serve,
    }
}

// ---------------------------------------------------------------------------
// Signed deliveries
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Delivery {
    key_id: String,
    secret: String,
    ts: i64,
    nonce: String,
    envelope_to: Vec<String>,
    envelope_from: String,
    received_at: String,
    body: Vec<u8>,
    content_type: String,
}

impl Delivery {
    fn new(body: impl Into<Vec<u8>>) -> Self {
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

    fn signature_header(&self) -> String {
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
    fn unsigned_request(&self, fx: &Fixture) -> reqwest::RequestBuilder {
        let mut request = fx
            .client
            .post(format!("{}{INBOUND_MESSAGES_PATH}", fx.base))
            .header("content-type", &self.content_type)
            .header("x-ah-envelope-from", &self.envelope_from)
            .header("x-ah-received-at", &self.received_at);
        for rcpt in &self.envelope_to {
            request = request.header("x-ah-envelope-to", rcpt);
        }
        request.body(self.body.clone())
    }

    async fn send(&self, fx: &Fixture) -> Reply {
        let request = self.unsigned_request(fx).header("x-ah-signature", self.signature_header());
        Reply::from_response(request.send().await.expect("request")).await
    }
}

struct Reply {
    status: StatusCode,
    retry_after: Option<String>,
    body: serde_json::Value,
}

impl Reply {
    async fn from_response(response: reqwest::Response) -> Self {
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

fn fresh_nonce() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn take_all(receiver: &mut InboundMessageReceiver) -> Vec<AcceptedInboundMessage> {
    std::iter::from_fn(|| receiver.try_recv()).collect()
}

fn unauthenticated_reason(message: &AcceptedInboundMessage) -> Option<UnauthenticatedReason> {
    match &message.authentication.verdict {
        MailAuthVerdict::Unauthenticated { reason, .. } => Some(*reason),
        MailAuthVerdict::Authenticated { .. } => None,
    }
}

// ---------------------------------------------------------------------------
// Verification tests (milestone M2)
// ---------------------------------------------------------------------------

/// Correctly signed requests are accepted; a bad signature, an unknown or
/// revoked key, a stale timestamp and a replayed nonce are refused `401`
/// without the message being processed: nothing reaches the dispatch seam,
/// sender verification never runs (no DNS query), and a refused request does
/// not consume its nonce.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_inbound_message_api_authentication() {
    let mut log = TestLog::new("authentication");
    let mut fx = start(1024 * 1024, 16, None).await;
    let body = unsigned_message("alice@example.com", "hello", "first");

    // Refusals first, so the DNS query log proves none of them was processed.
    let good = Delivery::new(body.clone());

    let mut bad_sig = good.clone();
    bad_sig.secret = "wrong-secret-wrong-secret-wrong-secret".to_string();
    let reply = bad_sig.send(&fx).await;
    log.record(format!("bad signature: {} {}", reply.status, reply.body));
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(reply.body["error"], "unauthorized");

    let mut unknown = Delivery::new(body.clone());
    unknown.key_id = "never-configured".to_string();
    assert_eq!(unknown.send(&fx).await.status, StatusCode::UNAUTHORIZED);

    let mut revoked = Delivery::new(body.clone());
    revoked.key_id = REVOKED_KEY_ID.to_string();
    revoked.secret = REVOKED_SECRET.to_string();
    let reply = revoked.send(&fx).await;
    log.record(format!("revoked key: {}", reply.status));
    assert_eq!(
        reply.status,
        StatusCode::UNAUTHORIZED,
        "a revoked key is refused even though its secret is still configured"
    );

    let mut stale = Delivery::new(body.clone());
    stale.ts -= 301;
    assert_eq!(
        stale.send(&fx).await.status,
        StatusCode::UNAUTHORIZED,
        "a timestamp older than the window is refused"
    );
    let mut future = Delivery::new(body.clone());
    future.ts += 301;
    assert_eq!(
        future.send(&fx).await.status,
        StatusCode::UNAUTHORIZED,
        "a timestamp beyond the window is refused"
    );

    let missing = good.unsigned_request(&fx).send().await.expect("request");
    assert_eq!(
        missing.status(),
        StatusCode::UNAUTHORIZED,
        "a request without a signature is refused"
    );

    assert!(
        take_all(&mut fx.receiver).is_empty(),
        "no refused request reached the dispatch seam"
    );
    assert!(
        fx.dns.queries().is_empty(),
        "no refused request reached sender verification: {:?}",
        fx.dns.queries()
    );

    // The bad-signature request used `good`'s nonce; refusing it must not
    // have consumed the nonce, so the genuine request is accepted.
    let reply = good.send(&fx).await;
    log.record(format!("good: {} {}", reply.status, reply.body));
    assert_eq!(reply.status, StatusCode::ACCEPTED);
    assert_eq!(reply.body["status"], "accepted");
    let delivered = take_all(&mut fx.receiver);
    assert_eq!(delivered.len(), 1);
    let message = &delivered[0];
    assert_eq!(
        message.raw.as_ref(),
        body.as_bytes(),
        "the message is delivered byte-for-byte"
    );
    assert_eq!(message.adapter_key_id, KEY_ID);
    assert_eq!(message.nonce, good.nonce);
    assert_eq!(
        message.envelope_from.as_deref(),
        Some("forwarder@gmail.com")
    );
    assert_eq!(
        message.received_at.to_rfc3339(),
        "2026-10-15T12:00:00+00:00"
    );

    // Replayed nonce: the same nonce on different content, correctly signed.
    let mut replay = good.clone();
    replay.body = unsigned_message("alice@example.com", "hello", "second").into_bytes();
    replay.ts = chrono::Utc::now().timestamp();
    let reply = replay.send(&fx).await;
    log.record(format!("replayed nonce: {}", reply.status));
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    // Same nonce, same content, different recipients: also a different
    // request, also refused.
    let mut rerouted = good.clone();
    rerouted.envelope_to = vec![MANAGER_RCPT.to_string()];
    assert_eq!(rerouted.send(&fx).await.status, StatusCode::UNAUTHORIZED);
    assert!(
        take_all(&mut fx.receiver).is_empty(),
        "replays reached nothing"
    );

    // A fresh nonce on the same content is a new delivery.
    let fresh = Delivery::new(body.clone());
    assert_eq!(fresh.send(&fx).await.status, StatusCode::ACCEPTED);
    assert_eq!(take_all(&mut fx.receiver).len(), 1);
}

/// A message with a valid DKIM signature is delivered authenticated; a body
/// altered after signing or an unsigned message is delivered unauthenticated,
/// and dropped when the From domain's DMARC policy is `p=reject`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_inbound_message_api_dkim() {
    let mut log = TestLog::new("dkim");
    let mut fx = start(1024 * 1024, 16, None).await;
    fx.dns.publish(
        &format!("{DKIM_SELECTOR}._domainkey.example.com"),
        &dkim_key_record(),
    );
    fx.dns.publish(
        &format!("{DKIM_SELECTOR}._domainkey.strict.example"),
        &dkim_key_record(),
    );
    fx.dns.publish("_dmarc.strict.example", "v=DMARC1; p=reject");

    // 1. Valid, aligned signature.
    let signed = dkim_signed_message(
        "login@example.com",
        "example.com",
        "https://claude.ai/magic-link#x",
    );
    let reply = Delivery::new(signed.clone()).send(&fx).await;
    log.record(format!("signed: {} {}", reply.status, reply.body));
    assert_eq!(reply.status, StatusCode::ACCEPTED);
    let delivered = take_all(&mut fx.receiver);
    assert_eq!(delivered.len(), 1);
    log.record(format!("signed verdict: {:?}", delivered[0].authentication));
    assert_eq!(delivered[0].authenticated_domain(), Some("example.com"));

    // A signature by a parent domain of the From domain is aligned (relaxed).
    let parent = dkim_signed_message("login@mail.example.com", "example.com", "parent");
    assert_eq!(
        Delivery::new(parent).send(&fx).await.status,
        StatusCode::ACCEPTED
    );
    let delivered = take_all(&mut fx.receiver);
    assert_eq!(
        delivered[0].authenticated_domain(),
        Some("mail.example.com")
    );

    // 2. The body altered after signing: the signature fails. No DMARC record
    //    for example.com, so the message is delivered, unauthenticated.
    let tampered = signed.replace("magic-link#x", "magic-link#evil");
    assert_ne!(tampered, signed);
    let reply = Delivery::new(tampered).send(&fx).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED);
    let delivered = take_all(&mut fx.receiver);
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].authenticated_domain(), None);
    assert_eq!(
        unauthenticated_reason(&delivered[0]),
        Some(UnauthenticatedReason::AlignedDkimFailed)
    );

    // 3. Unsigned: delivered, unauthenticated.
    let reply = Delivery::new(unsigned_message("login@example.com", "s", "b")).send(&fx).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED);
    let delivered = take_all(&mut fx.receiver);
    assert_eq!(
        unauthenticated_reason(&delivered[0]),
        Some(UnauthenticatedReason::NoDkimSignature)
    );

    // 4. A valid signature by an unrelated domain does not authenticate the
    //    From domain (DMARC identifier alignment).
    let unaligned = dkim_signed_message("login@example.com", "strict.example", "x");
    assert_eq!(
        Delivery::new(unaligned).send(&fx).await.status,
        StatusCode::ACCEPTED
    );
    let delivered = take_all(&mut fx.receiver);
    assert_eq!(
        unauthenticated_reason(&delivered[0]),
        Some(UnauthenticatedReason::NoAlignedDkimSignature)
    );

    // 5. p=reject: a valid signature passes; a tampered or unsigned message is
    //    acknowledged (retrying cannot help) but dropped.
    let strict = dkim_signed_message("login@strict.example", "strict.example", "ok");
    assert_eq!(
        Delivery::new(strict.clone()).send(&fx).await.status,
        StatusCode::ACCEPTED
    );
    let delivered = take_all(&mut fx.receiver);
    assert_eq!(delivered[0].authenticated_domain(), Some("strict.example"));
    assert!(matches!(
        delivered[0]
            .authentication
            .dmarc_policy
            .as_ref()
            .map(|p| p.record_domain.as_str()),
        Some("strict.example")
    ));

    let reply = Delivery::new(strict.replace("\r\nok\r\n", "\r\nforged\r\n")).send(&fx).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED);
    let reply2 = Delivery::new(unsigned_message("login@strict.example", "s", "b"))
        .send(&fx)
        .await;
    assert_eq!(reply2.status, StatusCode::ACCEPTED);
    // A subdomain inherits the policy through the tree walk.
    let reply3 = Delivery::new(unsigned_message("login@sub.strict.example", "s", "b"))
        .send(&fx)
        .await;
    assert_eq!(reply3.status, StatusCode::ACCEPTED);
    assert!(
        take_all(&mut fx.receiver).is_empty(),
        "p=reject drops unauthenticated mail"
    );
    assert!(fx.dns.queries().contains(&"_dmarc.sub.strict.example".to_string()));
    assert!(fx.dns.queries().contains(&"_dmarc.strict.example".to_string()));

    // 6. p=quarantine: delivered unauthenticated, carrying the disposition.
    fx.dns.publish("_dmarc.quarantine.example", "v=DMARC1; p=quarantine");
    let reply = Delivery::new(unsigned_message("login@quarantine.example", "s", "b"))
        .send(&fx)
        .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED);
    let delivered = take_all(&mut fx.receiver);
    assert!(matches!(
        delivered[0].authentication.verdict,
        MailAuthVerdict::Unauthenticated {
            disposition: DmarcVerdict::Quarantine,
            ..
        }
    ));

    // 7. Two From addresses never authenticate.
    let two_from = signed.replacen(
        "From: Sender <login@example.com>",
        "From: login@example.com, x@evil.example",
        1,
    );
    assert_eq!(
        Delivery::new(two_from).send(&fx).await.status,
        StatusCode::ACCEPTED
    );
    let delivered = take_all(&mut fx.receiver);
    assert_eq!(
        unauthenticated_reason(&delivered[0]),
        Some(UnauthenticatedReason::NoSingleFromDomain)
    );
}

// ---------------------------------------------------------------------------
// Edge tests
// ---------------------------------------------------------------------------

fn disposition(message: &AcceptedInboundMessage) -> Option<DmarcVerdict> {
    match &message.authentication.verdict {
        MailAuthVerdict::Unauthenticated { disposition, .. } => Some(*disposition),
        MailAuthVerdict::Authenticated { .. } => None,
    }
}

/// The edges of DMARC identifier alignment without a public-suffix list: a
/// subdomain signer never authenticates its parent (but such mail is not
/// dropped on a guess), `adkim=s` is honoured from a parent's record, a
/// failed policy lookup aligns strictly, a revoked DKIM key is a permanent
/// failure rather than a retry loop, and a message with more signatures than
/// are evaluated is not evaluated at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_inbound_message_api_dkim_alignment_edges() {
    let mut log = TestLog::new("dkim_alignment_edges");
    let mut fx = start(1024 * 1024, 16, None).await;
    for domain in [
        "mg.example.org",
        "strictalign.example",
        "example.net",
        "example.com",
    ] {
        fx.dns.publish(
            &format!("{DKIM_SELECTOR}._domainkey.{domain}"),
            &dkim_key_record(),
        );
    }
    fx.dns.publish("_dmarc.example.org", "v=DMARC1; p=reject");

    // 1. A valid signature by a subdomain of the From domain does not
    //    authenticate it: the subdomain may belong to someone else. A
    //    receiver with a public-suffix list might align it, so p=reject is
    //    lowered to quarantine instead of dropping the message.
    let child = dkim_signed_message("login@example.org", "mg.example.org", "child");
    assert_eq!(
        Delivery::new(child).send(&fx).await.status,
        StatusCode::ACCEPTED
    );
    let delivered = take_all(&mut fx.receiver);
    log.record(format!("child signer: {:?}", delivered[0].authentication));
    assert_eq!(delivered[0].authenticated_domain(), None);
    assert_eq!(
        unauthenticated_reason(&delivered[0]),
        Some(UnauthenticatedReason::NoAlignedDkimSignature)
    );
    assert_eq!(disposition(&delivered[0]), Some(DmarcVerdict::Quarantine));
    // The control: unsigned mail from the same p=reject domain is dropped.
    let unsigned = Delivery::new(unsigned_message("login@example.org", "s", "b"));
    assert_eq!(unsigned.send(&fx).await.status, StatusCode::ACCEPTED);
    assert!(take_all(&mut fx.receiver).is_empty());

    // 2. adkim=s published by the organizational domain applies to its
    //    subdomains: a parent signer is then not aligned.
    fx.dns.publish("_dmarc.strictalign.example", "v=DMARC1; p=none; adkim=s");
    let strict = dkim_signed_message("login@mail.strictalign.example", "strictalign.example", "s");
    assert_eq!(
        Delivery::new(strict).send(&fx).await.status,
        StatusCode::ACCEPTED
    );
    let delivered = take_all(&mut fx.receiver);
    assert_eq!(delivered[0].authenticated_domain(), None);
    assert_eq!(
        unauthenticated_reason(&delivered[0]),
        Some(UnauthenticatedReason::NoAlignedDkimSignature)
    );

    // 3. A transient failure looking up the policy aligns strictly (adkim=s
    //    cannot be ruled out) and drops nothing.
    fx.dns.fail("_dmarc.mail.example.net", true);
    let parent = dkim_signed_message("login@mail.example.net", "example.net", "p");
    assert_eq!(
        Delivery::new(parent.clone()).send(&fx).await.status,
        StatusCode::ACCEPTED
    );
    let delivered = take_all(&mut fx.receiver);
    assert_eq!(delivered[0].authenticated_domain(), None);
    assert_eq!(disposition(&delivered[0]), Some(DmarcVerdict::Pass));
    fx.dns.fail("_dmarc.mail.example.net", false);
    assert_eq!(
        Delivery::new(parent).send(&fx).await.status,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        take_all(&mut fx.receiver)[0].authenticated_domain(),
        Some("mail.example.net"),
        "once the policy lookup succeeds (no record) the parent signer aligns"
    );

    // 4. A revoked key (empty p=, RFC 6376 §3.6.1) is a permanent failure:
    //    the message is delivered unauthenticated, not answered 503 forever.
    fx.dns.publish(
        &format!("{DKIM_SELECTOR}._domainkey.revoked.example"),
        "v=DKIM1; k=ed25519; p=",
    );
    let revoked = dkim_signed_message("login@revoked.example", "revoked.example", "r");
    let reply = Delivery::new(revoked).send(&fx).await;
    log.record(format!("revoked DKIM key: {} {}", reply.status, reply.body));
    assert_eq!(reply.status, StatusCode::ACCEPTED);
    let delivered = take_all(&mut fx.receiver);
    assert_eq!(
        unauthenticated_reason(&delivered[0]),
        Some(UnauthenticatedReason::AlignedDkimFailed)
    );

    // 5. More DKIM-Signature fields than are evaluated: none is evaluated (no
    //    key lookup at all), even though one of them is valid.
    let valid = dkim_signed_message("login@example.com", "example.com", "many");
    let extra: String = (0..ah_bot_manager::adapters::email::authentication::MAX_DKIM_SIGNATURES)
        .map(|i| {
            format!(
                "DKIM-Signature: v=1; a=ed25519-sha256; d=example.com; s=flood{i}; \
                 h=from; bh=AAAA; b=AAAA\r\n"
            )
        })
        .collect();
    let queries_before = fx.dns.queries().len();
    assert_eq!(
        Delivery::new(format!("{extra}{valid}")).send(&fx).await.status,
        StatusCode::ACCEPTED
    );
    let delivered = take_all(&mut fx.receiver);
    assert_eq!(
        unauthenticated_reason(&delivered[0]),
        Some(UnauthenticatedReason::TooManyDkimSignatures)
    );
    assert!(
        fx.dns.queries()[queries_before..]
            .iter()
            .all(|name| !name.contains("._domainkey.")),
        "no DKIM key was fetched: {:?}",
        &fx.dns.queries()[queries_before..]
    );
}

/// A transient DNS failure while fetching the DKIM key is `503` with
/// `Retry-After`; the nonce is released, so the adapter's retry of the same
/// request is processed once DNS recovers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_inbound_message_api_dkim_tempfail_is_retryable() {
    let mut log = TestLog::new("dkim_tempfail");
    let mut fx = start(1024 * 1024, 16, None).await;
    let key_name = format!("{DKIM_SELECTOR}._domainkey.example.com");
    fx.dns.publish(&key_name, &dkim_key_record());
    fx.dns.fail(&key_name, true);

    let delivery = Delivery::new(dkim_signed_message("login@example.com", "example.com", "x"));
    let reply = delivery.send(&fx).await;
    log.record(format!(
        "tempfail: {} {:?} {}",
        reply.status, reply.retry_after, reply.body
    ));
    assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(reply.retry_after.as_deref(), Some("30"));
    assert!(take_all(&mut fx.receiver).is_empty());

    fx.dns.fail(&key_name, false);
    let reply = delivery.send(&fx).await;
    assert_eq!(
        reply.status,
        StatusCode::ACCEPTED,
        "the retry with the same nonce is processed"
    );
    assert_eq!(reply.body["status"], "accepted");
    let delivered = take_all(&mut fx.receiver);
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].authenticated_domain(), Some("example.com"));
}

/// Malformed requests are `400`: missing envelope recipient, wrong
/// Content-Type, malformed or repeated signature header, bad Received-At, a
/// list in one recipient header, an empty body.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_inbound_message_api_malformed_requests() {
    let mut log = TestLog::new("malformed");
    let mut fx = start(1024 * 1024, 16, None).await;
    let body = unsigned_message("alice@example.com", "s", "b");

    let mut no_rcpt = Delivery::new(body.clone());
    no_rcpt.envelope_to.clear();
    let reply = no_rcpt.send(&fx).await;
    log.record(format!("no recipient: {} {}", reply.status, reply.body));
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.body["error"], "malformed");

    let mut content_type = Delivery::new(body.clone());
    content_type.content_type = "text/plain".to_string();
    assert_eq!(content_type.send(&fx).await.status, StatusCode::BAD_REQUEST);
    // Parameters on the right media type are fine.
    let mut with_params = Delivery::new(body.clone());
    with_params.content_type = "Message/RFC822; charset=binary".to_string();
    assert_eq!(with_params.send(&fx).await.status, StatusCode::ACCEPTED);
    assert_eq!(take_all(&mut fx.receiver).len(), 1);

    let good = Delivery::new(body.clone());
    for header in [
        "keyid=cf-worker-2026, ts=1",
        "keyid=cf-worker-2026; ts=1; nonce=AAAAAAAAAAAAAAAA; sig=00",
        &format!(
            "keyid={KEY_ID}, ts=now, nonce={}, sig={}",
            good.nonce,
            "0".repeat(64)
        ),
        &format!("keyid={KEY_ID}, ts=1, nonce=short, sig={}", "0".repeat(64)),
    ] {
        let response = good
            .unsigned_request(&fx)
            .header("x-ah-signature", header)
            .send()
            .await
            .unwrap();
        log.record(format!("signature {header:?}: {}", response.status()));
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{header}");
    }
    let repeated = good
        .unsigned_request(&fx)
        .header("x-ah-signature", good.signature_header())
        .header("x-ah-signature", good.signature_header())
        .send()
        .await
        .unwrap();
    assert_eq!(repeated.status(), StatusCode::BAD_REQUEST);

    let mut received_at = Delivery::new(body.clone());
    received_at.received_at = "15 Oct 2026 12:00".to_string();
    assert_eq!(received_at.send(&fx).await.status, StatusCode::BAD_REQUEST);

    let mut list = Delivery::new(body.clone());
    list.envelope_to = vec![format!("{LOGIN_RCPT}, {MANAGER_RCPT}")];
    assert_eq!(list.send(&fx).await.status, StatusCode::BAD_REQUEST);

    let mut too_many = Delivery::new(body.clone());
    too_many.envelope_to = (0..51).map(|i| format!("r{i}@example.com")).collect();
    assert_eq!(too_many.send(&fx).await.status, StatusCode::BAD_REQUEST);

    let empty = Delivery::new(Vec::new());
    assert_eq!(empty.send(&fx).await.status, StatusCode::BAD_REQUEST);

    assert!(take_all(&mut fx.receiver).is_empty());
}

/// Bodies over the configured limit are `413`, whether the size is declared
/// (`Content-Length`) or only discovered while streaming (chunked).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_inbound_message_api_size_limit() {
    let mut log = TestLog::new("size_limit");
    let limit = 64 * 1024;
    let mut fx = start(limit, 16, None).await;

    let at_limit = {
        let mut message = unsigned_message("alice@example.com", "s", "");
        message.push_str(&"a".repeat(limit - message.len()));
        message
    };
    assert_eq!(at_limit.len(), limit);
    assert_eq!(
        Delivery::new(at_limit.clone()).send(&fx).await.status,
        StatusCode::ACCEPTED
    );
    assert_eq!(take_all(&mut fx.receiver).len(), 1);

    let over = format!("{at_limit}a");
    let reply = Delivery::new(over.clone()).send(&fx).await;
    log.record(format!("over: {} {}", reply.status, reply.body));
    assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(reply.body["max_message_bytes"], limit);

    // Chunked transfer: no Content-Length, so the limit is enforced while the
    // body streams in.
    let delivery = Delivery::new(over.clone());
    let addr = fx.base.trim_start_matches("http://").to_string();
    let mut stream = tokio::net::TcpStream::connect(&addr).await.expect("connect");
    let mut head = format!(
        "POST {INBOUND_MESSAGES_PATH} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: message/rfc822\r\n\
         Transfer-Encoding: chunked\r\nConnection: close\r\nX-AH-Received-At: {}\r\n\
         X-AH-Envelope-From: {}\r\nX-AH-Signature: {}\r\n",
        delivery.received_at,
        delivery.envelope_from,
        delivery.signature_header()
    );
    for rcpt in &delivery.envelope_to {
        head.push_str(&format!("X-AH-Envelope-To: {rcpt}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    for chunk in over.as_bytes().chunks(8 * 1024) {
        let frame = [format!("{:x}\r\n", chunk.len()).as_bytes(), chunk, b"\r\n"].concat();
        if stream.write_all(&frame).await.is_err() {
            break; // the server may answer and close before the upload ends
        }
    }
    let _ = stream.write_all(b"0\r\n\r\n").await;
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response).await;
    let response = String::from_utf8_lossy(&response);
    log.record(format!(
        "chunked: {}",
        response.lines().next().unwrap_or("")
    ));
    assert!(
        response.starts_with("HTTP/1.1 413"),
        "{}",
        response.lines().next().unwrap_or("")
    );
    assert!(take_all(&mut fx.receiver).is_empty());
}

/// Retries are deduplicated by nonce: an identical retry, and a retry re-signed
/// with a new timestamp, are acknowledged `202 duplicate` without
/// reprocessing. A delivery refused `503` (full dispatch queue) releases its
/// nonce, and the retry is accepted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_inbound_message_api_retry_dedup() {
    let mut log = TestLog::new("retry_dedup");
    let mut fx = start(1024 * 1024, 1, None).await;

    let first = Delivery::new(unsigned_message("alice@example.com", "s", "one"));
    assert_eq!(first.send(&fx).await.body["status"], "accepted");

    let reply = first.send(&fx).await;
    log.record(format!("identical retry: {} {}", reply.status, reply.body));
    assert_eq!(reply.status, StatusCode::ACCEPTED);
    assert_eq!(reply.body["status"], "duplicate");

    let mut resigned = first.clone();
    resigned.ts += 7;
    let reply = resigned.send(&fx).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED);
    assert_eq!(
        reply.body["status"], "duplicate",
        "re-signing a retry does not make it a new delivery"
    );

    // The queue (capacity 1) still holds `first`: a second message is 503.
    let second = Delivery::new(unsigned_message("alice@example.com", "s", "two"));
    let reply = second.send(&fx).await;
    log.record(format!(
        "queue full: {} {:?}",
        reply.status, reply.retry_after
    ));
    assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(reply.retry_after.is_some());

    let delivered = take_all(&mut fx.receiver);
    assert_eq!(delivered.len(), 1, "duplicates were not reprocessed");
    assert_eq!(delivered[0].nonce, first.nonce);

    let reply = second.send(&fx).await;
    assert_eq!(
        reply.body["status"], "accepted",
        "the 503 released the nonce"
    );
    let delivered = take_all(&mut fx.receiver);
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].nonce, second.nonce);
}

/// A replay store that cannot be reached is a retryable `503`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_inbound_message_api_store_unavailable_is_retryable() {
    struct FailingStore;
    #[async_trait::async_trait]
    impl InboundNonceStore for FailingStore {
        async fn claim(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: i64,
            _: i64,
        ) -> Result<NonceClaim, String> {
            Err("database unavailable".to_string())
        }
        async fn mark_accepted(&self, _: &str, _: &str) -> Result<(), String> {
            Err("database unavailable".to_string())
        }
        async fn release(&self, _: &str, _: &str) -> Result<(), String> {
            Err("database unavailable".to_string())
        }
    }
    let _log = TestLog::new("store_unavailable");
    let mut fx = start(1024 * 1024, 4, Some(Arc::new(FailingStore))).await;
    let reply = Delivery::new(unsigned_message("alice@example.com", "s", "b")).send(&fx).await;
    assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(reply.retry_after.as_deref(), Some("30"));
    assert!(take_all(&mut fx.receiver).is_empty());
}

/// Several envelope recipients reach the seam in the order received, each
/// routed through the address model.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_inbound_message_api_multiple_recipients() {
    let mut log = TestLog::new("multiple_recipients");
    let mut fx = start(1024 * 1024, 4, None).await;
    let mut delivery = Delivery::new(unsigned_message("alice@example.com", "s", "b"));
    delivery.envelope_to = vec![
        MANAGER_RCPT.to_string(),
        LOGIN_RCPT.to_ascii_uppercase(),
        "alice.login@mail.agent-harbor.com".to_string(),
        "someone@gmail.com".to_string(),
    ];
    delivery.envelope_from = String::new();
    assert_eq!(delivery.send(&fx).await.status, StatusCode::ACCEPTED);
    let delivered = take_all(&mut fx.receiver);
    let message = &delivered[0];
    log.record(format!("routes: {:?}", message.envelope_to));
    let addresses: Vec<&str> = message.envelope_to.iter().map(|r| r.address.as_str()).collect();
    assert_eq!(
        addresses,
        delivery.envelope_to.iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert!(
        matches!(&message.envelope_to[0].route, RecipientRoute::Mailbox(p) if p.purpose_name() == "manager" && p.slug.as_ref().map(|s| s.as_str()) == Some("alice"))
    );
    match &message.envelope_to[1].route {
        RecipientRoute::Mailbox(p) => {
            assert_eq!(p.purpose_name(), "login");
            assert_eq!(
                p.token().map(|t| t.as_str()),
                Some("0123456789abcdefghijklmnoo")
            );
        }
        other => panic!("login recipient routed as {other:?}"),
    }
    assert!(
        matches!(message.envelope_to[2].route, RecipientRoute::Invalid(_)),
        "login without a token"
    );
    assert_eq!(message.envelope_to[3].route, RecipientRoute::ForeignDomain);
    assert_eq!(
        message.envelope_from, None,
        "an empty envelope sender is the null reverse-path"
    );

    // The null reverse-path spelled "<>" is signed as sent and delivered as
    // no sender.
    let mut bracketed = Delivery::new(unsigned_message("alice@example.com", "s", "b"));
    bracketed.envelope_from = "<>".to_string();
    assert_eq!(bracketed.send(&fx).await.status, StatusCode::ACCEPTED);
    let delivered = take_all(&mut fx.receiver);
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].envelope_from, None);
}

/// The published test vector of `specs/Communication-Channels.md`: fixed key
/// and inputs give the documented canonical string, signature and request
/// digest. The expected values were computed independently (Python `hmac` /
/// `hashlib`), so this pins the wire format the Cloudflare Worker implements.
#[test]
fn test_inbound_message_api_signing_string_vector() {
    let body = b"From: Alice <alice@example.com>\r\nTo: alice@example.com\r\nSubject: Test vector\r\n\r\nHello.\r\n";
    let body_hash = body_sha256_hex(body);
    assert_eq!(
        body_hash,
        "379d259df14389ab11096caf74595f3f54c750a31e3395b5a88cb42a9cba2032"
    );
    let envelope_to = vec![LOGIN_RCPT.to_string(), MANAGER_RCPT.to_string()];
    let request = SignedRequest {
        method: "POST",
        path: "/api/v1/inbound-email/messages",
        timestamp: "1792065600",
        nonce: "6f0d3c1e9a8b4f27b5d1c0e2a3f49876",
        envelope_from: "forwarder@example.com",
        received_at: "2026-10-15T12:00:00Z",
        envelope_to: &envelope_to,
        body_sha256_hex: &body_hash,
    };
    assert_eq!(
        request.canonical_string(),
        "AH-INBOUND-EMAIL-V1\nPOST\n/api/v1/inbound-email/messages\n1792065600\n\
         6f0d3c1e9a8b4f27b5d1c0e2a3f49876\nforwarder@example.com\n2026-10-15T12:00:00Z\n2\n\
         alice.login-0123456789abcdefghijklmnoo@mail.agent-harbor.com\n\
         alice.manager@mail.agent-harbor.com\n\
         379d259df14389ab11096caf74595f3f54c750a31e3395b5a88cb42a9cba2032"
    );
    let sig = compute_signature(
        b"ah-inbound-email-test-vector-key-0001",
        &request.canonical_string(),
    );
    assert_eq!(
        hex::encode(sig),
        "b06684f85e7f29c832f372c8160efbb0f6c2ecc8fc8331592c947cd8ebdc8bf1"
    );
    assert_eq!(
        format_signature_header("vector", "1792065600", request.nonce, &sig),
        "keyid=vector, ts=1792065600, nonce=6f0d3c1e9a8b4f27b5d1c0e2a3f49876, \
         sig=b06684f85e7f29c832f372c8160efbb0f6c2ecc8fc8331592c947cd8ebdc8bf1"
    );
    assert_eq!(
        request.request_digest(),
        "e522e18c71e188b2848655963ecb4103ced9cee95fc07dab72289a85b8293bd5"
    );
}

/// The production wiring: keys come from the runtime-secret environment values
/// and limits from the `[inbound-email]` section, through
/// `DefaultServerDependencies` (no test override of the API).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_inbound_message_api_config_from_env() {
    let mut log = TestLog::new("config_from_env");
    let config = ServerConfig {
        inbound_email: InboundEmailConfig {
            mail_domain: Some(MAIL_DOMAIN.to_string()),
            max_message_bytes: Some(64 * 1024),
            ..InboundEmailConfig::default()
        },
        ..base_config()
    }
    .with_inbound_email_env(
        Some(&format!(
            "{KEY_ID}={SECRET}, {REVOKED_KEY_ID}={REVOKED_SECRET}"
        )),
        Some(REVOKED_KEY_ID),
    )
    .expect("keys parse");
    log.record(format!("keys: {:?}", config.inbound_email_keys));
    assert!(
        !format!("{config:?}").contains(SECRET),
        "Debug never prints a secret"
    );

    let (base, _serve) = start_server(config, |_| {}).await;
    let fx = Fixture {
        base,
        client: reqwest::Client::new(),
        receiver: InboundMessageQueue::new(1).1,
        dns: Arc::new(FixtureDns::default()),
        _serve: tokio::spawn(async {}),
    };
    // A valid key and an oversized body: the configured 64 KiB limit applies
    // (checked before sender verification, so no DNS is involved).
    let big = Delivery::new(vec![b'a'; 64 * 1024 + 1]);
    assert_eq!(big.send(&fx).await.status, StatusCode::PAYLOAD_TOO_LARGE);
    let mut revoked = Delivery::new(b"From: a@example.com\r\n\r\nb".to_vec());
    revoked.key_id = REVOKED_KEY_ID.to_string();
    revoked.secret = REVOKED_SECRET.to_string();
    assert_eq!(revoked.send(&fx).await.status, StatusCode::UNAUTHORIZED);
    let mut wrong = Delivery::new(b"From: a@example.com\r\n\r\nb".to_vec());
    wrong.secret = REVOKED_SECRET.to_string();
    assert_eq!(wrong.send(&fx).await.status, StatusCode::UNAUTHORIZED);

    assert!(
        ServerConfig::default().with_inbound_email_env(Some("broken"), None).is_err(),
        "a malformed key variable is a startup error"
    );
}
