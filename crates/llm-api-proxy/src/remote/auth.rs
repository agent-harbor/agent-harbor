// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Device authentication for the remote proxy.
//!
//! The remote proxy injects real provider credentials, so an unauthenticated
//! proxy would be an open relay for the user's accounts. Every proxied
//! request carries a **device proxy token** in `Proxy-Authorization`, and the
//! proxy checks it before it looks up a route or dials anything
//! (`specs/Remote-LLM-Proxy-Trust.md` § Device authentication).
//!
//! The check is behind [`DeviceTokenVerifier`], so where the truth lives can
//! change without touching the listener:
//!
//! - [`StaticTokenVerifier`] reads a file of token digests (local use and
//!   tests).
//! - A server-introspection verifier (asking the Agent Harbor server, which
//!   knows about issuance and revocation) implements the same trait; it may
//!   fail with [`VerifierError::Unavailable`] for a token the server never
//!   accepted, which the listener turns into a refusal, never into a pass;
//!   a token it accepted before is answered from that last good answer
//!   while the server does not answer (decision Q117).
//!
//! # `Proxy-Authorization` forms
//!
//! - `Bearer <token>`
//! - `Basic base64(<capture-session-id>:<token>)`: the user-name part is
//!   reserved for a capture session id, which a relay sends so the proxy can
//!   attribute requests to one recorded session. It is parsed and carried in
//!   [`AuthenticatedDevice::capture_session_id`]; an empty user name means
//!   none. The listener accepts only a capture session it issued to the same
//!   device and token (`crate::remote::capture`).
//!
//! The token itself is held in a [`DeviceToken`], whose `Debug` output is
//! redacted, and is never logged.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use futures::future::BoxFuture;
use sha2::{Digest, Sha256};

/// Upper bound on a token's length, so a hostile header cannot make the
/// proxy hash or forward an arbitrarily large value.
pub const MAX_TOKEN_BYTES: usize = 1024;

/// A device proxy token as presented by a client. `Debug` is redacted.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceToken(String);

impl DeviceToken {
    /// Wrap a token value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The token value, for a verifier that must send it on (for example to
    /// the server's introspection endpoint). Never log it.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Lowercase hex SHA-256 of the token: the only form a token is stored
    /// in on the proxy host or the server.
    pub fn sha256_hex(&self) -> String {
        hex::encode(Sha256::digest(self.0.as_bytes()))
    }
}

impl std::fmt::Debug for DeviceToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DeviceToken(<redacted>)")
    }
}

/// The device a valid token belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceIdentity {
    /// The device id the token was issued to.
    pub device_id: String,
}

/// Why a well-formed token was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenRejection {
    /// No such token.
    Unknown,
    /// The token, or its device, was revoked.
    Revoked,
    /// The token expired.
    Expired,
}

impl TokenRejection {
    /// A short label for logs and response bodies.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown token",
            Self::Revoked => "revoked token",
            Self::Expired => "expired token",
        }
    }
}

/// A verifier's answer for one token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenVerdict {
    /// The token is valid for this device.
    Accepted(DeviceIdentity),
    /// The token is not valid.
    Rejected(TokenRejection),
}

/// A verifier could not reach a verdict and holds no earlier acceptance to
/// fall back to. The listener refuses the request (`503`
/// `remote_proxy_token_verifier_unavailable`).
#[derive(Debug, Clone, thiserror::Error)]
pub enum VerifierError {
    /// The source of truth (for example the Agent Harbor server) is
    /// unreachable or answered unusably.
    #[error("device token verifier unavailable: {0}")]
    Unavailable(String),
}

/// What a verifier reports about answering from its last good answers
/// (decision Q117; the status document's `verifier`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct VerifierStatus {
    /// Tokens whose last good answer is held (counted, never listed).
    pub last_good_tokens: usize,
    /// Admissions and token rechecks answered from a last good answer
    /// because the source of truth did not answer.
    pub stale_acceptances: u64,
    /// When the first unanswered request of the current outage was sent;
    /// `None` while the source of truth answers.
    pub unanswered_since: Option<chrono::DateTime<chrono::Utc>>,
}

/// Decides whether a device proxy token is valid.
///
/// Implementations must not log the token, must not cache a rejection (a
/// newly issued token has to work at once), and must return
/// [`VerifierError`] rather than a verdict when they cannot know.
pub trait DeviceTokenVerifier: Send + Sync {
    /// Verify `token`.
    fn verify<'a>(
        &'a self,
        token: &'a DeviceToken,
    ) -> BoxFuture<'a, Result<TokenVerdict, VerifierError>>;

    /// Verify `token` again for a connection that is already open: from the
    /// source of truth, never from a cache of earlier positive answers, so a
    /// revocation ends the connection at the next revalidation rather than
    /// when a cached answer lapses. A rejection also drops any cached
    /// acceptance of the token. A verifier without such a cache (the default)
    /// verifies as [`Self::verify`] does.
    fn verify_fresh<'a>(
        &'a self,
        token: &'a DeviceToken,
    ) -> BoxFuture<'a, Result<TokenVerdict, VerifierError>> {
        self.verify(token)
    }

    /// An open connection now holds the token with SHA-256 `digest`; a
    /// verifier that bounds what it remembers must not forget that token
    /// while it is held (decision Q117, "Bounds"). Calls nest: each `hold`
    /// is matched by one [`Self::release`].
    fn hold(&self, digest: &str) {
        let _ = digest;
    }

    /// The connection that held `digest` ended.
    fn release(&self, digest: &str) {
        let _ = digest;
    }

    /// The verifier's last-good-answer report, when it keeps last good
    /// answers (the server verifier); `None` otherwise.
    fn status(&self) -> Option<VerifierStatus> {
        None
    }
}

/// Errors reading a static token file.
#[derive(Debug, thiserror::Error)]
pub enum StaticTokenFileError {
    /// The file cannot be read.
    #[error("read device token file {path}: {source}")]
    Read {
        /// The file.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// A line is not `<sha256-hex> <device-id>`.
    #[error("device token file line {line}: {reason}")]
    Line {
        /// 1-based line number.
        line: usize,
        /// What is wrong.
        reason: &'static str,
    },
}

/// A verifier backed by a fixed table of token digests.
///
/// File format, one entry per line: the lowercase hex SHA-256 of the token,
/// whitespace, and the device id. Blank lines and lines starting with `#`
/// are ignored. The file holds digests only, so reading it does not reveal a
/// usable token. Produce a digest with `printf %s "$TOKEN" | sha256sum`.
#[derive(Debug, Clone, Default)]
pub struct StaticTokenVerifier {
    by_digest: HashMap<String, DeviceIdentity>,
}

impl StaticTokenVerifier {
    /// Read a token file.
    pub fn from_file(path: &Path) -> Result<Self, StaticTokenFileError> {
        let text = std::fs::read_to_string(path).map_err(|source| StaticTokenFileError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Self::parse(&text)
    }

    /// Parse token file contents.
    pub fn parse(text: &str) -> Result<Self, StaticTokenFileError> {
        let by_digest = parse_digest_table(text)
            .map_err(|(line, reason)| StaticTokenFileError::Line { line, reason })?
            .into_iter()
            .map(|(digest, device_id)| (digest, DeviceIdentity { device_id }))
            .collect();
        Ok(Self { by_digest })
    }

    /// Build a verifier from `(token digest, device id)` pairs.
    pub fn from_digests<I, D, S>(entries: I) -> Self
    where
        I: IntoIterator<Item = (D, S)>,
        D: Into<String>,
        S: Into<String>,
    {
        Self {
            by_digest: entries
                .into_iter()
                .map(|(digest, device_id)| {
                    (
                        digest.into(),
                        DeviceIdentity {
                            device_id: device_id.into(),
                        },
                    )
                })
                .collect(),
        }
    }

    /// Number of tokens in the table.
    pub fn len(&self) -> usize {
        self.by_digest.len()
    }

    /// Whether the table is empty.
    pub fn is_empty(&self) -> bool {
        self.by_digest.is_empty()
    }
}

impl DeviceTokenVerifier for StaticTokenVerifier {
    fn verify<'a>(
        &'a self,
        token: &'a DeviceToken,
    ) -> BoxFuture<'a, Result<TokenVerdict, VerifierError>> {
        // The lookup is by digest, so comparison time depends on the digest,
        // not on how much of a guessed token is right.
        let verdict = match self.by_digest.get(&token.sha256_hex()) {
            Some(identity) => TokenVerdict::Accepted(identity.clone()),
            None => TokenVerdict::Rejected(TokenRejection::Unknown),
        };
        Box::pin(async move { Ok(verdict) })
    }
}

/// Parse a table of token digests: one `<sha256-hex> <name>` per line, blank
/// lines and `#` comments ignored. The digest is the lowercase hex SHA-256 of
/// the token ([`DeviceToken::sha256_hex`]); the name is a device id (the
/// device token file) or an admin label (the admin token hashes file,
/// [`crate::admin`]). The two files are read into separate tables and are
/// never merged.
///
/// A malformed line is reported as its 1-based number and the reason.
pub(crate) fn parse_digest_table(
    text: &str,
) -> Result<HashMap<String, String>, (usize, &'static str)> {
    let mut by_digest = HashMap::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let error = |reason| (index + 1, reason);
        let mut fields = line.split_whitespace();
        let digest = fields.next().ok_or_else(|| error("missing digest"))?;
        let name = fields.next().ok_or_else(|| error("missing name after the digest"))?;
        if fields.next().is_some() {
            return Err(error("expected exactly two fields: <sha256-hex> <name>"));
        }
        if !is_sha256_hex(digest) {
            return Err(error("digest is not 64 lowercase hex characters"));
        }
        if by_digest.insert(digest.to_string(), name.to_string()).is_some() {
            return Err(error("duplicate digest"));
        }
    }
    Ok(by_digest)
}

/// Whether `digest` is 64 lowercase hex characters (a SHA-256 as stored).
fn is_sha256_hex(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Credentials parsed from a `Proxy-Authorization` header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyCredentials {
    /// The device token.
    pub token: DeviceToken,
    /// The capture session id from a `Basic` header's user-name part.
    pub capture_session_id: Option<String>,
}

/// Why a request's credentials could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthFailure {
    /// No `Proxy-Authorization` header.
    Missing,
    /// A `Proxy-Authorization` header that cannot be parsed.
    Malformed(&'static str),
    /// A well-formed token that the verifier rejected.
    Rejected(TokenRejection),
    /// The verifier could not decide.
    Unavailable,
}

impl AuthFailure {
    /// A fixed snake_case code for the log's `reason` field
    /// (`llm_proxy_request_refused`, specs/Fleet-Observability.md § 3.5);
    /// [`Self::describe`] is the text for people.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Missing => "missing_credential",
            Self::Malformed(_) => "malformed_credential",
            Self::Rejected(TokenRejection::Unknown) => "unknown_token",
            Self::Rejected(TokenRejection::Revoked) => "revoked_token",
            Self::Rejected(TokenRejection::Expired) => "expired_token",
            Self::Unavailable => "verifier_unavailable",
        }
    }

    /// A short, secret-free label for logs and response bodies.
    pub fn describe(&self) -> &'static str {
        match self {
            Self::Missing => "missing Proxy-Authorization",
            Self::Malformed(reason) => reason,
            Self::Rejected(rejection) => rejection.as_str(),
            Self::Unavailable => "device token verifier unavailable",
        }
    }
}

/// An authenticated request's device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedDevice {
    /// Who the token belongs to.
    pub identity: DeviceIdentity,
    /// Lowercase hex SHA-256 of the presented token: a capture session is
    /// bound to the device and the token it was issued under.
    pub token_sha256: String,
    /// The capture session the client named, if any. Not validated here:
    /// the listener checks it against the capture sessions it issued
    /// (`crate::remote::capture`).
    pub capture_session_id: Option<String>,
}

/// Parse the `Proxy-Authorization` header out of `headers`.
pub fn proxy_credentials(headers: &[(String, String)]) -> Result<ProxyCredentials, AuthFailure> {
    let mut values = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("proxy-authorization"))
        .map(|(_, value)| value.as_str());
    let value = values.next().ok_or(AuthFailure::Missing)?;
    if values.next().is_some() {
        return Err(AuthFailure::Malformed(
            "more than one Proxy-Authorization header",
        ));
    }
    let (scheme, rest) = value.trim().split_once(char::is_whitespace).ok_or(
        AuthFailure::Malformed("Proxy-Authorization has no credentials after its scheme"),
    )?;
    let rest = rest.trim();
    let (token, capture_session_id) = if scheme.eq_ignore_ascii_case("bearer") {
        (rest.to_string(), None)
    } else if scheme.eq_ignore_ascii_case("basic") {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(rest)
            .map_err(|_| AuthFailure::Malformed("Proxy-Authorization Basic is not base64"))?;
        let decoded = String::from_utf8(decoded)
            .map_err(|_| AuthFailure::Malformed("Proxy-Authorization Basic is not UTF-8"))?;
        let (user, token) = decoded.split_once(':').ok_or(AuthFailure::Malformed(
            "Proxy-Authorization Basic has no ':' separator",
        ))?;
        let user = (!user.is_empty()).then(|| user.to_string());
        (token.to_string(), user)
    } else {
        return Err(AuthFailure::Malformed(
            "Proxy-Authorization scheme is neither Bearer nor Basic",
        ));
    };
    if token.is_empty() {
        return Err(AuthFailure::Malformed("empty device token"));
    }
    if token.len() > MAX_TOKEN_BYTES {
        return Err(AuthFailure::Malformed("device token too long"));
    }
    if !token.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(AuthFailure::Malformed(
            "device token has non-printable characters",
        ));
    }
    Ok(ProxyCredentials {
        token: DeviceToken::new(token),
        capture_session_id,
    })
}

/// Authenticate a request from its headers.
pub async fn authenticate(
    verifier: &dyn DeviceTokenVerifier,
    headers: &[(String, String)],
) -> Result<AuthenticatedDevice, AuthFailure> {
    let credentials = proxy_credentials(headers)?;
    match verifier.verify(&credentials.token).await {
        Ok(TokenVerdict::Accepted(identity)) => Ok(AuthenticatedDevice {
            identity,
            token_sha256: credentials.token.sha256_hex(),
            capture_session_id: credentials.capture_session_id,
        }),
        Ok(TokenVerdict::Rejected(rejection)) => Err(AuthFailure::Rejected(rejection)),
        Err(error) => {
            tracing::warn!(%error, "device token verification failed; refusing request");
            Err(AuthFailure::Unavailable)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(value: &str) -> Vec<(String, String)> {
        vec![("Proxy-Authorization".to_string(), value.to_string())]
    }

    #[test]
    fn proxy_credentials_accepts_bearer_and_basic_forms() {
        let bearer = proxy_credentials(&header("Bearer ahpx_test")).expect("bearer");
        assert_eq!(bearer.token.expose(), "ahpx_test");
        assert_eq!(bearer.capture_session_id, None);

        let encoded = base64::engine::general_purpose::STANDARD.encode("session-1:ahpx_test");
        let basic = proxy_credentials(&header(&format!("Basic {encoded}"))).expect("basic");
        assert_eq!(basic.token.expose(), "ahpx_test");
        assert_eq!(basic.capture_session_id.as_deref(), Some("session-1"));

        let encoded = base64::engine::general_purpose::STANDARD.encode(":ahpx_test");
        let basic = proxy_credentials(&header(&format!("basic {encoded}"))).expect("basic");
        assert_eq!(basic.capture_session_id, None);
    }

    #[test]
    fn proxy_credentials_rejects_missing_duplicate_and_malformed_headers() {
        assert_eq!(proxy_credentials(&[]), Err(AuthFailure::Missing));
        let mut twice = header("Bearer a");
        twice.extend(header("Bearer b"));
        assert!(matches!(
            proxy_credentials(&twice),
            Err(AuthFailure::Malformed(_))
        ));
        for value in [
            "Bearer",
            "Bearer ",
            "Digest abc",
            "Basic !!!",
            "Basic YWJj", // "abc": no separator
            "Bearer a b",
        ] {
            assert!(
                matches!(
                    proxy_credentials(&header(value)),
                    Err(AuthFailure::Malformed(_))
                ),
                "{value:?} must be malformed"
            );
        }
        let long = format!("Bearer {}", "a".repeat(MAX_TOKEN_BYTES + 1));
        assert!(matches!(
            proxy_credentials(&header(&long)),
            Err(AuthFailure::Malformed(_))
        ));
    }

    #[test]
    fn device_token_debug_is_redacted() {
        let token = DeviceToken::new("ahpx_secret_value");
        assert!(!format!("{token:?}").contains("secret"));
        let credentials = proxy_credentials(&header("Bearer ahpx_secret_value")).expect("parse");
        assert!(!format!("{credentials:?}").contains("secret"));
    }

    #[tokio::test]
    async fn static_verifier_matches_by_digest_only() {
        let token = DeviceToken::new("ahpx_known");
        let file = format!(
            "# comment\n\n{} device-a\n{} device-b\n",
            token.sha256_hex(),
            DeviceToken::new("ahpx_other").sha256_hex()
        );
        let verifier = StaticTokenVerifier::parse(&file).expect("parse");
        assert_eq!(verifier.len(), 2);
        assert_eq!(
            verifier.verify(&token).await.expect("verdict"),
            TokenVerdict::Accepted(DeviceIdentity {
                device_id: "device-a".to_string()
            })
        );
        // The digest itself is not a token.
        assert_eq!(
            verifier.verify(&DeviceToken::new(token.sha256_hex())).await.expect("verdict"),
            TokenVerdict::Rejected(TokenRejection::Unknown)
        );
    }

    #[test]
    fn static_token_file_rejects_bad_lines() {
        let digest = DeviceToken::new("t").sha256_hex();
        for text in [
            "abc device".to_string(),
            digest.to_string(),
            format!("{digest} device extra"),
            format!("{} device", digest.to_uppercase()),
            format!("{digest} a\n{digest} b"),
        ] {
            assert!(
                StaticTokenVerifier::parse(&text).is_err(),
                "{text:?} must be refused"
            );
        }
    }
}
