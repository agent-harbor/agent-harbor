// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Account identity (`specs/Vault-Account-Credentials.md` § Account identity,
//! decision Q82): which provider account a credential belongs to, read from
//! the credential's own claims, never from what a user typed.
//!
//! | Credential | Identifier fields |
//! | --- | --- |
//! | Codex / OpenCode ChatGPT login | `chatgpt_account_id` and `chatgpt_user_id` (else `user_id`) of the `id_token`'s `https://api.openai.com/auth` claim, as Codex reads them (`codex-rs/login/src/token_data.rs`, `parse_chatgpt_jwt_claims`) |
//! | `grok login` (xAI OIDC) | the `id_token`'s `iss` and `sub` |
//! | Claude Code `claudeAiOauth` login | `account.uuid` and `organization.uuid` of a token response ([`identity_of_claude_token_response`]); `.credentials.json` itself carries neither |
//! | Google OAuth login (agy, Gemini CLI) | the `id_token`'s `sub` |
//! | setup tokens, API keys, PATs | none |
//!
//! Both ChatGPT fields are needed: the members of a ChatGPT workspace share
//! one `chatgpt_account_id`, and each has a limit of their own. A field that
//! is absent or empty gives **no** identity (`unknown`), never a partial one.
//!
//! A claim is decoded, not verified (the JWT signature is not checked): the
//! identity only groups credentials the operator already holds, and a stale
//! or mis-read value can refuse an attachment or report a shared identity,
//! never merge two accounts (rule 5 of Q82).
//!
//! Only the hash leaves this module: an identifier can be an e-mail-like or
//! personal value, so the vault, the CLI and the logs carry
//! `provider_account_sha256` alone.

use ah_account_limits::LimitProvider;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::account_limits::facts::jwt_claims;
use crate::types::AgentSoftware;

/// The domain separator hashed in front of every identity
/// (`provider_account_sha256 = SHA-256("ah-account-identity/v1\n" + limit
/// provider + "\n" + identifier fields, newline-separated)`).
pub const IDENTITY_DOMAIN: &str = "ah-account-identity/v1";

/// The JWT claim that carries the ChatGPT account and user ids.
const OPENAI_AUTH_CLAIM: &str = "https://api.openai.com/auth";

/// Where an account's identity came from. The order is the merge order of
/// decision Q88: a more specific source wins.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum IdentitySource {
    /// No identifier is known.
    Unknown,
    /// The operator asserted that two credentials are one account where the
    /// provider gives no identifier (Q82 rule 3).
    Asserted,
    /// Read from a credential's own claims.
    Claims,
}

impl IdentitySource {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Asserted => "asserted",
            Self::Claims => "claims",
        }
    }
}

/// An account's (or a credential's) identity: the hash of the provider's
/// account identifier, where it came from, and the limit provider it was
/// hashed under.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccountIdentity {
    /// `SHA-256(IDENTITY_DOMAIN \n limit_provider \n fields…)`, lowercase hex;
    /// empty when the identity is unknown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub provider_account_sha256: String,
    /// Where it came from.
    pub source: IdentitySource,
    /// The limit provider (`openai-chatgpt`, `xai`, …;
    /// `specs/Account-Limits-Dashboard.md` § Terminology).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub limit_provider: String,
}

impl AccountIdentity {
    /// An unknown identity under `limit_provider`.
    pub fn unknown(limit_provider: impl Into<String>) -> Self {
        Self {
            provider_account_sha256: String::new(),
            source: IdentitySource::Unknown,
            limit_provider: limit_provider.into(),
        }
    }

    /// Whether an identifier is known (claimed or asserted).
    pub fn is_known(&self) -> bool {
        self.source != IdentitySource::Unknown && !self.provider_account_sha256.is_empty()
    }

    /// Whether both identities are read from claims and name the same
    /// provider account.
    pub fn same_claimed_account(&self, other: &Self) -> bool {
        self.source == IdentitySource::Claims
            && other.source == IdentitySource::Claims
            && !self.provider_account_sha256.is_empty()
            && self.provider_account_sha256 == other.provider_account_sha256
    }

    /// Whether both identities are read from claims and name **different**
    /// provider accounts (`account_identity_mismatch`, Q82 rule 1).
    pub fn conflicts_with(&self, other: &Self) -> bool {
        self.source == IdentitySource::Claims
            && other.source == IdentitySource::Claims
            && self.provider_account_sha256 != other.provider_account_sha256
    }
}

/// The identity hash of `fields` under `limit_provider`, or `None` when any
/// field is absent or empty (never a partial identity).
pub fn identity_hash(limit_provider: &str, fields: &[Option<&str>]) -> Option<String> {
    let mut hasher = Sha256::new();
    hasher.update(IDENTITY_DOMAIN.as_bytes());
    hasher.update(b"\n");
    hasher.update(limit_provider.as_bytes());
    if fields.is_empty() {
        return None;
    }
    for field in fields {
        let field = field.map(str::trim).filter(|field| !field.is_empty())?;
        hasher.update(b"\n");
        hasher.update(field.as_bytes());
    }
    Some(hex::encode(hasher.finalize()))
}

/// The limit provider an identity of `agent`'s login is hashed under. A
/// ChatGPT login is `openai-chatgpt` whichever agent stores it, so the same
/// ChatGPT user in Codex and in OpenCode has one identity.
pub fn identity_limit_provider(agent: AgentSoftware) -> LimitProvider {
    match agent {
        AgentSoftware::Codex | AgentSoftware::Opencode => LimitProvider::OpenAiChatgpt,
        other => ah_account_limits::limit_provider_for(other, None),
    }
}

/// The identity of `payload`, a stored login of `agent`: read from its own
/// claims, or [`IdentitySource::Unknown`] when it carries none.
pub fn identity_of(agent: AgentSoftware, payload: &Value) -> AccountIdentity {
    let provider = identity_limit_provider(agent);
    match claimed_identity_hash(agent, payload, provider) {
        Some(hash) => AccountIdentity {
            provider_account_sha256: hash,
            source: IdentitySource::Claims,
            limit_provider: provider.as_str().to_string(),
        },
        None => AccountIdentity::unknown(provider.as_str()),
    }
}

/// The identity of a Claude sign-in or refresh **token response**, which
/// names the account and organization (`account.uuid`,
/// `organization.uuid`). The stored `.credentials.json` carries neither, so
/// a stored Claude login's identity is unknown until Agent Harbor records
/// one from a token response.
pub fn identity_of_claude_token_response(response: &Value) -> AccountIdentity {
    let provider = LimitProvider::Anthropic;
    let account = string_at(response, &["account", "uuid"]);
    let organization = string_at(response, &["organization", "uuid"]);
    match identity_hash(provider.as_str(), &[account, organization]) {
        Some(hash) => AccountIdentity {
            provider_account_sha256: hash,
            source: IdentitySource::Claims,
            limit_provider: provider.as_str().to_string(),
        },
        None => AccountIdentity::unknown(provider.as_str()),
    }
}

fn claimed_identity_hash(
    agent: AgentSoftware,
    payload: &Value,
    provider: LimitProvider,
) -> Option<String> {
    let provider = provider.as_str();
    match agent {
        AgentSoftware::Codex => {
            chatgpt_identity(provider, string_at(payload, &["tokens", "id_token"])?)
        }
        // OpenCode keeps its ChatGPT login under `openai`; a login converted
        // to Codex's shape keeps the `id_token` under `tokens`.
        AgentSoftware::Opencode => {
            let id_token = string_at(payload, &["openai", "id_token"])
                .or_else(|| string_at(payload, &["tokens", "id_token"]))?;
            chatgpt_identity(provider, id_token)
        }
        AgentSoftware::Grok => {
            let entries = payload.as_object()?;
            let mut found = None;
            for (key, entry) in entries {
                if !key.contains("::") {
                    continue;
                }
                let Some(id_token) = string_at(entry, &["id_token"]) else {
                    continue;
                };
                if found.is_some() {
                    // Two signed-in entries: which one the agent uses is not
                    // knowable, so neither names the account.
                    return None;
                }
                let claims = jwt_claims(id_token)?;
                found = identity_hash(
                    provider,
                    &[claim_str(&claims, "iss"), claim_str(&claims, "sub")],
                );
            }
            found
        }
        AgentSoftware::AntiGravity | AgentSoftware::Antigravity => {
            let id_token = string_at(payload, &["token", "id_token"])
                .or_else(|| string_at(payload, &["id_token"]))?;
            google_identity(provider, id_token)
        }
        AgentSoftware::Gemini => {
            let id_token = string_at(payload, &["oauth_creds.json", "id_token"])
                .or_else(|| string_at(payload, &["id_token"]))?;
            google_identity(provider, id_token)
        }
        _ => None,
    }
}

/// `chatgpt_account_id` and `chatgpt_user_id` (else `user_id`) of the
/// `https://api.openai.com/auth` claim, as Codex's `parse_chatgpt_jwt_claims`
/// reads them.
fn chatgpt_identity(provider: &str, id_token: &str) -> Option<String> {
    let claims = jwt_claims(id_token)?;
    let auth = claims.get(OPENAI_AUTH_CLAIM)?;
    let account_id = claim_str(auth, "chatgpt_account_id");
    let user_id = claim_str(auth, "chatgpt_user_id").or_else(|| claim_str(auth, "user_id"));
    identity_hash(provider, &[account_id, user_id])
}

/// The Google subject (`sub`) of an `id_token`.
fn google_identity(provider: &str, id_token: &str) -> Option<String> {
    let claims = jwt_claims(id_token)?;
    identity_hash(provider, &[claim_str(&claims, "sub")])
}

fn claim_str<'a>(claims: &'a Value, name: &str) -> Option<&'a str> {
    claims.get(name)?.as_str().map(str::trim).filter(|value| !value.is_empty())
}

fn string_at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut current = value;
    for key in path {
        current = current.get(key)?;
    }
    current.as_str().map(str::trim).filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::TestLog;
    use base64::Engine as _;
    use serde_json::json;

    /// An unsigned JWT carrying `claims` (decoded, never verified).
    fn jwt(claims: &Value) -> String {
        let encode = |value: &Value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(serde_json::to_vec(value).expect("encode claims"))
        };
        format!(
            "{}.{}.fake-signature",
            encode(&json!({"alg": "none"})),
            encode(claims)
        )
    }

    fn codex_login(auth: Value) -> Value {
        json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "id_token": jwt(&json!({"https://api.openai.com/auth": auth})),
                "access_token": "fake-access",
                "refresh_token": "fake-refresh",
            }
        })
    }

    #[test]
    fn chatgpt_identity_needs_both_the_account_and_the_user() {
        let log = TestLog::new("vault_identity_chatgpt");
        let full = identity_of(
            AgentSoftware::Codex,
            &codex_login(
                json!({"chatgpt_account_id": "acct-fixture-1", "chatgpt_user_id": "user-fixture-1"}),
            ),
        );
        log.append(format!("full: {:?}", full.source));
        assert_eq!(full.source, IdentitySource::Claims);
        assert_eq!(full.limit_provider, "openai-chatgpt");
        assert_eq!(full.provider_account_sha256.len(), 64);
        assert!(!full.provider_account_sha256.contains("acct-fixture-1"));

        // `user_id` stands in for a missing `chatgpt_user_id`, as in Codex.
        let fallback = identity_of(
            AgentSoftware::Codex,
            &codex_login(
                json!({"chatgpt_account_id": "acct-fixture-1", "user_id": "user-fixture-1"}),
            ),
        );
        assert_eq!(fallback, full);

        // A missing field gives no identity, never a partial one.
        for auth in [
            json!({"chatgpt_account_id": "acct-fixture-1"}),
            json!({"chatgpt_user_id": "user-fixture-1"}),
            json!({"chatgpt_account_id": "", "chatgpt_user_id": "user-fixture-1"}),
            json!({"chatgpt_account_id": "acct-fixture-1", "chatgpt_user_id": "  "}),
        ] {
            let identity = identity_of(AgentSoftware::Codex, &codex_login(auth.clone()));
            assert_eq!(identity.source, IdentitySource::Unknown, "{auth}");
            assert!(identity.provider_account_sha256.is_empty());
            assert!(!identity.is_known());
        }
        // No id_token, or one that is not a JWT.
        assert!(!identity_of(AgentSoftware::Codex, &json!({"tokens": {}})).is_known());
        assert!(
            !identity_of(
                AgentSoftware::Codex,
                &json!({"tokens": {"id_token": "not-a-jwt"}})
            )
            .is_known()
        );
    }

    /// Two members of one ChatGPT workspace share the account id and have
    /// different user ids: two identities, never one.
    #[test]
    fn two_users_of_one_chatgpt_workspace_are_two_identities() {
        let _log = TestLog::new("vault_identity_workspace_members");
        let first = identity_of(
            AgentSoftware::Codex,
            &codex_login(
                json!({"chatgpt_account_id": "workspace-fixture", "chatgpt_user_id": "member-a"}),
            ),
        );
        let second = identity_of(
            AgentSoftware::Codex,
            &codex_login(
                json!({"chatgpt_account_id": "workspace-fixture", "chatgpt_user_id": "member-b"}),
            ),
        );
        assert!(first.is_known() && second.is_known());
        assert_ne!(
            first.provider_account_sha256,
            second.provider_account_sha256
        );
        assert!(first.conflicts_with(&second));
        assert!(!first.same_claimed_account(&second));
    }

    /// The same ChatGPT user is one identity in Codex and in OpenCode.
    #[test]
    fn a_chatgpt_user_is_one_identity_in_codex_and_opencode() {
        let _log = TestLog::new("vault_identity_codex_opencode");
        let auth =
            json!({"chatgpt_account_id": "acct-fixture-2", "chatgpt_user_id": "user-fixture-2"});
        let codex = identity_of(AgentSoftware::Codex, &codex_login(auth.clone()));
        let opencode = identity_of(
            AgentSoftware::Opencode,
            &json!({"openai": {"type": "oauth", "refresh": "r", "access": "a", "expires": 1,
                    "id_token": jwt(&json!({"https://api.openai.com/auth": auth}))}}),
        );
        assert!(codex.same_claimed_account(&opencode));
        // OpenCode's usual login stores no id_token: unknown.
        assert!(
            !identity_of(
                AgentSoftware::Opencode,
                &json!({"openai": {"type": "oauth", "refresh": "r", "access": "a", "expires": 1}})
            )
            .is_known()
        );
    }

    #[test]
    fn grok_identity_is_the_issuer_and_subject_of_the_id_token() {
        let _log = TestLog::new("vault_identity_grok");
        let login = |sub: &str| {
            json!({"https://auth.x.ai::fixture-client": {
                "key": "fake-access", "auth_mode": "oidc", "refresh_token": "fake-refresh",
                "id_token": jwt(&json!({"iss": "https://auth.x.ai", "sub": sub})),
            }})
        };
        let a = identity_of(AgentSoftware::Grok, &login("subject-a"));
        let b = identity_of(AgentSoftware::Grok, &login("subject-b"));
        assert_eq!(a.limit_provider, "xai");
        assert!(a.is_known() && b.is_known() && a.conflicts_with(&b));
        // The stored login without an id_token, or with an id_token
        // missing `sub`, has no identity.
        assert!(
            !identity_of(
                AgentSoftware::Grok,
                &json!({"https://auth.x.ai::fixture-client": {"key": "a", "refresh_token": "r"}})
            )
            .is_known()
        );
        assert!(
            !identity_of(
                AgentSoftware::Grok,
                &json!({"https://auth.x.ai::fixture-client": {
                    "refresh_token": "r", "id_token": jwt(&json!({"iss": "https://auth.x.ai"}))}})
            )
            .is_known()
        );
    }

    #[test]
    fn google_identity_is_the_subject_and_claude_is_unknown_until_a_token_response() {
        let _log = TestLog::new("vault_identity_google_claude");
        let id_token = jwt(&json!({"sub": "google-subject-fixture"}));
        let agy = identity_of(
            AgentSoftware::AntiGravity,
            &json!({"auth_method": "consumer", "token": {"refresh_token": "r", "id_token": id_token}}),
        );
        let gemini = identity_of(
            AgentSoftware::Gemini,
            &json!({"oauth_creds.json": {"refresh_token": "r", "id_token": id_token}}),
        );
        assert!(agy.is_known());
        assert!(
            agy.same_claimed_account(&gemini),
            "one Google account, one identity"
        );
        assert!(
            !identity_of(
                AgentSoftware::AntiGravity,
                &json!({"auth_method": "consumer", "token": {"refresh_token": "r"}})
            )
            .is_known()
        );

        // A stored Claude login carries no account id.
        let claude = identity_of(
            AgentSoftware::Claude,
            &json!({"claudeAiOauth": {"accessToken": "a", "refreshToken": "r", "expiresAt": 1}}),
        );
        assert_eq!(claude.source, IdentitySource::Unknown);
        assert_eq!(claude.limit_provider, "anthropic");
        // A token response names it; both UUIDs are needed.
        let response = identity_of_claude_token_response(
            &json!({"account": {"uuid": "acct-uuid-fixture"}, "organization": {"uuid": "org-uuid-fixture"}}),
        );
        assert!(response.is_known());
        assert!(
            !identity_of_claude_token_response(&json!({"account": {"uuid": "acct-uuid-fixture"}}))
                .is_known()
        );
        // API keys and setup tokens have none.
        assert!(
            !identity_of(
                AgentSoftware::Claude,
                &json!({"CLAUDE_CODE_OAUTH_TOKEN": "t"})
            )
            .is_known()
        );
        assert!(!identity_of(AgentSoftware::Grok, &json!({"api_key": "k"})).is_known());
    }

    #[test]
    fn the_hash_is_domain_separated_by_limit_provider() {
        let _log = TestLog::new("vault_identity_domain");
        let a = identity_hash("openai-chatgpt", &[Some("x"), Some("y")]).unwrap();
        let b = identity_hash("xai", &[Some("x"), Some("y")]).unwrap();
        assert_ne!(a, b);
        assert_eq!(identity_hash("xai", &[]), None);
        assert_eq!(identity_hash("xai", &[None]), None);
    }
}
