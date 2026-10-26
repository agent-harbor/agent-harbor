// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub Copilot CLI's GitHub tokens, as `ah credentials add copilot` /
//! `import copilot` store them and the remote LLM proxy presents them
//! (`specs/Remote-LLM-Proxy-Goose-Qwen-Copilot.md` § GitHub Copilot CLI,
//! decision Q55; `specs/Remote-LLM-Proxy-Coverage.md` G9).
//!
//! Copilot CLI 1.0.40 sends its GitHub token straight to the Copilot model
//! API as `Authorization: Bearer` (no Copilot-token exchange). It takes the
//! token from `COPILOT_GITHUB_TOKEN`, `GH_TOKEN`, `GITHUB_TOKEN`, then its
//! stored login (the OS keychain, service `copilot-cli`, or the plaintext
//! `$COPILOT_HOME/config.json`: `copilotTokens` keyed `<host>:<login>` with
//! `lastLoggedInUser`; 1.0.21 wrote `copilot_tokens` / `last_logged_in_user`),
//! then `gh auth token`. It refuses classic personal access tokens (`ghp_`)
//! and accepts, after a check against `api.github.com`, OAuth tokens
//! (`gho_`, from `copilot /login`: non-expiring), GitHub App user tokens
//! (`ghu_`) and fine-grained tokens (`github_pat_`, Agent Harbor's
//! `credentials login copilot` mints one with the Copilot Requests
//! permission only).
//!
//! A token whose value starts with [`PLACEHOLDER_TOKEN_PREFIX`] is accepted
//! without that check, sent to `https://api.githubcopilot.com`, and makes
//! Copilot skip its `copilot_internal/user` lookup, policy fetches and
//! telemetry: the remote-mode placeholder is [`PLACEHOLDER_TOKEN`], so a
//! device's Copilot never contacts `api.github.com` and holds no GitHub
//! token.
//!
//! Served tokens ([`servable_token`]) are static: `gho_` and `github_pat_`.
//! A `ghu_` token expires (eight hours by default) and its refresh token is
//! not something Copilot keeps, so it is refused rather than served until it
//! dies; `ghp_` is refused as Copilot refuses it. Only `github.com` logins are
//! served: a GitHub Enterprise login's API (`copilot-api.<tenant>.ghe.com`) is
//! not intercepted.

use serde_json::{Value, json};

use crate::provider_headers::json_string_at;

/// The account payload key of a Copilot GitHub token (the variable Copilot
/// reads first).
pub const TOKEN_ENV: &str = "COPILOT_GITHUB_TOKEN";

/// The variables Copilot CLI reads a GitHub token from, in its order.
pub const TOKEN_ENVS: [&str; 3] = [TOKEN_ENV, "GH_TOKEN", "GITHUB_TOKEN"];

/// The prefix of a token Copilot CLI 1.0.40 accepts without validation and
/// sends to `api.githubcopilot.com` (its `openshell:resolve:env:` sandbox
/// placeholder; the bundle's `Fno()` check).
pub const PLACEHOLDER_TOKEN_PREFIX: &str = "openshell:resolve:env:";

/// The remote-mode placeholder a device's Copilot runs with: never a GitHub
/// token, replaced by the proxy on `api.githubcopilot.com`.
pub const PLACEHOLDER_TOKEN: &str = concat!("openshell:resolve:env:", "AH_PROXY_MANAGED");

/// The GitHub host whose logins are served.
pub const GITHUB_HOST: &str = "https://github.com";

/// Why a GitHub token is not stored as a Copilot account.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CopilotTokenError {
    /// A classic personal access token, which Copilot CLI refuses.
    #[error(
        "the token is a classic personal access token (`ghp_`), which GitHub Copilot CLI refuses; \
         use `copilot /login` or a fine-grained token with the Copilot Requests permission"
    )]
    ClassicPat,
    /// A GitHub App user token, which expires.
    #[error(
        "the token is an expiring GitHub App user token (`ghu_`); the remote LLM proxy serves only \
         non-expiring `gho_` OAuth tokens and fine-grained `github_pat_` tokens"
    )]
    Expiring,
    /// The remote-mode placeholder.
    #[error("the token is the remote LLM proxy's placeholder, not a GitHub token")]
    Placeholder,
    /// Anything else.
    #[error("the value is not a GitHub token Copilot CLI uses (`gho_…` or `github_pat_…`)")]
    Unrecognized,
}

/// Check that `token` is a GitHub token the proxy serves for Copilot
/// ([`CopilotTokenError`] otherwise); the trimmed token.
pub fn servable_token(token: &str) -> Result<String, CopilotTokenError> {
    let token = token.trim();
    if token.starts_with(PLACEHOLDER_TOKEN_PREFIX)
        || token == crate::held_placeholder::PLACEHOLDER_REFRESH_TOKEN
    {
        return Err(CopilotTokenError::Placeholder);
    }
    if token.starts_with("ghp_") {
        return Err(CopilotTokenError::ClassicPat);
    }
    if token.starts_with("ghu_") {
        return Err(CopilotTokenError::Expiring);
    }
    let plain = token.len() <= 512
        && token.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    if plain && (token.starts_with("gho_") || token.starts_with("github_pat_")) {
        Ok(token.to_string())
    } else {
        Err(CopilotTokenError::Unrecognized)
    }
}

/// The account payload of a served token.
pub fn token_payload(token: &str) -> Value {
    json!({ TOKEN_ENV: token, "token_kind": "issued-token" })
}

/// The `github.com` login stored in a Copilot CLI `config.json` (1.0.40's
/// `copilotTokens` / `lastLoggedInUser`, or 1.0.21's `copilot_tokens` /
/// `last_logged_in_user`): the token of the last logged-in user, else of
/// the only `github.com` login. `None` when it holds no `github.com` token.
pub fn config_token(config: &Value) -> Option<String> {
    let tokens = config
        .get("copilotTokens")
        .or_else(|| config.get("copilot_tokens"))?
        .as_object()?;
    let github: Vec<(&String, String)> = tokens
        .iter()
        .filter(|(key, _)| key.starts_with(&format!("{GITHUB_HOST}:")))
        .filter_map(|(key, value)| {
            value
                .as_str()
                .map(str::trim)
                .filter(|token| !token.is_empty())
                .map(|token| (key, token.to_string()))
        })
        .collect();
    let last = config.get("lastLoggedInUser").or_else(|| config.get("last_logged_in_user"));
    let last_key = match last {
        Some(Value::Object(user)) => {
            let host = user.get("host").and_then(Value::as_str).unwrap_or(GITHUB_HOST);
            user.get("login").and_then(Value::as_str).map(|login| format!("{host}:{login}"))
        }
        Some(Value::String(login)) => Some(format!("{GITHUB_HOST}:{login}")),
        _ => None,
    };
    if let Some(found) =
        last_key.and_then(|wanted| github.iter().find(|(key, _)| **key == wanted).cloned())
    {
        return Some(found.1);
    }
    match github.as_slice() {
        [(_, token)] => Some(token.clone()),
        _ => None,
    }
}

/// The GitHub token of a stored Copilot account payload.
pub fn stored_token(payload: &Value) -> Option<String> {
    TOKEN_ENVS.iter().find_map(|name| json_string_at(payload, &[name]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake token of `prefix` (assembled, so no token-shaped literal is
    /// committed).
    fn fake(prefix: &str) -> String {
        format!("{prefix}{}", "A1b2C3d4E5f6".repeat(3))
    }

    #[test]
    fn only_static_github_tokens_are_served() {
        for prefix in ["gho_", "github_pat_"] {
            let token = fake(prefix);
            assert_eq!(servable_token(&format!(" {token}\n")), Ok(token));
        }
        assert_eq!(
            servable_token(&fake("ghp_")),
            Err(CopilotTokenError::ClassicPat)
        );
        assert_eq!(
            servable_token(&fake("ghu_")),
            Err(CopilotTokenError::Expiring)
        );
        assert_eq!(
            servable_token(PLACEHOLDER_TOKEN),
            Err(CopilotTokenError::Placeholder)
        );
        assert_eq!(
            servable_token("ah-proxy-managed"),
            Err(CopilotTokenError::Placeholder)
        );
        for other in ["", "sk-abc", "gho_with space", "gho_x\"y"] {
            assert_eq!(
                servable_token(other),
                Err(CopilotTokenError::Unrecognized),
                "{other}"
            );
        }
        assert!(PLACEHOLDER_TOKEN.starts_with(PLACEHOLDER_TOKEN_PREFIX));
    }

    #[test]
    fn config_tokens_of_both_releases_are_read_for_github_com_only() {
        let token = fake("gho_");
        let current = json!({
            "copilotTokens": {
                "https://github.com:octo": token,
                "https://corp.ghe.com:octo": fake("gho_e"),
            },
            "lastLoggedInUser": {"host": "https://github.com", "login": "octo"},
        });
        assert_eq!(config_token(&current), Some(token.clone()));
        let legacy = json!({
            "copilot_tokens": {"https://github.com:octo": token},
            "last_logged_in_user": "octo",
        });
        assert_eq!(config_token(&legacy), Some(token.clone()));
        // Only an Enterprise login: nothing served.
        assert_eq!(
            config_token(&json!({"copilotTokens": {"https://corp.ghe.com:o": fake("gho_")}})),
            None
        );
        // Two github.com logins and no last user: ambiguous.
        assert_eq!(
            config_token(&json!({"copilotTokens": {
                "https://github.com:a": fake("gho_a"), "https://github.com:b": fake("gho_b")
            }})),
            None
        );
        assert_eq!(stored_token(&token_payload(&token)), Some(token));
    }
}
