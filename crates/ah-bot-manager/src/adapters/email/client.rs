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
    /// A signature of the sender's domain could not be checked because its
    /// key could not be fetched for a transient reason (RFC 6376 §6.1.2
    /// TEMPFAIL): the verdict may change on retry. Never treated as a pass;
    /// the receiving paths leave such a message for a later attempt instead
    /// of acting on it or dropping it.
    TempError,
}

/// A DKIM verdict, with what its passing signature authenticates beyond the
/// sender's domain ([`EmailApiClient::verify_dkim_detailed`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DkimVerification {
    /// The verdict, as [`EmailApiClient::verify_dkim`] reports it.
    pub result: DkimResult,
    /// For a [`DkimResult::Pass`]: the message's one `From:` mailbox, which
    /// the pass requires to equal the sender the caller acts on — the local
    /// part lowercased, the domain lowercased without a trailing dot.
    /// `None` for any other verdict.
    pub from_mailbox: Option<String>,
    /// For a [`DkimResult::Pass`] of a message with one `Message-ID` field
    /// that a verifying signature of the sender's domain lists in its `h=`
    /// tag: that field's value, without its angle brackets, as the verifier
    /// read it. The `Message-ID` is then the sender domain's, and nobody
    /// else can send a passing message carrying it unchanged (RFC 6376 §3.5,
    /// §5.4). `None` otherwise.
    pub signed_message_id: Option<String>,
    /// For a [`DkimResult::Pass`] of a message with exactly one `Subject:`
    /// field: whether a verifying signature of the sender's domain lists
    /// `Subject` in its `h=` tag, so that nobody but that domain could have
    /// written the field. A slash command is taken from the `Subject:` of a
    /// passing message only when this is set. `false` otherwise.
    pub subject_signed: bool,
    /// For a [`DkimResult::Pass`] of a message with exactly one
    /// `Content-Type:` field and at most one `Content-Transfer-Encoding:`
    /// field: whether a verifying signature of the sender's domain lists both
    /// in its `h=` tag (the latter even when absent, which covers its
    /// absence), and the text body reads the same once the body's whitespace
    /// is canonicalized as a `relaxed` signature hashes it (whitespace it
    /// ignores can move where a nested part's body starts). A signature
    /// authenticates the body's bytes, not how they are read as MIME: without
    /// this, whoever holds the message can re-split or re-encode it so the
    /// text read from it begins where they choose. A slash command is taken
    /// from the body of a passing message only when this is set. `false`
    /// otherwise.
    pub body_structure_signed: bool,
}

/// Stream type the [`EmailApiClient::poll_inbox`] surface returns.
/// Boxed so the trait doesn't have to expose the inner stream's
/// concrete type.
pub type EmailInboxStream =
    Pin<Box<dyn Stream<Item = Result<InboundMessageUid, EmailError>> + Send>>;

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

    /// Verify the DKIM signature of `raw` for `sender`, the `From:`
    /// mailbox the caller will act on (`ParsedEmail::from`): a pass requires
    /// the message's one `From:` mailbox to be `sender`
    /// ([`super::dkim::verify_dkim_with_resolver`]). Production uses the
    /// client's owned resolver (real DNS); tests use a static
    /// resolver seeded with the fixture's public TXT record.
    async fn verify_dkim(&self, raw: &[u8], sender: &str) -> DkimResult;

    /// [`Self::verify_dkim`], also reporting what the passing signature
    /// authenticates ([`DkimVerification`]). The default reports no signed
    /// `Message-ID`, no signed `Subject:` and no signed body structure, which
    /// leaves a caller that deduplicates by the first with the message's bytes
    /// alone and takes no command from the `Subject:` or the body of a passing
    /// message; the clients that verify with a resolver answer all three
    /// ([`super::dkim::verify_dkim_detailed_with_resolver`]).
    async fn verify_dkim_detailed(&self, raw: &[u8], sender: &str) -> DkimVerification {
        DkimVerification {
            result: self.verify_dkim(raw, sender).await,
            from_mailbox: None,
            signed_message_id: None,
            subject_signed: false,
            body_structure_signed: false,
        }
    }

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
        let plaintext =
            install.extra.get("smtp_plaintext").and_then(|v| v.as_bool()).unwrap_or(false);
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

    async fn verify_dkim(&self, raw: &[u8], sender: &str) -> DkimResult {
        super::dkim::verify_dkim_with_resolver(raw, sender, self.dkim_resolver.clone()).await
    }

    async fn verify_dkim_detailed(&self, raw: &[u8], sender: &str) -> DkimVerification {
        super::dkim::verify_dkim_detailed_with_resolver(raw, sender, self.dkim_resolver.clone())
            .await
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

fn mailpit_message_id(message: &serde_json::Value) -> Option<&str> {
    message.get("ID").and_then(|value| value.as_str()).filter(|id| !id.is_empty())
}

fn mailpit_message_is_unread(message: &serde_json::Value) -> bool {
    !message.get("Read").and_then(|value| value.as_bool()).unwrap_or(false)
}

fn mailpit_address_email(value: &serde_json::Value) -> Option<&str> {
    value
        .get("Email")
        .or_else(|| value.get("Address"))
        .and_then(|email| email.as_str())
        .filter(|email| !email.is_empty())
}

fn mailpit_recipient_matches_bot(message: &serde_json::Value, bot_email: &str) -> bool {
    ["To", "Cc", "Bcc"].iter().any(|field| {
        message
            .get(field)
            .and_then(|value| value.as_array())
            .map(|addresses| {
                addresses.iter().any(|address| {
                    mailpit_address_email(address)
                        .map(|email| email.eq_ignore_ascii_case(bot_email))
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false)
    })
}

fn mailpit_message_belongs_to_install(
    message: &serde_json::Value,
    install: &OrgInstall,
) -> Result<bool, EmailError> {
    let bot_email = RealEmailApiClient::read_str(install, "bot_email_address")?;
    Ok(mailpit_recipient_matches_bot(message, &bot_email))
}

fn mailpit_synthetic_uid(message_id: &str) -> u32 {
    const FNV_OFFSET: u32 = 0x811c9dc5;
    const FNV_PRIME: u32 = 0x01000193;

    let mut hash = FNV_OFFSET;
    for byte in message_id.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    0x8000_0000 | (hash & 0x7fff_ffff)
}

fn mailpit_unread_message_for_uid<'a>(
    messages: &'a [serde_json::Value],
    install: &OrgInstall,
    uid: u32,
) -> Result<Option<&'a serde_json::Value>, EmailError> {
    let mut matching =
        messages.iter().filter(|message| mailpit_message_is_unread(message)).filter_map(
            |message| match mailpit_message_belongs_to_install(message, install) {
                Ok(true) => Some(Ok(message)),
                Ok(false) => None,
                Err(err) => Some(Err(err)),
            },
        );

    for message in &mut matching {
        let message = message?;
        if mailpit_message_id(message).map(mailpit_synthetic_uid) == Some(uid) {
            return Ok(Some(message));
        }
    }

    Ok(None)
}

#[async_trait]
impl EmailApiClient for MailpitHttpEmailApiClient {
    async fn poll_inbox(&self, install: &OrgInstall) -> Result<EmailInboxStream, EmailError> {
        // Mailpit's `GET /api/v1/messages` returns the inbox list. Map each
        // Mailpit string ID to a stable fixture UID so fetch and mark-read
        // still address the same message if newer unread mail appears between
        // poll iterations. Mailpit's list is global across SMTP traffic, so
        // filter to the install's bot mailbox; otherwise unread outbound
        // replies look like new inbound mail and can self-trigger loops.
        let url = format!("{}/api/v1/messages?limit=200", self.http_base);
        let resp = self.http.get(&url).send().await.map_err(|e| EmailError::Http(e.to_string()))?;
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
        let messages =
            value.get("messages").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let mut uids: Vec<Result<InboundMessageUid, EmailError>> = Vec::new();
        for msg in messages.iter().filter(|message| mailpit_message_is_unread(message)) {
            if !mailpit_message_belongs_to_install(msg, install)? {
                continue;
            }
            let Some(id) = mailpit_message_id(msg) else {
                continue;
            };
            uids.push(Ok(InboundMessageUid {
                uid: mailpit_synthetic_uid(id),
            }));
        }
        let stream = futures::stream::iter(uids);
        Ok(Box::pin(stream))
    }

    async fn fetch_message_by_uid(
        &self,
        install: &OrgInstall,
        uid: u32,
    ) -> Result<RawEmail, EmailError> {
        // Re-list Mailpit's messages and resolve the stable fixture UID back
        // to the Mailpit message ID. Tests only inject a small number of
        // messages, so the extra list call is fine.
        let url = format!("{}/api/v1/messages?limit=200", self.http_base);
        let resp = self.http.get(&url).send().await.map_err(|e| EmailError::Http(e.to_string()))?;
        let bytes = resp.bytes().await.map_err(|e| EmailError::Http(e.to_string()))?;
        let value: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| EmailError::Http(format!("parse messages: {e}")))?;
        let messages =
            value.get("messages").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let msg = mailpit_unread_message_for_uid(&messages, install, uid)?
            .ok_or_else(|| EmailError::Http(format!("UID {uid} not in Mailpit inbox")))?;
        let id = mailpit_message_id(msg)
            .ok_or_else(|| EmailError::Http("Mailpit message missing ID".to_string()))?;

        let raw_url = format!("{}/api/v1/message/{}/raw", self.http_base, id);
        let raw_resp = self
            .http
            .get(&raw_url)
            .send()
            .await
            .map_err(|e| EmailError::Http(e.to_string()))?;
        let raw_status = raw_resp.status();
        let raw_bytes = raw_resp.bytes().await.map_err(|e| EmailError::Http(e.to_string()))?;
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

    async fn mark_as_seen(&self, install: &OrgInstall, uid: u32) -> Result<(), EmailError> {
        // Map the stable fixture UID back to a Mailpit message id and PUT the
        // Read flag.
        let url = format!("{}/api/v1/messages?limit=200", self.http_base);
        let resp = self.http.get(&url).send().await.map_err(|e| EmailError::Http(e.to_string()))?;
        let bytes = resp.bytes().await.map_err(|e| EmailError::Http(e.to_string()))?;
        let value: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| EmailError::Http(format!("parse messages: {e}")))?;
        let messages =
            value.get("messages").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        if let Some(msg) = mailpit_unread_message_for_uid(&messages, install, uid)? {
            let Some(id) = mailpit_message_id(msg) else {
                return Ok(());
            };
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

    async fn verify_dkim(&self, raw: &[u8], sender: &str) -> DkimResult {
        super::dkim::verify_dkim_with_resolver(raw, sender, self.dkim_resolver.clone()).await
    }

    async fn verify_dkim_detailed(&self, raw: &[u8], sender: &str) -> DkimVerification {
        super::dkim::verify_dkim_detailed_with_resolver(raw, sender, self.dkim_resolver.clone())
            .await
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn install_with_bot(bot_email: &str) -> OrgInstall {
        OrgInstall {
            id: "install-1".to_string(),
            channel_type: EMAIL_CHANNEL_TYPE.to_string(),
            bot_handle: bot_email.to_string(),
            org_id: "tenant-1".to_string(),
            extra: HashMap::from([(
                "bot_email_address".to_string(),
                serde_json::Value::String(bot_email.to_string()),
            )]),
        }
    }

    #[test]
    fn mailpit_synthetic_uid_tracks_message_id_not_unread_position() {
        let install = install_with_bot("bot@acme.com");
        let old = serde_json::json!({
            "ID": "old-message",
            "Read": false,
            "To": [{"Address": "bot@acme.com"}],
        });
        let new = serde_json::json!({
            "ID": "new-message",
            "Read": false,
            "To": [{"Address": "bot@acme.com"}],
        });
        let reordered = vec![new, old];
        let old_uid = mailpit_synthetic_uid("old-message");

        let matched = mailpit_unread_message_for_uid(&reordered, &install, old_uid)
            .expect("lookup should succeed")
            .and_then(mailpit_message_id)
            .expect("old message should still be addressable after reordering");

        assert_eq!(matched, "old-message");
    }

    #[test]
    fn mailpit_mailbox_filter_excludes_unread_outbound_replies() {
        let install = install_with_bot("bot@acme.com");
        let inbound = serde_json::json!({
            "ID": "inbound",
            "Read": false,
            "From": {"Address": "alice@example.com"},
            "To": [{"Address": "bot@acme.com"}],
        });
        let outbound = serde_json::json!({
            "ID": "outbound-reply",
            "Read": false,
            "From": {"Email": "bot@acme.com"},
            "To": [{"Email": "alice@example.com"}],
        });
        let messages = vec![outbound, inbound];

        let inbound_uid = mailpit_synthetic_uid("inbound");
        let outbound_uid = mailpit_synthetic_uid("outbound-reply");

        let matched = mailpit_unread_message_for_uid(&messages, &install, inbound_uid)
            .expect("lookup should succeed")
            .and_then(mailpit_message_id)
            .expect("inbound message addressed to bot should be visible");

        assert_eq!(matched, "inbound");
        assert!(
            mailpit_unread_message_for_uid(&messages, &install, outbound_uid)
                .expect("lookup should succeed")
                .is_none(),
            "unread outbound replies should not be polled as bot mailbox inbound"
        );
    }
}
