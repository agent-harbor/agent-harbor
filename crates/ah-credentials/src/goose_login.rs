// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Goose's subscription logins that rotate, as `ah credentials import goose`
//! reads them and the remote LLM proxy serves them
//! (`specs/Remote-LLM-Proxy-Goose-Qwen-Copilot.md` § Goose's ChatGPT and
//! SuperGrok logins, decision Q57).
//!
//! Goose 1.50.1 keeps two OAuth logins whose refresh tokens rotate, each in
//! `<goose configuration directory>/<provider>/tokens.json`
//! (`crates/goose/src/providers/chatgpt_codex.rs`, `xai_oauth.rs` at tag
//! `v1.50.1`), as `{"access_token", "refresh_token", "id_token"?,
//! "expires_at" (RFC 3339), "account_id"?}`:
//!
//! - **`chatgpt_codex`**: issued to the Codex CLI's OAuth client at
//!   `auth.openai.com`; Goose refreshes it 60 seconds before `expires_at`
//!   with Codex's form-encoded grant and sends it to
//!   `chatgpt.com/backend-api/codex/responses` with `chatgpt-account-id`.
//! - **`xai_oauth`**: issued to the grok CLI's OAuth client at `auth.x.ai`;
//!   refreshed 120 seconds before `expires_at` (form-encoded, `/oauth2/token`),
//!   sent to `api.x.ai/v1`.
//!
//! Both are the logins OpenCode's ChatGPT and SuperGrok logins are (the same
//! clients), so they are held as a **Codex** ChatGPT login and a **grok** OIDC
//! login: one held login of either family serves `codex` (or `grok`),
//! `opencode` and `goose` sessions alike (decisions Q39 and Q57,
//! [`crate::held::accounts_serving`]). The device's Goose runs on a
//! placeholder `tokens.json`
//! ([`crate::held_placeholder::PlaceholderDescriptor::goose_tokens_expiring`]).
//!
//! Nothing here logs or formats a token: [`GooseLogin`]'s `Debug` redacts
//! every secret.

use std::path::{Path, PathBuf};

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};

use crate::provider_headers::json_string_at;
use crate::types::AgentSoftware;

/// Goose's provider of the ChatGPT login.
pub const CHATGPT_PROVIDER: &str = "chatgpt_codex";
/// Goose's provider of the SuperGrok (xAI) login.
pub const XAI_PROVIDER: &str = "xai_oauth";
/// The file each login is kept in, inside its provider's directory.
pub const TOKENS_FILE: &str = "tokens.json";

/// A rotating Goose login. `Debug` redacts every token.
#[derive(Clone, PartialEq, Eq)]
pub enum GooseLogin {
    /// `chatgpt_codex`: the ChatGPT login (Codex's OAuth client).
    ChatGpt {
        /// The access token.
        access: String,
        /// The refresh token.
        refresh: String,
        /// The id token, when Goose kept one.
        id_token: Option<String>,
        /// The ChatGPT account (workspace) id, when Goose kept one.
        account_id: Option<String>,
    },
    /// `xai_oauth`: the SuperGrok login (grok CLI's OAuth client).
    Xai {
        /// The access token.
        access: String,
        /// The refresh token.
        refresh: String,
        /// When the access token expires.
        expires_at: Option<DateTime<Utc>>,
    },
}

impl std::fmt::Debug for GooseLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ChatGpt { account_id, .. } => f
                .debug_struct("ChatGpt")
                .field("tokens", &"<redacted>")
                .field("account_id", account_id)
                .finish(),
            Self::Xai { expires_at, .. } => f
                .debug_struct("Xai")
                .field("tokens", &"<redacted>")
                .field("expires_at", expires_at)
                .finish(),
        }
    }
}

impl GooseLogin {
    /// The login Goose keeps for `provider` (`chatgpt_codex`, `xai_oauth`)
    /// in `tokens`, its `tokens.json`. `None` for another provider, or a
    /// file without both tokens.
    pub fn of_tokens(provider: &str, tokens: &Value) -> Option<Self> {
        let access = json_string_at(tokens, &["access_token"])?;
        let refresh = json_string_at(tokens, &["refresh_token"])?;
        match provider {
            CHATGPT_PROVIDER => Some(Self::ChatGpt {
                access,
                refresh,
                id_token: json_string_at(tokens, &["id_token"]),
                account_id: json_string_at(tokens, &["account_id"]),
            }),
            XAI_PROVIDER => Some(Self::Xai {
                access,
                refresh,
                expires_at: json_string_at(tokens, &["expires_at"])
                    .and_then(|at| DateTime::parse_from_rfc3339(&at).ok())
                    .map(|at| at.with_timezone(&Utc)),
            }),
            _ => None,
        }
    }

    /// The agent whose held login this becomes: Codex for the ChatGPT
    /// login, grok for the SuperGrok login.
    pub fn account_agent(&self) -> AgentSoftware {
        match self {
            Self::ChatGpt { .. } => AgentSoftware::Codex,
            Self::Xai { .. } => AgentSoftware::Grok,
        }
    }

    /// The refresh token (custody looks for its other copies by it).
    pub fn refresh_token(&self) -> &str {
        match self {
            Self::ChatGpt { refresh, .. } | Self::Xai { refresh, .. } => refresh,
        }
    }

    /// The stored payload of the held login, at `now`: a Codex `auth.json`
    /// in ChatGPT mode, or a grok `auth.json` entry keyed
    /// `https://auth.x.ai::<grok CLI's client id>`, as an OpenCode import
    /// stores the same logins ([`crate::opencode_login`]), with Goose's id
    /// token kept when it has one.
    pub fn stored_payload(&self, now: DateTime<Utc>) -> Value {
        use crate::opencode_login::OpencodeLogin;
        match self {
            Self::ChatGpt {
                access,
                refresh,
                id_token,
                account_id,
            } => {
                let mut payload = OpencodeLogin::ChatGpt {
                    refresh: refresh.clone(),
                    access: access.clone(),
                    account_id: account_id.clone(),
                }
                .stored_payload(now);
                if let Some(id_token) = id_token {
                    payload["tokens"]["id_token"] = Value::String(id_token.clone());
                }
                payload
            }
            Self::Xai {
                access,
                refresh,
                expires_at,
            } => OpencodeLogin::SuperGrok {
                refresh: refresh.clone(),
                access: access.clone(),
                expires_at: *expires_at,
            }
            .stored_payload(now),
        }
    }
}

/// Goose's configuration directory as Goose resolves it on Linux and macOS
/// (`config/paths.rs`): `<GOOSE_PATH_ROOT>/config` when that is absolute,
/// else `$XDG_CONFIG_HOME/goose`, else `<home>/.config/goose`. `None`
/// without a home and either variable.
pub fn config_dir(
    goose_path_root: Option<&Path>,
    xdg_config_home: Option<&Path>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(root) = goose_path_root.filter(|root| root.is_absolute()) {
        return Some(root.join("config"));
    }
    xdg_config_home
        .filter(|dir| dir.is_absolute())
        .map(Path::to_path_buf)
        .or_else(|| home.map(|home| home.join(".config")))
        .map(|dir| dir.join("goose"))
}

/// The `tokens.json` of `provider` in Goose's configuration directory.
pub fn tokens_file(config_dir: &Path, provider: &str) -> PathBuf {
    config_dir.join(provider).join(TOKENS_FILE)
}

/// The Goose files that may hold a copy of an `agent` held login on this
/// host (for custody's retirement of the other copies): Goose's
/// `chatgpt_codex/tokens.json` for Codex, `xai_oauth/tokens.json` for grok,
/// in the configuration directory the process environment names.
pub fn native_token_files(agent: AgentSoftware, home: Option<&Path>) -> Vec<PathBuf> {
    let provider = match agent {
        AgentSoftware::Codex => CHATGPT_PROVIDER,
        AgentSoftware::Grok => XAI_PROVIDER,
        _ => return Vec::new(),
    };
    let env_path =
        |name: &str| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    let root = env_path("GOOSE_PATH_ROOT");
    let xdg = env_path("XDG_CONFIG_HOME");
    let mut files: Vec<PathBuf> = config_dir(root.as_deref(), xdg.as_deref(), home)
        .map(|dir| tokens_file(&dir, provider))
        .into_iter()
        .collect();
    // Goose's default location as well, when the variables point elsewhere.
    if let Some(default) = config_dir(None, None, home).map(|dir| tokens_file(&dir, provider)) {
        if !files.contains(&default) {
            files.push(default);
        }
    }
    files
}

/// Goose's `tokens.json` of a placeholder login, at `now`, expiring at
/// `expires` (the shape Goose 1.50.1 deserializes).
pub fn placeholder_tokens(
    access: String,
    id_token: Option<String>,
    account_id: Option<&str>,
    expires: DateTime<Utc>,
) -> Value {
    let mut tokens = json!({
        "access_token": access,
        "refresh_token": crate::held_placeholder::PLACEHOLDER_REFRESH_TOKEN,
        "expires_at": expires.to_rfc3339_opts(SecondsFormat::Secs, true),
    });
    if let Some(id_token) = id_token {
        tokens["id_token"] = Value::String(id_token);
    }
    if let Some(account_id) = account_id {
        tokens["account_id"] = Value::String(account_id.to_string());
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-10-25T09:00:00Z")
            .expect("time")
            .with_timezone(&Utc)
    }

    #[test]
    fn goose_logins_become_codex_and_grok_held_logins() {
        let chatgpt = GooseLogin::of_tokens(
            CHATGPT_PROVIDER,
            &json!({
                "access_token": "fake-access",
                "refresh_token": "fake-refresh",
                "id_token": "fake-id",
                "expires_at": "2026-10-25T10:00:00Z",
                "account_id": "fake-account",
            }),
        )
        .expect("chatgpt");
        assert_eq!(chatgpt.account_agent(), AgentSoftware::Codex);
        assert!(!format!("{chatgpt:?}").contains("fake-refresh"));
        let payload = chatgpt.stored_payload(now());
        assert_eq!(payload["auth_mode"], "chatgpt");
        assert_eq!(payload["tokens"]["refresh_token"], "fake-refresh");
        assert_eq!(payload["tokens"]["id_token"], "fake-id");
        assert_eq!(payload["tokens"]["account_id"], "fake-account");
        assert!(crate::held::HeldLoginShape::of(AgentSoftware::Codex, &payload).is_some());

        let xai = GooseLogin::of_tokens(
            XAI_PROVIDER,
            &json!({
                "access_token": "fake-access",
                "refresh_token": "fake-refresh",
                "expires_at": "2026-10-25T10:00:00Z",
            }),
        )
        .expect("xai");
        assert_eq!(xai.account_agent(), AgentSoftware::Grok);
        let payload = xai.stored_payload(now());
        assert!(crate::held::HeldLoginShape::of(AgentSoftware::Grok, &payload).is_some());

        assert!(GooseLogin::of_tokens("gemini_oauth", &json!({})).is_none());
        assert!(GooseLogin::of_tokens(CHATGPT_PROVIDER, &json!({"access_token": "a"})).is_none());
    }

    #[test]
    fn the_configuration_directory_follows_goose() {
        let home = Path::new("/home/test-user");
        assert_eq!(
            config_dir(Some(Path::new("/srv/goose")), None, Some(home)),
            Some(PathBuf::from("/srv/goose/config"))
        );
        assert_eq!(
            config_dir(
                Some(Path::new("relative")),
                Some(Path::new("/xdg")),
                Some(home)
            ),
            Some(PathBuf::from("/xdg/goose"))
        );
        assert_eq!(
            config_dir(None, None, Some(home)),
            Some(PathBuf::from("/home/test-user/.config/goose"))
        );
        assert_eq!(
            tokens_file(Path::new("/c"), CHATGPT_PROVIDER),
            PathBuf::from("/c/chatgpt_codex/tokens.json")
        );
        let tokens = placeholder_tokens("a".into(), None, Some("acct"), now());
        assert_eq!(
            tokens["refresh_token"],
            crate::held_placeholder::PLACEHOLDER_REFRESH_TOKEN
        );
        assert_eq!(tokens["expires_at"], "2026-10-25T09:00:00Z");
        assert_eq!(tokens["account_id"], "acct");
    }
}
