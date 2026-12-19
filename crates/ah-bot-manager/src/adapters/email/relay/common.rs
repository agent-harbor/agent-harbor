// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Common types for the relay-mode webhook parsers.

use std::collections::HashMap;

use zeroize::Zeroizing;

use super::postmark::PostmarkCredentials;
use crate::adapters::email::client::RawEmail;

/// `install_metadata` field naming an install's relay provider.
pub const RELAY_PROVIDER_FIELD: &str = "relay_provider";
/// `install_metadata` field holding the SendGrid or Mailgun webhook HMAC key.
pub const RELAY_SIGNING_SECRET_FIELD: &str = "relay_signing_secret";
/// `install_metadata` field holding the Postmark webhook's Basic user.
pub const POSTMARK_BASIC_USER_FIELD: &str = "postmark_basic_user";
/// `install_metadata` field holding the Postmark webhook's Basic password.
pub const POSTMARK_BASIC_PASSWORD_FIELD: &str = "postmark_basic_password";

/// Identifier for which relay provider an install uses.  Mirrors the
/// `install_metadata.relay_provider` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayProvider {
    /// SendGrid Inbound Parse webhook.
    Sendgrid,
    /// Mailgun Routes webhook.
    Mailgun,
    /// Postmark Inbound Parse webhook.
    Postmark,
}

impl RelayProvider {
    /// Parse the `install_metadata.relay_provider` field.
    pub fn parse(s: &str) -> Option<RelayProvider> {
        match s.trim().to_ascii_lowercase().as_str() {
            "sendgrid" => Some(RelayProvider::Sendgrid),
            "mailgun" => Some(RelayProvider::Mailgun),
            "postmark" => Some(RelayProvider::Postmark),
            _ => None,
        }
    }

    /// The provider's name, as messages show it.
    pub fn name(self) -> &'static str {
        match self {
            RelayProvider::Sendgrid => "SendGrid",
            RelayProvider::Mailgun => "Mailgun",
            RelayProvider::Postmark => "Postmark",
        }
    }
}

/// Errors returned by the relay parsers + signature verifiers.
#[derive(Debug, Clone, thiserror::Error)]
pub enum RelayParseError {
    /// Signature header / payload mismatch.
    #[error("signature verification failed: {0}")]
    SignatureFailed(String),
    /// Required field missing or malformed.
    #[error("malformed payload: {0}")]
    MalformedPayload(String),
    /// Unknown / unsupported provider.
    #[error("unknown provider: {0}")]
    UnknownProvider(String),
    /// The payload carries only parsed fields, not the raw message, so Agent
    /// Harbor cannot verify its DKIM signatures. The text names the provider
    /// setting that makes the provider include the raw message.
    #[error("the payload carries no raw MIME message: {0}")]
    RawMimeMissing(&'static str),
    /// The payload names no envelope recipient (the routing key).
    #[error("the payload carries no envelope recipient: {0}")]
    EnvelopeMissing(String),
    /// The request reuses a single-use webhook token (Mailgun's `token`)
    /// already verified by the same signing key; refused as a replay.
    #[error("possible replay: {0}")]
    Replay(&'static str),
    /// The token store cannot record the request's token because the key
    /// holder's share is full; refused (fail closed) until tokens age out.
    /// Not evidence of a replay: a transient refusal the provider retries.
    #[error("token store full: {0}")]
    ReplayStoreFull(&'static str),
}

/// Why a relay webhook's configuration is refused, before it serves a
/// request. The message names the provider and the `install_metadata` field,
/// never a value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RelayConfigError {
    /// `relay_provider` is absent or names no supported provider.
    #[error(
        "refusing to start the email relay: `relay_provider` must be one of sendgrid, mailgun, postmark"
    )]
    UnknownProvider,
    /// A credential is absent, empty or blank.
    #[error(
        "refusing to start the {provider} relay: `{field}` is missing or empty; with an empty credential anyone can forge {provider} webhook requests"
    )]
    EmptySecret {
        /// The provider ([`RelayProvider::name`]).
        provider: &'static str,
        /// The `install_metadata` field.
        field: &'static str,
    },
    /// A credential is present but unusable.
    #[error("refusing to start the {provider} relay: `{field}` {reason}")]
    InvalidSecret {
        /// The provider ([`RelayProvider::name`]).
        provider: &'static str,
        /// The `install_metadata` field.
        field: &'static str,
        /// What is wrong with it.
        reason: &'static str,
    },
}

/// A SendGrid or Mailgun webhook HMAC key known not to be empty
/// ([`Self::new`]): an HMAC keyed with nothing is computable by anyone, so a
/// relay with an empty key must not start. `Debug` redacts it.
#[derive(Clone)]
pub struct RelaySigningSecret(Zeroizing<String>);

impl std::fmt::Debug for RelaySigningSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RelaySigningSecret(<redacted>)")
    }
}

/// The shortest relay secret accepted: the rule the deployment's own relay
/// applies to its `AH_INBOUND_EMAIL_*` secrets
/// (`ah_rest_server::inbound_email::relay::RelaySecrets::from_env_values`),
/// so an install's secret is no weaker than the deployment's.
///
/// It is enforced on every request, not only at start-up: the per-install
/// relay webhook validates the install's credentials
/// ([`RelayCredentials::from_install_metadata`]) before it uses
/// anything in the request, and refuses a request whose install's secret is
/// shorter (`503`, so the provider retries while the operator rotates it).
/// The deployment relay refuses to start with a shorter secret, and the
/// server logs every relay install whose secret breaks the rule at
/// start-up. The verifiers themselves refuse an empty key
/// ([`super::MailgunVerifier::verify`], [`super::SendgridVerifier::verify`],
/// [`super::PostmarkAuth::verify`]).
pub const RELAY_SECRET_MIN_LEN: usize = 16;

/// Why `value` cannot be a relay secret, if it cannot: it is shorter than
/// [`RELAY_SECRET_MIN_LEN`] bytes, or holds a byte that is not printable
/// ASCII (a space or a control character included).
pub(crate) fn relay_secret_rule_violation(value: &str) -> Option<&'static str> {
    (value.len() < RELAY_SECRET_MIN_LEN || !value.bytes().all(|b| b.is_ascii_graphic()))
        .then_some("must be at least 16 printable ASCII characters without spaces")
}

impl RelaySigningSecret {
    /// Accept `value`, read from `field`, as `provider`'s signing key. An
    /// absent, empty or blank value is refused with
    /// [`RelayConfigError::EmptySecret`], and one that breaks the
    /// [`RELAY_SECRET_MIN_LEN`] rule with [`RelayConfigError::InvalidSecret`].
    /// A usable value is kept as given.
    pub fn new(
        provider: RelayProvider,
        field: &'static str,
        value: Option<&str>,
    ) -> Result<Self, RelayConfigError> {
        let Some(value) = value.filter(|value| !value.trim().is_empty()) else {
            return Err(RelayConfigError::EmptySecret {
                provider: provider.name(),
                field,
            });
        };
        if let Some(reason) = relay_secret_rule_violation(value) {
            return Err(RelayConfigError::InvalidSecret {
                provider: provider.name(),
                field,
                reason,
            });
        }
        Ok(Self(Zeroizing::new(value.to_owned())))
    }

    /// The key, for the provider's verifier.
    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

/// The credentials an Email Channel install's relay webhook verifies
/// requests with, read from its `install_metadata`
/// ([`Self::from_install_metadata`]).
#[derive(Clone, Debug)]
pub enum RelayCredentials {
    /// The SendGrid or Mailgun HMAC key (`relay_signing_secret`).
    SigningSecret {
        /// SendGrid or Mailgun.
        provider: RelayProvider,
        /// The key.
        secret: RelaySigningSecret,
    },
    /// Postmark's Basic credentials (`postmark_basic_user`,
    /// `postmark_basic_password`).
    Postmark(PostmarkCredentials),
}

impl RelayCredentials {
    /// Read the relay configuration from an install's `install_metadata`: the
    /// provider (`relay_provider`) and its credentials. A configuration the
    /// relay must not start with is refused, naming the field: an unknown
    /// provider, or an absent, empty, blank or non-string credential (the
    /// webhook would otherwise verify against `""`, which anyone can sign
    /// with, or accept `Basic Og==`).
    pub fn from_install_metadata(metadata: &serde_json::Value) -> Result<Self, RelayConfigError> {
        let text = |field: &str| metadata.get(field).and_then(serde_json::Value::as_str);
        let provider = text(RELAY_PROVIDER_FIELD)
            .and_then(RelayProvider::parse)
            .ok_or(RelayConfigError::UnknownProvider)?;
        match provider {
            RelayProvider::Sendgrid | RelayProvider::Mailgun => Ok(Self::SigningSecret {
                provider,
                secret: RelaySigningSecret::new(
                    provider,
                    RELAY_SIGNING_SECRET_FIELD,
                    text(RELAY_SIGNING_SECRET_FIELD),
                )?,
            }),
            RelayProvider::Postmark => Ok(Self::Postmark(PostmarkCredentials::new(
                text(POSTMARK_BASIC_USER_FIELD).unwrap_or_default(),
                text(POSTMARK_BASIC_PASSWORD_FIELD).unwrap_or_default(),
            )?)),
        }
    }

    /// The provider these credentials are for.
    pub fn provider(&self) -> RelayProvider {
        match self {
            Self::SigningSecret { provider, .. } => *provider,
            Self::Postmark(_) => RelayProvider::Postmark,
        }
    }
}

/// What an agent-mailbox relay webhook delivers to the inbound path
/// (`specs/Communication-Channels.md` §"Inbound email: agent mailboxes",
/// "Relay webhooks"): the raw message byte-for-byte, so Agent Harbor verifies
/// DKIM itself, and the SMTP envelope the provider reported, whose recipients
/// are the routing key. Built only from payloads that carry the raw message;
/// the parsed-field reconstruction of [`parse_mailgun_form`](super::parse_mailgun_form)
/// and friends is never used for it.
///
/// `Debug` prints sizes only: the message can carry a one-time login link and
/// a recipient can be a secret login address.
#[derive(Clone, PartialEq, Eq)]
pub struct RelayDelivery {
    /// The raw RFC 5322 message as the provider received it.
    pub raw_mime: Vec<u8>,
    /// The envelope recipients (RCPT TO) of this delivery, in the provider's
    /// order.
    pub envelope_to: Vec<String>,
    /// The envelope sender (MAIL FROM), when the provider reports one.
    pub envelope_from: Option<String>,
}

impl std::fmt::Debug for RelayDelivery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayDelivery")
            .field("raw_mime_len", &self.raw_mime.len())
            .field("envelope_to", &self.envelope_to.len())
            .field("envelope_from", &self.envelope_from.is_some())
            .finish()
    }
}

/// Split a provider's recipient field (one address, or a comma-separated
/// list) into trimmed, non-empty addresses, refusing CR/LF/NUL.
pub(crate) fn split_recipients(field: &str, value: &str) -> Result<Vec<String>, RelayParseError> {
    validate_header_value(field, value)?;
    let recipients: Vec<String> = value
        .split(',')
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(str::to_string)
        .collect();
    if recipients.is_empty() {
        return Err(RelayParseError::EnvelopeMissing(format!(
            "`{field}` is empty"
        )));
    }
    Ok(recipients)
}

/// A UTF-8 form field, or `None` when absent; a non-UTF-8 value is malformed.
pub(crate) fn text_field<'a>(
    parts: &'a HashMap<String, Vec<u8>>,
    name: &str,
) -> Result<Option<&'a str>, RelayParseError> {
    parts
        .get(name)
        .map(|value| {
            std::str::from_utf8(value).map_err(|_| {
                RelayParseError::MalformedPayload(format!("form field `{name}` is not UTF-8"))
            })
        })
        .transpose()
}

/// Parse a `multipart/form-data` body
/// ([RFC 7578](https://www.rfc-editor.org/rfc/rfc7578)) into its fields,
/// keeping every value byte-for-byte (a raw MIME message must not be
/// re-encoded, or its DKIM body hash breaks). `content_type` is the request's
/// `Content-Type`, whose `boundary` parameter delimits the parts. A part
/// without a `name` is skipped; a repeated name keeps the first value.
///
/// Hand-rolled because the relay providers post a small fixed set of fields
/// and the server would otherwise need a multipart stack for three webhooks.
pub fn parse_multipart_form(
    content_type: &str,
    body: &[u8],
) -> Result<HashMap<String, Vec<u8>>, String> {
    let boundary = multipart_boundary(content_type)
        .ok_or_else(|| "missing or malformed multipart boundary".to_string())?;
    let delimiter = format!("--{boundary}").into_bytes();
    let mut fields = HashMap::new();

    // The preamble before the first delimiter is ignored (RFC 2046 §5.1.1).
    let Some(first) = find_subslice(body, &delimiter) else {
        return Err("no multipart delimiter in the body".to_string());
    };
    let mut rest = &body[first + delimiter.len()..];
    loop {
        // `--` after a delimiter closes the body.
        if rest.starts_with(b"--") {
            break;
        }
        rest = rest.strip_prefix(b"\r\n").or_else(|| rest.strip_prefix(b"\n")).unwrap_or(rest);
        // The part ends at the next delimiter, which is preceded by CRLF
        // (or a bare LF from lenient clients) that belongs to the delimiter.
        let Some(end) = find_subslice(rest, &delimiter) else {
            return Err("unterminated multipart body".to_string());
        };
        let mut part = &rest[..end];
        part = part.strip_suffix(b"\r\n").or_else(|| part.strip_suffix(b"\n")).unwrap_or(part);
        let (headers, value) = match find_subslice(part, b"\r\n\r\n") {
            Some(split) => (&part[..split], &part[split + 4..]),
            None => match find_subslice(part, b"\n\n") {
                Some(split) => (&part[..split], &part[split + 2..]),
                None => (part, &[][..]),
            },
        };
        if let Some(name) = disposition_name(headers) {
            fields.entry(name).or_insert_with(|| value.to_vec());
        }
        rest = &rest[end + delimiter.len()..];
    }
    Ok(fields)
}

/// Parse an HTML form body of either encoding the relay providers use:
/// `multipart/form-data` ([`parse_multipart_form`]) or
/// `application/x-www-form-urlencoded` ([`parse_urlencoded_form`]; Mailgun
/// posts its raw-MIME forwards this way), chosen by `content_type`.
pub fn parse_form_body(
    content_type: &str,
    body: &[u8],
) -> Result<HashMap<String, Vec<u8>>, String> {
    let media_type = content_type.split(';').next().unwrap_or("").trim();
    if media_type.eq_ignore_ascii_case("application/x-www-form-urlencoded") {
        parse_urlencoded_form(body)
    } else {
        parse_multipart_form(content_type, body)
    }
}

/// Parse an `application/x-www-form-urlencoded` body
/// (<https://url.spec.whatwg.org/#urlencoded-parsing>) into its fields,
/// percent-decoding every value to **bytes** (`+` is a space): a raw MIME
/// message must survive byte-for-byte, so no UTF-8 conversion happens. A
/// repeated name keeps the first value; a malformed escape is an error.
pub fn parse_urlencoded_form(body: &[u8]) -> Result<HashMap<String, Vec<u8>>, String> {
    let mut fields = HashMap::new();
    for pair in body.split(|&b| b == b'&').filter(|pair| !pair.is_empty()) {
        let (name, value) = match pair.iter().position(|&b| b == b'=') {
            Some(eq) => (&pair[..eq], &pair[eq + 1..]),
            None => (pair, &[][..]),
        };
        let name = String::from_utf8(percent_decode(name)?)
            .map_err(|_| "a form field name is not UTF-8".to_string())?;
        fields.entry(name).or_insert(percent_decode(value)?);
    }
    Ok(fields)
}

fn percent_decode(input: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        match input[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let hex = input
                    .get(i + 1..i + 3)
                    .and_then(|h| std::str::from_utf8(h).ok())
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
                    .ok_or_else(|| "malformed percent escape in the form body".to_string())?;
                out.push(hex);
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    Ok(out)
}

/// The `boundary` parameter of a `multipart/form-data` content type.
fn multipart_boundary(content_type: &str) -> Option<String> {
    let mut params = content_type.split(';');
    let media_type = params.next()?.trim();
    if !media_type.eq_ignore_ascii_case("multipart/form-data") {
        return None;
    }
    params.find_map(|param| {
        let (key, value) = param.split_once('=')?;
        if !key.trim().eq_ignore_ascii_case("boundary") {
            return None;
        }
        let value = value.trim().trim_matches('"');
        (!value.is_empty() && value.len() <= 70).then(|| value.to_string())
    })
}

/// The `name` parameter of a part's `Content-Disposition: form-data` header
/// (not `filename`).
fn disposition_name(headers: &[u8]) -> Option<String> {
    let headers = std::str::from_utf8(headers).ok()?;
    let disposition = headers.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim().eq_ignore_ascii_case("content-disposition").then_some(value)
    })?;
    disposition.split(';').skip(1).find_map(|param| {
        let (key, value) = param.split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case("name")
            .then(|| value.trim().trim_matches('"').to_string())
    })
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Build a [`RawEmail`] from the relay-extracted MIME bytes.  The
/// `uid` field is synthetic — relays don't carry a UID, so the
/// caller passes a stable monotonic id (or 0 when none is needed).
pub fn parsed_into_raw_email(uid: u32, raw_mime: Vec<u8>) -> RawEmail {
    RawEmail { uid, raw: raw_mime }
}

/// Validate a header-value field from a relay-provider webhook
/// fallback payload (`from`, `to`, `subject`, `message_id`).
///
/// The fallback branch in each relay parser reconstructs an RFC 5322
/// envelope by interpolating these fields into a `"Header: {value}\r\n"`
/// template. RFC 5322 §2.2 forbids CR/LF in header values; the relay
/// providers normalize legitimate email so a CR/LF here is always
/// either an upstream bug or an injection attempt by the original
/// (unauthenticated) message sender. Reject the request rather than
/// build a MIME blob that downstream parsers would treat as carrying
/// attacker-supplied extra headers (e.g. `Bcc:`, `Reply-To:`, or a
/// re-stated `Content-Type:` redirecting the parse).
pub fn validate_header_value(field: &str, value: &str) -> Result<(), RelayParseError> {
    if value.bytes().any(|b| b == b'\r' || b == b'\n' || b == b'\0') {
        return Err(RelayParseError::MalformedPayload(format!(
            "header field `{field}` contains illegal CR/LF/NUL"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_keeps_values_byte_for_byte() {
        let raw: &[u8] = b"From: a@x.example\r\nSubject: caf\xe9\r\n\r\nbody\r\n";
        let mut body = Vec::new();
        body.extend_from_slice(b"preamble\r\n--B0\r\nContent-Disposition: form-data; filename=\"m.eml\"; name=\"email\"\r\nContent-Type: message/rfc822\r\n\r\n");
        body.extend_from_slice(raw);
        body.extend_from_slice(b"\r\n--B0\r\nContent-Disposition: form-data; name=\"to\"\r\n\r\nbot@x.example\r\n--B0--\r\n");
        let fields =
            parse_multipart_form("multipart/form-data; boundary=\"B0\"", &body).expect("parse");
        assert_eq!(fields.get("email").map(Vec::as_slice), Some(raw));
        assert_eq!(
            fields.get("to").map(Vec::as_slice),
            Some(&b"bot@x.example"[..])
        );
        assert!(parse_multipart_form("application/json", &body).is_err());
        assert!(parse_multipart_form("multipart/form-data; boundary=B0", b"--B0\r\nx").is_err());
    }

    #[test]
    fn urlencoded_values_decode_to_bytes() {
        let fields = parse_form_body(
            "application/x-www-form-urlencoded; charset=utf-8",
            b"recipient=a.manager%40ah.example.com&body-mime=From%3A+a%0D%0A%0D%0Acaf%E9&empty",
        )
        .expect("parse");
        assert_eq!(fields["recipient"], b"a.manager@ah.example.com");
        assert_eq!(fields["body-mime"], b"From: a\r\n\r\ncaf\xe9");
        assert_eq!(fields["empty"], b"");
        assert!(parse_urlencoded_form(b"a=%G1").is_err());
        assert!(parse_urlencoded_form(b"a=%4").is_err());
    }

    /// Start-up refuses an install whose relay would verify against an
    /// empty secret, with an error naming the field and the provider.
    #[test]
    fn relay_credentials_refuse_an_empty_signing_secret_at_startup() {
        for provider in ["mailgun", "sendgrid"] {
            for metadata in [
                serde_json::json!({ "relay_provider": provider, "relay_signing_secret": "" }),
                serde_json::json!({ "relay_provider": provider, "relay_signing_secret": "  " }),
                serde_json::json!({ "relay_provider": provider }),
                serde_json::json!({ "relay_provider": provider, "relay_signing_secret": 7 }),
            ] {
                let err = RelayCredentials::from_install_metadata(&metadata)
                    .expect_err("an empty secret must not start the relay");
                assert!(
                    matches!(err, RelayConfigError::EmptySecret { .. }),
                    "{err:?}"
                );
                let text = err.to_string();
                let name = RelayProvider::parse(provider).expect("provider").name();
                assert!(
                    text.contains("relay_signing_secret")
                        && text.contains("empty")
                        && text.contains(name),
                    "the error names the field, the problem and the provider: {text}"
                );
            }
        }
        let err = RelayCredentials::from_install_metadata(&serde_json::json!({
            "relay_provider": "postmark",
            "postmark_basic_user": "",
            "postmark_basic_password": "",
        }))
        .expect_err("empty Postmark credentials must not start the relay");
        assert!(err.to_string().contains("postmark_basic_user"), "{err}");
        assert_eq!(
            RelayCredentials::from_install_metadata(
                &serde_json::json!({ "relay_provider": "smtp" })
            )
            .expect_err("unknown provider"),
            RelayConfigError::UnknownProvider
        );
        assert_eq!(
            RelaySigningSecret::new(RelayProvider::Mailgun, "relay_signing_secret", Some(""))
                .expect_err("empty"),
            RelayConfigError::EmptySecret {
                provider: "Mailgun",
                field: "relay_signing_secret"
            }
        );
    }

    #[test]
    fn relay_credentials_accept_configured_secrets_and_redact_them() {
        let creds = RelayCredentials::from_install_metadata(&serde_json::json!({
            "relay_provider": "Mailgun",
            "relay_signing_secret": "key-0123456789abcdef",
        }))
        .expect("configured");
        assert_eq!(creds.provider(), RelayProvider::Mailgun);
        assert!(!format!("{creds:?}").contains("0123456789abcdef"));
        match &creds {
            RelayCredentials::SigningSecret { secret, .. } => {
                assert_eq!(secret.as_bytes(), b"key-0123456789abcdef");
            }
            other => panic!("expected a signing secret: {other:?}"),
        }
        let postmark = RelayCredentials::from_install_metadata(&serde_json::json!({
            "relay_provider": "postmark",
            "postmark_basic_user": "ah-user",
            "postmark_basic_password": "ah-pass-0123456789",
        }))
        .expect("configured");
        assert_eq!(postmark.provider(), RelayProvider::Postmark);
        assert!(!format!("{postmark:?}").contains("ah-pass"));
    }

    /// Start-up holds an install's secrets to the deployment relay's rule:
    /// at least 16 printable ASCII characters without spaces.
    #[test]
    fn relay_credentials_refuse_short_or_non_printable_secrets_at_startup() {
        for secret in [
            "x",
            "short-secret",
            "0123456789abcde",
            "0123456789 abcdef",
            "0123456789abcdé",
        ] {
            let err = RelaySigningSecret::new(
                RelayProvider::Mailgun,
                RELAY_SIGNING_SECRET_FIELD,
                Some(secret),
            )
            .expect_err("a weak secret must not start the relay");
            assert!(
                matches!(
                    err,
                    RelayConfigError::InvalidSecret {
                        field: "relay_signing_secret",
                        ..
                    }
                ),
                "{secret:?}: {err:?}"
            );
            let text = err.to_string();
            assert!(text.contains("16") && text.contains("Mailgun"), "{text}");
            assert!(
                !text.contains(secret),
                "the error never quotes the value: {text}"
            );
        }
        assert!(
            RelaySigningSecret::new(
                RelayProvider::Sendgrid,
                RELAY_SIGNING_SECRET_FIELD,
                Some("0123456789abcdef")
            )
            .is_ok(),
            "16 printable characters are enough"
        );
        let err = RelayCredentials::from_install_metadata(&serde_json::json!({
            "relay_provider": "postmark",
            "postmark_basic_user": "ah-user",
            "postmark_basic_password": "ah-pass",
        }))
        .expect_err("a short Postmark password must not start the relay");
        assert!(
            matches!(
                err,
                RelayConfigError::InvalidSecret {
                    field: "postmark_basic_password",
                    ..
                }
            ),
            "{err:?}"
        );
    }

    #[test]
    fn recipients_split_and_refuse_injection() {
        assert_eq!(
            split_recipients("recipient", " a@x.example, b@x.example ,").unwrap(),
            vec!["a@x.example".to_string(), "b@x.example".to_string()]
        );
        assert!(split_recipients("recipient", " , ").is_err());
        assert!(split_recipients("recipient", "a@x.example\r\nBcc: c@y").is_err());
    }
}
