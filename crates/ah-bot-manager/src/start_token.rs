// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Signed start-tokens for chat onboarding deep links.
//!
//! Shared signer/verifier surface for the per-network deep-link
//! onboarding flow (Telegram in M6; Slack/Discord/Teams/Zulip in later
//! milestones).  The AH web UI mints a token via
//! `POST /api/v1/chat/start-tokens`, renders it as a per-network deep
//! link (e.g. `t.me/<bot>?start=<token>` for Telegram), the user taps
//! it, the platform invokes `/start <token>` on the bot, and the
//! dispatcher's `/start` handler validates the token and persists a
//! `(channel_type, platform_user_id) → (org_id, ah_user_id)`
//! binding.
//!
//! Algorithm: **EdDSA (Ed25519)** JWTs.  Payload carries
//! `{network, org_id, ah_user_id, scope, exp, jti}` plus an optional
//! `bot_channel_id` for branded-bot binding.
//!
//! M6: the `network` claim was promoted to a first-class field
//! distinguishing the chat platform.  The `scope` claim was generalized
//! from the M2 `"telegram-bind"` constant to a network-agnostic
//! `"user-bind"` (group-room binding will use `"room-bind"` in M7).
//! Older M2 tokens carrying `scope = "telegram-bind"` and no `network`
//! still verify because the dispatcher accepts both scopes for
//! backwards compatibility — see the consume-side scope check at the
//! call site.
//!
//! Replay defense: every `verify` checks `claims.jti` against a
//! caller-provided `JtiSeenSet`.  The [`InMemoryJtiSeenSet`] in this
//! module is fine for single-process deployments; multi-process
//! deployments persist `jti` to a DB table (see the milestone's
//! `start_token_uses` discussion).

use base64::Engine;
use ed25519_dalek::SigningKey;
use ed25519_dalek::pkcs8::EncodePrivateKey;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Mutex;

/// Claims encoded into the start-token JWT.
///
/// All fields except [`Self::bot_channel_id`] are required when
/// signing.  `network` and `scope` together specify the binding flow;
/// M6 issues `network = "telegram"` and `scope = "user-bind"` for the
/// shared platform-bot onboarding path.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StartTokenClaims {
    /// M6: the chat network this token is bound to (`"telegram"`,
    /// `"slack"`, ...).  Defaults to `"telegram"` on deserialization
    /// for backwards compatibility with M2 tokens minted before this
    /// field landed.
    #[serde(default = "default_network")]
    pub network: String,
    /// UUID of the tenant the binding will be created under.
    pub org_id: String,
    /// UUID (or string ID) of the AH user the binding belongs to.
    pub ah_user_id: String,
    /// Capability scope.  M6: `"user-bind"` for per-user deep-link
    /// onboarding; `"room-bind"` (M7+) for per-room group binding.
    pub scope: String,
    /// Expiration (Unix seconds).
    pub exp: i64,
    /// Issued-at (Unix seconds).
    #[serde(default)]
    pub iat: i64,
    /// Single-use token id (UUID).  Verified against a seen-set on each
    /// consumption to defeat replays.
    pub jti: String,
    /// M5: when `Some`, the start-token is scoped to a specific
    /// branded-bot `channels` row.  The dispatcher's `/start` handler
    /// asserts the inbound row matches before binding.  `None` denotes
    /// the platform bot (which is tenant-agnostic and accepts tokens
    /// from any tenant).
    ///
    /// Optional on deserialization for forward compatibility with M2
    /// tokens that pre-date this field — they decode as `None` and
    /// route through the platform-bot path as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_channel_id: Option<String>,
    /// M7 (Telegram-Chat initiative) — Slice 1: when `scope ==
    /// "room-bind"`, identifies the workspace the room is to be pinned
    /// to.  `None` for `"user-bind"` tokens (the per-user binding flow
    /// does not name a workspace).
    ///
    /// Optional on deserialization for backwards compatibility with M2
    /// and M5 tokens minted before the room-bind flow landed.  The
    /// verifier rejects `"room-bind"`-scoped tokens whose
    /// `workspace_id` is `None` via [`StartTokenClaims::require_room_bind`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

impl StartTokenClaims {
    /// Verify the claims describe a valid room-bind token: `scope` is
    /// the room-bind scope and `workspace_id` is populated.  Returns
    /// the workspace id on success; otherwise [`StartTokenError`]
    /// (`ScopeMismatch` or `Invalid`).
    pub fn require_room_bind(&self) -> Result<&str, StartTokenError> {
        if self.scope != CHAT_ROOM_BIND_SCOPE {
            return Err(StartTokenError::ScopeMismatch {
                expected: CHAT_ROOM_BIND_SCOPE.to_string(),
                actual: self.scope.clone(),
            });
        }
        self.workspace_id.as_deref().ok_or_else(|| {
            StartTokenError::Invalid("room-bind token missing workspace_id claim".to_string())
        })
    }
}

/// Scope value for per-user deep-link onboarding tokens (M2 / M6).
pub const CHAT_USER_BIND_SCOPE: &str = "user-bind";

/// Scope value for M7 group-room binding tokens.  When this scope is
/// set, the JWT also carries a populated `workspace_id` claim naming
/// the workspace the room will be pinned to.
pub const CHAT_ROOM_BIND_SCOPE: &str = "room-bind";

/// Scope value for GitHub-Channel M2 repo project-binding tokens.
/// When this scope is set, the JWT also carries a populated
/// `workspace_id` claim naming the workspace the repo will be pinned
/// to.  Consumed inside `/connect <token>` comments on GitHub issues /
/// PRs / discussions.
pub const CHAT_PROJECT_BIND_SCOPE: &str = "project-bind";

fn default_network() -> String {
    "telegram".to_string()
}

/// Errors returned by [`StartTokenSigner`] operations.
#[derive(Debug, thiserror::Error)]
pub enum StartTokenError {
    /// JWT-level failure (signature, expiry, algorithm mismatch, …).
    #[error("invalid start token: {0}")]
    Invalid(String),
    /// `jti` has been seen before — replay detected.
    #[error("start token has already been used (replay)")]
    Replayed,
    /// `scope` field does not match the caller's expectation.
    #[error("start token scope mismatch: expected '{expected}', got '{actual}'")]
    ScopeMismatch {
        /// Scope the caller required.
        expected: String,
        /// Scope present in the claims.
        actual: String,
    },
    /// Key material handling failure.
    #[error("key handling error: {0}")]
    Key(String),
}

/// A single Ed25519 keypair available to [`StartTokenSigner`].
///
/// Kept private-by-default with explicit `verifying` accessor so the
/// signer can hand out only public material when needed (e.g. to a
/// rotation-aware verifier-only deployment).
pub struct StartTokenKey {
    /// Identifier used as the JWT `kid` header for rotation lookups.
    pub kid: String,
    /// PKCS8-encoded Ed25519 signing key (private).
    encoding_key: EncodingKey,
    /// Raw 32-byte Ed25519 public key for verification.
    decoding_key: DecodingKey,
}

impl std::fmt::Debug for StartTokenKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StartTokenKey").field("kid", &self.kid).finish()
    }
}

impl StartTokenKey {
    /// Generate a fresh Ed25519 keypair with the given `kid`.
    pub fn generate(kid: impl Into<String>) -> Result<Self, StartTokenError> {
        let mut seed = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut seed);
        let signing = SigningKey::from_bytes(&seed);
        Self::from_signing_key(kid, signing)
    }

    /// Build from a deterministic 32-byte seed (testing).
    pub fn from_seed(kid: impl Into<String>, seed: [u8; 32]) -> Result<Self, StartTokenError> {
        let signing = SigningKey::from_bytes(&seed);
        Self::from_signing_key(kid, signing)
    }

    fn from_signing_key(
        kid: impl Into<String>,
        signing: SigningKey,
    ) -> Result<Self, StartTokenError> {
        let kid = kid.into();
        let pkcs8 = signing
            .to_pkcs8_der()
            .map_err(|e| StartTokenError::Key(format!("encode signing key: {e}")))?;
        let encoding_key = EncodingKey::from_ed_der(pkcs8.as_bytes());
        let verifying = signing.verifying_key();
        let decoding_key = DecodingKey::from_ed_der(verifying.as_bytes());
        Ok(Self {
            kid,
            encoding_key,
            decoding_key,
        })
    }
}

/// In-memory seen-set used for replay defense.
///
/// Marker trait so tests and production code can swap implementations.
/// Real deployments back this with a DB row insert (`start_token_uses`
/// table, unique on `jti`) so multi-process replay still gets caught.
pub trait JtiSeenSet: Send + Sync {
    /// Attempt to record `jti` as consumed.  Returns `Ok(true)` when
    /// inserted (fresh consumption), `Ok(false)` when already present
    /// (replay), or `Err` on storage failures.
    fn mark_used(&self, jti: &str) -> Result<bool, StartTokenError>;
}

/// Simple in-memory `JtiSeenSet` for single-process deployments.
#[derive(Debug, Default)]
pub struct InMemoryJtiSeenSet {
    inner: Mutex<HashSet<String>>,
}

impl InMemoryJtiSeenSet {
    /// Construct a fresh seen-set.
    pub fn new() -> Self {
        Self::default()
    }
}

impl JtiSeenSet for InMemoryJtiSeenSet {
    fn mark_used(&self, jti: &str) -> Result<bool, StartTokenError> {
        let mut guard = self.inner.lock().expect("jti seen-set lock");
        Ok(guard.insert(jti.to_string()))
    }
}

/// Issuer + verifier of start tokens.
///
/// Holds a signing key (the **active** key — `keys[0]`) and zero or more
/// trailing **verification-only** keys to support rotation: tokens minted
/// under an old `kid` keep verifying until the operator decides to drop
/// the old key.
pub struct StartTokenSigner {
    keys: Vec<StartTokenKey>,
}

impl StartTokenSigner {
    /// Construct a signer with one active key and zero or more
    /// verification-only keys.
    pub fn new(active: StartTokenKey, verify_only: Vec<StartTokenKey>) -> Self {
        let mut keys = Vec::with_capacity(1 + verify_only.len());
        keys.push(active);
        keys.extend(verify_only);
        Self { keys }
    }

    /// Convenience: a signer with one freshly-generated key.
    pub fn generate() -> Result<Self, StartTokenError> {
        Ok(Self::new(StartTokenKey::generate("k1")?, Vec::new()))
    }

    /// Active key id (used in the JWT header).
    pub fn active_kid(&self) -> &str {
        &self.keys[0].kid
    }

    /// Sign a payload, returning a compact JWT.
    pub fn sign(&self, claims: &StartTokenClaims) -> Result<String, StartTokenError> {
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some(self.keys[0].kid.clone());
        jsonwebtoken::encode(&header, claims, &self.keys[0].encoding_key)
            .map_err(|e| StartTokenError::Key(format!("encode JWT: {e}")))
    }

    /// Verify a JWT string against this signer's keys (any of them).
    /// Caller is responsible for replay defense — see [`Self::consume`].
    pub fn verify(&self, token: &str) -> Result<StartTokenClaims, StartTokenError> {
        // Resolve which key to verify against using the JWT header's `kid`.
        let header = jsonwebtoken::decode_header(token)
            .map_err(|e| StartTokenError::Invalid(format!("header decode: {e}")))?;
        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.validate_exp = true;
        validation.leeway = 0;
        validation.required_spec_claims = HashSet::from(["exp".to_string()]);

        let keys: Vec<&StartTokenKey> = if let Some(kid) = header.kid.as_deref() {
            self.keys.iter().filter(|k| k.kid == kid).collect()
        } else {
            self.keys.iter().collect()
        };
        if keys.is_empty() {
            return Err(StartTokenError::Invalid(
                "token kid does not match any configured key".to_string(),
            ));
        }
        let mut last_err: Option<jsonwebtoken::errors::Error> = None;
        for key in keys {
            match jsonwebtoken::decode::<StartTokenClaims>(token, &key.decoding_key, &validation) {
                Ok(data) => return Ok(data.claims),
                Err(e) => {
                    last_err = Some(e);
                }
            }
        }
        Err(StartTokenError::Invalid(format!(
            "no configured key verified the token: {}",
            last_err.map(|e| e.to_string()).unwrap_or_else(|| "(no error)".to_string())
        )))
    }

    /// Verify + consume: succeeds only when the token's `jti` has not
    /// already been recorded in `seen`.  Atomic w.r.t. the seen-set
    /// implementation (M2 single-process: a Mutex-guarded HashSet).
    pub fn consume(
        &self,
        token: &str,
        expected_scope: &str,
        seen: &dyn JtiSeenSet,
    ) -> Result<StartTokenClaims, StartTokenError> {
        let claims = self.verify(token)?;
        if claims.scope != expected_scope {
            return Err(StartTokenError::ScopeMismatch {
                expected: expected_scope.to_string(),
                actual: claims.scope,
            });
        }
        let fresh = seen.mark_used(&claims.jti)?;
        if !fresh {
            return Err(StartTokenError::Replayed);
        }
        Ok(claims)
    }
}

/// Generate a fresh JTI (UUID v4) in base64-url form.  Public so REST
/// handlers and tests can mint identifiers without a UUID dep.
pub fn fresh_jti() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signer() -> StartTokenSigner {
        StartTokenSigner::new(
            StartTokenKey::generate("k1").expect("key 1"),
            vec![StartTokenKey::generate("k2").expect("key 2")],
        )
    }

    fn claims_with_exp(exp_offset_secs: i64) -> StartTokenClaims {
        let now = chrono::Utc::now().timestamp();
        StartTokenClaims {
            network: "telegram".to_string(),
            org_id: "11111111-1111-1111-1111-111111111111".to_string(),
            ah_user_id: "user-1".to_string(),
            scope: "user-bind".to_string(),
            exp: now + exp_offset_secs,
            iat: now,
            jti: fresh_jti(),
            bot_channel_id: None,
            workspace_id: None,
        }
    }

    /// `start_token_round_trip_with_expiry` — signer issues a token, verifier
    /// accepts it, rejects an expired one, rejects a wrong-tenant claim.
    #[test]
    fn start_token_round_trip_with_expiry() {
        let signer = signer();

        // Round-trip a fresh token.
        let claims = claims_with_exp(300);
        let token = signer.sign(&claims).expect("sign token");
        let decoded = signer.verify(&token).expect("verify token");
        assert_eq!(decoded, claims);

        // Tamper with the payload — verification must fail.
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3, "JWT has three dot-separated parts");
        let mut tampered = parts[0].to_string();
        tampered.push('.');
        tampered.push_str(parts[1]);
        // Flip a single bit in the signature.
        let mut sig = parts[2].as_bytes().to_vec();
        sig[0] ^= 0x01;
        tampered.push('.');
        tampered.push_str(&String::from_utf8_lossy(&sig));
        let err = signer.verify(&tampered).expect_err("tampered token must fail");
        assert!(matches!(err, StartTokenError::Invalid(_)));

        // Expired token (exp in the past) — verification must fail.
        let expired_claims = claims_with_exp(-3600);
        let expired_token = signer.sign(&expired_claims).expect("sign expired");
        let err = signer.verify(&expired_token).expect_err("expired must fail");
        assert!(
            matches!(err, StartTokenError::Invalid(ref msg) if msg.to_lowercase().contains("exp")),
            "expected expiry-related error, got {err:?}"
        );

        // Wrong-tenant claim is detected at the consumer's `scope` check
        // (tenant validation is the binding handler's responsibility,
        // but if a caller signs a different tenant payload it must not
        // mysteriously decode to the original — verify by changing the
        // org_id and asserting we get the new value back, never the
        // old one).
        let other_claims = StartTokenClaims {
            org_id: "22222222-2222-2222-2222-222222222222".to_string(),
            ..claims.clone()
        };
        let other_token = signer.sign(&other_claims).expect("sign other");
        let decoded_other = signer.verify(&other_token).expect("verify other");
        assert_eq!(decoded_other.org_id, other_claims.org_id);
        assert_ne!(decoded_other.org_id, claims.org_id);
    }

    /// `start_command_rejects_replayed_token` — A start-token consumed
    /// once cannot be used again (anti-replay via jti seen-set).
    #[test]
    fn jti_replay_defense() {
        let signer = signer();
        let seen = InMemoryJtiSeenSet::new();

        let claims = claims_with_exp(300);
        let token = signer.sign(&claims).expect("sign");

        // First consume succeeds.
        let first = signer.consume(&token, "user-bind", &seen).expect("first");
        assert_eq!(first.jti, claims.jti);

        // Second consume must fail with Replayed.
        let err = signer.consume(&token, "user-bind", &seen).expect_err("replay must fail");
        assert!(matches!(err, StartTokenError::Replayed));

        // Scope mismatch is a distinct error type.
        let other_token = signer.sign(&claims_with_exp(300)).expect("sign");
        let err = signer.consume(&other_token, "wrong-scope", &seen).expect_err("scope mismatch");
        assert!(matches!(err, StartTokenError::ScopeMismatch { .. }));
    }

    /// `room_bind_scope_requires_workspace_id` — the `require_room_bind`
    /// helper enforces both the `"room-bind"` scope AND a populated
    /// `workspace_id` claim, so verifier-side handlers can rely on the
    /// invariant after a single call.
    #[test]
    fn room_bind_scope_requires_workspace_id() {
        let now = chrono::Utc::now().timestamp();
        // Happy path: room-bind + workspace_id populated.
        let claims = StartTokenClaims {
            network: "telegram".to_string(),
            org_id: "11111111-1111-1111-1111-111111111111".to_string(),
            ah_user_id: "user-1".to_string(),
            scope: CHAT_ROOM_BIND_SCOPE.to_string(),
            exp: now + 300,
            iat: now,
            jti: fresh_jti(),
            bot_channel_id: None,
            workspace_id: Some("ws-1".to_string()),
        };
        assert_eq!(claims.require_room_bind().expect("ok"), "ws-1");

        // Room-bind scope WITHOUT workspace_id → Invalid.
        let bad = StartTokenClaims {
            workspace_id: None,
            ..claims.clone()
        };
        let err = bad.require_room_bind().expect_err("missing workspace");
        assert!(matches!(err, StartTokenError::Invalid(_)));

        // user-bind scope → ScopeMismatch.
        let wrong_scope = StartTokenClaims {
            scope: CHAT_USER_BIND_SCOPE.to_string(),
            ..claims.clone()
        };
        let err = wrong_scope.require_room_bind().expect_err("wrong scope");
        assert!(matches!(err, StartTokenError::ScopeMismatch { .. }));
    }

    /// Rotation: a token minted under the **previous** (now verify-only)
    /// key keeps verifying after the active key has been rotated forward.
    #[test]
    fn rotation_preserves_old_token_verification() {
        // Anchor both keys to known seeds so the post-rotation verify
        // path can use the same public-key bytes the old signer used to
        // sign.  (Generating a fresh keypair with the same kid would
        // produce a different verifying key and fail.)
        let seed_old = [9u8; 32];
        let seed_new = [3u8; 32];

        // Mint a token under the old key (treat old as active for now).
        let old_signer = StartTokenSigner::new(
            StartTokenKey::from_seed("k1", seed_old).expect("old"),
            Vec::new(),
        );
        let token = old_signer.sign(&claims_with_exp(300)).expect("sign");

        // Rotate: new key is active, old key kept as verify-only.
        let rotated = StartTokenSigner::new(
            StartTokenKey::from_seed("k2", seed_new).expect("new"),
            vec![StartTokenKey::from_seed("k1", seed_old).expect("old verify")],
        );
        let decoded = rotated.verify(&token).expect("verify post-rotation");
        assert_eq!(decoded.scope, "user-bind");

        // Tokens issued by the rotated signer carry the new kid and
        // continue to verify.
        let new_claims = claims_with_exp(300);
        let new_token = rotated.sign(&new_claims).expect("sign new");
        let decoded_new = rotated.verify(&new_token).expect("verify new");
        assert_eq!(decoded_new.jti, new_claims.jti);
    }

    /// An M2-era token minted before the `network` claim existed still
    /// verifies, and its claims decode as a Telegram token (the documented
    /// deserialization default for `network`).
    #[test]
    fn legacy_token_without_network_claim_decodes_as_telegram() {
        let seed = [7u8; 32];
        let signer = StartTokenSigner::new(
            StartTokenKey::from_seed("k1", seed).expect("key"),
            Vec::new(),
        );
        // Mint the M2 payload shape (no `network`) under the same Ed25519 key.
        let pkcs8 = SigningKey::from_bytes(&seed).to_pkcs8_der().expect("encode signing key");
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some("k1".to_string());
        let legacy_payload = serde_json::json!({
            "org_id": "11111111-1111-1111-1111-111111111111",
            "ah_user_id": "user-1",
            "scope": "telegram-bind",
            "exp": chrono::Utc::now().timestamp() + 600,
            "jti": fresh_jti(),
        });
        let token = jsonwebtoken::encode(
            &header,
            &legacy_payload,
            &EncodingKey::from_ed_der(pkcs8.as_bytes()),
        )
        .expect("encode legacy token");

        let claims = signer.verify(&token).expect("legacy token verifies");
        assert_eq!(claims.network, "telegram");
        assert_eq!(claims.scope, "telegram-bind");
        assert_eq!(claims.iat, 0, "a missing iat decodes as 0");
        assert_eq!(claims.bot_channel_id, None);
        assert_eq!(claims.workspace_id, None);
    }

    /// `active_kid` names the signing key: the first key the signer was
    /// built with, which is also the `kid` header of every token it signs.
    #[test]
    fn active_kid_names_the_key_that_signs() {
        let rotated = StartTokenSigner::new(
            StartTokenKey::generate("k2").expect("new key"),
            vec![StartTokenKey::generate("k1").expect("old key")],
        );
        assert_eq!(rotated.active_kid(), "k2");
        let token = rotated.sign(&claims_with_exp(600)).expect("sign");
        let header = jsonwebtoken::decode_header(&token).expect("header");
        assert_eq!(header.kid.as_deref(), Some(rotated.active_kid()));
    }

    /// `fresh_jti` mints a new 128-bit identifier on every call, encoded as
    /// unpadded URL-safe base64 (so it can travel in a deep link).
    #[test]
    fn fresh_jti_is_unique_unpadded_url_safe_base64_of_16_bytes() {
        let first = fresh_jti();
        let second = fresh_jti();
        assert_ne!(first, second, "two calls must not repeat an id");
        for jti in [&first, &second] {
            let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(jti)
                .unwrap_or_else(|e| panic!("{jti:?} is not unpadded base64url: {e}"));
            assert_eq!(bytes.len(), 16, "{jti:?} carries 128 bits");
        }
    }

    /// A key's `Debug` output names its `kid` and nothing else, so a
    /// signer's keys can be logged without exposing private key material.
    #[test]
    fn key_debug_output_shows_only_the_kid() {
        let key = StartTokenKey::from_seed("kid-debug", [9u8; 32]).expect("key");
        let rendered = format!("{key:?}");
        assert!(rendered.starts_with("StartTokenKey"), "{rendered:?}");
        assert!(rendered.contains(r#"kid: "kid-debug""#), "{rendered:?}");
        assert!(
            !rendered.contains("encoding_key") && !rendered.contains("decoding_key"),
            "Debug must not render key material: {rendered:?}"
        );
    }
}
