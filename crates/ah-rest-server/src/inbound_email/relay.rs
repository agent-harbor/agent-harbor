// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Relay-provider webhooks for agent mailboxes (Inbound Email M8;
//! `specs/Communication-Channels.md` §"Inbound email: agent mailboxes", "Relay
//! webhooks"):
//!
//! | Route                                              | Provider | Provider setting that must be on                        |
//! | -------------------------------------------------- | -------- | ------------------------------------------------------- |
//! | `POST /api/v1/inbound-email/relay/mailgun/mime`    | Mailgun  | route forwards to this URL (ending in `mime`)           |
//! | `POST /api/v1/inbound-email/relay/sendgrid`        | SendGrid | Inbound Parse "POST the raw, full MIME message"         |
//! | `POST /api/v1/inbound-email/relay/postmark`        | Postmark | inbound stream "Include raw email content in JSON payload" |
//!
//! A self-hosted deployment whose mail domain's MX points at one of these
//! providers configures a catch-all route to the deployment's endpoint. Each
//! request is processed as:
//!
//! 1. the provider's own webhook authentication, with the deployment's secret
//!    for that provider (runtime secrets, below) — Mailgun's HMAC over
//!    `timestamp + token`, SendGrid's ECDSA signature of a Parse webhook
//!    security policy, Postmark's HTTP Basic credentials — before anything in
//!    the payload is used (`401` otherwise). Mailgun's signature does not
//!    cover the body, so a verified Mailgun token is also consumed in the
//!    server's token store ([`InboundEmailApi::mailgun_replay_cache`]), for
//!    the key that verified it and charged to the deployment's share: a
//!    second request with the same token verified by the same key — on this
//!    route or a per-install route that uses the same Mailgun account — is
//!    refused `401` as a replay while its timestamp is in the ±300-second
//!    window, with this body or any other (`503` while the share is full);
//! 2. the **raw message** is taken from the payload (`body-mime`, `email`,
//!    `RawEmail`). A payload with only parsed fields is refused `400`, naming
//!    the provider setting: Agent Harbor verifies DKIM itself, which needs the
//!    message byte-for-byte, and a message rebuilt from parsed fields carries
//!    no verifiable signature;
//! 3. the **envelope recipients** come from the provider's envelope fields
//!    (Mailgun `recipient`, SendGrid `envelope.to`, Postmark
//!    `OriginalRecipient`) — never from `To:` — and are routed through the
//!    address template;
//! 4. the message goes through [`InboundEmailApi::ingest`]: DKIM and DMARC
//!    alignment by the shared verifier, then purpose dispatch (login mail into
//!    the database-backed login mailboxes, named purposes into the Email
//!    Channel, anything else dropped and audited).
//!
//! Accepted and DMARC-dropped messages are answered `200` (what the three
//! providers expect); transient failures `503`, which the providers retry.
//!
//! These routes are separate from the Email Channel's per-install relay
//! webhook (`/api/v1/chat/email/relay-webhook/{secret}`), which serves a
//! tenant's own bot mailbox on the tenant's domain under that channel's rules.
//!
//! # Runtime secrets
//!
//! A provider's route is enabled by its secret; without one it answers `404`.
//! Read from the serving environment like the adapter keys, never from the
//! configuration file:
//!
//! * `AH_INBOUND_EMAIL_MAILGUN_SIGNING_KEY` — the Mailgun account's HTTP
//!   webhook signing key;
//! * `AH_INBOUND_EMAIL_SENDGRID_VERIFICATION_KEY` — the `public_key` of the
//!   SendGrid Parse webhook security policy with signature verification
//!   attached to the Inbound Parse host (base64 DER, as SendGrid shows it; PEM
//!   armour is accepted too). Not a secret, but configured with the others;
//! * `AH_INBOUND_EMAIL_POSTMARK_BASIC_AUTH` — `<user>:<password>`, the
//!   credentials put in the Postmark webhook URL.
//!
//! # SendGrid signatures
//!
//! SendGrid signs Inbound Parse requests only when a Parse webhook security
//! policy with signature verification is attached to the Parse host
//! (<https://www.twilio.com/docs/sendgrid/for-developers/parsing-email/securing-your-parse-webhooks>).
//! The scheme is the Event Webhook's
//! (<https://www.twilio.com/docs/sendgrid/for-developers/tracking-events/getting-started-event-webhook-security-features>):
//! `X-Twilio-Email-Event-Webhook-Signature` is the base64 of a DER-encoded
//! ECDSA P-256 / SHA-256 signature over the
//! `X-Twilio-Email-Event-Webhook-Timestamp` value followed by the raw request
//! body, verified with the policy's public key. The route verifies that
//! signature itself (no verifying proxy is needed) and also requires the
//! timestamp to be within [`SENDGRID_MAX_AGE_SECS`] of the server clock, so a
//! captured request cannot be replayed later. The Email Channel's per-install
//! relay webhook keeps its own HMAC scheme (`SendgridVerifier`); it is not
//! used here.

use std::fmt;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, header};
use base64::Engine as _;
use chrono::Utc;
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::{Signature, VerifyingKey};
use p256::pkcs8::DecodePublicKey as _;
use zeroize::Zeroizing;

use ah_bot_manager::adapters::email::relay::sendgrid::{
    SENDGRID_SIGNATURE_HEADER, SENDGRID_TIMESTAMP_HEADER,
};
use ah_bot_manager::adapters::email::relay::{
    MailgunReplayScope, MailgunVerifier, PostmarkAuth, RelayDelivery, RelayParseError,
    RelayProvider, mailgun_delivery, parse_form_body, postmark_delivery, sendgrid_delivery,
};

use super::envelope::{EnvelopeRecipient, MAX_ENVELOPE_RECIPIENTS, check_source_recipient};
use super::{InboundAcceptance, InboundEmailApi, InboundRejection, SourceDelivery, read_body};

/// The Mailgun route path, relative to the server root. Mailgun posts the raw
/// message (`body-mime`) only to a URL ending in `mime`.
pub const MAILGUN_PATH: &str = "/api/v1/inbound-email/relay/mailgun/mime";
/// The SendGrid route path.
pub const SENDGRID_PATH: &str = "/api/v1/inbound-email/relay/sendgrid";
/// The Postmark route path.
pub const POSTMARK_PATH: &str = "/api/v1/inbound-email/relay/postmark";

/// Environment variable carrying the Mailgun webhook signing key.
pub const MAILGUN_SIGNING_KEY_ENV: &str = "AH_INBOUND_EMAIL_MAILGUN_SIGNING_KEY";
/// Environment variable carrying the public key of the SendGrid Parse
/// webhook security policy (module documentation, "SendGrid signatures").
pub const SENDGRID_VERIFICATION_KEY_ENV: &str = "AH_INBOUND_EMAIL_SENDGRID_VERIFICATION_KEY";
/// Environment variable carrying the Postmark Basic credentials (`user:password`).
pub const POSTMARK_BASIC_AUTH_ENV: &str = "AH_INBOUND_EMAIL_POSTMARK_BASIC_AUTH";

/// Allowed difference between a SendGrid request timestamp and the server
/// clock, either way (the window Mailgun's verifier applies too).
pub const SENDGRID_MAX_AGE_SECS: i64 = 300;

/// Payload bytes allowed beyond `max-message-bytes`: the providers send the
/// raw message next to parsed copies of it (text and HTML bodies,
/// attachments), JSON-escaped for Postmark.
const PAYLOAD_OVERHEAD_FACTOR: usize = 3;
const PAYLOAD_OVERHEAD_BYTES: usize = 1024 * 1024;

/// The deployment's relay-provider webhook secrets. `Debug` names the
/// configured providers only.
///
/// Shared behind an `Arc`: it travels inside `ServerConfig` and
/// [`InboundEmailApi`], which the server start-up moves by value through
/// deep async frames, so it is kept one pointer wide.
#[derive(Clone, Default)]
pub struct RelaySecrets {
    inner: std::sync::Arc<RelaySecretValues>,
}

#[derive(Default)]
struct RelaySecretValues {
    mailgun_signing_key: Option<Zeroizing<String>>,
    sendgrid_verification_key: Option<VerifyingKey>,
    postmark_basic_auth: Option<(String, Zeroizing<String>)>,
}

impl fmt::Debug for RelaySecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelaySecrets")
            .field("mailgun", &self.inner.mailgun_signing_key.is_some())
            .field("sendgrid", &self.inner.sendgrid_verification_key.is_some())
            .field("postmark", &self.inner.postmark_basic_auth.is_some())
            .finish()
    }
}

impl RelaySecrets {
    /// Parse the three runtime-secret values (each may be absent or empty). A
    /// malformed value is an error, so a typo cannot silently disable a
    /// provider's authentication. Errors never quote a value.
    pub fn from_env_values(
        mailgun_signing_key: Option<&str>,
        sendgrid_verification_key: Option<&str>,
        postmark_basic_auth: Option<&str>,
    ) -> Result<Self, String> {
        let secret = |name: &str,
                      value: Option<&str>|
         -> Result<Option<Zeroizing<String>>, String> {
            match value.map(str::trim).filter(|v| !v.is_empty()) {
                None => Ok(None),
                Some(v) if v.len() < 16 || !v.bytes().all(|b| b.is_ascii_graphic()) => Err(
                    format!("{name} must be at least 16 printable ASCII characters without spaces"),
                ),
                Some(v) => Ok(Some(Zeroizing::new(v.to_string()))),
            }
        };
        let postmark_basic_auth = match secret(POSTMARK_BASIC_AUTH_ENV, postmark_basic_auth)? {
            None => None,
            Some(value) => {
                let (user, password) = value
                    .split_once(':')
                    .filter(|(user, password)| !user.is_empty() && !password.is_empty())
                    .ok_or_else(|| {
                        format!("{POSTMARK_BASIC_AUTH_ENV} must be <user>:<password>")
                    })?;
                Some((user.to_string(), Zeroizing::new(password.to_string())))
            }
        };
        Ok(Self {
            inner: std::sync::Arc::new(RelaySecretValues {
                mailgun_signing_key: secret(MAILGUN_SIGNING_KEY_ENV, mailgun_signing_key)?,
                sendgrid_verification_key: sendgrid_verification_key
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(parse_sendgrid_verification_key)
                    .transpose()?,
                postmark_basic_auth,
            }),
        })
    }

    /// Read the three variables from the process environment.
    pub fn from_process_env() -> Result<Self, String> {
        // Through `server_secrets::var`: a daemon took these out of its
        // environment at start-up.
        let read = |name| ah_proc_contain::server_secrets::var(name).ok().map(Zeroizing::new);
        let mailgun = read(MAILGUN_SIGNING_KEY_ENV);
        let sendgrid = read(SENDGRID_VERIFICATION_KEY_ENV);
        let postmark = read(POSTMARK_BASIC_AUTH_ENV);
        Self::from_env_values(
            mailgun.as_deref().map(String::as_str),
            sendgrid.as_deref().map(String::as_str),
            postmark.as_deref().map(String::as_str),
        )
    }

    /// Whether `provider`'s route is enabled.
    pub fn is_configured(&self, provider: RelayProvider) -> bool {
        match provider {
            RelayProvider::Mailgun => self.inner.mailgun_signing_key.is_some(),
            RelayProvider::Sendgrid => self.inner.sendgrid_verification_key.is_some(),
            RelayProvider::Postmark => self.inner.postmark_basic_auth.is_some(),
        }
    }
}

/// Why a relay webhook request was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RelayRejection {
    /// `404`: the deployment has no secret for this provider.
    #[error("this relay provider is not configured")]
    NotConfigured,
    /// The status of the inbound path (`400`, `401`, `413`, `503`).
    #[error(transparent)]
    Inbound(#[from] InboundRejection),
}

/// The audit / log name of a provider's source.
fn source_name(provider: RelayProvider) -> &'static str {
    match provider {
        RelayProvider::Mailgun => "relay:mailgun",
        RelayProvider::Sendgrid => "relay:sendgrid",
        RelayProvider::Postmark => "relay:postmark",
    }
}

impl InboundEmailApi {
    /// Process one relay webhook request of `provider` (module
    /// documentation).
    pub async fn receive_relay(
        &self,
        provider: RelayProvider,
        headers: &HeaderMap,
        body: Body,
    ) -> Result<InboundAcceptance, RelayRejection> {
        if !self.relay.is_configured(provider) {
            return Err(RelayRejection::NotConfigured);
        }
        let source = source_name(provider);
        // Postmark authenticates in a header, so a request without its
        // credentials is refused before the body is read.
        if provider == RelayProvider::Postmark {
            self.verify_postmark(headers, source)?;
        }
        let limit = self
            .settings
            .max_message_bytes
            .saturating_mul(PAYLOAD_OVERHEAD_FACTOR)
            .saturating_add(PAYLOAD_OVERHEAD_BYTES);
        let body = read_body(headers, body, limit).await.map_err(|rejection| match rejection {
            // The payload limit is not the message limit the adapter docs name.
            InboundRejection::TooLarge(_) => {
                InboundRejection::TooLarge(self.settings.max_message_bytes)
            }
            other => other,
        })?;
        let delivery = match provider {
            RelayProvider::Mailgun => {
                // Mailgun posts raw-MIME forwards urlencoded; multipart is
                // accepted too.
                let parts = multipart(headers, &body)?;
                let field = |name: &str| {
                    parts
                        .get(name)
                        .and_then(|v| std::str::from_utf8(v).ok())
                        .unwrap_or_default()
                        .to_string()
                };
                let key = self.relay.inner.mailgun_signing_key.as_deref().map(String::as_str);
                // Mailgun signs `timestamp + token` only, so the token is
                // consumed (single use, bound to this body) before anything
                // in the payload is used: a captured request cannot be
                // replayed, with its own body or another (module
                // documentation, step 1).
                MailgunVerifier::verify_and_consume(
                    key.unwrap_or_default().as_bytes(),
                    &field("timestamp"),
                    &field("token"),
                    &field("signature"),
                    &body,
                    Utc::now().timestamp(),
                    self.mailgun_replay_cache().scope(MailgunReplayScope::Deployment),
                )
                .map_err(|err| unauthorized(source, &err))?;
                mailgun_delivery(&parts).map_err(|err| malformed(source, err))?
            }
            RelayProvider::Sendgrid => {
                let header_text = |name: &str| {
                    headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default()
                };
                let timestamp = header_text(SENDGRID_TIMESTAMP_HEADER);
                let key = self
                    .relay
                    .inner
                    .sendgrid_verification_key
                    .as_ref()
                    .ok_or(InboundRejection::Unauthorized("not_configured"))?;
                verify_sendgrid_signature(
                    key,
                    timestamp,
                    &body,
                    header_text(SENDGRID_SIGNATURE_HEADER),
                )
                .map_err(|err| unauthorized(source, &err))?;
                // The signature covers the timestamp; a stale one is a replay.
                let fresh = timestamp
                    .trim()
                    .parse::<i64>()
                    .is_ok_and(|ts| (Utc::now().timestamp() - ts).abs() <= SENDGRID_MAX_AGE_SECS);
                if !fresh {
                    tracing::warn!(
                        source,
                        reason = "stale_timestamp",
                        "inbound email: relay request refused"
                    );
                    return Err(InboundRejection::Unauthorized("stale_timestamp").into());
                }
                let parts = multipart(headers, &body)?;
                sendgrid_delivery(&parts).map_err(|err| malformed(source, err))?
            }
            RelayProvider::Postmark => {
                let value: serde_json::Value = serde_json::from_slice(&body).map_err(|e| {
                    InboundRejection::Malformed(format!("the payload is not JSON: {e}"))
                })?;
                postmark_delivery(&value).map_err(|err| malformed(source, err))?
            }
        };
        let delivery_id = uuid::Uuid::new_v4().simple().to_string();
        let delivery = self.route_relay_delivery(delivery, source, delivery_id)?;
        Ok(self.ingest(delivery).await?)
    }

    fn verify_postmark(&self, headers: &HeaderMap, source: &str) -> Result<(), InboundRejection> {
        let Some((user, password)) = self.relay.inner.postmark_basic_auth.as_ref() else {
            return Err(InboundRejection::Unauthorized("not_configured"));
        };
        let auth = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("");
        PostmarkAuth::verify(auth, user, password).map_err(|err| unauthorized(source, &err))
    }

    /// Check and route the provider's envelope recipients.
    fn route_relay_delivery(
        &self,
        delivery: RelayDelivery,
        source: &str,
        delivery_id: String,
    ) -> Result<SourceDelivery, InboundRejection> {
        let RelayDelivery {
            raw_mime,
            envelope_to,
            envelope_from,
        } = delivery;
        if envelope_to.len() > MAX_ENVELOPE_RECIPIENTS {
            return Err(InboundRejection::Malformed(format!(
                "at most {MAX_ENVELOPE_RECIPIENTS} envelope recipients are accepted"
            )));
        }
        let mut recipients = Vec::with_capacity(envelope_to.len());
        for (index, address) in envelope_to.iter().enumerate() {
            check_source_recipient(address).map_err(|reason| {
                InboundRejection::Malformed(format!(
                    "envelope recipient #{} is not an address: {reason}",
                    index + 1
                ))
            })?;
            recipients.push(EnvelopeRecipient::route(
                address,
                self.settings.address_template.as_ref(),
            ));
        }
        let envelope_from = envelope_from.filter(|sender| check_source_recipient(sender).is_ok());
        tracing::debug!(
            source,
            delivery_id,
            recipients = recipients.len(),
            "inbound email: relay delivery parsed"
        );
        Ok(SourceDelivery {
            raw: Bytes::from(raw_mime),
            envelope_to: recipients,
            envelope_from,
            received_at: Utc::now(),
            source: source.to_string(),
            delivery_id,
        })
    }
}

/// Parse the SendGrid security policy's public key: base64 DER
/// (SubjectPublicKeyInfo), as SendGrid shows it, optionally inside PEM
/// `PUBLIC KEY` armour. Only a P-256 key is accepted. Errors never quote the
/// value.
fn parse_sendgrid_verification_key(value: &str) -> Result<VerifyingKey, String> {
    let base64_text: String =
        value.lines().map(str::trim).filter(|line| !line.starts_with("-----")).collect();
    let der = base64::engine::general_purpose::STANDARD
        .decode(base64_text.as_bytes())
        .map_err(|_| format!("{SENDGRID_VERIFICATION_KEY_ENV} is not base64"))?;
    VerifyingKey::from_public_key_der(&der).map_err(|_| {
        format!("{SENDGRID_VERIFICATION_KEY_ENV} is not a P-256 public key (SubjectPublicKeyInfo)")
    })
}

/// Verify a SendGrid signature (module documentation, "SendGrid signatures"):
/// `signature_b64` is the base64 of a DER ECDSA signature by `key` over
/// `timestamp` followed by `body`.
fn verify_sendgrid_signature(
    key: &VerifyingKey,
    timestamp: &str,
    body: &[u8],
    signature_b64: &str,
) -> Result<(), RelayParseError> {
    let der = base64::engine::general_purpose::STANDARD
        .decode(signature_b64.trim().as_bytes())
        .map_err(|_| RelayParseError::SignatureFailed("signature is not base64".to_string()))?;
    let signature = Signature::from_der(&der)
        .map_err(|_| RelayParseError::SignatureFailed("signature is not DER ECDSA".to_string()))?;
    let mut signed = Vec::with_capacity(timestamp.len() + body.len());
    signed.extend_from_slice(timestamp.as_bytes());
    signed.extend_from_slice(body);
    key.verify(&signed, &signature)
        .map_err(|_| RelayParseError::SignatureFailed("ECDSA signature mismatch".to_string()))
}

fn multipart(
    headers: &HeaderMap,
    body: &[u8],
) -> Result<std::collections::HashMap<String, Vec<u8>>, InboundRejection> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    parse_form_body(content_type, body)
        .map_err(|e| InboundRejection::Malformed(format!("form payload: {e}")))
}

fn unauthorized(source: &str, err: &RelayParseError) -> InboundRejection {
    // The verifier's reason is logged, never returned.
    match err {
        RelayParseError::Replay(_) => {
            tracing::warn!(source, error = %err, "inbound email: relay request refused as a replay");
            InboundRejection::Unauthorized("replay")
        }
        // Not a replay and not a bad signature: the deployment key's share of
        // the token store is full. Transient (`503`), so the provider retries
        // once tokens age out.
        RelayParseError::ReplayStoreFull(_) => {
            tracing::warn!(source, error = %err, "inbound email: relay request deferred, the token store share is full");
            InboundRejection::Unavailable(
                "the webhook token store is full; retry later".to_string(),
            )
        }
        _ => {
            tracing::warn!(source, error = %err, "inbound email: relay request refused");
            InboundRejection::Unauthorized("bad_signature")
        }
    }
}

fn malformed(source: &str, err: RelayParseError) -> InboundRejection {
    tracing::warn!(source, error = %err, "inbound email: relay payload refused");
    InboundRejection::Malformed(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn relay_secrets_parse_and_redact() {
        let secrets = RelaySecrets::from_env_values(
            Some("key-0123456789abcdef"),
            None,
            Some("postmark-user:0123456789abcdef"),
        )
        .expect("valid values");
        assert!(secrets.is_configured(RelayProvider::Mailgun));
        assert!(!secrets.is_configured(RelayProvider::Sendgrid));
        assert!(secrets.is_configured(RelayProvider::Postmark));
        let debug = format!("{secrets:?}");
        assert!(!debug.contains("0123456789abcdef"), "{debug}");

        for (mailgun, postmark) in [
            (Some("short"), None),
            (Some("has a space in it 0123"), None),
            (None, Some("no-colon-0123456789abcdef")),
            (None, Some(":0123456789abcdef-no-user")),
        ] {
            let err = RelaySecrets::from_env_values(mailgun, None, postmark).expect_err("refused");
            assert!(!err.contains("0123"), "errors never quote the value: {err}");
        }
        assert!(
            !RelaySecrets::from_env_values(Some("  "), Some(""), None)
                .expect("empty is unset")
                .is_configured(RelayProvider::Mailgun)
        );
    }

    /// A deterministic P-256 key standing in for a SendGrid security policy's
    /// key pair.
    fn sendgrid_test_key() -> p256::ecdsa::SigningKey {
        p256::ecdsa::SigningKey::from_slice(&[7u8; 32]).expect("valid scalar")
    }

    fn sendgrid_public_key_b64(key: &p256::ecdsa::SigningKey) -> String {
        use p256::pkcs8::EncodePublicKey as _;
        let der = key.verifying_key().to_public_key_der().expect("SPKI DER");
        base64::engine::general_purpose::STANDARD.encode(der.as_bytes())
    }

    /// SendGrid's scheme: base64(DER(ECDSA-P256-SHA256(timestamp || body)))
    /// verifies against the policy's base64 SubjectPublicKeyInfo key (bare or
    /// PEM-armoured), whatever the signature's S half (SendGrid's signers do
    /// not normalise it); any change to the timestamp, the body or the key
    /// fails, and so does a malformed signature.
    #[test]
    #[serial_test::parallel(env)]
    fn sendgrid_ecdsa_signature_verifies_and_rejects_tampering() {
        use p256::ecdsa::signature::Signer as _;
        let signing = sendgrid_test_key();
        let public = sendgrid_public_key_b64(&signing);
        let pem = format!("-----BEGIN PUBLIC KEY-----\n{public}\n-----END PUBLIC KEY-----\n");
        let timestamp = "1760600000";
        let body = b"--b\r\nContent-Disposition: form-data; name=\"email\"\r\n\r\nraw\r\n--b--\r\n";
        let mut signed = timestamp.as_bytes().to_vec();
        signed.extend_from_slice(body);
        let signature: Signature = signing.sign(&signed);
        let low_s = base64::engine::general_purpose::STANDARD.encode(signature.to_der().as_bytes());
        let (r, s) = signature.split_scalars();
        let high = Signature::from_scalars(r, -*s).expect("negated s");
        let high_s = base64::engine::general_purpose::STANDARD.encode(high.to_der().as_bytes());

        for value in [public.as_str(), pem.as_str()] {
            let key = parse_sendgrid_verification_key(value).expect("policy key");
            for sig in [&low_s, &high_s] {
                verify_sendgrid_signature(&key, timestamp, body, sig).expect("valid signature");
            }
            assert!(verify_sendgrid_signature(&key, "1760600001", body, &low_s).is_err());
            assert!(verify_sendgrid_signature(&key, timestamp, b"tampered", &low_s).is_err());
            assert!(verify_sendgrid_signature(&key, timestamp, body, "").is_err());
            assert!(verify_sendgrid_signature(&key, timestamp, body, "bm90IERFUg==").is_err());
        }
        let other = p256::ecdsa::SigningKey::from_slice(&[9u8; 32]).expect("valid scalar");
        let other_key =
            parse_sendgrid_verification_key(&sendgrid_public_key_b64(&other)).expect("other key");
        assert!(verify_sendgrid_signature(&other_key, timestamp, body, &low_s).is_err());

        // Configuration: a valid key enables the route; junk stops the server
        // without quoting the value.
        let secrets = RelaySecrets::from_env_values(None, Some(&public), None).expect("key");
        assert!(secrets.is_configured(RelayProvider::Sendgrid));
        for junk in [
            "not base64 at all!",
            "c2hvcnQ=",
            "sendgrid-signing-secret-0123456789",
        ] {
            let err = RelaySecrets::from_env_values(None, Some(junk), None).expect_err("refused");
            assert!(!err.contains(junk), "errors never quote the value: {err}");
        }
    }
}
