// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The plaintext of a **credential projection** (Self-Hosted-Fleet M7,
//! `specs/Self-Hosted-Fleet.md` § 3.6 "Launcher projection").
//!
//! A session placed on a remote executor needs the account's credential on that
//! machine, but the server that places it must never hold it. So the launching
//! device resolves the account from its own unlocked vault and seals this
//! document for the executor's vault device (`Vault::seal_projection`); the
//! sealed envelope rides the placement as ciphertext, and the executor opens it
//! with its own device key and turns it into the launch environment with
//! [`ProjectionPayload::launch_env`], applying the same launch-projection rule a
//! local `ah agent start --account` applies.
//!
//! Only a Claude setup-token account is projected today: it is self-contained
//! (no rotating refresh token that two machines would fight over) and is
//! delivered as environment, never as a file. Any other account is refused
//! when the payload is built, with the reason, rather than shipped half-usable.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::kind::CredentialKind;
use crate::provider_headers::claude_setup_token;
use crate::types::{Account, AgentSoftware};

/// The `format` tag of a projection payload.
pub const PROJECTION_FORMAT: &str = "ah-credential-projection/v1";

/// How long a sealed projection stays openable. It is opened when the executor
/// starts the run, seconds after placement; the bound only limits how long a
/// copy kept by something that saw the envelope could be replayed.
pub const PROJECTION_TTL_MS: i64 = 10 * 60 * 1000;

/// Why an account cannot be projected, or a payload cannot be applied.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProjectionError {
    /// The account's kind has no projection.
    #[error("{0}")]
    Unsupported(String),
    /// The payload is not a projection document or is for another agent.
    #[error("{0}")]
    Malformed(String),
    /// The payload's lifetime has passed.
    #[error("the credential projection expired")]
    Expired,
}

/// What a launching device seals for an executor.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectionPayload {
    /// Always [`PROJECTION_FORMAT`].
    pub format: String,
    /// The agent the credential is for (`claude`).
    pub agent: AgentSoftware,
    /// The account name, for the executor's log line (never a secret).
    pub account: String,
    /// When the payload stops being openable (Unix milliseconds).
    pub expires_at_ms: i64,
    /// The decrypted registry credential payload.
    pub credential: Value,
}

// A derived `Debug` would print the credential into any log line that formats the
// payload (a span field, an error chain, a panic message); print the shape only.
impl std::fmt::Debug for ProjectionPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectionPayload")
            .field("format", &self.format)
            .field("agent", &self.agent)
            .field("account", &self.account)
            .field("expires_at_ms", &self.expires_at_ms)
            .field("credential", &"[REDACTED]")
            .finish()
    }
}

impl ProjectionPayload {
    /// Build the payload for `account` holding `credential`. Refuses an account
    /// whose credential is not a Claude setup token: the reason names what is
    /// supported.
    pub fn for_account(account: &Account, credential: Value) -> Result<Self, ProjectionError> {
        if account.agent != AgentSoftware::Claude || claude_setup_token(&credential).is_none() {
            return Err(ProjectionError::Unsupported(format!(
                "account '{}' cannot be projected to a remote executor: only a Claude setup-token \
                 account is delivered this way. Mint one with `ah credentials mint --provider \
                 claude`, or enroll the executor as a vault device and let it pull the account",
                account.name
            )));
        }
        if account
            .credential_kind
            .is_some_and(|kind| kind != CredentialKind::LongLivedIssuedToken)
        {
            return Err(ProjectionError::Unsupported(format!(
                "account '{}' is not a long-lived token and is not projected to other machines",
                account.name
            )));
        }
        Ok(Self {
            format: PROJECTION_FORMAT.to_string(),
            agent: account.agent,
            account: account.name.clone(),
            expires_at_ms: Utc::now().timestamp_millis() + PROJECTION_TTL_MS,
            credential,
        })
    }

    /// The bytes that get sealed.
    pub fn to_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }

    /// Parse opened plaintext.
    pub fn parse(plaintext: &[u8]) -> Result<Self, ProjectionError> {
        let payload: Self = serde_json::from_slice(plaintext)
            .map_err(|_| ProjectionError::Malformed("not a credential projection".to_string()))?;
        if payload.format != PROJECTION_FORMAT {
            return Err(ProjectionError::Malformed(
                "unsupported credential projection format".to_string(),
            ));
        }
        Ok(payload)
    }

    /// The environment a launch of `agent` receives from this payload, as
    /// `(name, value)` pairs, at `now_ms`.
    ///
    /// For a Claude setup token this is the launch-projection rule
    /// ([`crate::setup_token_projection`]): `CLAUDE_CODE_OAUTH_TOKEN` is the
    /// token and `ANTHROPIC_API_KEY` is blanked, because an API key set in the
    /// executor's environment would take precedence over the subscription token.
    pub fn launch_env(
        &self,
        agent: &str,
        now_ms: i64,
    ) -> Result<Vec<(String, String)>, ProjectionError> {
        if now_ms > self.expires_at_ms {
            return Err(ProjectionError::Expired);
        }
        if self.agent.cli_arg() != agent {
            return Err(ProjectionError::Malformed(format!(
                "the projection is for {}, not {agent}",
                self.agent.cli_arg()
            )));
        }
        let token = claude_setup_token(&self.credential)
            .filter(|_| self.agent == AgentSoftware::Claude)
            .ok_or_else(|| {
                ProjectionError::Unsupported(
                    "the projection holds no Claude setup token".to_string(),
                )
            })?;
        Ok(crate::setup_token_projection(&token)
            .into_iter()
            .map(|(name, value)| (name.to_string(), value.unwrap_or_default()))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn claude_account() -> Account {
        let mut account = Account::new("fleet".to_string(), AgentSoftware::Claude);
        account.credential_kind = Some(CredentialKind::LongLivedIssuedToken);
        account
    }

    fn setup_token() -> Value {
        json!({ "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-INVENTED-PROJECTION-0001", "token_kind": "setup-token" })
    }

    #[test]
    fn a_setup_token_projects_to_the_token_and_a_blank_api_key() {
        let payload = ProjectionPayload::for_account(&claude_account(), setup_token()).unwrap();
        let env = payload.launch_env("claude", Utc::now().timestamp_millis()).unwrap();
        assert!(env.contains(&(
            "CLAUDE_CODE_OAUTH_TOKEN".to_string(),
            "sk-ant-oat01-INVENTED-PROJECTION-0001".to_string()
        )));
        assert!(env.contains(&("ANTHROPIC_API_KEY".to_string(), String::new())));
        // It survives the sealed round trip.
        let parsed = ProjectionPayload::parse(&payload.to_bytes().unwrap()).unwrap();
        assert_eq!(parsed, payload);
    }

    #[test]
    fn only_a_claude_setup_token_account_is_projected() {
        let codex = Account::new("work".to_string(), AgentSoftware::Codex);
        assert!(matches!(
            ProjectionPayload::for_account(&codex, json!({ "tokens": {} })),
            Err(ProjectionError::Unsupported(_))
        ));
        assert!(matches!(
            ProjectionPayload::for_account(&claude_account(), json!({ "claudeAiOauth": {} })),
            Err(ProjectionError::Unsupported(_))
        ));
        let mut rotating = claude_account();
        rotating.credential_kind = Some(CredentialKind::RotatingToken);
        assert!(matches!(
            ProjectionPayload::for_account(&rotating, setup_token()),
            Err(ProjectionError::Unsupported(_))
        ));
    }

    #[test]
    fn an_expired_or_misdirected_projection_is_refused() {
        let payload = ProjectionPayload::for_account(&claude_account(), setup_token()).unwrap();
        assert_eq!(
            payload.launch_env("claude", payload.expires_at_ms + 1),
            Err(ProjectionError::Expired)
        );
        assert!(matches!(
            payload.launch_env("codex", 0),
            Err(ProjectionError::Malformed(_))
        ));
        assert!(ProjectionPayload::parse(b"{\"format\":\"other\"}").is_err());
    }

    #[test]
    fn debug_output_never_carries_the_credential() {
        let payload = ProjectionPayload::for_account(&claude_account(), setup_token()).unwrap();
        let text = format!("{payload:?}");
        assert!(!text.contains("INVENTED-PROJECTION"), "{text}");
        assert!(text.contains("REDACTED"), "{text}");
    }
}
