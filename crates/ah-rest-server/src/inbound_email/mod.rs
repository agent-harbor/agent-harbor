// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The provider-neutral inbound message API:
//! `POST /api/v1/inbound-email/messages`
//! (`specs/Communication-Channels.md` §"The inbound message API").
//!
//! Every external mail provider reaches Agent Harbor through this one
//! endpoint; provider specifics live in small adapters outside the product
//! core (the hosted platform's Cloudflare Email Worker, an operator's MTA
//! hook, …). A request carries the raw RFC 5322 message
//! ([RFC 5322](https://www.rfc-editor.org/rfc/rfc5322)) byte-for-byte as its
//! `message/rfc822` body, the SMTP envelope in headers ([`envelope`]), and an
//! HMAC signature under the adapter's own key ([`signature`], [`keyring`]).
//!
//! Processing order, chosen so that nothing about the message is examined
//! before the request is authenticated:
//!
//! 1. `Content-Type`, the signature header and the envelope headers are
//!    checked for form (`400`; a missing signature is `401`);
//! 2. the key id must be configured and not revoked, and the timestamp within
//!    the window (`401`) — all before the body is read;
//! 3. the body is read up to the size limit (`413`) and the HMAC verified
//!    (`401`);
//! 4. the nonce is claimed ([`nonce`]): a reused nonce on different content is
//!    `401`; a retry of an accepted delivery is acknowledged `202` without
//!    reprocessing; a retry racing an in-flight one is `503`;
//! 5. the message is parsed (`400` when it is not a message), its sender
//!    verified — DKIM and DMARC alignment, by Agent Harbor itself
//!    ([`ah_bot_manager::InboundMailAuthenticator`]) — and its envelope
//!    recipients routed through the address model;
//! 6. it is handed to the dispatch seam ([`sink`]) and acknowledged `202`;
//!    purpose dispatch ([`dispatch`], [`handlers`]) consumes it from there. A
//!    message whose From domain's DMARC policy is `p=reject` and which is not
//!    authenticated is dropped instead (still `202`: retrying cannot change the
//!    verdict).
//!
//! Failures the adapter should retry (storage, a temporary DNS failure while
//! fetching a DKIM key, a full dispatch queue) are `503` with `Retry-After`,
//! and release the nonce so the retry is processed.
//!
//! Steps 5-6 are shared with the self-hosted backends (Inbound Email M8):
//! the relay webhooks ([`relay`]) and the IMAP source ([`imap`]) authenticate
//! their own transport, then hand the raw message and its envelope
//! recipients to [`InboundEmailApi::ingest`], so every source gets the same
//! sender verification, routing and purpose dispatch.

pub mod audit;
pub mod dispatch;
pub mod envelope;
pub mod handlers;
pub mod imap;
pub mod keyring;
pub mod login_audit;
pub mod nonce;
pub mod relay;
pub mod signature;
pub mod sink;

use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, header};
use chrono::{DateTime, Utc};
use futures::{FutureExt, StreamExt};

use ah_bot_manager::adapters::email::relay::MailgunReplayCache;
use ah_bot_manager::{InboundMailAuthenticator, MailAuthError, MailAuthVerdict};
use ah_config_types::inbound_email::InboundEmailConfig;
use ah_credentials::inbound_address::AddressTemplate;
use ah_credentials::login_sender_profiles::{DeploymentProfileDefinition, LoginSenderProfiles};
use ah_local_db::{Database, NonceClaim, NonceState};

use self::envelope::{EnvelopeHeaders, EnvelopeRecipient, SIGNATURE_HEADER};
use self::keyring::InboundEmailKeyring;
use self::nonce::{DbInboundNonceStore, InboundNonceStore, UnavailableNonceStore};
use self::relay::RelaySecrets;
use self::signature::{SignatureHeader, SignedRequest, body_sha256_hex, verify_signature};
use self::sink::{
    AcceptedInboundMessage, DEFAULT_QUEUE_CAPACITY, InboundMessageQueue, InboundMessageReceiver,
    InboundMessageSink,
};

/// The route path, relative to the server root.
pub const INBOUND_MESSAGES_PATH: &str = "/api/v1/inbound-email/messages";

/// The media type of the request body.
pub const MESSAGE_RFC822: &str = "message/rfc822";

/// Seconds an adapter is asked to wait before retrying a `503`.
pub const RETRY_AFTER_SECS: u64 = 30;

/// Validated, non-secret settings of the API.
#[derive(Debug, Clone)]
pub struct InboundEmailSettings {
    /// Largest accepted body, in bytes.
    pub max_message_bytes: usize,
    /// Allowed difference between a signature timestamp and the server clock,
    /// in seconds, in either direction.
    pub signature_window_secs: i64,
    /// The deployment's inbound address template, when it has inbound
    /// mailboxes.
    pub address_template: Option<AddressTemplate>,
    /// Requests a minute the front door admits to [`INBOUND_MESSAGES_PATH`]
    /// per adapter key ([`InboundEmailApi::rate_limit_key_id`]); requests
    /// without a usable signature header keep the per-client-IP limit.
    pub adapter_requests_per_minute: u32,
    /// The sender profiles a pending login on a login mailbox may name: the
    /// built-ins plus `inbound-email.login-sender-profiles`
    /// (`/api/v1/login-mailboxes`, [`crate::handlers::login_mailboxes`]).
    pub login_sender_profiles: LoginSenderProfiles,
    /// How many login mailboxes one user may set up
    /// (`inbound-email.max-login-mailboxes-per-user`).
    pub max_login_mailboxes_per_user: u64,
}

impl InboundEmailSettings {
    /// Settings from the `[inbound-email]` section, validated.
    pub fn from_config(config: &InboundEmailConfig) -> Result<Self, String> {
        let max_message_bytes =
            usize::try_from(config.effective_max_message_bytes()?).map_err(|_| {
                "inbound-email.max-message-bytes does not fit this platform".to_string()
            })?;
        let signature_window_secs = i64::try_from(config.effective_signature_window_seconds()?)
            .map_err(|_| "inbound-email.signature-window-seconds is too large".to_string())?;
        let address_template = AddressTemplate::from_config(config)
            .map_err(|e| format!("inbound-email address configuration: {e}"))?;
        let adapter_requests_per_minute = config.effective_adapter_requests_per_minute()?;
        let login_sender_profiles = LoginSenderProfiles::with_deployment_profiles(
            config.login_sender_profiles.iter().flatten().map(|profile| {
                DeploymentProfileDefinition {
                    name: profile.name.clone(),
                    sender_domains: profile.sender_domains.clone(),
                    subject_contains: profile.subject_contains.clone(),
                }
            }),
        )
        .map_err(|e| format!("inbound-email.login-sender-profiles: {e}"))?;
        let max_login_mailboxes_per_user = config.effective_max_login_mailboxes_per_user()?;
        Ok(Self {
            max_message_bytes,
            signature_window_secs,
            address_template,
            adapter_requests_per_minute,
            login_sender_profiles,
            max_login_mailboxes_per_user,
        })
    }
}

impl Default for InboundEmailSettings {
    fn default() -> Self {
        // The defaults of an empty section always validate.
        Self {
            max_message_bytes: ah_config_types::inbound_email::DEFAULT_MAX_MESSAGE_BYTES as usize,
            signature_window_secs: ah_config_types::inbound_email::DEFAULT_SIGNATURE_WINDOW_SECONDS
                as i64,
            address_template: None,
            adapter_requests_per_minute:
                ah_config_types::inbound_email::DEFAULT_ADAPTER_REQUESTS_PER_MINUTE,
            login_sender_profiles: LoginSenderProfiles::built_in(),
            max_login_mailboxes_per_user:
                ah_config_types::inbound_email::DEFAULT_MAX_LOGIN_MAILBOXES_PER_USER,
        }
    }
}

/// How a request was acknowledged (`202`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboundAcceptance {
    /// The message was handed to the dispatch seam.
    Accepted,
    /// The message was dropped because its From domain's DMARC policy rejects
    /// unauthenticated mail.
    DroppedByDmarc,
    /// A retry of a delivery that was already accepted; not reprocessed.
    Duplicate,
}

/// A message from a source that authenticated its own transport — a relay
/// webhook (the provider's signature) or the IMAP source (the server's own
/// login to the mailbox) — ready for [`InboundEmailApi::ingest`].
///
/// `Debug` prints sizes and metadata only.
pub struct SourceDelivery {
    /// The raw RFC 5322 message, byte-for-byte.
    pub raw: Bytes,
    /// The envelope recipients, already routed through the address template
    /// ([`EnvelopeRecipient::route`], or [`EnvelopeRecipient::missing`]).
    pub envelope_to: Vec<EnvelopeRecipient>,
    /// The envelope sender, when the source knows it. Informational.
    pub envelope_from: Option<String>,
    /// When the source received the message.
    pub received_at: DateTime<Utc>,
    /// The source, recorded where the inbound message API records the adapter
    /// key id: `imap`, `relay:mailgun`, `relay:sendgrid`, `relay:postmark`.
    pub source: String,
    /// The source's delivery id, recorded where the API records the nonce.
    pub delivery_id: String,
}

impl std::fmt::Debug for SourceDelivery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceDelivery")
            .field("raw_len", &self.raw.len())
            .field("envelope_to", &self.envelope_to.len())
            .field("received_at", &self.received_at)
            .field("source", &self.source)
            .field("delivery_id", &self.delivery_id)
            .finish_non_exhaustive()
    }
}

/// Why a request was refused. The `Display` text is safe to return to the
/// adapter and to log: it never contains key material or message content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InboundRejection {
    /// `400`: the request or the message is malformed.
    #[error("malformed request: {0}")]
    Malformed(String),
    /// `401`: authentication failed. The reason is logged, not returned.
    #[error("unauthorized: {0}")]
    Unauthorized(&'static str),
    /// `413`: the body exceeds the size limit.
    #[error("the message exceeds {0} bytes")]
    TooLarge(usize),
    /// `503`: a transient failure; the adapter should retry.
    #[error("temporarily unavailable: {0}")]
    Unavailable(String),
}

/// The inbound message API service: settings, keys, replay store, sender
/// authenticator and dispatch seam.
pub struct InboundEmailApi {
    settings: InboundEmailSettings,
    keyring: InboundEmailKeyring,
    nonces: Arc<dyn InboundNonceStore>,
    authenticator: InboundMailAuthenticator,
    sink: Arc<dyn InboundMessageSink>,
    /// The receiver of the default queue, until the dispatcher takes it.
    receiver: Mutex<Option<InboundMessageReceiver>>,
    /// The deployment's relay-provider webhook secrets ([`relay`]).
    relay: RelaySecrets,
    /// The server's Mailgun token store ([`Self::mailgun_replay_cache`]).
    mailgun_replay: Arc<MailgunReplayCache>,
}

impl std::fmt::Debug for InboundEmailApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InboundEmailApi")
            .field("settings", &self.settings)
            .field("keyring", &self.keyring)
            .field("relay", &self.relay)
            .finish_non_exhaustive()
    }
}

impl InboundEmailApi {
    /// Assemble the service from its parts. `sink` receives accepted
    /// messages; [`Self::take_receiver`] returns `None` for a service built
    /// this way.
    pub fn new(
        settings: InboundEmailSettings,
        keyring: InboundEmailKeyring,
        nonces: Arc<dyn InboundNonceStore>,
        authenticator: InboundMailAuthenticator,
        sink: Arc<dyn InboundMessageSink>,
    ) -> Self {
        Self {
            settings,
            keyring,
            nonces,
            authenticator,
            sink,
            receiver: Mutex::new(None),
            relay: RelaySecrets::default(),
            mailgun_replay: Arc::new(MailgunReplayCache::new()),
        }
    }

    /// The same service, accepting the relay providers whose webhook secrets
    /// `relay` carries ([`relay`]).
    pub fn with_relay_secrets(mut self, relay: RelaySecrets) -> Self {
        self.relay = relay;
        self
    }

    /// The relay-provider webhook secrets.
    pub fn relay_secrets(&self) -> &RelaySecrets {
        &self.relay
    }

    /// The sender authenticator, whose DNS also verifies the sender a
    /// purpose handler acts on
    /// ([`InboundMailAuthenticator::verify_sender`]).
    pub fn authenticator(&self) -> &InboundMailAuthenticator {
        &self.authenticator
    }

    /// The same service, recording Mailgun tokens in `cache` instead of a
    /// fresh [`MailgunReplayCache::new`] (a test bounds each scope's share
    /// with [`MailgunReplayCache::with_capacity_per_scope`]).
    pub fn with_mailgun_replay_cache(mut self, cache: Arc<MailgunReplayCache>) -> Self {
        self.mailgun_replay = cache;
        self
    }

    /// The server's one Mailgun token store: every verified Mailgun webhook
    /// token is consumed in it, so a captured request cannot be replayed
    /// while its timestamp is in the window (Mailgun's signature covers
    /// `timestamp + token`, not the body; `specs/Communication-Channels.md`
    /// § "Inbound authentication", "Mailgun tokens"). Both Mailgun routes
    /// share it: a token is spent for the signing key that verified it, on
    /// either route, and charged to its key holder's share — the deployment's
    /// relay webhook ([`relay`]) to [`MailgunReplayScope::Deployment`], the
    /// Email Channel's per-install relay webhook (`handlers::email_relay`) to
    /// [`MailgunReplayScope::Tenant`] of the install row's tenant, never a
    /// tenant named by the request. The store is in memory: a restart empties
    /// it, and each server process keeps its own.
    ///
    /// [`MailgunReplayScope::Deployment`]: ah_bot_manager::adapters::email::relay::MailgunReplayScope::Deployment
    /// [`MailgunReplayScope::Tenant`]: ah_bot_manager::adapters::email::relay::MailgunReplayScope::Tenant
    pub fn mailgun_replay_cache(&self) -> &MailgunReplayCache {
        &self.mailgun_replay
    }

    /// The adapter key id a request to [`INBOUND_MESSAGES_PATH`] carries, when
    /// its `X-AH-Signature` header names a configured, unrevoked key and its
    /// timestamp is within the signature window — the checks step 2 makes
    /// before the body is read. The front door rate-limits such requests per
    /// key instead of per client IP (`specs/Communication-Channels.md`, "Rate
    /// limits"). The HMAC is not verified here (it covers the body), so a
    /// party that knows a key id — key ids are not secret — can spend that
    /// key's allowance with requests the handler then refuses `401`; it cannot
    /// get anything accepted, and the adapter retries `429` with backoff.
    pub fn rate_limit_key_id(&self, headers: &HeaderMap) -> Option<String> {
        let mut values = headers.get_all(SIGNATURE_HEADER).iter();
        let (Some(value), None) = (values.next(), values.next()) else {
            return None;
        };
        let signature = SignatureHeader::parse(value.to_str().ok()?).ok()?;
        self.keyring.secret(&signature.key_id).ok()?;
        let now = Utc::now().timestamp();
        ((now - signature.timestamp_secs).abs() <= self.settings.signature_window_secs)
            .then_some(signature.key_id)
    }

    /// The production service: settings from `config`, nonces in `db`, DNS
    /// from the system resolver, the relay-provider secrets `relay`, and the
    /// default in-process queue whose receiver the dispatcher takes with
    /// [`Self::take_receiver`]. Returned shared, as the server holds it, so
    /// the (large) service is built in this frame only and never moved
    /// through the server's start-up future.
    ///
    /// A host without a usable DNS configuration still starts: sender
    /// verification then fails transiently and signed requests are answered
    /// `503`, which keeps the adapter's messages queued for retry.
    pub fn from_config(
        config: &InboundEmailConfig,
        keyring: InboundEmailKeyring,
        relay: RelaySecrets,
        db: Arc<Database>,
    ) -> Result<Arc<Self>, String> {
        let settings = InboundEmailSettings::from_config(config)?;
        let authenticator = InboundMailAuthenticator::with_system_dns().unwrap_or_else(|err| {
            tracing::warn!(error = %err, "inbound email: no system DNS configuration; sender verification will fail until it is available");
            InboundMailAuthenticator::unavailable("no system DNS configuration")
        });
        let mut api = Self::with_queue(
            settings,
            keyring,
            Arc::new(DbInboundNonceStore::new(db)),
            authenticator,
            DEFAULT_QUEUE_CAPACITY,
        );
        api.relay = relay;
        Ok(Arc::new(api))
    }

    /// A service handing accepted messages to an in-process queue of
    /// `capacity`, whose receiver purpose dispatch takes with
    /// [`Self::take_receiver`] (the server does so at startup).
    pub fn with_queue(
        settings: InboundEmailSettings,
        keyring: InboundEmailKeyring,
        nonces: Arc<dyn InboundNonceStore>,
        authenticator: InboundMailAuthenticator,
        capacity: usize,
    ) -> Self {
        let (queue, receiver) = InboundMessageQueue::new(capacity);
        let mut api = Self::new(settings, keyring, nonces, authenticator, Arc::new(queue));
        api.receiver = Mutex::new(Some(receiver));
        api
    }

    /// A service with no adapter keys: every request is refused `401` before
    /// anything else is consulted. For embedders and tests that construct an
    /// [`crate::state::AppState`] without a database.
    pub fn unconfigured() -> Self {
        let (queue, _receiver) = InboundMessageQueue::new(1);
        Self::new(
            InboundEmailSettings::default(),
            InboundEmailKeyring::empty(),
            Arc::new(UnavailableNonceStore),
            InboundMailAuthenticator::unavailable("inbound email is not configured"),
            Arc::new(queue),
        )
    }

    /// The validated settings.
    pub fn settings(&self) -> &InboundEmailSettings {
        &self.settings
    }

    /// Take the default queue's receiver (once). The server calls this at
    /// startup and drains it with purpose dispatch ([`dispatch`]).
    pub fn take_receiver(&self) -> Option<InboundMessageReceiver> {
        self.receiver.lock().ok().and_then(|mut slot| slot.take())
    }

    /// Process one request. `path` is the request path as received, without
    /// the query string.
    pub async fn process(
        self: &Arc<Self>,
        path: &str,
        headers: &HeaderMap,
        body: Body,
    ) -> Result<InboundAcceptance, InboundRejection> {
        check_content_type(headers)?;
        let signature = signature_header(headers)?;
        let envelope = EnvelopeHeaders::from_headers(headers)
            .map_err(|e| InboundRejection::Malformed(e.to_string()))?;

        let key_id = signature.key_id.as_str();
        let secret = self.keyring.secret(key_id).map_err(|rejection| {
            tracing::warn!(
                key_id,
                reason = rejection.as_str(),
                "inbound email: request refused"
            );
            InboundRejection::Unauthorized(rejection.as_str())
        })?;
        let now = chrono::Utc::now().timestamp();
        if (now - signature.timestamp_secs).abs() > self.settings.signature_window_secs {
            tracing::warn!(
                key_id,
                reason = "stale_timestamp",
                "inbound email: request refused"
            );
            return Err(InboundRejection::Unauthorized("stale_timestamp"));
        }

        let raw = read_body(headers, body, self.settings.max_message_bytes).await?;
        let body_hash = body_sha256_hex(&raw);
        let signed = SignedRequest {
            method: "POST",
            path,
            timestamp: &signature.timestamp,
            nonce: &signature.nonce,
            envelope_from: &envelope.envelope_from,
            received_at: &envelope.received_at_raw,
            envelope_to: &envelope.envelope_to,
            body_sha256_hex: &body_hash,
        };
        if !verify_signature(secret, &signed.canonical_string(), &signature.signature) {
            tracing::warn!(
                key_id,
                reason = "bad_signature",
                "inbound email: request refused"
            );
            return Err(InboundRejection::Unauthorized("bad_signature"));
        }

        // The claim outlives every instant at which this signed request could
        // still pass the timestamp check, so a captured request cannot be
        // replayed after its claim expires.
        let claim = NonceClaimRequest {
            key_id: signature.key_id.clone(),
            nonce: signature.nonce.clone(),
            request_digest: signed.request_digest(),
            expires_at: now.max(signature.timestamp_secs) + self.settings.signature_window_secs,
            now,
        };

        // From the claim on, the work runs in its own task: if the adapter
        // disconnects mid-request the handler future is dropped, but the claim
        // is still settled (accepted or released) instead of lingering as
        // `pending` and answering the adapter's retries 503 until it expires.
        let api = Arc::clone(self);
        tokio::spawn(async move { api.claim_and_accept(claim, raw, envelope).await })
            .await
            .unwrap_or_else(|err| {
                tracing::error!(error = %err, "inbound email: processing task failed");
                Err(InboundRejection::Unavailable(
                    "processing failed".to_string(),
                ))
            })
    }

    /// Step 4 onwards: claim the nonce, process, then settle the claim.
    async fn claim_and_accept(
        &self,
        claim: NonceClaimRequest,
        raw: Bytes,
        envelope: EnvelopeHeaders,
    ) -> Result<InboundAcceptance, InboundRejection> {
        let key_id = claim.key_id.as_str();
        let nonce = claim.nonce.as_str();
        match self
            .nonces
            .claim(
                key_id,
                nonce,
                &claim.request_digest,
                claim.expires_at,
                claim.now,
            )
            .await
        {
            Ok(NonceClaim::Claimed) => {}
            Ok(NonceClaim::Duplicate {
                same_request: false,
                ..
            }) => {
                tracing::warn!(
                    key_id,
                    nonce,
                    reason = "replayed_nonce",
                    "inbound email: request refused"
                );
                return Err(InboundRejection::Unauthorized("replayed_nonce"));
            }
            Ok(NonceClaim::Duplicate {
                state: NonceState::Accepted,
                same_request: true,
            }) => {
                tracing::info!(
                    key_id,
                    nonce,
                    "inbound email: duplicate delivery acknowledged"
                );
                return Ok(InboundAcceptance::Duplicate);
            }
            Ok(NonceClaim::Duplicate {
                state: NonceState::Pending,
                same_request: true,
            }) => {
                return Err(InboundRejection::Unavailable(
                    "the same delivery is being processed".to_string(),
                ));
            }
            Err(err) => {
                tracing::warn!(key_id, error = %err, "inbound email: nonce store unavailable");
                return Err(InboundRejection::Unavailable(
                    "replay store unavailable".to_string(),
                ));
            }
        }

        // Parsing and DKIM verification run third-party code over
        // attacker-supplied bytes. A panic there must still settle the claim
        // (released below, so the retry is processed) instead of leaving it
        // `pending` until it expires.
        let outcome = AssertUnwindSafe(self.accept(raw, envelope, key_id, nonce))
            .catch_unwind()
            .await
            .unwrap_or_else(|_| {
                tracing::error!(key_id, nonce, "inbound email: processing panicked");
                Err(InboundRejection::Unavailable(
                    "processing failed".to_string(),
                ))
            });
        match &outcome {
            Ok(_) => {
                if let Err(err) = self.nonces.mark_accepted(key_id, nonce).await {
                    // The message is already with the dispatcher. A retry
                    // now sees a pending claim and is asked to wait until the
                    // claim expires; dispatch is idempotent for credential
                    // purposes (single-use correlation).
                    tracing::warn!(key_id, nonce, error = %err, "inbound email: could not mark the nonce accepted");
                }
            }
            Err(_) => {
                if let Err(err) = self.nonces.release(key_id, nonce).await {
                    tracing::warn!(key_id, nonce, error = %err, "inbound email: could not release the nonce");
                }
            }
        }
        outcome
    }

    /// Steps 5-6 for a signed request: route the envelope headers' recipients,
    /// then [`Self::ingest`].
    async fn accept(
        &self,
        raw: Bytes,
        envelope: EnvelopeHeaders,
        key_id: &str,
        nonce: &str,
    ) -> Result<InboundAcceptance, InboundRejection> {
        let envelope_to = envelope
            .envelope_to
            .iter()
            .map(|address| {
                EnvelopeRecipient::route(address, self.settings.address_template.as_ref())
            })
            .collect();
        self.ingest(SourceDelivery {
            raw,
            envelope_to,
            envelope_from: envelope.envelope_sender().map(str::to_string),
            received_at: envelope.received_at,
            source: key_id.to_string(),
            delivery_id: nonce.to_string(),
        })
        .await
    }

    /// Verify the sender of `delivery` — DKIM and DMARC alignment, by Agent
    /// Harbor itself — and hand it to purpose dispatch: the processing every
    /// inbound source shares once its transport is authenticated (the signed
    /// API, a relay webhook's provider signature, the IMAP source's own
    /// mailbox login).
    ///
    /// Outcomes: [`InboundAcceptance::Accepted`] (dispatch has it), or
    /// [`InboundAcceptance::DroppedByDmarc`]; [`InboundRejection::TooLarge`]
    /// above `max-message-bytes`, [`InboundRejection::Malformed`] when it is not
    /// a message (both permanent), [`InboundRejection::Unavailable`] when DNS
    /// or the dispatch queue failed transiently (retry later).
    pub async fn ingest(
        &self,
        delivery: SourceDelivery,
    ) -> Result<InboundAcceptance, InboundRejection> {
        let SourceDelivery {
            raw,
            envelope_to,
            envelope_from,
            received_at,
            source,
            delivery_id,
        } = delivery;
        let key_id = source.as_str();
        let nonce = delivery_id.as_str();
        if raw.len() > self.settings.max_message_bytes {
            return Err(InboundRejection::TooLarge(self.settings.max_message_bytes));
        }
        let authentication = match self.authenticator.authenticate(&raw).await {
            Ok(authentication) => authentication,
            Err(MailAuthError::Malformed(reason)) => {
                return Err(InboundRejection::Malformed(format!(
                    "the body is not an RFC 5322 message: {reason}"
                )));
            }
            Err(MailAuthError::TempError(reason)) => {
                tracing::warn!(
                    key_id,
                    nonce,
                    reason,
                    "inbound email: sender verification failed transiently"
                );
                return Err(InboundRejection::Unavailable(
                    "sender verification failed transiently".to_string(),
                ));
            }
        };
        let verdict = authentication.verdict_label();
        let reason = match &authentication.verdict {
            MailAuthVerdict::Authenticated { .. } => "",
            MailAuthVerdict::Unauthenticated { reason, .. } => reason.as_str(),
        };
        if authentication.dmarc_rejects() {
            tracing::info!(key_id, nonce, reason, from_domain = ?authentication.from_domain, "inbound email: dropped by the sender's DMARC policy");
            return Ok(InboundAcceptance::DroppedByDmarc);
        }

        let recipients = envelope_to.len();
        let message = AcceptedInboundMessage {
            raw,
            envelope_to,
            envelope_from,
            received_at,
            adapter_key_id: source.clone(),
            nonce: delivery_id.clone(),
            authentication,
        };
        self.sink.deliver(message).await.map_err(|err| {
            tracing::warn!(key_id, nonce, error = %err, "inbound email: dispatch unavailable");
            InboundRejection::Unavailable(err.to_string())
        })?;
        // Recipient addresses can carry login tokens: log counts only.
        tracing::info!(
            key_id,
            nonce,
            recipients,
            verdict,
            reason,
            "inbound email: message accepted"
        );
        Ok(InboundAcceptance::Accepted)
    }
}

/// Read a request body, refusing it as soon as it exceeds `limit` bytes,
/// whether declared by `Content-Length` or discovered while a chunked body
/// streams. An empty body is malformed.
async fn read_body(
    headers: &HeaderMap,
    body: Body,
    limit: usize,
) -> Result<Bytes, InboundRejection> {
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|len| len > limit as u64) {
        return Err(InboundRejection::TooLarge(limit));
    }
    let mut buffer = Vec::with_capacity(declared.map_or(0, |len| len as usize).min(limit));
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(|e| InboundRejection::Malformed(format!("the body could not be read: {e}")))?;
        if buffer.len() + chunk.len() > limit {
            return Err(InboundRejection::TooLarge(limit));
        }
        buffer.extend_from_slice(&chunk);
    }
    if buffer.is_empty() {
        return Err(InboundRejection::Malformed("the body is empty".to_string()));
    }
    Ok(Bytes::from(buffer))
}

/// The nonce claim of an authenticated request.
struct NonceClaimRequest {
    key_id: String,
    nonce: String,
    request_digest: String,
    expires_at: i64,
    now: i64,
}

/// `Content-Type` must be `message/rfc822` (parameters are ignored).
fn check_content_type(headers: &HeaderMap) -> Result<(), InboundRejection> {
    let content_type =
        headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).ok_or_else(|| {
            InboundRejection::Malformed(format!("Content-Type must be {MESSAGE_RFC822}"))
        })?;
    let media_type = content_type.split(';').next().unwrap_or("").trim();
    if media_type.eq_ignore_ascii_case(MESSAGE_RFC822) {
        Ok(())
    } else {
        Err(InboundRejection::Malformed(format!(
            "Content-Type must be {MESSAGE_RFC822}"
        )))
    }
}

/// The single `X-AH-Signature` header: absent is `401`, repeated or malformed
/// is `400`.
fn signature_header(headers: &HeaderMap) -> Result<SignatureHeader, InboundRejection> {
    let mut values = headers.get_all(SIGNATURE_HEADER).iter();
    let value = match (values.next(), values.next()) {
        (None, _) => {
            tracing::warn!(
                reason = "missing_signature",
                "inbound email: request refused"
            );
            return Err(InboundRejection::Unauthorized("missing_signature"));
        }
        (Some(_), Some(_)) => {
            return Err(InboundRejection::Malformed(
                "X-AH-Signature is sent more than once".to_string(),
            ));
        }
        (Some(value), None) => value,
    };
    let value = value
        .to_str()
        .map_err(|_| InboundRejection::Malformed("X-AH-Signature is not ASCII".to_string()))?;
    SignatureHeader::parse(value)
        .map_err(|e| InboundRejection::Malformed(format!("X-AH-Signature: {e}")))
}
