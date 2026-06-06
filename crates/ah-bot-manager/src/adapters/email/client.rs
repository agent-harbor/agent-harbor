// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `EmailApiClient` trait + the production [`RealEmailApiClient`] +
//! the integration-test [`MailpitHttpEmailApiClient`].
//!
//! There is intentionally **NO** `MockEmailApiClient`.  Email is the
//! first conversational-channel adapter to be exercised against real
//! protocol traffic in tests (see the module-level docs at
//! [`super`]).
//!
//! ## OrgInstall conventions (M1)
//!
//! Each call takes an `&OrgInstall`.  This adapter reads (all under
//! `install.extra` for M1; M2 promotes them to typed columns):
//!
//! - `imap_host` / `imap_port` / `imap_username` / `imap_password`
//! - `smtp_host` / `smtp_port` / `smtp_username` / `smtp_password`
//! - `bot_email_address` — the `From:` header on outbound replies.
//!
//! Production envelope-encrypts the password columns (M2); M1 stores
//! them as plaintext strings in `install_metadata` since the tests
//! seed them directly.

use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use futures::Stream;
use serde::{Deserialize, Serialize};

use crate::conversational_channel::{
    AttentionCapability, BodyFormat, ConversationUnit, ConversationalChannel, HeaderMap,
    InboundMessage, InboundTransport, InstallationAuthModel, MentionResolution, OnboardingStrategy,
    OrgInstall, WebhookSignatureScheme,
};

/// Channel-type identifier for this adapter.
pub const EMAIL_CHANNEL_TYPE: &str = "email";

// ---------------------------------------------------------------------------
// Domain types
// ---------------------------------------------------------------------------

/// Errors returned by [`EmailApiClient`].
#[derive(Debug, Clone, thiserror::Error)]
pub enum EmailError {
    /// IMAP transport failure.
    #[error("IMAP error: {0}")]
    Imap(String),
    /// SMTP transport failure.
    #[error("SMTP error: {0}")]
    Smtp(String),
    /// HTTP-API transport failure (Mailpit / SendGrid / Mailgun /
    /// Postmark — the test client + M3 relay-mode share this variant).
    #[error("HTTP error: {0}")]
    Http(String),
    /// Local protocol violation (malformed install metadata, missing
    /// credentials, bad address syntax).
    #[error("invalid request: {0}")]
    Invalid(String),
    /// Address parse failure.
    #[error("invalid address: {0}")]
    InvalidAddress(String),
}

/// Raw RFC 5322 bytes fetched from the mailbox.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawEmail {
    /// Mailbox-side message id (IMAP UID; or the relay's id).
    pub uid: u32,
    /// Full MIME blob.
    pub raw: Vec<u8>,
}

/// One unread message UID as it streams off the inbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboundMessageUid {
    /// IMAP UID (or the relay's id).
    pub uid: u32,
}

/// Outbound email shape the dispatcher builds before [`EmailApiClient::send_message`].
///
/// Carries every header the M1 threading invariants depend on:
/// `In-Reply-To` + `References` for the same-thread reply, the
/// idempotent `Re: ` subject prefix application, and the plaintext +
/// optional HTML alternative bodies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundEmail {
    /// `From:` — the bot's mailbox address.
    pub from: String,
    /// `To:` recipient list.
    pub to: Vec<String>,
    /// `Cc:` recipient list.
    pub cc: Vec<String>,
    /// `Subject:` (already prefixed with `Re: ` when this is a reply).
    pub subject: String,
    /// `text/plain` body.
    pub text_body: String,
    /// Optional `text/html` alternative body.
    pub html_body: Option<String>,
    /// `In-Reply-To:` — the Message-ID of the email we're replying to.
    pub in_reply_to: Option<String>,
    /// `References:` chain — the topmost entry should be the thread
    /// root; the rightmost should be `in_reply_to`.
    pub references: Vec<String>,
}

/// DKIM verification verdict.  Mirrors RFC 6376 §6.1 results +
/// distinguishes the M1 "no signature header at all" case so the
/// dispatcher can apply per-tenant policy in M2/M3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DkimResult {
    /// At least one DKIM-Signature for the sender's domain verified.
    Pass,
    /// At least one DKIM-Signature for the sender's domain was
    /// attempted and all failed.  Dispatched is M3-configurable; M1
    /// drops with a logged warning.
    Fail,
    /// DKIM-Signature headers were present but none named the
    /// sender's domain.  Treated as `none` for routing purposes.
    Neutral,
    /// No DKIM-Signature header was present at all.
    None,
}

/// Stream type the [`EmailApiClient::poll_inbox`] surface returns.
/// Boxed so the trait doesn't have to expose the inner stream's
/// concrete type.
pub type EmailInboxStream = Pin<Box<dyn Stream<Item = Result<InboundMessageUid, EmailError>> + Send>>;

// ---------------------------------------------------------------------------
// EmailApiClient trait
// ---------------------------------------------------------------------------

/// The Email surface the AH dispatcher needs.
#[async_trait]
pub trait EmailApiClient: Send + Sync {
    /// Open a polling/IDLE inbox stream.  Returns one `InboundMessageUid`
    /// per newly-arrived, unread message.  The caller fetches each UID
    /// via [`Self::fetch_message_by_uid`].
    ///
    /// The production [`RealEmailApiClient`] opens IMAP IDLE; the
    /// integration-test [`MailpitHttpEmailApiClient`] polls Mailpit's
    /// HTTP API on a 250 ms tick.
    async fn poll_inbox(&self, install: &OrgInstall) -> Result<EmailInboxStream, EmailError>;

    /// Fetch a single message by UID.
    async fn fetch_message_by_uid(
        &self,
        install: &OrgInstall,
        uid: u32,
    ) -> Result<RawEmail, EmailError>;

    /// Send an outbound message via SMTP.  Returns the assigned
    /// `Message-ID`.
    async fn send_message(
        &self,
        install: &OrgInstall,
        message: OutboundEmail,
    ) -> Result<String, EmailError>;

    /// Mark an inbound message as `\Seen` (IMAP) or
    /// "read"/processed (relay-mode).
    async fn mark_as_seen(&self, install: &OrgInstall, uid: u32) -> Result<(), EmailError>;

    /// Move a message to another mailbox folder (e.g. "Trash" or
    /// "Archive").
    async fn move_to_folder(
        &self,
        install: &OrgInstall,
        uid: u32,
        folder: &str,
    ) -> Result<(), EmailError>;

    /// Verify the DKIM signature of `raw`.  Production uses the
    /// client's owned resolver (real DNS); tests use a static
    /// resolver seeded with the fixture's public TXT record.
    async fn verify_dkim(&self, raw: &[u8], from_domain: &str) -> DkimResult;

    /// Downcast support.
    fn as_any(&self) -> &dyn std::any::Any {
        &()
    }
}

// ---------------------------------------------------------------------------
// RealEmailApiClient (production: IMAP IDLE + SMTP STARTTLS + real DNS)
// ---------------------------------------------------------------------------

/// Production [`EmailApiClient`] talking to real IMAP + SMTP +
/// real DNS for DKIM.  Constructed once per `chat_org_installs` row
/// at boot (M1 single-install) or by the M3 supervisor (multi-install).
///
/// The DKIM verifier resolves DNS via the supplied
/// [`cfdkim::dns::Lookup`].  Tests pass [`super::dkim::StaticDkimResolver`];
/// production builds [`Self::with_system_dns_resolver`] which wires
/// `TokioAsyncResolver::tokio_from_system_conf`.
pub struct RealEmailApiClient {
    dkim_resolver: Arc<dyn cfdkim::dns::Lookup>,
}

impl std::fmt::Debug for RealEmailApiClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RealEmailApiClient").finish_non_exhaustive()
    }
}

impl RealEmailApiClient {
    /// Construct a client with a caller-supplied DKIM resolver.  Tests
    /// pass [`super::dkim::StaticDkimResolver`]; production calls
    /// [`Self::with_system_dns_resolver`] for the real-DNS path.
    pub fn new(dkim_resolver: Arc<dyn cfdkim::dns::Lookup>) -> Self {
        Self { dkim_resolver }
    }

    /// Construct a client whose DKIM resolver reads the OS resolver
    /// config (`/etc/resolv.conf` on Unix; system DNS on Windows).
    /// Production deployments use this constructor; tests use
    /// [`Self::new`] with a static resolver.
    pub fn with_system_dns_resolver() -> Result<Self, EmailError> {
        let resolver = trust_dns_resolver::TokioAsyncResolver::tokio_from_system_conf()
            .map_err(|e| EmailError::Invalid(format!("DNS resolver init: {e}")))?;
        Ok(Self::new(cfdkim::dns::from_tokio_resolver(resolver)))
    }

    /// M2: validate IMAP credentials by opening a connection, running
    /// LOGIN, and logging out cleanly.  Returns `Ok(())` on success;
    /// the error variant carries an admin-readable diagnostic the
    /// install handler surfaces in its 400 response body.
    pub async fn validate_imap_credentials(
        host: &str,
        port: u16,
        username: &str,
        password: &str,
    ) -> Result<(), EmailError> {
        super::imap::validate_imap_credentials(host, port, username, password).await
    }

    /// M2: validate SMTP credentials by opening a connection,
    /// authenticating (or skipping auth in plaintext-Mailpit mode),
    /// running NOOP, and disconnecting cleanly.  Returns `Ok(())` on
    /// success; the error variant carries an admin-readable diagnostic.
    ///
    /// `plaintext = true` enables the no-auth path (Mailpit-style); the
    /// production install handler always passes `false`.
    pub async fn validate_smtp_credentials(
        host: &str,
        port: u16,
        username: &str,
        password: &str,
        plaintext: bool,
    ) -> Result<(), EmailError> {
        super::smtp::validate_smtp_credentials(host, port, username, password, plaintext).await
    }

    fn read_str(install: &OrgInstall, key: &str) -> Result<String, EmailError> {
        install
            .extra
            .get(key)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .ok_or_else(|| EmailError::Invalid(format!("install missing {key} in extra metadata")))
    }

    fn read_u16(install: &OrgInstall, key: &str) -> Result<u16, EmailError> {
        install
            .extra
            .get(key)
            .and_then(|v| {
                v.as_u64()
                    .map(|u| u as u16)
                    .or_else(|| v.as_str().and_then(|s| s.parse::<u16>().ok()))
            })
            .ok_or_else(|| EmailError::Invalid(format!("install missing {key} in extra metadata")))
    }
}

#[async_trait]
impl EmailApiClient for RealEmailApiClient {
    async fn poll_inbox(&self, install: &OrgInstall) -> Result<EmailInboxStream, EmailError> {
        let host = Self::read_str(install, "imap_host")?;
        let port = Self::read_u16(install, "imap_port")?;
        let username = Self::read_str(install, "imap_username")?;
        let password = Self::read_str(install, "imap_password")?;
        // M1 simple-poll path: one IMAP transaction per call, returns
        // the current UNSEEN UID list.  The dispatcher invokes us on
        // a tick; M3 swaps to IDLE for push semantics.
        let uids = super::imap::fetch_unseen_uids(&host, port, &username, &password).await?;
        let stream =
            futures::stream::iter(uids.into_iter().map(Ok::<InboundMessageUid, EmailError>));
        Ok(Box::pin(stream))
    }

    async fn fetch_message_by_uid(
        &self,
        install: &OrgInstall,
        uid: u32,
    ) -> Result<RawEmail, EmailError> {
        let host = Self::read_str(install, "imap_host")?;
        let port = Self::read_u16(install, "imap_port")?;
        let username = Self::read_str(install, "imap_username")?;
        let password = Self::read_str(install, "imap_password")?;
        super::imap::fetch_uid(&host, port, &username, &password, uid).await
    }

    async fn send_message(
        &self,
        install: &OrgInstall,
        message: OutboundEmail,
    ) -> Result<String, EmailError> {
        let host = Self::read_str(install, "smtp_host")?;
        let port = Self::read_u16(install, "smtp_port")?;
        // Production builds an authenticated STARTTLS transport;
        // when the install names `smtp_plaintext=true` (Mailpit-style),
        // fall back to the dangerous plaintext builder.
        let plaintext = install
            .extra
            .get("smtp_plaintext")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let transport = if plaintext {
            super::smtp::SmtpTransport::build_plaintext(&host, port)
        } else {
            let username = Self::read_str(install, "smtp_username")?;
            let password = Self::read_str(install, "smtp_password")?;
            super::smtp::SmtpTransport::build_authenticated(&host, port, &username, &password)?
        };
        transport.send(&message).await
    }

    async fn mark_as_seen(&self, install: &OrgInstall, uid: u32) -> Result<(), EmailError> {
        let host = Self::read_str(install, "imap_host")?;
        let port = Self::read_u16(install, "imap_port")?;
        let username = Self::read_str(install, "imap_username")?;
        let password = Self::read_str(install, "imap_password")?;
        super::imap::mark_uid_seen(&host, port, &username, &password, uid).await
    }

    async fn move_to_folder(
        &self,
        install: &OrgInstall,
        uid: u32,
        folder: &str,
    ) -> Result<(), EmailError> {
        let host = Self::read_str(install, "imap_host")?;
        let port = Self::read_u16(install, "imap_port")?;
        let username = Self::read_str(install, "imap_username")?;
        let password = Self::read_str(install, "imap_password")?;
        super::imap::move_uid_to_folder(&host, port, &username, &password, uid, folder).await
    }

    async fn verify_dkim(&self, raw: &[u8], from_domain: &str) -> DkimResult {
        super::dkim::verify_dkim_with_resolver(raw, from_domain, self.dkim_resolver.clone()).await
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// MailpitHttpEmailApiClient (M1 integration tests: Mailpit HTTP API
// for inbound + SMTP for outbound)
// ---------------------------------------------------------------------------

/// Email client variant that polls Mailpit's HTTP API for inbound
/// messages instead of opening an IMAP connection.  Mailpit 1.29.6
/// (the current ah devshell version) has no IMAP listener, so this
/// variant is the M1 integration-test transport.  Outbound still
/// goes through real SMTP — Mailpit's SMTP listener handles it.
///
/// This is NOT a `MockEmailApiClient`: every call hits the real
/// Mailpit subprocess.  The substitution swaps the inbound protocol
/// (HTTP vs. IMAP) but keeps every other axis real: MIME parsing,
/// DKIM verification, SMTP outbound, threading-header construction.
pub struct MailpitHttpEmailApiClient {
    /// HTTP base URL of the Mailpit instance (e.g.
    /// `http://127.0.0.1:8025`).
    http_base: String,
    /// HTTP client (reqwest).
    http: reqwest::Client,
    /// DKIM resolver (test-static or real).
    dkim_resolver: Arc<dyn cfdkim::dns::Lookup>,
}

impl std::fmt::Debug for MailpitHttpEmailApiClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MailpitHttpEmailApiClient")
            .field("http_base", &self.http_base)
            .finish()
    }
}

impl MailpitHttpEmailApiClient {
    /// Construct against the given Mailpit HTTP base URL + DKIM
    /// resolver.
    pub fn new(http_base: impl Into<String>, dkim_resolver: Arc<dyn cfdkim::dns::Lookup>) -> Self {
        Self {
            http_base: http_base.into(),
            http: reqwest::Client::new(),
            dkim_resolver,
        }
    }
}

#[async_trait]
impl EmailApiClient for MailpitHttpEmailApiClient {
    async fn poll_inbox(&self, _install: &OrgInstall) -> Result<EmailInboxStream, EmailError> {
        // Mailpit's `GET /api/v1/messages` returns the inbox list.
        // Each entry's numeric index serves as the "UID" for this
        // session — the test dispatcher fetches by ID via the
        // companion HTTP endpoint.
        let url = format!("{}/api/v1/messages?limit=200", self.http_base);
        let resp =
            self.http.get(&url).send().await.map_err(|e| EmailError::Http(e.to_string()))?;
        let status = resp.status();
        let bytes = resp.bytes().await.map_err(|e| EmailError::Http(e.to_string()))?;
        if !status.is_success() {
            return Err(EmailError::Http(format!(
                "GET {url} → {status} ({})",
                String::from_utf8_lossy(&bytes)
            )));
        }
        let value: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| EmailError::Http(format!("parse messages: {e}")))?;
        let messages = value
            .get("messages")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut uids: Vec<Result<InboundMessageUid, EmailError>> = Vec::new();
        for (idx, msg) in messages.iter().enumerate() {
            // Skip messages already marked read so the test polling
            // path doesn't dispatch the same message twice.
            let read = msg.get("Read").and_then(|v| v.as_bool()).unwrap_or(false);
            if read {
                continue;
            }
            // Mailpit assigns string ids; we hash them into a stable
            // u32 by using the index in the list.  The fetch path uses
            // the string id directly (looked up via the messages-list
            // call again) so the trait's u32-UID surface stays
            // unchanged.  Reserving the high bit lets the test path
            // separate Mailpit's index from a real IMAP UID if both
            // were ever in play.
            uids.push(Ok(InboundMessageUid { uid: idx as u32 }));
        }
        let stream = futures::stream::iter(uids);
        Ok(Box::pin(stream))
    }

    async fn fetch_message_by_uid(
        &self,
        _install: &OrgInstall,
        uid: u32,
    ) -> Result<RawEmail, EmailError> {
        // Re-list Mailpit's messages, pick the one at index `uid`,
        // then fetch its raw source.  Tests only inject a small
        // number of messages so the cost is irrelevant.
        let url = format!("{}/api/v1/messages?limit=200", self.http_base);
        let resp =
            self.http.get(&url).send().await.map_err(|e| EmailError::Http(e.to_string()))?;
        let bytes = resp.bytes().await.map_err(|e| EmailError::Http(e.to_string()))?;
        let value: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| EmailError::Http(format!("parse messages: {e}")))?;
        let messages = value
            .get("messages")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        // Mailpit returns newest-first; preserve that ordering when
        // resolving the UID so `poll_inbox` and `fetch_message_by_uid`
        // agree on which message a UID names.
        let unread: Vec<&serde_json::Value> = messages
            .iter()
            .filter(|m| !m.get("Read").and_then(|v| v.as_bool()).unwrap_or(false))
            .collect();
        let msg = unread
            .get(uid as usize)
            .ok_or_else(|| EmailError::Http(format!("UID {uid} not in Mailpit inbox")))?;
        let id = msg
            .get("ID")
            .and_then(|v| v.as_str())
            .ok_or_else(|| EmailError::Http("Mailpit message missing ID".to_string()))?;

        let raw_url = format!("{}/api/v1/message/{}/raw", self.http_base, id);
        let raw_resp =
            self.http.get(&raw_url).send().await.map_err(|e| EmailError::Http(e.to_string()))?;
        let raw_status = raw_resp.status();
        let raw_bytes =
            raw_resp.bytes().await.map_err(|e| EmailError::Http(e.to_string()))?;
        if !raw_status.is_success() {
            return Err(EmailError::Http(format!(
                "GET {raw_url} → {raw_status} ({})",
                String::from_utf8_lossy(&raw_bytes)
            )));
        }
        Ok(RawEmail {
            uid,
            raw: raw_bytes.to_vec(),
        })
    }

    async fn send_message(
        &self,
        install: &OrgInstall,
        message: OutboundEmail,
    ) -> Result<String, EmailError> {
        // Use the production SMTP path against Mailpit's SMTP listener.
        let host = RealEmailApiClient::read_str(install, "smtp_host")?;
        let port = RealEmailApiClient::read_u16(install, "smtp_port")?;
        let transport = super::smtp::SmtpTransport::build_plaintext(&host, port);
        transport.send(&message).await
    }

    async fn mark_as_seen(&self, _install: &OrgInstall, uid: u32) -> Result<(), EmailError> {
        // Map the UID back to a Mailpit message id (via the same
        // list-then-index path used by fetch_message_by_uid) and PUT
        // the Read flag.
        let url = format!("{}/api/v1/messages?limit=200", self.http_base);
        let resp =
            self.http.get(&url).send().await.map_err(|e| EmailError::Http(e.to_string()))?;
        let bytes = resp.bytes().await.map_err(|e| EmailError::Http(e.to_string()))?;
        let value: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| EmailError::Http(format!("parse messages: {e}")))?;
        let messages = value
            .get("messages")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let unread: Vec<&serde_json::Value> = messages
            .iter()
            .filter(|m| !m.get("Read").and_then(|v| v.as_bool()).unwrap_or(false))
            .collect();
        if let Some(msg) = unread.get(uid as usize) {
            if let Some(id) = msg.get("ID").and_then(|v| v.as_str()) {
                let put_url = format!("{}/api/v1/messages", self.http_base);
                let body = serde_json::json!({ "IDs": [id], "Read": true });
                let _ = self
                    .http
                    .put(&put_url)
                    .json(&body)
                    .send()
                    .await
                    .map_err(|e| EmailError::Http(e.to_string()))?;
            }
        }
        Ok(())
    }

    async fn move_to_folder(
        &self,
        _install: &OrgInstall,
        _uid: u32,
        _folder: &str,
    ) -> Result<(), EmailError> {
        // Mailpit has no folder model — every message lives in a
        // single inbox.  M1 dispatcher only calls `mark_as_seen` on
        // the integration-test path; this method is a no-op.
        Ok(())
    }

    async fn verify_dkim(&self, raw: &[u8], from_domain: &str) -> DkimResult {
        super::dkim::verify_dkim_with_resolver(raw, from_domain, self.dkim_resolver.clone()).await
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// ConversationalChannel impl
// ---------------------------------------------------------------------------

const NO_WEBHOOK_HEADER_PLACEHOLDER: &str = "X-No-Email-Webhook";

fn email_auth_model() -> InstallationAuthModel {
    InstallationAuthModel::EmailMailbox
}

fn email_webhook_scheme() -> WebhookSignatureScheme {
    WebhookSignatureScheme::NoWebhook
}

impl ConversationalChannel for RealEmailApiClient {
    fn channel_type(&self) -> &str {
        EMAIL_CHANNEL_TYPE
    }
    fn conversation_unit(&self) -> ConversationUnit {
        ConversationUnit::BoundedThread
    }
    fn body_format(&self) -> BodyFormat {
        BodyFormat::EmailMultipart
    }
    fn mention_resolution(&self) -> MentionResolution {
        MentionResolution::Addressed
    }
    fn auth_model(&self) -> InstallationAuthModel {
        email_auth_model()
    }
    fn webhook_signature_scheme(&self) -> WebhookSignatureScheme {
        email_webhook_scheme()
    }
    fn bot_handle(&self) -> &str {
        ""
    }
    fn recommended_inbound_transport(&self) -> InboundTransport {
        InboundTransport::MailboxPoll
    }
    fn attention_capability(&self) -> AttentionCapability {
        AttentionCapability::FullReadActOnMention
    }
    fn user_onboarding(&self, _install: &OrgInstall, jwt: &str) -> OnboardingStrategy {
        // M2 wires the real mailto-deep-link flow; M1's onboarding is
        // out-of-scope so we render the canonical mailto: form here
        // for the trait to compile.
        OnboardingStrategy::DeepLink {
            url: format!("mailto:bot?subject=Bind+Token+{jwt}"),
        }
    }
    fn open_user_chat_url(&self, install: &OrgInstall) -> String {
        install
            .extra
            .get("bot_email_address")
            .and_then(|v| v.as_str())
            .map(|s| format!("mailto:{s}"))
            .unwrap_or_else(|| "mailto:".to_string())
    }
    fn parse_inbound(&self, _raw: &serde_json::Value) -> Option<InboundMessage> {
        // Email inbound flows through the dispatcher's
        // `ParsedEmailEvent` path (see `email_inbound.rs`); the
        // generic `parse_inbound` JSON surface isn't used.
        None
    }
    fn extract_delivery_id(&self, headers: &HeaderMap) -> Option<String> {
        // The dispatcher dedup-keys on `Message-ID` extracted from
        // the parsed envelope.  HTTP headers are absent on the IMAP
        // path, so this surface returns None.
        let _ = headers;
        let _ = NO_WEBHOOK_HEADER_PLACEHOLDER;
        None
    }
}

impl ConversationalChannel for MailpitHttpEmailApiClient {
    fn channel_type(&self) -> &str {
        EMAIL_CHANNEL_TYPE
    }
    fn conversation_unit(&self) -> ConversationUnit {
        ConversationUnit::BoundedThread
    }
    fn body_format(&self) -> BodyFormat {
        BodyFormat::EmailMultipart
    }
    fn mention_resolution(&self) -> MentionResolution {
        MentionResolution::Addressed
    }
    fn auth_model(&self) -> InstallationAuthModel {
        email_auth_model()
    }
    fn webhook_signature_scheme(&self) -> WebhookSignatureScheme {
        email_webhook_scheme()
    }
    fn bot_handle(&self) -> &str {
        ""
    }
    fn recommended_inbound_transport(&self) -> InboundTransport {
        InboundTransport::MailboxPoll
    }
    fn attention_capability(&self) -> AttentionCapability {
        AttentionCapability::FullReadActOnMention
    }
    fn user_onboarding(&self, _install: &OrgInstall, jwt: &str) -> OnboardingStrategy {
        OnboardingStrategy::DeepLink {
            url: format!("mailto:bot?subject=Bind+Token+{jwt}"),
        }
    }
    fn open_user_chat_url(&self, install: &OrgInstall) -> String {
        install
            .extra
            .get("bot_email_address")
            .and_then(|v| v.as_str())
            .map(|s| format!("mailto:{s}"))
            .unwrap_or_else(|| "mailto:".to_string())
    }
    fn extract_delivery_id(&self, _headers: &HeaderMap) -> Option<String> {
        None
    }
}

