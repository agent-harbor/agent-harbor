// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mailgun Routes inbound webhook parser + signature verifier.
//!
//! Mailgun posts inbound emails as `multipart/form-data` (a raw-MIME forward
//! as `application/x-www-form-urlencoded`) with parts:
//!   - `body-mime` — the raw MIME blob (when "Forward (raw)" route).
//!   - `From`, `To`, `subject`, `body-plain`, `body-html`, `Message-Id`,
//!     `In-Reply-To`, `References` — parsed convenience fields.
//!
//! # Signature
//!
//! Three form fields authenticate a request
//! (<https://documentation.mailgun.com/docs/mailgun/user-manual/webhooks/securing-webhooks>):
//!   - `timestamp` — Unix seconds;
//!   - `token` — a random 50-character string, new for every request;
//!   - `signature` — hex HMAC-SHA256, keyed with the account's webhook
//!     signing key, of `timestamp` and `token` concatenated.
//!
//! What the signature covers, and what it cannot:
//!
//! * It covers **`timestamp + token` only**: not the body — not `body-mime`,
//!   `recipient` or `sender`. A captured signature is valid with *any* body
//!   until its timestamp leaves the window. Mailgun binds the body only for
//!   a JSON forward, whose whole body takes the token's place in the HMAC
//!   (<https://documentation.mailgun.com/docs/mailgun/user-manual/receive-forward-store/receive-http>);
//!   the raw-MIME route Agent Harbor needs, to verify DKIM itself, is a form
//!   post, which that does not apply to.
//! * What binds the body instead: the token is **single use**
//!   ([`MailgunReplayCache`], Mailgun's own replay advice), and the cache
//!   records the SHA-256 of the body the token was first accepted with, so a
//!   captured signature carries one body — the first to arrive — and a reuse
//!   with another body is refused and reported as such. TLS between Mailgun
//!   and the server protects the body in transit, and downstream the raw
//!   message's DKIM signature authenticates its author.
//! * An empty signing key is refused: anyone can compute an HMAC with it.
//!
//! # Replay defense
//!
//! The timestamp must be within [`MAILGUN_MAX_AGE_SECS`] of the server clock,
//! either way. Mailgun recommends the check without naming a window, and
//! warns that its webhook delivery can be delayed, so the window is 5
//! minutes. [`MailgunVerifier::verify_and_consume`] adds the token replay
//! cache: a token is remembered until its timestamp leaves that window,
//! after which the window alone refuses it. A token is spent for the
//! **signing key** that verified it (the cache keys it by the key's SHA-256),
//! so two holders that verify with one key — a self-hosted organization on
//! the deployment's Mailgun account, two organizations under one account —
//! cannot replay each other's requests. The *bound* is per key holder
//! ([`MailgunReplayScope`]: a tenant, or the deployment), so one tenant's
//! flood fills only its own share. [`MailgunVerifier::verify`] checks the
//! signature and the window only.

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, PoisonError};

use super::common::{
    RelayDelivery, RelayParseError, parsed_into_raw_email, split_recipients, text_field,
    validate_header_value,
};
use crate::adapters::email::client::RawEmail;

type HmacSha256 = Hmac<Sha256>;

/// Maximum allowed clock skew between Mailgun's timestamp and the AH
/// server's clock, either way.  Rejects replays older than this window.
pub const MAILGUN_MAX_AGE_SECS: i64 = 300;

/// Longest `token` [`MailgunVerifier::verify_and_consume`] accepts. Mailgun's
/// tokens are 50 characters; the bound keeps a replay-cache entry small.
pub const MAILGUN_MAX_TOKEN_LEN: usize = 256;

/// How many live tokens one [`MailgunReplayScope`] may hold in a
/// [`MailgunReplayCache::new`]. Mailgun signs a request as it sends it, so a
/// token is held about [`MAILGUN_MAX_AGE_SECS`] (at most twice that, for a
/// timestamp at the far edge of the window): a scope's share holds about 33
/// verified requests per second of genuine traffic, in a few MiB.
pub const MAILGUN_REPLAY_TOKENS_PER_SCOPE: usize = 10_000;

/// Signature verifier for Mailgun Routes inbound webhooks.
pub struct MailgunVerifier;

impl MailgunVerifier {
    /// Verify the request signature and the timestamp window.
    ///
    /// `timestamp` + `token` come from form fields; `signature` is the
    /// claimed hex-encoded HMAC.  `now_secs` is the current Unix
    /// timestamp (caller supplies it for test determinism).  An empty
    /// `api_key` refuses every request.
    ///
    /// This does not stop a replay within the window: use
    /// [`Self::verify_and_consume`] for a request that is acted on.
    pub fn verify(
        api_key: &[u8],
        timestamp: &str,
        token: &str,
        signature: &str,
        now_secs: i64,
    ) -> Result<(), RelayParseError> {
        Self::verify_signature(api_key, timestamp, token, signature, now_secs).map(|_| ())
    }

    /// Verify a request like [`Self::verify`], then consume its token for
    /// `api_key` in `replay` — a [`MailgunReplayCache`], charged to the share
    /// of the holder of `api_key` ([`MailgunReplayCache::scope`]) — bound to
    /// the SHA-256 of `body` (the whole request body), so the same token
    /// verified by the same key is refused for the rest of its window
    /// ([`RelayParseError::Replay`]) — with this body or any other, and in
    /// any scope. A full share refuses with
    /// [`RelayParseError::ReplayStoreFull`].
    ///
    /// The token is consumed before the payload is processed, so a request
    /// that fails later is not accepted again within the window. Mailgun's
    /// first retry of a failed delivery comes 10 minutes later, past the
    /// window (<https://documentation.mailgun.com/docs/mailgun/user-manual/receive-forward-store/receive-http>),
    /// so the cache never refuses a retry the window would have accepted.
    pub fn verify_and_consume(
        api_key: &[u8],
        timestamp: &str,
        token: &str,
        signature: &str,
        body: &[u8],
        now_secs: i64,
        replay: ScopedMailgunReplayCache<'_>,
    ) -> Result<(), RelayParseError> {
        if token.is_empty() || token.len() > MAILGUN_MAX_TOKEN_LEN {
            return Err(RelayParseError::SignatureFailed(format!(
                "the token must be 1 to {MAILGUN_MAX_TOKEN_LEN} bytes"
            )));
        }
        let timestamp_secs =
            Self::verify_signature(api_key, timestamp, token, signature, now_secs)?;
        let key_sha256: [u8; 32] = Sha256::digest(api_key).into();
        replay.cache.consume(
            replay.scope,
            key_sha256,
            token,
            timestamp_secs,
            body,
            now_secs,
        )
    }

    /// The checks of [`Self::verify`]; returns the parsed timestamp.
    fn verify_signature(
        api_key: &[u8],
        timestamp: &str,
        token: &str,
        signature: &str,
        now_secs: i64,
    ) -> Result<i64, RelayParseError> {
        if api_key.is_empty() {
            return Err(RelayParseError::SignatureFailed(
                "no signing key is configured: an HMAC keyed with nothing is anyone's".to_string(),
            ));
        }
        let ts_int: i64 = timestamp
            .parse()
            .map_err(|_| RelayParseError::SignatureFailed("non-numeric timestamp".to_string()))?;
        // `abs_diff`: the timestamp is unauthenticated here, and
        // `now - i64::MIN` would overflow.
        if now_secs.abs_diff(ts_int) > MAILGUN_MAX_AGE_SECS.unsigned_abs() {
            return Err(RelayParseError::SignatureFailed(
                "timestamp out of window".to_string(),
            ));
        }
        let mut mac = HmacSha256::new_from_slice(api_key)
            .map_err(|e| RelayParseError::SignatureFailed(format!("key init: {e}")))?;
        // Mailgun's signing scheme: HMAC over `timestamp + token`.
        mac.update(timestamp.as_bytes());
        mac.update(token.as_bytes());
        let computed = mac.finalize().into_bytes();
        let computed_hex = hex_encode(&computed);
        if !constant_time_eq(computed_hex.as_bytes(), signature.trim().as_bytes()) {
            return Err(RelayParseError::SignatureFailed(
                "HMAC mismatch".to_string(),
            ));
        }
        Ok(ts_int)
    }

    /// Compute the canonical signature.  Used by tests.
    pub fn compute_signature(api_key: &[u8], timestamp: &str, token: &str) -> String {
        let mut mac = HmacSha256::new_from_slice(api_key).expect("HMAC any key");
        mac.update(timestamp.as_bytes());
        mac.update(token.as_bytes());
        hex_encode(&mac.finalize().into_bytes())
    }
}

/// Whose signing key verified a Mailgun request. A [`MailgunReplayCache`]
/// keeps each scope's tokens apart and bounds each scope on its own, so the
/// holder of a key can fill only its own share: a tenant's admin, who sets
/// the install's `relay_signing_secret`, can sign as many requests as they
/// like, but only against their tenant's share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailgunReplayScope<'a> {
    /// A tenant's per-install key (`install_metadata.relay_signing_secret`),
    /// by the tenant's id. All of a tenant's installs draw on one share.
    Tenant(&'a str),
    /// The deployment's own key (`AH_INBOUND_EMAIL_MAILGUN_SIGNING_KEY`).
    Deployment,
}

/// A [`MailgunReplayScope`], owned, as the cache's key.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum ScopeKey {
    Tenant(String),
    Deployment,
}

impl From<MailgunReplayScope<'_>> for ScopeKey {
    fn from(scope: MailgunReplayScope<'_>) -> Self {
        match scope {
            MailgunReplayScope::Tenant(tenant) => Self::Tenant(tenant.to_owned()),
            MailgunReplayScope::Deployment => Self::Deployment,
        }
    }
}

/// The tokens of the Mailgun webhook requests already accepted
/// ([`MailgunVerifier::verify_and_consume`]): Mailgun's replay advice is to
/// "cache the `token` value locally and do not honor any subsequent request
/// with the same token" (module documentation, "Signature").
///
/// Each token is kept, with the SHA-256 of the request body it was accepted
/// with, until its timestamp leaves the [`MAILGUN_MAX_AGE_SECS`] window; from
/// then on the window check refuses it without the cache. Only requests whose
/// signature verified are recorded, so only a key's holder can add tokens.
///
/// **Namespace: the signing key.** A token is recorded under the SHA-256 of
/// the key that verified it, so the same token verified by the same key is
/// refused in every scope: two scopes that share a key (a tenant using the
/// deployment's Mailgun account, two tenants under one account) cannot
/// replay each other's requests. A token verified by another key is another
/// request.
///
/// **Bound: the scope.** A tenant holds its own key and can sign requests at
/// will, so each [`MailgunReplayScope`] may hold at most
/// [`Self::with_capacity_per_scope`] live tokens. A full scope refuses its
/// own new tokens ([`RelayParseError::ReplayStoreFull`]; fail closed, Mailgun
/// retries later) rather than forgetting live ones, and no scope's flood
/// evicts or blocks another scope's tokens. A scope's count leaves with its
/// last token, so memory follows the live tokens: at most the bound, times a
/// few hundred bytes, for each scope.
///
/// The cache is per process: share one instance (in an `Arc`) between the
/// handlers of a server; servers behind one webhook URL each refuse the
/// replays they see themselves.
pub struct MailgunReplayCache {
    capacity_per_scope: usize,
    state: Mutex<ReplayState>,
}

impl std::fmt::Debug for MailgunReplayCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.lock();
        f.debug_struct("MailgunReplayCache")
            .field("capacity_per_scope", &self.capacity_per_scope)
            .field("scopes", &state.scopes.len())
            .field("len", &state.len())
            .finish()
    }
}

/// A live token: the SHA-256 of the key that verified it, and the token.
type TokenKey = ([u8; 32], String);

#[derive(Debug, Default)]
struct ReplayState {
    /// The live tokens, by verifying key and token.
    tokens: HashMap<TokenKey, ReplayEntry>,
    /// How many live tokens each scope was charged. A scope leaves with its
    /// last token.
    scopes: HashMap<ScopeKey, usize>,
    /// `(expiry, key digest, token)`, soonest first, so expired tokens leave
    /// in order, whichever scope was charged for them.
    by_expiry: BTreeSet<(i64, [u8; 32], String)>,
}

#[derive(Debug)]
struct ReplayEntry {
    /// The last Unix second the window accepts the token's timestamp.
    expires_at: i64,
    /// SHA-256 of the request body the token was accepted with.
    body_sha256: [u8; 32],
    /// The scope charged for the token.
    scope: ScopeKey,
}

impl Default for MailgunReplayCache {
    fn default() -> Self {
        Self::new()
    }
}

impl MailgunReplayCache {
    /// A cache of up to [`MAILGUN_REPLAY_TOKENS_PER_SCOPE`] live tokens per
    /// scope.
    pub fn new() -> Self {
        Self::with_capacity_per_scope(MAILGUN_REPLAY_TOKENS_PER_SCOPE)
    }

    /// A cache of up to `capacity` live tokens per scope.
    pub fn with_capacity_per_scope(capacity: usize) -> Self {
        Self {
            capacity_per_scope: capacity,
            state: Mutex::new(ReplayState::default()),
        }
    }

    /// The share of the cache that holds `scope`'s tokens, for
    /// [`MailgunVerifier::verify_and_consume`].
    pub fn scope<'a>(&'a self, scope: MailgunReplayScope<'a>) -> ScopedMailgunReplayCache<'a> {
        ScopedMailgunReplayCache { cache: self, scope }
    }

    /// The number of tokens remembered, in all scopes (expired ones included
    /// until the next request is recorded).
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Whether no token is remembered.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Record `token` (of a request stamped `timestamp_secs`, whose
    /// signature verified with the key whose SHA-256 is `key_sha256`) as used
    /// for `body`, charged to `scope`, or refuse it as a replay.
    fn consume(
        &self,
        scope: MailgunReplayScope<'_>,
        key_sha256: [u8; 32],
        token: &str,
        timestamp_secs: i64,
        body: &[u8],
        now_secs: i64,
    ) -> Result<(), RelayParseError> {
        let scope = ScopeKey::from(scope);
        let token_key: TokenKey = (key_sha256, token.to_owned());
        let body_sha256: [u8; 32] = Sha256::digest(body).into();
        let mut state = self.lock();
        state.drop_expired(now_secs);
        if let Some(entry) = state.tokens.get(&token_key) {
            return Err(RelayParseError::Replay(
                if entry.body_sha256 == body_sha256 {
                    "the token was already used, with the same body"
                } else {
                    "the token was already used, with a different body"
                },
            ));
        }
        if state.scopes.get(&scope).copied().unwrap_or(0) >= self.capacity_per_scope {
            return Err(RelayParseError::ReplayStoreFull(
                "this key holder's share of the token store is full, so the token cannot be recorded",
            ));
        }
        let expires_at = timestamp_secs.saturating_add(MAILGUN_MAX_AGE_SECS);
        state.by_expiry.insert((expires_at, key_sha256, token.to_owned()));
        *state.scopes.entry(scope.clone()).or_default() += 1;
        state.tokens.insert(
            token_key,
            ReplayEntry {
                expires_at,
                body_sha256,
                scope,
            },
        );
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ReplayState> {
        // Nothing that runs under this lock panics, so it is not expected
        // to be poisoned; if it were, the two collections would still be
        // consistent, and refusing all mail would turn one panic into an
        // outage.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One [`MailgunReplayScope`]'s share of a [`MailgunReplayCache`]
/// ([`MailgunReplayCache::scope`]).
#[derive(Debug, Clone, Copy)]
pub struct ScopedMailgunReplayCache<'a> {
    cache: &'a MailgunReplayCache,
    scope: MailgunReplayScope<'a>,
}

impl ReplayState {
    /// The number of live tokens, in all scopes.
    fn len(&self) -> usize {
        self.tokens.len()
    }

    /// Forget the tokens whose timestamp the window refuses at `now_secs`,
    /// uncharging their scopes, and the scopes left with none.
    fn drop_expired(&mut self, now_secs: i64) {
        while self.by_expiry.first().is_some_and(|(expires_at, _, _)| *expires_at < now_secs) {
            let Some((expires_at, key_sha256, token)) = self.by_expiry.pop_first() else {
                break;
            };
            let token_key: TokenKey = (key_sha256, token);
            // Only the entry this expiry was recorded for: never a later
            // entry of the same token.
            if self.tokens.get(&token_key).is_none_or(|entry| entry.expires_at != expires_at) {
                continue;
            }
            let Some(entry) = self.tokens.remove(&token_key) else {
                continue;
            };
            if let Some(count) = self.scopes.get_mut(&entry.scope) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    self.scopes.remove(&entry.scope);
                }
            }
        }
    }
}

/// Parse a Mailgun multipart/form-data inbound payload.  Prefers the
/// `body-mime` raw field; falls back to reconstructing a minimal RFC
/// 5322 message from the convenience fields.
pub fn parse_mailgun_form(parts: &HashMap<String, String>) -> Result<RawEmail, RelayParseError> {
    if let Some(raw) = parts.get("body-mime") {
        return Ok(parsed_into_raw_email(0, raw.as_bytes().to_vec()));
    }
    let from = parts
        .get("From")
        .or_else(|| parts.get("from"))
        .map(|s| s.as_str())
        .unwrap_or("");
    let to = parts
        .get("To")
        .or_else(|| parts.get("to"))
        .or_else(|| parts.get("recipient"))
        .map(|s| s.as_str())
        .unwrap_or("");
    let subject = parts.get("subject").map(|s| s.as_str()).unwrap_or("");
    let text = parts
        .get("body-plain")
        .or_else(|| parts.get("stripped-text"))
        .map(|s| s.as_str())
        .unwrap_or("");
    let message_id = parts.get("Message-Id").map(|s| s.as_str()).unwrap_or("");
    if from.is_empty() || to.is_empty() {
        return Err(RelayParseError::MalformedPayload(
            "missing `body-mime` and missing From/To fallback fields".to_string(),
        ));
    }
    validate_header_value("From", from)?;
    validate_header_value("To", to)?;
    validate_header_value("Subject", subject)?;
    validate_header_value("Message-Id", message_id)?;
    let msg_id_header = if message_id.is_empty() {
        String::new()
    } else {
        format!("Message-ID: {message_id}\r\n")
    };
    let raw =
        format!("From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\n{msg_id_header}\r\n{text}\r\n");
    Ok(parsed_into_raw_email(0, raw.into_bytes()))
}

/// The Mailgun setting that makes a route post the raw message: forward to a
/// URL whose path ends in `mime`, which makes Mailgun send the whole message as
/// `body-mime` (urlencoded, without the parsed `body-plain` / `body-html`) (<https://documentation.mailgun.com/docs/mailgun/user-manual/receive-forward-store/receive-http>).
pub const MAILGUN_RAW_MIME_SETTING: &str =
    "forward the Mailgun route to a URL ending in /mime so Mailgun posts `body-mime`";

/// The agent-mailbox delivery in a Mailgun route webhook: the raw message
/// (`body-mime`, required), the envelope recipient(s) (`recipient`) and the
/// envelope sender (`sender`). The signature fields are verified separately
/// ([`MailgunVerifier`]).
pub fn mailgun_delivery(
    parts: &HashMap<String, Vec<u8>>,
) -> Result<RelayDelivery, RelayParseError> {
    let raw_mime = parts
        .get("body-mime")
        .filter(|raw| !raw.is_empty())
        .ok_or(RelayParseError::RawMimeMissing(MAILGUN_RAW_MIME_SETTING))?
        .clone();
    let recipient = text_field(parts, "recipient")?
        .ok_or_else(|| RelayParseError::EnvelopeMissing("no `recipient` field".to_string()))?;
    let envelope_to = split_recipients("recipient", recipient)?;
    let envelope_from = match text_field(parts, "sender")? {
        Some(sender) => {
            validate_header_value("sender", sender)?;
            Some(sender.trim().to_string()).filter(|s| !s.is_empty())
        }
        None => None,
    };
    Ok(RelayDelivery {
        raw_mime,
        envelope_to,
        envelope_from,
    })
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut acc = 0u8;
    for i in 0..a.len() {
        acc |= a[i] ^ b[i];
    }
    acc == 0
}

#[cfg(test)]
mod tests_unit {
    use super::*;

    #[test]
    fn mailgun_verify_round_trip() {
        let key = b"api-key";
        let ts = "1717584000";
        let token = "tok-1234";
        let now: i64 = 1717584010;
        let sig = MailgunVerifier::compute_signature(key, ts, token);
        assert!(MailgunVerifier::verify(key, ts, token, &sig, now).is_ok());
        assert!(MailgunVerifier::verify(key, ts, token, "badsig", now).is_err());
    }

    #[test]
    fn mailgun_verify_rejects_old_timestamp() {
        let key = b"api-key";
        let ts = "1700000000";
        let token = "tok";
        let now: i64 = 1717584000;
        let sig = MailgunVerifier::compute_signature(key, ts, token);
        assert!(MailgunVerifier::verify(key, ts, token, &sig, now).is_err());
    }

    /// An HMAC keyed with the empty string is computable by anyone, so an
    /// install whose `relay_signing_secret` is absent (read as `""`) must
    /// refuse every request instead of accepting self-signed ones.
    #[test]
    fn mailgun_verify_refuses_empty_signing_key() {
        let ts = "1717584000";
        let token = "tok-1234";
        let now: i64 = 1717584010;
        let forged = MailgunVerifier::compute_signature(b"", ts, token);
        assert!(
            MailgunVerifier::verify(b"", ts, token, &forged, now).is_err(),
            "a request signed with the empty key must not verify"
        );
    }

    /// A stale timestamp is refused, and the window check itself survives
    /// extreme values (it runs before the signature check, so anyone can
    /// send them) instead of overflowing.
    #[test]
    fn mailgun_verify_refuses_stale_and_extreme_timestamps() {
        let key = b"api-key";
        let token = "tok";
        let now: i64 = 1717584000;
        for ts in [
            (now - MAILGUN_MAX_AGE_SECS - 1).to_string(),
            (now + MAILGUN_MAX_AGE_SECS + 1).to_string(),
            i64::MIN.to_string(),
            i64::MAX.to_string(),
        ] {
            let sig = MailgunVerifier::compute_signature(key, &ts, token);
            assert!(
                MailgunVerifier::verify(key, &ts, token, &sig, now).is_err(),
                "timestamp {ts} is outside the window"
            );
        }
        for ts in [now - MAILGUN_MAX_AGE_SECS, now + MAILGUN_MAX_AGE_SECS] {
            let ts = ts.to_string();
            let sig = MailgunVerifier::compute_signature(key, &ts, token);
            assert!(
                MailgunVerifier::verify(key, &ts, token, &sig, now).is_ok(),
                "timestamp {ts} is on the edge of the window"
            );
        }
    }

    const TENANT_A: MailgunReplayScope<'static> = MailgunReplayScope::Tenant("tenant-a");

    /// A signed request for `(ts, token)` with `body`, checked through
    /// `scope`'s share of the replay cache.
    fn consume_as(
        cache: &MailgunReplayCache,
        scope: MailgunReplayScope<'_>,
        ts: i64,
        token: &str,
        body: &[u8],
        now: i64,
    ) -> Result<(), RelayParseError> {
        consume_keyed(cache, b"api-key", scope, ts, token, body, now)
    }

    /// [`consume_as`] for a request signed and verified with `key`.
    fn consume_keyed(
        cache: &MailgunReplayCache,
        key: &[u8],
        scope: MailgunReplayScope<'_>,
        ts: i64,
        token: &str,
        body: &[u8],
        now: i64,
    ) -> Result<(), RelayParseError> {
        let ts = ts.to_string();
        let sig = MailgunVerifier::compute_signature(key, &ts, token);
        MailgunVerifier::verify_and_consume(key, &ts, token, &sig, body, now, cache.scope(scope))
    }

    const KEY_A: &[u8] = b"mailgun-key-of-tenant-a";
    const KEY_B: &[u8] = b"mailgun-key-of-tenant-b";
    const KEY_DEPLOYMENT: &[u8] = b"mailgun-key-of-the-deployment";

    /// [`consume_as`] for one tenant.
    fn consume(
        cache: &MailgunReplayCache,
        ts: i64,
        token: &str,
        body: &[u8],
        now: i64,
    ) -> Result<(), RelayParseError> {
        consume_as(cache, TENANT_A, ts, token, body, now)
    }

    /// Mailgun's signature covers `timestamp + token` only, so a captured
    /// request verifies again, with any body, until its timestamp is stale:
    /// the token is single use.
    #[test]
    fn mailgun_replayed_token_is_refused() {
        let cache = MailgunReplayCache::new();
        let now: i64 = 1717584000;
        let token = "a".repeat(50);
        consume(&cache, now, &token, b"body-mime=first", now).expect("first use");
        let replay = consume(&cache, now, &token, b"body-mime=first", now + 1);
        assert!(
            matches!(replay, Err(RelayParseError::Replay(_))),
            "the same request again is a replay: {replay:?}"
        );
        let swapped = consume(&cache, now, &token, b"body-mime=forged", now + 2);
        match swapped {
            Err(RelayParseError::Replay(reason)) => assert!(
                reason.contains("different body"),
                "a reuse with another body is reported as such: {reason}"
            ),
            other => panic!("a reused token with another body must be refused: {other:?}"),
        }
        consume(&cache, now, &"b".repeat(50), b"body-mime=first", now + 3)
            .expect("another token is another request");
        assert_eq!(cache.len(), 2);
    }

    /// A stale timestamp is refused before the token is recorded, and a
    /// token is forgotten only once its timestamp is stale, so the window
    /// keeps refusing it after the cache does not.
    #[test]
    fn mailgun_stale_timestamp_is_refused_and_bounds_the_replay_cache() {
        let cache = MailgunReplayCache::new();
        let now: i64 = 1717584000;
        let stale = consume(
            &cache,
            now - MAILGUN_MAX_AGE_SECS - 1,
            "tok-stale",
            b"b",
            now,
        );
        assert!(
            matches!(stale, Err(RelayParseError::SignatureFailed(_))),
            "a stale timestamp is refused: {stale:?}"
        );
        let future = consume(
            &cache,
            now + MAILGUN_MAX_AGE_SECS + 1,
            "tok-future",
            b"b",
            now,
        );
        assert!(future.is_err(), "a timestamp too far ahead is refused");
        assert!(cache.is_empty(), "refused requests leave no token behind");

        consume(&cache, now, "tok-live", b"b", now).expect("fresh");
        // Still inside the window: the cache refuses the replay.
        let last_moment = now + MAILGUN_MAX_AGE_SECS;
        assert!(matches!(
            consume(&cache, now, "tok-live", b"b", last_moment),
            Err(RelayParseError::Replay(_))
        ));
        // Past the window: the timestamp check refuses it, and the cache
        // drops the token on its next use.
        let after = last_moment + 1;
        assert!(matches!(
            consume(&cache, now, "tok-live", b"b", after),
            Err(RelayParseError::SignatureFailed(_))
        ));
        consume(&cache, after, "tok-next", b"b", after).expect("fresh");
        assert_eq!(cache.len(), 1, "the stale token was dropped");
    }

    /// Only requests whose signature verified are recorded, so nobody
    /// without the key can fill the cache; a full cache refuses new tokens
    /// (fail closed) until old ones expire.
    #[test]
    fn mailgun_replay_cache_records_only_verified_tokens_and_fails_closed_when_full() {
        let cache = MailgunReplayCache::with_capacity_per_scope(1);
        let now: i64 = 1717584000;
        let ts = now.to_string();
        let forged = MailgunVerifier::compute_signature(b"wrong-key", &ts, "tok-forged");
        assert!(
            MailgunVerifier::verify_and_consume(
                b"api-key",
                &ts,
                "tok-forged",
                &forged,
                b"b",
                now,
                cache.scope(TENANT_A)
            )
            .is_err()
        );
        assert!(cache.is_empty(), "a forged request records nothing");

        consume(&cache, now, "tok-1", b"b", now).expect("fits");
        assert!(matches!(
            consume(&cache, now, "tok-2", b"b", now),
            Err(RelayParseError::ReplayStoreFull(_))
        ));
        let later = now + MAILGUN_MAX_AGE_SECS + 1;
        consume(&cache, later, "tok-2", b"b", later).expect("tok-1 expired");
    }

    /// The bound is per key holder: a tenant signs requests with its own key,
    /// so it can flood the cache at will, and the flood fills only its own
    /// share. It neither evicts another tenant's tokens (their replays stay
    /// refused) nor blocks their new ones. The namespace is the verifying
    /// key: the same token string verified by another key is another
    /// request.
    #[test]
    fn mailgun_replay_cache_bounds_each_tenant_and_keys_tokens_by_signing_key() {
        let cache = MailgunReplayCache::with_capacity_per_scope(3);
        let now: i64 = 1717584000;
        let tenant_b = MailgunReplayScope::Tenant("tenant-b");
        consume_keyed(&cache, KEY_B, tenant_b, now, "b-1", b"b", now).expect("B's first request");
        for token in ["a-1", "a-2", "a-3"] {
            consume_keyed(&cache, KEY_A, TENANT_A, now, token, b"a", now)
                .expect("within A's share");
        }
        match consume_keyed(&cache, KEY_A, TENANT_A, now, "a-4", b"a", now) {
            Err(RelayParseError::ReplayStoreFull(reason)) => {
                assert!(reason.contains("full"), "A's share is full: {reason}")
            }
            other => panic!("A's share is bounded: {other:?}"),
        }
        assert!(
            matches!(
                consume_keyed(&cache, KEY_B, tenant_b, now, "b-1", b"b", now + 1),
                Err(RelayParseError::Replay(_))
            ),
            "A's flood must not evict B's token, so B's replay stays refused"
        );
        consume_keyed(&cache, KEY_B, tenant_b, now, "b-2", b"b", now + 1)
            .expect("A's flood must not block B");
        consume_keyed(&cache, KEY_B, tenant_b, now, "a-1", b"b", now + 1)
            .expect("A's token string verified by B's key is another request");
        assert!(
            matches!(
                consume_keyed(&cache, KEY_B, tenant_b, now, "b-3", b"b", now + 1),
                Err(RelayParseError::ReplayStoreFull(_))
            ),
            "B's share has the same bound"
        );
        consume_keyed(
            &cache,
            KEY_DEPLOYMENT,
            MailgunReplayScope::Deployment,
            now,
            "a-1",
            b"d",
            now + 1,
        )
        .expect("the deployment's key is another namespace, with its own share");
        assert_eq!(cache.len(), 7);

        // Once the window has passed, every scope's tokens expire and the
        // emptied scopes leave.
        let later = now + MAILGUN_MAX_AGE_SECS + 1;
        consume_keyed(&cache, KEY_A, TENANT_A, later, "a-5", b"a", later)
            .expect("A's tokens expired");
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.lock().scopes.len(), 1, "empty scopes are dropped");
    }

    /// Two key holders that verify with one key — a self-hosted organization
    /// on the deployment's Mailgun account, two tenants under one account —
    /// share that key's token namespace: a token accepted in one scope is a
    /// replay in the other, with this body or another, while each scope is
    /// still charged only for its own tokens.
    #[test]
    fn mailgun_token_verified_by_one_key_is_spent_in_every_scope() {
        let cache = MailgunReplayCache::with_capacity_per_scope(1);
        let now: i64 = 1717584000;
        let tenant_b = MailgunReplayScope::Tenant("tenant-b");
        consume_keyed(
            &cache,
            KEY_A,
            MailgunReplayScope::Deployment,
            now,
            "shared",
            b"x",
            now,
        )
        .expect("first use");
        for (scope, body) in [(TENANT_A, &b"x"[..]), (tenant_b, &b"forged"[..])] {
            assert!(
                matches!(
                    consume_keyed(&cache, KEY_A, scope, now, "shared", body, now + 1),
                    Err(RelayParseError::Replay(_))
                ),
                "the same key's token is spent in {scope:?}"
            );
        }
        consume_keyed(&cache, KEY_B, tenant_b, now, "shared", b"x", now + 1)
            .expect("another key verifies another request, and B's share was not charged");
        assert_eq!(cache.len(), 2);
    }

    /// The token is the cache key: an empty one, or one far longer than
    /// Mailgun's 50 characters, is refused.
    #[test]
    fn mailgun_replay_cache_refuses_malformed_tokens() {
        let cache = MailgunReplayCache::new();
        let now: i64 = 1717584000;
        assert!(consume(&cache, now, "", b"b", now).is_err());
        let long = "t".repeat(MAILGUN_MAX_TOKEN_LEN + 1);
        assert!(consume(&cache, now, &long, b"b", now).is_err());
        assert!(cache.is_empty());
        consume(&cache, now, &"t".repeat(MAILGUN_MAX_TOKEN_LEN), b"b", now).expect("at the limit");
    }

    #[test]
    fn mailgun_parse_body_mime_field() {
        let mut parts = HashMap::new();
        parts.insert("body-mime".to_string(), "From: a\r\n\r\nbody".to_string());
        let raw = parse_mailgun_form(&parts).expect("parse");
        assert!(raw.raw.starts_with(b"From: a"));
    }

    #[test]
    fn mailgun_parse_fallback() {
        let mut parts = HashMap::new();
        parts.insert("From".to_string(), "alice@x.com".to_string());
        parts.insert("To".to_string(), "bot@y.com".to_string());
        parts.insert("subject".to_string(), "hi".to_string());
        parts.insert("body-plain".to_string(), "the body".to_string());
        let raw = parse_mailgun_form(&parts).expect("parse");
        let s = std::str::from_utf8(&raw.raw).unwrap();
        assert!(s.contains("From: alice@x.com"));
        assert!(s.contains("the body"));
    }

    /// Without the raw `body-mime` field the message is rebuilt from the
    /// convenience fields, and only when both a sender (`From`) and a
    /// recipient (`To`) are given: a payload carrying just one of them is
    /// refused rather than rebuilt with an empty `From:` or `To:` header.
    ///
    /// Falsifying mutation: `||` -> `&&` in the From/To check of
    /// `parse_mailgun_form` (mailgun.rs), under which only a payload missing
    /// both is refused.
    #[test]
    fn mailgun_parse_refuses_a_fallback_payload_missing_from_or_to() {
        let fallback = |from: Option<&str>, to: Option<&str>| {
            let mut parts = HashMap::new();
            if let Some(from) = from {
                parts.insert("From".to_string(), from.to_string());
            }
            if let Some(to) = to {
                parts.insert("To".to_string(), to.to_string());
            }
            parts.insert("subject".to_string(), "hi".to_string());
            parts.insert("body-plain".to_string(), "the body".to_string());
            parse_mailgun_form(&parts)
        };
        fallback(Some("alice@x.com"), Some("bot@y.com")).expect("both given");
        for (from, to) in [(Some("alice@x.com"), None), (None, Some("bot@y.com"))] {
            match fallback(from, to) {
                Err(RelayParseError::MalformedPayload(msg)) => {
                    assert!(
                        msg.contains("fallback fields"),
                        "from {from:?}, to {to:?}: {msg}"
                    );
                }
                other => {
                    panic!("from {from:?}, to {to:?}: expected MalformedPayload, got {other:?}")
                }
            }
        }
    }

    /// Header-injection regression: a malicious sender supplying a
    /// `subject` containing `\r\nBcc: ...` must NOT result in a MIME
    /// blob carrying the injected `Bcc:` header.
    #[test]
    fn mailgun_parse_rejects_subject_header_injection() {
        let mut parts = HashMap::new();
        parts.insert("From".to_string(), "alice@x.com".to_string());
        parts.insert("To".to_string(), "bot@y.com".to_string());
        parts.insert(
            "subject".to_string(),
            "hi\r\nBcc: attacker@evil.com".to_string(),
        );
        parts.insert("body-plain".to_string(), "the body".to_string());
        assert!(parse_mailgun_form(&parts).is_err());
    }

    #[test]
    fn mailgun_delivery_requires_raw_mime_and_recipient() {
        let mut parts: HashMap<String, Vec<u8>> = HashMap::new();
        parts.insert("From".to_string(), b"alice@x.com".to_vec());
        parts.insert(
            "recipient".to_string(),
            b"a.manager@ah.example.com".to_vec(),
        );
        assert!(matches!(
            mailgun_delivery(&parts),
            Err(RelayParseError::RawMimeMissing(_))
        ));
        parts.insert("body-mime".to_string(), b"From: a\r\n\r\nbody".to_vec());
        parts.insert("sender".to_string(), b"bounce@x.com".to_vec());
        let delivery = mailgun_delivery(&parts).expect("delivery");
        assert_eq!(delivery.envelope_to, vec!["a.manager@ah.example.com"]);
        assert_eq!(delivery.envelope_from.as_deref(), Some("bounce@x.com"));
        parts.remove("recipient");
        assert!(matches!(
            mailgun_delivery(&parts),
            Err(RelayParseError::EnvelopeMissing(_))
        ));
    }

    /// Header-injection regression for the `Message-Id` field.
    #[test]
    fn mailgun_parse_rejects_message_id_header_injection() {
        let mut parts = HashMap::new();
        parts.insert("From".to_string(), "alice@x.com".to_string());
        parts.insert("To".to_string(), "bot@y.com".to_string());
        parts.insert("subject".to_string(), "hi".to_string());
        parts.insert(
            "Message-Id".to_string(),
            "abc\r\nReply-To: attacker@evil.com".to_string(),
        );
        parts.insert("body-plain".to_string(), "body".to_string());
        assert!(parse_mailgun_form(&parts).is_err());
    }

    /// A new cache is empty, and a verified request leaves its token in it:
    /// `is_empty` and `len` report what the cache holds.
    ///
    /// Falsifying mutation: `MailgunReplayCache::is_empty` returning `true`.
    #[test]
    fn mailgun_replay_cache_is_empty_until_a_token_is_consumed() {
        let cache = MailgunReplayCache::new();
        assert!(cache.is_empty());
        assert_eq!(cache.len(), 0);
        let now: i64 = 1717584000;
        consume(&cache, now, "token-1", b"body-mime=x", now).expect("a fresh token");
        assert!(!cache.is_empty(), "the consumed token is held");
        assert_eq!(cache.len(), 1);
    }

    /// The cache's `Debug` reports how full it is — the per-scope bound, the
    /// scopes charged and the live tokens — and never a token, which a reader
    /// of the log could replay within its window.
    ///
    /// Falsifying mutation: the `Debug` implementation of `MailgunReplayCache`
    /// writing nothing.
    #[test]
    fn mailgun_replay_cache_debug_reports_its_size_but_no_token() {
        let cache = MailgunReplayCache::with_capacity_per_scope(7);
        let now: i64 = 1717584000;
        consume(&cache, now, "secret-token-1", b"b", now).expect("a fresh token");
        consume(&cache, now, "secret-token-2", b"b", now).expect("a fresh token");
        let debug = format!("{cache:?}");
        for field in [
            "MailgunReplayCache",
            "capacity_per_scope: 7",
            "scopes: 1",
            "len: 2",
        ] {
            assert!(debug.contains(field), "{field} in {debug}");
        }
        assert!(!debug.contains("secret-token"), "{debug}");
    }
}
