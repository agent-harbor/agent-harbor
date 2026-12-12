// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Credential-kind taxonomy and multi-executor scope rule (M1).
//!
//! Every credential AH stores is one of four kinds. The kind alone decides
//! whether the credential is a **shared** vault object (one per fleet, synced to
//! every executor) or an **executor-scoped** vault object (one per
//! `(agent, account, executor)`, never cross-applied onto another machine):
//!
//! | Kind | Examples | Scope |
//! | ---- | -------- | ----- |
//! | [`CredentialKind::StaticKey`] | `XAI_API_KEY`, `ANTHROPIC_API_KEY` | **Shared** |
//! | [`CredentialKind::LongLivedIssuedToken`] | Claude `setup-token`, `CURSOR_API_KEY`, Copilot PAT, Google OAuth logins (agy, Gemini CLI) | **Shared** |
//! | [`CredentialKind::RotatingToken`] | Codex/ChatGPT OAuth, Claude OAuth, `grok login`, goose OAuth | **Executor-scoped** |
//! | [`CredentialKind::BrowserSession`] | cookie-based logins | **Executor-scoped** (per-machine) |
//!
//! The rule matters because rotating OAuth tokens use refresh-token rotation
//! with reuse detection (RFC 9700): presenting an already-rotated token can
//! invalidate the whole token family, so the same live rotating token on two
//! machines is a self-inflicted invalidation. Static keys and long-lived issued
//! tokens carry no such rotation state and are safe to share.
//!
//! A refresh token alone does not make a login rotating: whether it rotates is
//! a property of the provider, recorded once in [`RefreshTokenSemantics::of`].
//! Google's OAuth refresh tokens (agy, Gemini CLI) are reused unchanged on
//! every refresh, so such a login is a shareable long-lived issued token.
//!
//! This module encodes the rule as [`CredentialKind::scope`]; the storage/lookup
//! path in [`crate::storage`] consumes it so an executor can never *name*
//! another executor's rotating credential (see
//! [`crate::storage::scoped_credential_file_path`]).

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::types::AgentSoftware;

/// The four credential kinds AH classifies stored credentials into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CredentialKind {
    /// A static, non-expiring API key (`XAI_API_KEY`, `ANTHROPIC_API_KEY`).
    /// No rotation state; freely shareable across the fleet.
    StaticKey,

    /// A long-lived issued token minted once and reused for months
    /// (Claude `CLAUDE_CODE_OAUTH_TOKEN` setup-token, `CURSOR_API_KEY`,
    /// Copilot PAT, Codex Business/Enterprise `CODEX_ACCESS_TOKEN`). An OAuth
    /// login whose provider reuses the refresh token unchanged
    /// ([`RefreshTokenSemantics::Reusable`], Google's agy and Gemini CLI
    /// logins) is one too: the refresh token is the long-lived credential.
    /// Exempt from per-executor lineage and refresh orchestration; shareable
    /// until expiry, then re-minted.
    LongLivedIssuedToken,

    /// A rotating OAuth/subscription token (refresh-token rotation, usually with
    /// reuse detection). Must never be shared live: each executor owns its own
    /// lineage.
    RotatingToken,

    /// A browser cookie session. Per-machine; migratable only when not
    /// device-bound. Treated as executor-scoped by the storage path.
    BrowserSession,
}

/// What a provider's OAuth refresh grant does with the refresh token it is
/// given, which decides whether a login carrying one may be shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshTokenSemantics {
    /// A refresh may issue a new refresh token and retire the presented one,
    /// usually with reuse detection (RFC 9700 §4.14.2): presenting a retired
    /// token can revoke the whole token family. Only one holder may use the
    /// login.
    Rotating,
    /// The refresh token is not replaced by a refresh and stays valid until
    /// it is revoked or expires on the provider's own schedule, so several
    /// holders can refresh with the same token.
    Reusable,
}

impl RefreshTokenSemantics {
    /// The refresh-token semantics of `agent`'s own OAuth login.
    ///
    /// This is the single provider table that every rotation decision
    /// consults ([`CredentialKind::classify`], [`CredentialKind::classify_deep`],
    /// [`CredentialKind::refresh_token_rotates`] and, through it,
    /// `RegistryVaultPayload::is_rotating`, which gates `ah credentials push`).
    /// The match is exhaustive on purpose: a new agent must be placed here,
    /// and an agent whose provider documents no reusable refresh token stays
    /// [`RefreshTokenSemantics::Rotating`], the conservative choice.
    ///
    /// Sources:
    ///
    /// - Google (agy/Antigravity, Gemini CLI): refresh tokens do not rotate.
    ///   They stop working only when revoked, unused for six months, after a
    ///   password change (Gmail scopes), past the per-client token limit, or
    ///   for time-limited/testing-mode grants
    ///   (<https://developers.google.com/identity/protocols/oauth2#expiration>),
    ///   and the refresh response carries no new `refresh_token`
    ///   (<https://developers.google.com/identity/protocols/oauth2/web-server#offline>).
    ///   `specs/Credential-Automation-Discovery.md` D1/D3 records Gemini as
    ///   non-rotating OAuth.
    /// - OpenAI (Codex/ChatGPT login): rotating with reuse detection, proven
    ///   from Codex source (`specs/Credential-Automation-Discovery.md` D1).
    /// - Anthropic (Claude Code subscription OAuth): rotating. The refresh
    ///   response carries a new refresh token that Claude Code stores in
    ///   place of the old one, and a refresh invalidates every other holder
    ///   of the previous token (`specs/Credentials-Management.md`
    ///   §"Claude Code: an independent setup token, never the interactive
    ///   OAuth credential"). The minted `setup-token` has no refresh token and
    ///   is classified as a long-lived issued token before this table is read.
    /// - xAI (`grok login`), goose, Cline and every other provider: rotation
    ///   is documented or not ruled out (`specs/Credential-Automation-Discovery.md`
    ///   D1), so they stay rotating.
    /// - Meta (Muse Code's Meta-account login): single-holder until measured
    ///   (`specs/Credential-Automation.md` CRED-AREQ14 and the provider table).
    ///   Muse 1.4.15 never presents the refresh token; each holder mints its
    ///   own API key from the shared access token (`POST <mint>/muse-code/key`).
    ///   Whether a mint on one host revokes the key another host minted is
    ///   not measured. When that measurement shows it does not, Muse moves to
    ///   the `Reusable` arm (one line here, plus the spec's table row), and
    ///   [`crate::muse_login`] logins become shareable. A Meta API key has no
    ///   refresh token and is a static key either way.
    pub fn of(agent: &AgentSoftware) -> Self {
        match agent {
            // Google OAuth: agy, the Antigravity GUI and the Gemini CLI all
            // sign in with a Google account.
            AgentSoftware::AntiGravity | AgentSoftware::Antigravity | AgentSoftware::Gemini => {
                RefreshTokenSemantics::Reusable
            }
            AgentSoftware::Codex
            | AgentSoftware::Claude
            | AgentSoftware::Grok
            | AgentSoftware::Goose
            | AgentSoftware::Copilot
            | AgentSoftware::Opencode
            | AgentSoftware::Qwen
            | AgentSoftware::CursorCli
            | AgentSoftware::Cursor
            | AgentSoftware::Amp
            // Muse (Meta-account login): single-holder until a mint on a
            // second host is shown not to revoke the first host's minted key
            // (specs/Credential-Automation.md CRED-AREQ14). Flip it to
            // `Reusable` only with that measurement recorded in the spec.
            | AgentSoftware::Muse
            // ZCode (Z.ai login): whether a refresh rotates the refresh token
            // is unmeasured (specs/3rd-Party-Agents/Zai-ZCode.md § Credentials,
            // `rotation: unknown`).
            | AgentSoftware::Zcode
            // MiniMax Code (MiniMax account OAuth): refresh and rotation are
            // unmeasured (specs/3rd-Party-Agents/MiniMax-Code.md § Credentials,
            // `rotation: unknown`, campaign M3).
            | AgentSoftware::MinimaxCode
            | AgentSoftware::Acp
            | AgentSoftware::CloudCodex
            | AgentSoftware::CloudCopilot
            | AgentSoftware::CloudCursor
            | AgentSoftware::CloudJules => RefreshTokenSemantics::Rotating,
        }
    }
}

/// Keys under which an agent login keeps a refresh token.
const REFRESH_TOKEN_KEYS: &[&str] = &["refresh_token", "refreshToken"];
/// Keys under which a stored payload keeps browser session cookies.
const COOKIE_KEYS: &[&str] = &["cookies", "session_cookies"];

/// Whether `value` holds a present value under any of `keys`, at any depth.
///
/// A value is present unless it is `null` or a blank string. Stored payloads
/// are shallow; past the depth bound the search answers `true`, so a hostile,
/// deeply nested payload is treated as carrying the key (the conservative
/// answer for every caller) instead of recursing without limit.
fn contains_present_key(value: &serde_json::Value, keys: &[&str], depth: usize) -> bool {
    if depth > 8 {
        return true;
    }
    match value {
        serde_json::Value::Object(map) => map.iter().any(|(key, value)| {
            let present = match value {
                serde_json::Value::Null => false,
                serde_json::Value::String(text) => !text.trim().is_empty(),
                _ => true,
            };
            (present && keys.contains(&key.as_str()))
                || contains_present_key(value, keys, depth + 1)
        }),
        serde_json::Value::Array(items) => {
            items.iter().any(|item| contains_present_key(item, keys, depth + 1))
        }
        _ => false,
    }
}

/// Whether a credential is a single fleet-wide object or one object per
/// `(agent, account, executor)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialScope {
    /// One vault object per fleet, synced to every executor. Exempt from
    /// per-executor lineage.
    Shared,

    /// One vault object per `(agent, account, executor)`. Backed up and visible
    /// fleet-wide, but **never applied onto another executor**.
    ExecutorScoped,
}

impl CredentialKind {
    /// The multi-executor scope this kind is stored under.
    ///
    /// This is the single source of truth for the shareable-vs-per-executor
    /// branching; the storage path derives directory layout from it.
    pub fn scope(self) -> CredentialScope {
        match self {
            CredentialKind::StaticKey | CredentialKind::LongLivedIssuedToken => {
                CredentialScope::Shared
            }
            CredentialKind::RotatingToken | CredentialKind::BrowserSession => {
                CredentialScope::ExecutorScoped
            }
        }
    }

    /// `true` when this kind is a single shared vault object for the fleet.
    pub fn is_shared(self) -> bool {
        matches!(self.scope(), CredentialScope::Shared)
    }

    /// `true` when this kind must be stored per-executor and never cross-applied.
    pub fn requires_executor_scope(self) -> bool {
        matches!(self.scope(), CredentialScope::ExecutorScoped)
    }

    /// The stable kebab-case tag (matches the serde representation).
    pub fn as_str(self) -> &'static str {
        match self {
            CredentialKind::StaticKey => "static-key",
            CredentialKind::LongLivedIssuedToken => "long-lived-issued-token",
            CredentialKind::RotatingToken => "rotating-token",
            CredentialKind::BrowserSession => "browser-session",
        }
    }

    /// Best-effort classification of a decrypted credential payload for `agent`.
    ///
    /// This is a heuristic over the stored JSON shape used when a credential has
    /// no explicit [`crate::types::Account::credential_kind`]. It is deliberately
    /// conservative: an OAuth payload with a top-level refresh token is a
    /// [`CredentialKind::RotatingToken`] (it forces per-executor isolation
    /// rather than risking a shared live rotating token) unless `agent`'s
    /// provider reuses refresh tokens ([`RefreshTokenSemantics::of`]), in
    /// which case it is a [`CredentialKind::LongLivedIssuedToken`].
    pub fn classify(agent: &AgentSoftware, data: &serde_json::Value) -> CredentialKind {
        let obj = match data.as_object() {
            Some(obj) => obj,
            None => return CredentialKind::StaticKey,
        };

        // Muse Code's Meta credential: a Meta API key is a static key; a
        // Meta-account login is classified by the provider table, whether or
        // not it carries a refresh token (Muse recognises a login without
        // one), because a login copied to a second holder mints a second key
        // from the same access token (`crate::muse_login`).
        if *agent == AgentSoftware::Muse {
            match crate::muse_login::shape_of(data) {
                Some(crate::muse_login::MuseCredentialShape::ApiKey) => {
                    return CredentialKind::StaticKey;
                }
                Some(crate::muse_login::MuseCredentialShape::AccountLogin) => {
                    return match RefreshTokenSemantics::of(agent) {
                        RefreshTokenSemantics::Rotating => CredentialKind::RotatingToken,
                        RefreshTokenSemantics::Reusable => CredentialKind::LongLivedIssuedToken,
                    };
                }
                None => {}
            }
        }

        // A browser cookie session.
        if obj.contains_key("cookies") || obj.contains_key("session_cookies") {
            return CredentialKind::BrowserSession;
        }

        // A minted Claude setup-token / long-lived issued token: an access token
        // with a far-future (or absent) expiry and no refresh token to rotate.
        let has_refresh = obj.contains_key("refresh_token") || obj.contains_key("refreshToken");
        let looks_setup_token = obj.contains_key("setup_token")
            || obj.contains_key("CLAUDE_CODE_OAUTH_TOKEN")
            || obj
                .get("token_kind")
                .and_then(|v| v.as_str())
                .map(|s| {
                    s.eq_ignore_ascii_case("setup-token") || s.eq_ignore_ascii_case("issued-token")
                })
                .unwrap_or(false);
        if looks_setup_token {
            return CredentialKind::LongLivedIssuedToken;
        }

        // OAuth with a refresh token (and usually an access token): rotating
        // unless the provider documents reusable refresh tokens.
        if has_refresh {
            return match RefreshTokenSemantics::of(agent) {
                RefreshTokenSemantics::Rotating => CredentialKind::RotatingToken,
                RefreshTokenSemantics::Reusable => CredentialKind::LongLivedIssuedToken,
            };
        }

        // Bare access/OAuth token with an expiry but no refresh token — a
        // long-lived issued token (e.g. a PAT with an expiry date).
        let has_expiry = obj.contains_key("expires_at")
            || obj.contains_key("expiresAt")
            || obj.contains_key("expires_in");
        let has_access = obj.contains_key("access_token") || obj.contains_key("accessToken");
        if has_access && has_expiry {
            return CredentialKind::LongLivedIssuedToken;
        }

        // Anything else that is not obviously a token is treated as a static key
        // (api_key / key / value fields, or a bare string map).
        CredentialKind::StaticKey
    }

    /// Whether a stored credential rotates on use, so that only one holder
    /// may present it: a declared [`CredentialKind::RotatingToken`] or
    /// [`CredentialKind::BrowserSession`], or a payload that carries a refresh
    /// token or cookies anywhere in it.
    ///
    /// Unlike [`CredentialKind::classify`], which reads only top-level keys,
    /// this searches nested objects too: agent logins keep their refresh
    /// token one level down (Claude Code's `claudeAiOauth.refreshToken`,
    /// Codex's `tokens.refresh_token`). It errs towards `true`: a payload that
    /// shows rotation state is rotating whatever kind was declared for it. A
    /// minted setup token (`CLAUDE_CODE_OAUTH_TOKEN`) is a long-lived issued
    /// token and does not rotate.
    ///
    /// The remote LLM proxy refuses such credentials unless this host holds
    /// them (`specs/Remote-LLM-Proxy-Held-Logins.md` § Decisions, "Subscription
    /// credentials"; held logins: [`crate::held`]): presenting one from a
    /// central host as well as from the device that refreshes it trips
    /// refresh-token reuse detection (RFC 9700 §4.14.2) and invalidates the
    /// whole token family.
    ///
    /// This check deliberately does not consult [`RefreshTokenSemantics::of`]:
    /// single-holder ownership is defined only for Codex ChatGPT and `grok
    /// login` logins, and the only reusable logins the proxy serves are agy's
    /// and Gemini CLI's Google logins, which it recognises before this check
    /// ([`crate::google_login::GoogleLogin::of`], decisions Q32 and Q48); every other
    /// login that carries a refresh token stays refused, reusable or not.
    /// Sync decisions use [`CredentialKind::refresh_token_rotates`] instead.
    pub fn rotates_on_use(declared: Option<CredentialKind>, data: &serde_json::Value) -> bool {
        if matches!(
            declared,
            Some(CredentialKind::RotatingToken | CredentialKind::BrowserSession)
        ) {
            return true;
        }
        contains_present_key(data, REFRESH_TOKEN_KEYS, 0)
            || contains_present_key(data, COOKIE_KEYS, 0)
    }

    /// Whether `data`, an `agent` login, carries a refresh token that rotates
    /// on use: a non-empty refresh token anywhere in the payload (Codex's
    /// `tokens.refresh_token`, Claude Code's `claudeAiOauth.refreshToken`, …)
    /// whose provider [`RefreshTokenSemantics::of`] lists as rotating.
    ///
    /// `ah credentials push` holds back an account for which this is `true`
    /// until `--include-rotating` (`specs/Credential-Minting-and-Sync.md`
    /// §"Sync Policy by Credential Tier"). A Google login (agy, Gemini CLI)
    /// carries a refresh token that does not rotate, so it is shareable.
    pub fn refresh_token_rotates(agent: &AgentSoftware, data: &serde_json::Value) -> bool {
        RefreshTokenSemantics::of(agent) == RefreshTokenSemantics::Rotating
            && contains_present_key(data, REFRESH_TOKEN_KEYS, 0)
    }

    /// [`CredentialKind::classify`] that also sees rotation state nested
    /// inside the payload.
    ///
    /// `classify` reads only top-level keys, so it calls an agent login whose
    /// refresh token sits one level down a static key. Examples are
    /// AntiGravity's `token.refresh_token`, Grok's
    /// `<issuer>::<client>.refresh_token` and Codex's `tokens.refresh_token`.
    /// A payload that `classify` already places in an executor-scoped kind
    /// keeps that kind. A payload that `classify` would call shared is a
    /// [`CredentialKind::RotatingToken`] when it carries session cookies or a
    /// rotating refresh token ([`CredentialKind::refresh_token_rotates`])
    /// anywhere in it. A static-key-looking payload that carries a refresh
    /// token of a provider with reusable refresh tokens (agy's
    /// `token.refresh_token`, Gemini's `oauth_creds.json.refresh_token`) is a
    /// [`CredentialKind::LongLivedIssuedToken`].
    ///
    /// Callers that record a kind for a credential read from an agent's own
    /// login (for example `ah credentials import`) use this, so a rotating
    /// login is never treated as a shareable key.
    pub fn classify_deep(agent: &AgentSoftware, data: &serde_json::Value) -> CredentialKind {
        let shallow = Self::classify(agent, data);
        if !shallow.is_shared() {
            return shallow;
        }
        if contains_present_key(data, COOKIE_KEYS, 0) || Self::refresh_token_rotates(agent, data) {
            return CredentialKind::RotatingToken;
        }
        if shallow == CredentialKind::StaticKey && contains_present_key(data, REFRESH_TOKEN_KEYS, 0)
        {
            return CredentialKind::LongLivedIssuedToken;
        }
        shallow
    }
}

/// A validated executor identifier — the third dimension of a per-executor
/// lineage key `(agent, account, executor)`.
///
/// Executor ids appear directly in filesystem paths under the credentials vault,
/// so they are constrained to a filename-safe alphabet (alphanumerics plus
/// single interior `-`/`_`). This both keeps the layout predictable and refuses
/// path-traversal inputs such as `..`. Deserialization uses the same validation
/// as construction because storage uses the wrapped value as a path component.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ExecutorId(String);

impl ExecutorId {
    /// Construct and validate an executor id.
    pub fn new(id: impl Into<String>) -> Result<Self> {
        let id = id.into();
        Self::validate(&id)?;
        Ok(Self(id))
    }

    fn validate(id: &str) -> Result<()> {
        if id.is_empty() {
            return Err(Error::Validation("Executor id cannot be empty".to_string()));
        }
        if id.len() > 64 {
            return Err(Error::Validation(
                "Executor id cannot be longer than 64 characters".to_string(),
            ));
        }
        static EXECUTOR_REGEX: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let regex = EXECUTOR_REGEX
            .get_or_init(|| regex::Regex::new(r"^[a-zA-Z0-9]+(?:[-_][a-zA-Z0-9]+)*$").unwrap());
        if !regex.is_match(id) {
            return Err(Error::Validation(
                "Executor id must contain only alphanumeric characters, hyphens, and underscores, and must start and end with alphanumeric characters".to_string(),
            ));
        }
        Ok(())
    }

    /// Borrow the underlying string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ExecutorId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for ExecutorId {
    type Error = Error;

    fn try_from(value: String) -> Result<Self> {
        Self::new(value)
    }
}

impl From<ExecutorId> for String {
    fn from(value: ExecutorId) -> Self {
        value.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_on_use_finds_nested_refresh_tokens_and_declared_kinds() {
        use serde_json::json;
        // Agent logins keep the refresh token one level down.
        assert!(CredentialKind::rotates_on_use(
            None,
            &json!({"claudeAiOauth": {"accessToken": "a", "refreshToken": "r"}})
        ));
        assert!(CredentialKind::rotates_on_use(
            None,
            &json!({"auth_mode": "chatgpt", "tokens": {"access_token": "a", "refresh_token": "r"}})
        ));
        assert!(CredentialKind::rotates_on_use(
            Some(CredentialKind::StaticKey),
            &json!({"refresh_token": "r"})
        ));
        assert!(CredentialKind::rotates_on_use(
            Some(CredentialKind::RotatingToken),
            &json!({"api_key": "k"})
        ));
        assert!(CredentialKind::rotates_on_use(
            None,
            &json!({"cookies": [{"name": "s"}]})
        ));
        // Static keys and minted setup tokens do not rotate.
        assert!(!CredentialKind::rotates_on_use(
            None,
            &json!({"ANTHROPIC_API_KEY": "k"})
        ));
        assert!(!CredentialKind::rotates_on_use(
            Some(CredentialKind::LongLivedIssuedToken),
            &json!({"CLAUDE_CODE_OAUTH_TOKEN": "t"})
        ));
        assert!(!CredentialKind::rotates_on_use(
            None,
            &json!({"refresh_token": "", "api_key": "k"})
        ));
    }

    #[test]
    fn shared_kinds_are_exempt_from_executor_lineage() {
        assert!(CredentialKind::StaticKey.is_shared());
        assert!(CredentialKind::LongLivedIssuedToken.is_shared());
        assert!(!CredentialKind::StaticKey.requires_executor_scope());
        assert!(!CredentialKind::LongLivedIssuedToken.requires_executor_scope());
        assert_eq!(CredentialKind::StaticKey.scope(), CredentialScope::Shared);
        assert_eq!(
            CredentialKind::LongLivedIssuedToken.scope(),
            CredentialScope::Shared
        );
    }

    #[test]
    fn rotating_and_browser_kinds_are_executor_scoped() {
        assert!(CredentialKind::RotatingToken.requires_executor_scope());
        assert!(CredentialKind::BrowserSession.requires_executor_scope());
        assert!(!CredentialKind::RotatingToken.is_shared());
        assert_eq!(
            CredentialKind::RotatingToken.scope(),
            CredentialScope::ExecutorScoped
        );
    }

    #[test]
    fn kind_serializes_kebab_case() {
        assert_eq!(
            serde_json::to_string(&CredentialKind::LongLivedIssuedToken).unwrap(),
            r#""long-lived-issued-token""#
        );
        let parsed: CredentialKind = serde_json::from_str(r#""rotating-token""#).unwrap();
        assert_eq!(parsed, CredentialKind::RotatingToken);
        assert_eq!(CredentialKind::BrowserSession.as_str(), "browser-session");
    }

    #[test]
    fn classify_recognizes_the_kinds() {
        let claude = AgentSoftware::Claude;

        let setup_token =
            serde_json::json!({ "setup_token": "sk-ant-oat-...", "token_kind": "setup-token" });
        assert_eq!(
            CredentialKind::classify(&claude, &setup_token),
            CredentialKind::LongLivedIssuedToken
        );

        let rotating = serde_json::json!({ "access_token": "a", "refresh_token": "r", "expires_at": "2026-01-01T00:00:00Z" });
        assert_eq!(
            CredentialKind::classify(&claude, &rotating),
            CredentialKind::RotatingToken
        );

        let api_key = serde_json::json!({ "api_key": "sk-..." });
        assert_eq!(
            CredentialKind::classify(&claude, &api_key),
            CredentialKind::StaticKey
        );

        let cookies = serde_json::json!({ "cookies": [{"name": "sess", "value": "x"}] });
        assert_eq!(
            CredentialKind::classify(&claude, &cookies),
            CredentialKind::BrowserSession
        );
    }

    /// Agent logins keep their refresh token below the top level, which
    /// `classify` cannot see. `classify_deep` must call each of them rotating
    /// unless the provider table says its refresh tokens are reusable, and
    /// must leave other payloads with the kind `classify` gives.
    #[test]
    fn classify_deep_sees_nested_rotating_logins() {
        use serde_json::json;
        let log = crate::test_utils::TestLog::new("kind_classify_deep_rotating");
        let cases = [
            // Google refresh tokens do not rotate (RefreshTokenSemantics::of).
            (
                "agy",
                AgentSoftware::AntiGravity,
                json!({"auth_method": "consumer", "token": {"access_token": "fixture-access",
                       "refresh_token": "fixture-refresh", "expiry": "2099-01-01T00:00:00Z"}}),
                CredentialKind::LongLivedIssuedToken,
            ),
            (
                "gemini-oauth",
                AgentSoftware::Gemini,
                json!({"oauth_creds.json": {"access_token": "fixture-access",
                       "refresh_token": "fixture-refresh", "expiry_date": 4_070_908_800_000_u64}}),
                CredentialKind::LongLivedIssuedToken,
            ),
            (
                "gemini-top-level-oauth",
                AgentSoftware::Gemini,
                json!({"access_token": "a", "refresh_token": "r"}),
                CredentialKind::LongLivedIssuedToken,
            ),
            // The agy shape under a provider that rotates stays rotating.
            (
                "agy-shape-unknown-provider",
                AgentSoftware::Qwen,
                json!({"auth_method": "consumer", "token": {"access_token": "a", "refresh_token": "r"}}),
                CredentialKind::RotatingToken,
            ),
            (
                "agy-cookies",
                AgentSoftware::AntiGravity,
                json!({"session": {"cookies": [{"name": "sess", "value": "x"}]}}),
                CredentialKind::RotatingToken,
            ),
            (
                "grok-login",
                AgentSoftware::Grok,
                json!({"https://auth.x.ai::fixture-client": {"key": "fixture-access",
                       "auth_mode": "oidc", "refresh_token": "fixture-refresh"}}),
                CredentialKind::RotatingToken,
            ),
            (
                "codex-login",
                AgentSoftware::Codex,
                json!({"tokens": {"access_token": "fixture-access", "refresh_token": "fixture-refresh"}}),
                CredentialKind::RotatingToken,
            ),
            (
                "claude-login",
                AgentSoftware::Claude,
                json!({"claudeAiOauth": {"accessToken": "fixture-access",
                       "refreshToken": "fixture-refresh", "expiresAt": 4_070_908_800_000_u64}}),
                CredentialKind::RotatingToken,
            ),
            (
                "top-level-rotating",
                AgentSoftware::Claude,
                json!({"access_token": "a", "refresh_token": "r"}),
                CredentialKind::RotatingToken,
            ),
            (
                "api-key",
                AgentSoftware::Grok,
                json!({"api_key": "fixture-key", "credential_source": "XAI_API_KEY"}),
                CredentialKind::StaticKey,
            ),
            (
                "setup-token",
                AgentSoftware::Claude,
                json!({"CLAUDE_CODE_OAUTH_TOKEN": "fixture", "token_kind": "setup-token"}),
                CredentialKind::LongLivedIssuedToken,
            ),
            (
                "issued-token-marker",
                AgentSoftware::Copilot,
                json!({"COPILOT_GITHUB_TOKEN": "fixture", "token_kind": "issued-token"}),
                CredentialKind::LongLivedIssuedToken,
            ),
            // The marker does not turn an unmarked or differently marked payload
            // into a shared credential.
            (
                "serving-marker-is-not-issued",
                AgentSoftware::Codex,
                json!({"tokens": {"access_token": "a", "refresh_token": "r"}, "token_kind": "serving"}),
                CredentialKind::RotatingToken,
            ),
            (
                "issued-token-prefix-is-not-the-marker",
                AgentSoftware::Codex,
                json!({"tokens": {"access_token": "a", "refresh_token": "r"}, "token_kind": "issued-token-x"}),
                CredentialKind::RotatingToken,
            ),
            (
                "empty-nested-refresh",
                AgentSoftware::AntiGravity,
                json!({"auth_method": "consumer", "token": {"access_token": "a", "refresh_token": ""}}),
                CredentialKind::StaticKey,
            ),
            (
                "cookies",
                AgentSoftware::Claude,
                json!({"cookies": [{"name": "sess", "value": "x"}]}),
                CredentialKind::BrowserSession,
            ),
        ];
        for (name, agent, payload, expected) in cases {
            let kind = CredentialKind::classify_deep(&agent, &payload);
            log.append(format!("case={name} kind={}", kind.as_str()));
            assert_eq!(kind, expected, "case {name}; log: {}", log.path().display());
        }
    }

    /// The provider table: Google logins reuse refresh tokens; Codex, Claude
    /// and `grok login` rotate; an agent with no documented semantics is
    /// conservative.
    #[test]
    fn refresh_token_semantics_table() {
        use serde_json::json;
        let log = crate::test_utils::TestLog::new("kind_refresh_token_semantics");
        for agent in [
            AgentSoftware::AntiGravity,
            AgentSoftware::Antigravity,
            AgentSoftware::Gemini,
        ] {
            log.append(format!("reusable agent={agent:?}"));
            assert_eq!(
                RefreshTokenSemantics::of(&agent),
                RefreshTokenSemantics::Reusable
            );
        }
        for agent in [
            AgentSoftware::Codex,
            AgentSoftware::Claude,
            AgentSoftware::Grok,
            AgentSoftware::Goose,
            AgentSoftware::Qwen,
        ] {
            log.append(format!("rotating agent={agent:?}"));
            assert_eq!(
                RefreshTokenSemantics::of(&agent),
                RefreshTokenSemantics::Rotating
            );
        }
        let nested = json!({"token": {"access_token": "a", "refresh_token": "r"}});
        assert!(!CredentialKind::refresh_token_rotates(
            &AgentSoftware::AntiGravity,
            &nested
        ));
        assert!(CredentialKind::refresh_token_rotates(
            &AgentSoftware::Codex,
            &nested
        ));
        assert!(!CredentialKind::refresh_token_rotates(
            &AgentSoftware::Codex,
            &json!({"token": {"refresh_token": "  "}})
        ));
        // The proxy guard stays agent-agnostic: a Google login is refused too.
        assert!(CredentialKind::rotates_on_use(None, &nested));
    }

    /// SAC-M15 (CRED-AREQ14): a Muse Meta API key is a static key, and a
    /// Meta-account login is executor-scoped and single-holder whether or
    /// not it carries a refresh token, until the provider table moves Meta
    /// to `Reusable`.
    #[test]
    fn muse_credentials_follow_the_provider_table() {
        let muse = AgentSoftware::Muse;
        let key = serde_json::json!({"api_key": "k"});
        assert_eq!(
            CredentialKind::classify(&muse, &key),
            CredentialKind::StaticKey
        );
        assert_eq!(
            CredentialKind::classify_deep(&muse, &key),
            CredentialKind::StaticKey
        );
        assert!(!crate::held::is_single_holder_login(muse, None, &key));
        assert_eq!(
            RefreshTokenSemantics::of(&muse),
            RefreshTokenSemantics::Rotating
        );
        for login in [
            serde_json::json!({"mechanism": "oauth", "obtained_via": "device_code", "access_token": "a",
                   "refresh_token": "r", "expires_at": 1000}),
            serde_json::json!({"mechanism": "oauth", "obtained_via": "device_code", "access_token": "a",
                   "expires_at": 1000, "api_key": "minted"}),
        ] {
            assert_eq!(
                CredentialKind::classify(&muse, &login),
                CredentialKind::RotatingToken,
                "{login}"
            );
            assert_eq!(
                CredentialKind::classify_deep(&muse, &login),
                CredentialKind::RotatingToken,
                "{login}"
            );
            assert!(
                crate::held::is_single_holder_login(muse, None, &login),
                "{login}"
            );
            // The proxy cannot hold it: Muse has no held-login shape.
            assert!(crate::held::HeldLoginShape::of(muse, &login).is_none());
        }
    }

    #[test]
    fn executor_id_validates() {
        assert!(ExecutorId::new("laptop-01").is_ok());
        assert!(ExecutorId::new("ci_runner_2").is_ok());
        assert!(ExecutorId::new("").is_err());
        assert!(ExecutorId::new("..").is_err());
        assert!(ExecutorId::new("a/b").is_err());
        assert!(ExecutorId::new("-bad").is_err());
    }
}
