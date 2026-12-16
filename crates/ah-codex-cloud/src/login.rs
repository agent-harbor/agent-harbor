// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Codex CLI's ChatGPT login (spec § Environment operations, "Host and
//! login").
//!
//! The login is `$CODEX_HOME/auth.json` (default `~/.codex/auth.json`), as the
//! Codex CLI writes it: `tokens.access_token` and `tokens.account_id`. Only
//! those two fields are read; the refresh token is never read into memory,
//! because **the client never refreshes the login**: a refresh rotates the
//! refresh token and would revoke the copy the Codex CLI holds. An access
//! token whose JWT `exp` is past is refused before any request.
//!
//! `ah-credentials::provider_headers::codex_credential_info` parses the same
//! file, but that crate brings the vault, the local database and the
//! account-limits model with it; these two fields do not justify the
//! dependency.
//!
//! The process environment is read in one place, [`CodexEnv::from_process`],
//! so tests pass a [`CodexEnv`] of their own and never see the host's login.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde_json::Value;

use crate::error::CodexCloudError;

/// The environment variable naming the Codex home directory.
pub const CODEX_HOME_ENV: &str = "CODEX_HOME";
/// The environment variable overriding the API base URL
/// ([`crate::client::resolve_base_url`]).
pub const BASE_URL_ENV: &str = "AH_CODEX_CLOUD_BASE_URL";
/// The login file inside the Codex home.
pub const AUTH_FILE: &str = "auth.json";

/// An OAuth access token. `Debug` and `Display` print `[redacted]`; the value
/// is reachable only through [`AccessToken::expose_secret`].
#[derive(Clone, PartialEq, Eq)]
pub struct AccessToken(String);

impl AccessToken {
    /// Wraps a token value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The token value. Never print, log or store what this returns.
    pub fn expose_secret(&self) -> &str {
        &self.0
    }

    /// The JWT `exp` claim in Unix seconds, when the token is a JWT that
    /// carries one. An opaque token has no known expiry.
    pub fn expires_at(&self) -> Option<u64> {
        let payload = self.0.split('.').nth(1)?;
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload.trim_end_matches('='))
            .ok()?;
        let claims: Value = serde_json::from_slice(&bytes).ok()?;
        claims.get("exp")?.as_u64()
    }
}

impl fmt::Debug for AccessToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AccessToken([redacted])")
    }
}

impl fmt::Display for AccessToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

/// The environment facts the login and the base URL depend on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodexEnv {
    /// `CODEX_HOME`, if set and non-empty.
    pub codex_home: Option<PathBuf>,
    /// The user's home directory.
    pub home: Option<PathBuf>,
    /// `AH_CODEX_CLOUD_BASE_URL`, if set and non-empty.
    pub base_url: Option<String>,
}

impl CodexEnv {
    /// Reads the process environment. The only place this crate reads it.
    pub fn from_process() -> Self {
        Self {
            codex_home: std::env::var_os(CODEX_HOME_ENV)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            home: dirs::home_dir(),
            base_url: std::env::var(BASE_URL_ENV).ok().filter(|v| !v.is_empty()),
        }
    }

    /// The login file: `--codex-home` when given, else `CODEX_HOME`, else
    /// `~/.codex`, joined with `auth.json`.
    pub fn auth_file(&self, cli_codex_home: Option<&Path>) -> Option<PathBuf> {
        cli_codex_home
            .map(Path::to_path_buf)
            .or_else(|| self.codex_home.clone())
            .or_else(|| self.home.as_ref().map(|h| h.join(".codex")))
            .map(|dir| dir.join(AUTH_FILE))
    }
}

/// A ChatGPT login usable against Codex Cloud: the access token and the
/// ChatGPT account it acts for. `Debug` redacts both.
#[derive(Clone, PartialEq, Eq)]
pub struct CodexLogin {
    /// The access token.
    pub access_token: AccessToken,
    /// The ChatGPT account id (`chatgpt-account-id` header).
    pub account_id: String,
}

impl fmt::Debug for CodexLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodexLogin")
            .field("access_token", &self.access_token)
            .field("account_id", &"[redacted]")
            .finish()
    }
}

impl CodexLogin {
    /// Reads the login from `path` and refuses one whose access token has
    /// expired at `now` (Unix seconds).
    pub fn read(path: &Path, now: u64) -> Result<Self, CodexCloudError> {
        let text = std::fs::read_to_string(path).map_err(|e| CodexCloudError::LoginMissing {
            detail: format!("cannot read {}: {}", path.display(), e.kind()),
        })?;
        let value: Value =
            serde_json::from_str(&text).map_err(|_| CodexCloudError::LoginMissing {
                detail: format!("{} is not JSON", path.display()),
            })?;
        let login = Self::from_auth_json(&value).ok_or_else(|| CodexCloudError::LoginMissing {
            detail: format!(
                "{} holds no ChatGPT login (tokens.access_token and tokens.account_id); an API-key \
                 login cannot use Codex Cloud",
                path.display()
            ),
        })?;
        login.ensure_unexpired(now)?;
        Ok(login)
    }

    /// The two fields of a parsed `auth.json`, if both are present.
    pub fn from_auth_json(value: &Value) -> Option<Self> {
        let field = |name: &str| {
            value
                .pointer(&format!("/tokens/{name}"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        Some(Self {
            access_token: AccessToken::new(field("access_token")?),
            account_id: field("account_id")?,
        })
    }

    /// Refuses a login whose access token's `exp` is at or before `now`.
    pub fn ensure_unexpired(&self, now: u64) -> Result<(), CodexCloudError> {
        match self.access_token.expires_at() {
            Some(exp) if exp <= now => Err(CodexCloudError::LoginExpired {
                detail: format!("the access token expired {} s ago", now - exp),
            }),
            _ => Ok(()),
        }
    }
}

/// The current time in Unix seconds.
pub fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jwt_with_exp(exp: u64) -> String {
        let enc = |v: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v);
        format!(
            "{}.{}.sig",
            enc(r#"{"alg":"RS256"}"#),
            enc(&format!(r#"{{"exp":{exp}}}"#))
        )
    }

    #[test]
    fn reads_the_two_fields_and_refuses_an_expired_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(AUTH_FILE);
        let auth = serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": {"access_token": jwt_with_exp(1_000), "account_id": "acct-1",
                       "refresh_token": "rt-never-read"}
        });
        std::fs::write(&path, auth.to_string()).unwrap();

        let login = CodexLogin::read(&path, 999).unwrap();
        assert_eq!(login.account_id, "acct-1");
        assert_eq!(login.access_token.expires_at(), Some(1_000));
        assert!(!format!("{login:?}").contains("acct-1"));

        let err = CodexLogin::read(&path, 1_000).unwrap_err();
        assert_eq!(err.code(), "login_expired");
    }

    #[test]
    fn an_api_key_login_is_missing_not_expired() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(AUTH_FILE);
        std::fs::write(&path, r#"{"OPENAI_API_KEY":"sk-x"}"#).unwrap();
        let err = CodexLogin::read(&path, 0).unwrap_err();
        assert_eq!(err.code(), "login_missing");
        assert!(!err.to_string().contains("sk-x"));
    }

    #[test]
    fn an_opaque_token_has_no_known_expiry() {
        let login = CodexLogin {
            access_token: AccessToken::new("opaque"),
            account_id: "a".into(),
        };
        assert!(login.ensure_unexpired(u64::MAX).is_ok());
    }

    #[test]
    fn the_auth_file_prefers_the_flag_then_codex_home_then_home() {
        let env = CodexEnv {
            codex_home: Some("/ch".into()),
            home: Some("/h".into()),
            base_url: None,
        };
        assert_eq!(
            env.auth_file(Some(Path::new("/flag"))),
            Some(PathBuf::from("/flag/auth.json"))
        );
        assert_eq!(env.auth_file(None), Some(PathBuf::from("/ch/auth.json")));
        let env = CodexEnv {
            codex_home: None,
            ..env
        };
        assert_eq!(
            env.auth_file(None),
            Some(PathBuf::from("/h/.codex/auth.json"))
        );
    }
}
