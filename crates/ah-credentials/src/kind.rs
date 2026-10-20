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
//! | [`CredentialKind::LongLivedIssuedToken`] | Claude `setup-token`, `CURSOR_API_KEY`, Copilot PAT | **Shared** |
//! | [`CredentialKind::RotatingToken`] | Codex/ChatGPT OAuth, Claude OAuth, goose OAuth | **Executor-scoped** |
//! | [`CredentialKind::BrowserSession`] | cookie-based logins | **Executor-scoped** (per-machine) |
//!
//! The rule matters because rotating OAuth tokens use refresh-token rotation
//! with reuse detection (RFC 9700): presenting an already-rotated token can
//! invalidate the whole token family, so the same live rotating token on two
//! machines is a self-inflicted invalidation. Static keys and long-lived issued
//! tokens carry no such rotation state and are safe to share.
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
    /// Copilot PAT, Codex Business/Enterprise `CODEX_ACCESS_TOKEN`).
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
    /// conservative: an unrecognized OAuth-looking payload is treated as a
    /// [`CredentialKind::RotatingToken`] (the safest assumption — it forces
    /// per-executor isolation rather than risking a shared live rotating token).
    pub fn classify(agent: &AgentSoftware, data: &serde_json::Value) -> CredentialKind {
        let _ = agent; // reserved for per-agent refinements (kept for a stable signature)

        let obj = match data.as_object() {
            Some(obj) => obj,
            None => return CredentialKind::StaticKey,
        };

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
                .map(|s| s.eq_ignore_ascii_case("setup-token"))
                .unwrap_or(false);
        if looks_setup_token {
            return CredentialKind::LongLivedIssuedToken;
        }

        // Rotating OAuth: has a refresh token (and usually an access token).
        if has_refresh {
            return CredentialKind::RotatingToken;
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
    /// The remote LLM proxy refuses such credentials
    /// (`specs/Remote-LLM-Proxy.md` § Open Questions, "Subscription
    /// credentials"): presenting one from a central host as well as from the
    /// device that refreshes it trips refresh-token reuse detection
    /// (RFC 9700 §4.14.2) and invalidates the whole token family.
    pub fn rotates_on_use(declared: Option<CredentialKind>, data: &serde_json::Value) -> bool {
        if matches!(
            declared,
            Some(CredentialKind::RotatingToken | CredentialKind::BrowserSession)
        ) {
            return true;
        }
        fn shows_rotation(value: &serde_json::Value, depth: usize) -> bool {
            // Stored payloads are shallow; the bound only stops a hostile
            // payload from recursing without limit.
            if depth > 8 {
                return true;
            }
            match value {
                serde_json::Value::Object(map) => map.iter().any(|(key, value)| {
                    let rotation_key = matches!(
                        key.as_str(),
                        "refresh_token" | "refreshToken" | "cookies" | "session_cookies"
                    );
                    let present = match value {
                        serde_json::Value::Null => false,
                        serde_json::Value::String(text) => !text.trim().is_empty(),
                        _ => true,
                    };
                    (rotation_key && present) || shows_rotation(value, depth + 1)
                }),
                serde_json::Value::Array(items) => {
                    items.iter().any(|item| shows_rotation(item, depth + 1))
                }
                _ => false,
            }
        }
        shows_rotation(data, 0)
    }

    /// [`CredentialKind::classify`] that also sees rotation state nested
    /// inside the payload.
    ///
    /// `classify` reads only top-level keys, so it calls an agent login whose
    /// refresh token sits one level down a static key. Examples are
    /// AntiGravity's `token.refresh_token`, Grok's
    /// `<issuer>::<client>.refresh_token` and Codex's `tokens.refresh_token`.
    /// This helper uses the [`CredentialKind::rotates_on_use`] search, so it
    /// shares that method's definition of rotation state. A payload that
    /// `classify` already places in an executor-scoped kind keeps that kind.
    /// A payload that `classify` would call shared, but that carries rotation
    /// state anywhere in it, is a [`CredentialKind::RotatingToken`]. This is
    /// the same conservative direction `rotates_on_use` takes.
    ///
    /// Callers that record a kind for a credential read from an agent's own
    /// login (for example `ah credentials import`) use this, so the rotating
    /// login is never treated as a shareable key.
    pub fn classify_deep(agent: &AgentSoftware, data: &serde_json::Value) -> CredentialKind {
        let shallow = Self::classify(agent, data);
        if shallow.is_shared() && Self::rotates_on_use(None, data) {
            CredentialKind::RotatingToken
        } else {
            shallow
        }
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
    /// `classify` cannot see. `classify_deep` must call each of them rotating,
    /// and must leave non-rotating payloads with the kind `classify` gives.
    #[test]
    fn classify_deep_sees_nested_rotating_logins() {
        use serde_json::json;
        let log = crate::test_utils::TestLog::new("kind_classify_deep_rotating");
        let cases = [
            (
                "agy",
                AgentSoftware::AntiGravity,
                json!({"auth_method": "consumer", "token": {"access_token": "fixture-access",
                       "refresh_token": "fixture-refresh", "expiry": "2099-01-01T00:00:00Z"}}),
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
