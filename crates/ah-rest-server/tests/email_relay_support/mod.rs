// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared fixtures of the Email Channel's per-install relay-webhook tests
//! (`POST /api/v1/chat/email/relay-webhook/{secret}`; `email_m3.rs`,
//! `email_relay_mailgun_shares.rs`): relay installs seeded through the real
//! install store, requests signed as SendGrid, Mailgun and Postmark sign them,
//! DKIM-signed fixture messages, and a recording agent.
//!
//! A test binary that declares this module also declares
//! `mod inbound_email_support;`, whose real DKIM signer (a fixed Ed25519 test
//! key, RFC 8463) the fixture messages are signed with.
//!
//! # Fakes
//!
//! * **DNS** ([`dkim_resolver_for`], a `StaticDkimResolver`): real DNS would
//!   tie the tests to the network and to zones nobody can publish test keys
//!   in. The signatures and their verification are real.
//! * **The agent behind the Email Channel** ([`RecordingAgent`]): invoking an
//!   agent is out of scope for webhook authentication; the tests record what
//!   reaches it.
//! * The relay providers are represented by requests in the shape their
//!   documentation specifies, signed with their own schemes.

// Each test binary uses its own subset of these helpers.
#![allow(dead_code)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use ah_bot_manager::adapters::email::relay::sendgrid::{
    SENDGRID_SIGNATURE_HEADER, SENDGRID_TIMESTAMP_HEADER,
};
use ah_bot_manager::{
    ChatOrgInstall, CreateChannelParams, CreateOrgInstallParams, EMAIL_CHANNEL_TYPE,
    EmailApiClient, MailgunVerifier, ParsedEmailEvent, SendgridVerifier, StaticDkimResolver,
};
use ah_local_db::TenantContext;
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::email_inbound::EmailInboundDispatcher;
use ah_rest_server::state::AppState;
use base64::Engine as _;
use reqwest::StatusCode;

use crate::inbound_email_support::{DKIM_SELECTOR, dkim_key_record, dkim_sign, unsigned_message};

/// A Mailgun webhook signing key that meets the relay-secret rule (at least
/// 16 printable ASCII characters without spaces).
pub const MAILGUN_SECRET: &str = "mailgun-relay-key-0123456789abcdef";
/// Another tenant's Mailgun signing key.
pub const MAILGUN_SECRET_B: &str = "mailgun-relay-key-tenant-b-fedcba98";
/// A SendGrid relay HMAC key that meets the rule.
pub const SENDGRID_SECRET: &str = "sendgrid-relay-key-0123456789abcdef";
/// Postmark Basic credentials that meet the rule.
pub const POSTMARK_USER: &str = "postmark-hook";
pub const POSTMARK_PASSWORD: &str = "postmark-relay-password-0123456789";

/// An in-memory server configuration on an ephemeral port.
pub fn memory_config() -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    }
}

/// Serve `state` with the production router; returns where it listens. The
/// server runs until the test's runtime shuts down.
pub async fn serve(config: ServerConfig, state: AppState) -> SocketAddr {
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    addr
}

/// Seed an Email Channel install of tenant `org_id` for the bot mailbox
/// `bot_email`, whose replies go out through the SMTP listener `smtp` (a
/// Mailpit fixture's, or an unused port for tests that send nothing), with
/// the relay fields of `relay` merged into its `install_metadata`.
pub async fn seed_relay_install(
    state: &AppState,
    org_id: &str,
    bot_email: &str,
    smtp: (&str, u16),
    relay: serde_json::Value,
) -> ChatOrgInstall {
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
        .expect("create channels row");
    let mut metadata = serde_json::json!({
        "bot_email_address": bot_email,
        "imap_host": "127.0.0.1",
        "imap_port": 1143,
        "imap_username": "ah-test",
        "imap_password": "ah-test",
        "smtp_host": smtp.0,
        "smtp_port": smtp.1,
        "smtp_plaintext": true,
    });
    if let (Some(map), Some(extra)) = (metadata.as_object_mut(), relay.as_object()) {
        for (key, value) in extra {
            map.insert(key.clone(), value.clone());
        }
    }
    state
        .chat_org_installs
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: EMAIL_CHANNEL_TYPE.to_string(),
            platform_org_id: bot_email.to_string(),
            platform_base_url: None,
            access_token_enc: b"placeholder".to_vec(),
            org_id: org_id.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(metadata),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row")
}

/// The agent behind the Email Channel (module documentation, "Fakes"):
/// records the subject of every message dispatched to it, sends nothing.
#[derive(Default)]
pub struct RecordingAgent {
    subjects: Mutex<Vec<String>>,
    /// When set, the next dispatch fails (and records nothing), as an agent
    /// that cannot be reached does.
    fail_next: std::sync::atomic::AtomicBool,
    /// When set, the next dispatch is held (see [`HeldDispatch`]).
    hold_next: Mutex<Option<HeldDispatch>>,
}

/// A dispatch held by [`RecordingAgent`]: it signals the first `Notify` as it
/// starts, waits for the second, then fails if the flag says so.
type HeldDispatch = (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>, bool);

impl RecordingAgent {
    /// The subjects of the messages dispatched so far, in order.
    pub fn subjects(&self) -> Vec<String> {
        self.subjects.lock().unwrap().clone()
    }

    /// Make the next dispatch fail.
    pub fn fail_next(&self) {
        self.fail_next.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Hold the next dispatch: it notifies the first returned `Notify` when
    /// it starts and waits for the second, then fails when `fail` is set.
    pub fn hold_next(&self, fail: bool) -> (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>) {
        let entered = Arc::new(tokio::sync::Notify::new());
        let proceed = Arc::new(tokio::sync::Notify::new());
        *self.hold_next.lock().unwrap() = Some((entered.clone(), proceed.clone(), fail));
        (entered, proceed)
    }
}

#[async_trait::async_trait]
impl EmailInboundDispatcher for RecordingAgent {
    async fn dispatch(
        &self,
        _install: ChatOrgInstall,
        event: ParsedEmailEvent,
        _client: Arc<dyn EmailApiClient>,
    ) -> anyhow::Result<()> {
        let hold = self.hold_next.lock().unwrap().take();
        if let Some((entered, proceed, fail)) = hold {
            entered.notify_one();
            proceed.notified().await;
            if fail {
                anyhow::bail!("the agent failed while held");
            }
        }
        if self.fail_next.swap(false, std::sync::atomic::Ordering::SeqCst) {
            anyhow::bail!("the agent is unavailable");
        }
        self.subjects.lock().unwrap().push(event.parsed.subject.clone());
        Ok(())
    }
}

/// A DNS fixture publishing the fixture DKIM key under `domains`.
pub fn dkim_resolver_for(domains: &[&str]) -> Arc<StaticDkimResolver> {
    let mut resolver = StaticDkimResolver::new();
    for domain in domains {
        resolver = resolver.with_record(
            format!("{DKIM_SELECTOR}._domainkey.{domain}"),
            vec![dkim_key_record()],
        );
    }
    Arc::new(resolver)
}

/// An unsigned message from `from` to `to`, with a fresh `Message-ID`.
pub fn message(from: &str, to: &str, subject: &str, body: &str) -> String {
    unsigned_message(from, subject, body)
        .replace("To: Alice <alice@gmail.com>", &format!("To: {to}"))
}

/// [`message`], DKIM-signed by `signing_domain` with the fixture key. Signed
/// by the sender's own domain, and verified against a resolver that
/// publishes it, its verdict is `Pass`; signed by another domain only, it is
/// `Neutral`.
pub fn message_signed_by(
    from: &str,
    to: &str,
    subject: &str,
    body: &str,
    signing_domain: &str,
) -> String {
    dkim_sign(&message(from, to, subject, body), signing_domain)
}

/// [`message`], DKIM-signed by the sender's own domain.
pub fn signed_message(from: &str, to: &str, subject: &str, body: &str) -> String {
    let domain = from.rsplit_once('@').map(|(_, domain)| domain).expect("sender domain");
    message_signed_by(from, to, subject, body, domain)
}

/// The current Unix time, as a webhook timestamp.
pub fn now_secs() -> String {
    chrono::Utc::now().timestamp().to_string()
}

/// A fresh Mailgun-style webhook token.
pub fn fresh_token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// A `multipart/form-data` body of `fields`, with its content type.
pub fn multipart_body(fields: &[(&str, &[u8])]) -> (String, Vec<u8>) {
    let boundary = format!("ahtest{}", uuid::Uuid::new_v4().simple());
    let mut body = Vec::new();
    for (name, value) in fields {
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n")
                .as_bytes(),
        );
        body.extend_from_slice(value);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// One relay-provider webhook request, ready to post (and to post again, as
/// a replay).
#[derive(Clone, Debug)]
pub struct RelayRequest {
    pub content_type: String,
    pub body: Vec<u8>,
    pub headers: Vec<(String, String)>,
}

impl RelayRequest {
    /// A Mailgun route forward of the raw message `raw`, as Mailgun signs
    /// it: `signature` is HMAC-SHA256, keyed with `key`, of `timestamp` and
    /// `token` only — the body is not signed. `extra` adds form fields.
    pub fn mailgun(
        key: &str,
        timestamp: &str,
        token: &str,
        raw: &[u8],
        extra: &[(&str, &[u8])],
    ) -> Self {
        let signature = MailgunVerifier::compute_signature(key.as_bytes(), timestamp, token);
        let mut fields: Vec<(&str, &[u8])> = vec![
            ("timestamp", timestamp.as_bytes()),
            ("token", token.as_bytes()),
            ("signature", signature.as_bytes()),
        ];
        fields.extend(extra.iter().copied());
        fields.push(("body-mime", raw));
        let (content_type, body) = multipart_body(&fields);
        Self {
            content_type,
            body,
            headers: Vec::new(),
        }
    }

    /// A Mailgun route forward of `raw` with a fresh token and timestamp.
    pub fn fresh_mailgun(key: &str, raw: &[u8]) -> Self {
        Self::mailgun(key, &now_secs(), &fresh_token(), raw, &[])
    }

    /// A SendGrid Inbound Parse post of `raw`, signed with the install's
    /// HMAC key `secret` over the timestamp header and the body.
    pub fn sendgrid(secret: &str, raw: &[u8]) -> Self {
        let (content_type, body) = multipart_body(&[("email", raw)]);
        let timestamp = now_secs();
        let signature = SendgridVerifier::compute_signature(secret.as_bytes(), &timestamp, &body);
        Self {
            content_type,
            body,
            headers: vec![
                (SENDGRID_TIMESTAMP_HEADER.to_string(), timestamp),
                (SENDGRID_SIGNATURE_HEADER.to_string(), signature),
            ],
        }
    }

    /// A Postmark inbound post of `raw` (`RawEmail`), with Basic credentials.
    pub fn postmark(user: &str, password: &str, raw: &str) -> Self {
        let payload = serde_json::json!({
            "From": "sender@example.com",
            "To": "bot@acme.com",
            "TextBody": "parsed copy",
            "RawEmail": raw,
        });
        let credentials =
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
        Self {
            content_type: "application/json".to_string(),
            body: serde_json::to_vec(&payload).expect("JSON"),
            headers: vec![("authorization".to_string(), format!("Basic {credentials}"))],
        }
    }

    /// The same request with the header `name: value` added.
    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    /// Post the request to the relay webhook of the install whose
    /// `webhook_secret` is `webhook_secret`; returns the response status.
    pub async fn post(&self, addr: SocketAddr, webhook_secret: &str) -> StatusCode {
        self.send(addr, webhook_secret, None).await.expect("POST relay-webhook")
    }

    /// [`Self::post`] by a client that gives up after `timeout`, as a
    /// provider does, dropping the connection.
    pub async fn post_with_timeout(
        &self,
        addr: SocketAddr,
        webhook_secret: &str,
        timeout: std::time::Duration,
    ) -> Result<StatusCode, reqwest::Error> {
        self.send(addr, webhook_secret, Some(timeout)).await
    }

    async fn send(
        &self,
        addr: SocketAddr,
        webhook_secret: &str,
        timeout: Option<std::time::Duration>,
    ) -> Result<StatusCode, reqwest::Error> {
        let mut builder = reqwest::Client::builder();
        if let Some(timeout) = timeout {
            builder = builder.timeout(timeout);
        }
        let mut request = builder
            .build()
            .expect("HTTP client")
            .post(format!(
                "http://{addr}/api/v1/chat/email/relay-webhook/{webhook_secret}"
            ))
            .header(reqwest::header::CONTENT_TYPE, &self.content_type)
            .body(self.body.clone());
        for (name, value) in &self.headers {
            request = request.header(name.as_str(), value.as_str());
        }
        request.send().await.map(|response| response.status())
    }
}
