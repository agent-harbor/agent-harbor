// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The IMAP inbound source (Inbound Email M8;
//! `specs/Communication-Channels.md` §"Inbound email: agent mailboxes", "IMAP
//! source").
//!
//! A self-hosted deployment can receive its agent mailboxes through a
//! **dedicated catch-all mailbox** on its mail domain that the server polls
//! (`[inbound-email.imap]`, password in `AH_INBOUND_EMAIL_IMAP_PASSWORD`).
//! Every poll logs in **once** and uses that one session for the whole cycle:
//! it fetches the unseen messages (by UID) without marking them, and for each:
//!
//! 1. takes its original envelope recipient from the **topmost** occurrence of
//!    the configured trace header (`Delivered-To` by default), and nothing
//!    else — never `To:`/`Cc:`, never a deeper or different header
//!    ([`ah_credentials::email_imap_source::original_recipient`] documents why),
//!    and routes it through the address template; a message without one keeps
//!    the [`RecipientRoute::Missing`](super::envelope::RecipientRoute::Missing)
//!    route, which purpose dispatch drops and audits (`no_original_recipient`);
//! 2. hands it to [`InboundEmailApi::ingest`] — DKIM and DMARC alignment by the
//!    shared verifier, then the same purpose dispatch as the inbound message
//!    API: login mail into the database-backed login mailboxes, named purposes
//!    into the Email Channel;
//! 3. marks it seen once ingestion has decided (accepted, dropped, or refused
//!    as permanently unusable). A transient failure (DNS, a full dispatch
//!    queue) leaves it unseen and ends the poll, so the next poll retries it.
//!
//! Providers (Gmail / Google Workspace, Fastmail) throttle or lock out an
//! account that logs in repeatedly, so marking never opens a connection of its
//! own. If the session fails mid-cycle (a dropped connection, a timeout), the
//! cycle ends there without reconnecting: the messages not yet marked stay
//! unseen, and the next poll logs in afresh.
//!
//! Mail is marked seen only after dispatch has it, so a crash between the two
//! delivers a message twice at most; login mail is single-use (the second copy
//! is a `duplicate`) and the Email Channel deduplicates by `Message-ID`.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Bytes;
use chrono::Utc;
use zeroize::Zeroizing;

use ah_bot_manager::adapters::email::EmailError;
use ah_bot_manager::adapters::email::imap::{
    ImapEndpoint, ImapMailboxSession, ImapTls, ImapTransport,
};
use ah_config_types::inbound_email::{ImapRecipientHeader, InboundEmailConfig};
use ah_credentials::email_imap_source::{
    MailboxError, OriginalRecipient, RawInboundMessage, RawMailboxReader, RawMailboxSession,
    original_recipient,
};

use super::envelope::EnvelopeRecipient;
use super::{InboundEmailApi, InboundRejection, SourceDelivery};

/// Environment variable carrying the catch-all mailbox's password.
pub const IMAP_PASSWORD_ENV: &str = "AH_INBOUND_EMAIL_IMAP_PASSWORD";

/// The source name recorded in dispatch audit records.
pub const IMAP_SOURCE: &str = "imap";

/// The most messages one poll fetches; the rest wait for the next poll.
pub const MAX_MESSAGES_PER_POLL: usize = 100;

/// The catch-all mailbox's password, a runtime secret. `Debug` redacts it.
/// One pointer wide, because it travels inside `ServerConfig`.
#[derive(Clone)]
pub struct ImapPassword(Arc<Zeroizing<String>>);

impl ImapPassword {
    /// The password from its runtime-secret value; absent or empty is `None`.
    pub fn from_env_value(raw: Option<&str>) -> Option<Self> {
        raw.filter(|raw| !raw.is_empty())
            .map(|raw| Self(Arc::new(Zeroizing::new(raw.to_string()))))
    }

    /// Read [`IMAP_PASSWORD_ENV`] from the process environment.
    pub fn from_process_env() -> Option<Self> {
        let raw = ah_proc_contain::server_secrets::var(IMAP_PASSWORD_ENV).ok().map(Zeroizing::new);
        Self::from_env_value(raw.as_deref().map(String::as_str))
    }
}

impl std::fmt::Debug for ImapPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ImapPassword(<redacted>)")
    }
}

/// A [`RawMailboxReader`] over a real IMAP mailbox ([`ImapEndpoint`]).
#[derive(Debug, Clone)]
pub struct ImapMailboxReader {
    endpoint: ImapEndpoint,
}

impl ImapMailboxReader {
    /// A reader over `endpoint`.
    pub fn new(endpoint: ImapEndpoint) -> Self {
        Self { endpoint }
    }
}

#[async_trait]
impl RawMailboxReader for ImapMailboxReader {
    async fn open(&self) -> Result<Box<dyn RawMailboxSession>, MailboxError> {
        let session = self
            .endpoint
            .connect()
            .await
            .map_err(|e| MailboxError::Transport(e.to_string()))?;
        Ok(Box::new(ImapReaderSession(session)))
    }
}

/// One poll cycle's IMAP session (one connection, one login).
#[derive(Debug)]
struct ImapReaderSession(ImapMailboxSession);

#[async_trait]
impl RawMailboxSession for ImapReaderSession {
    async fn fetch_unseen(&mut self) -> Result<Vec<RawInboundMessage>, MailboxError> {
        let messages = self
            .0
            .fetch_unseen(MAX_MESSAGES_PER_POLL)
            .await
            .map_err(|e| MailboxError::Transport(e.to_string()))?;
        Ok(messages
            .into_iter()
            .map(|message| RawInboundMessage {
                uid: message.uid,
                raw: message.raw,
            })
            .collect())
    }

    async fn mark_seen(&mut self, uid: u32) -> Result<(), MailboxError> {
        self.0.mark_seen(uid).await.map_err(|e| MailboxError::Transport(e.to_string()))
    }

    async fn close(self: Box<Self>) {
        self.0.logout().await;
    }
}

/// What one poll did, for logs and tests. Counts only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PollReport {
    /// Messages fetched.
    pub fetched: usize,
    /// Messages handed to purpose dispatch (or dropped by the sender's DMARC
    /// policy) and marked seen.
    pub ingested: usize,
    /// Messages refused as permanently unusable (not a message, too large)
    /// and marked seen.
    pub refused: usize,
    /// Messages left unseen for the next poll after a transient failure.
    pub deferred: usize,
}

/// The IMAP inbound source: polls a catch-all mailbox into the shared inbound
/// path (module documentation).
pub struct ImapInboundSource {
    reader: Arc<dyn RawMailboxReader>,
    api: Arc<InboundEmailApi>,
    header: ImapRecipientHeader,
}

impl std::fmt::Debug for ImapInboundSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImapInboundSource")
            .field("header", &self.header)
            .finish_non_exhaustive()
    }
}

impl ImapInboundSource {
    /// A source reading `reader`, routing by `header`, ingesting through `api`.
    pub fn new(
        reader: Arc<dyn RawMailboxReader>,
        api: Arc<InboundEmailApi>,
        header: ImapRecipientHeader,
    ) -> Self {
        Self {
            reader,
            api,
            header,
        }
    }

    /// The source a server runs for its `[inbound-email]` section, or `None`
    /// when the section has no `imap` table. Refuses an `imap` table that is
    /// invalid, on a deployment without inbound mailboxes (nothing to route
    /// to), or without its password.
    pub fn from_config(
        config: &InboundEmailConfig,
        password: Option<&ImapPassword>,
        api: Arc<InboundEmailApi>,
    ) -> Result<Option<(Self, Duration)>, String> {
        let Some(imap) = config.imap.as_ref() else {
            return Ok(None);
        };
        imap.validate()?;
        if api.settings().address_template.is_none() {
            return Err(
                "inbound-email.imap needs inbound-email.mail-domain or inbound-email.address-template: \
                 messages are routed by their recipient's mailbox"
                    .to_string(),
            );
        }
        let password = password.ok_or_else(|| {
            format!("inbound-email.imap is configured but {IMAP_PASSWORD_ENV} is not set")
        })?;
        let endpoint = ImapEndpoint {
            host: imap.host.trim().to_string(),
            port: imap.effective_port(),
            tls: imap.effective_tls().then(|| Arc::new(RustlsImapTls) as Arc<dyn ImapTls>),
            username: imap.username.trim().to_string(),
            password: Zeroizing::new(password.0.as_str().to_string()),
            mailbox: imap.effective_mailbox().to_string(),
        };
        if endpoint.tls.is_none() {
            tracing::warn!(host = %endpoint.host, "inbound email: the IMAP source connects without TLS");
        }
        let interval = Duration::from_secs(imap.effective_poll_interval_seconds()?);
        Ok(Some((
            Self::new(
                Arc::new(ImapMailboxReader::new(endpoint)),
                api,
                imap.effective_recipient_header(),
            ),
            interval,
        )))
    }

    /// Poll the mailbox once (module documentation): one session, closed at
    /// the end of the cycle whatever its outcome.
    pub async fn poll_once(&self) -> Result<PollReport, MailboxError> {
        let mut session = self.reader.open().await?;
        let result = self.poll_session(session.as_mut()).await;
        session.close().await;
        result
    }

    /// Fetch and process the unseen messages on `session`. A session error
    /// (the connection dropped, a command timed out) ends the cycle at once:
    /// it is never retried on a new connection here, and every message not yet
    /// marked stays unseen for the next poll.
    async fn poll_session(
        &self,
        session: &mut dyn RawMailboxSession,
    ) -> Result<PollReport, MailboxError> {
        let messages = session.fetch_unseen().await?;
        let mut report = PollReport {
            fetched: messages.len(),
            ..PollReport::default()
        };
        for message in messages {
            let uid = message.uid;
            let recipient = match original_recipient(&message.raw, self.header) {
                OriginalRecipient::Address(address) => EnvelopeRecipient::route(
                    &address,
                    self.api.settings().address_template.as_ref(),
                ),
                OriginalRecipient::Missing | OriginalRecipient::Malformed => {
                    EnvelopeRecipient::missing()
                }
            };
            let delivery = SourceDelivery {
                raw: Bytes::from(message.raw),
                envelope_to: vec![recipient],
                envelope_from: None,
                received_at: Utc::now(),
                source: IMAP_SOURCE.to_string(),
                delivery_id: format!("uid-{uid}"),
            };
            match self.api.ingest(delivery).await {
                Ok(_) => report.ingested += 1,
                Err(InboundRejection::Unavailable(reason)) => {
                    // Leave it (and the rest) unseen for the next poll.
                    tracing::warn!(uid, reason, "inbound email: IMAP message deferred");
                    report.deferred = report.fetched - report.ingested - report.refused;
                    return Ok(report);
                }
                Err(rejection) => {
                    tracing::warn!(uid, error = %rejection, "inbound email: IMAP message refused");
                    report.refused += 1;
                }
            }
            // Marked as soon as ingestion decided, on the same session, so a
            // dropped connection later in the cycle loses no decided message
            // (a decided but unmarked one is redelivered at most once; see
            // the module documentation).
            session.mark_seen(uid).await?;
        }
        Ok(report)
    }

    /// Poll every `interval` until the task is aborted. A failed poll is
    /// logged and retried at the next tick.
    pub fn spawn(self: Arc<Self>, interval: Duration) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                match self.poll_once().await {
                    Ok(report) if report.fetched > 0 => {
                        tracing::info!(?report, "inbound email: IMAP poll");
                    }
                    Ok(_) => {}
                    Err(error) => {
                        tracing::warn!(%error, "inbound email: IMAP poll failed");
                    }
                }
            }
        })
    }
}

/// Implicit TLS for the IMAP source, trusting the platform's root
/// certificates (`rustls-native-certs`, which honours `SSL_CERT_FILE` /
/// `SSL_CERT_DIR`).
#[derive(Debug, Clone, Copy)]
pub struct RustlsImapTls;

#[async_trait]
impl ImapTls for RustlsImapTls {
    async fn wrap(
        &self,
        host: &str,
        tcp: tokio::net::TcpStream,
    ) -> Result<Box<dyn ImapTransport>, EmailError> {
        use tokio_util::compat::TokioAsyncReadCompatExt;

        let mut roots = rustls::RootCertStore::empty();
        let native = rustls_native_certs::load_native_certs();
        for cert in native.certs {
            // A certificate the store cannot parse is skipped, as browsers do.
            let _ = roots.add(cert);
        }
        if roots.is_empty() {
            return Err(EmailError::Imap(format!(
                "no trusted root certificates available for IMAP TLS ({} load errors)",
                native.errors.len()
            )));
        }
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|e| EmailError::Imap(format!("TLS configuration: {e}")))?
        .with_root_certificates(roots)
        .with_no_client_auth();
        let server_name = rustls::pki_types::ServerName::try_from(host.to_string())
            .map_err(|e| EmailError::Imap(format!("TLS server name {host}: {e}")))?;
        let tls = tokio_rustls::TlsConnector::from(Arc::new(config))
            .connect(server_name, tcp)
            .await
            .map_err(|e| EmailError::Imap(format!("TLS handshake with {host}: {e}")))?;
        Ok(Box::new(tls.compat()))
    }
}
