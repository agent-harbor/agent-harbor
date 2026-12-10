// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An account's login material and its per-account Claude config dir
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Accounts and their
//! logins"; CLD-AREQ6).
//!
//! The preflight and the launcher read an account's login only through
//! [`AccountLogins`]. It answers an [`AccountLogin`]: the config dir that
//! `claude` gets as `CLAUDE_CONFIG_DIR` and the API client reads, the
//! login's scopes and expiry, and the organization UUID the GitHub calls
//! need. The token itself is never part of it: the API client reads it from
//! the dir when it is built ([`crate::token::TokenSource`]).
//!
//! [`ConfigDirLogins`] reads a directory the operator, or the materialization
//! of a held full login, has filled. `ah cloud` materializes the held login
//! of an account into that same dir, under the held-login lock, before it
//! reads it (`ah_credentials::claude_full_login::materialize_cloud_login`;
//! this crate does not depend on the credential store, so the CLI joins
//! them). [`StaticLogins`] is the in-memory implementation tests use.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::token::{ACCOUNT_FILE, CREDENTIALS_FILE};

/// The scopes a login needs for `claude --cloud` and the cloud-session API
/// (§ Credentials).
pub const REQUIRED_SCOPES: [&str; 2] = ["user:profile", "user:sessions:claude_code"];

/// An account's login, as the preflight and the launcher see it. Holds no
/// token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountLogin {
    /// The account label.
    pub account: String,
    /// The per-account Claude config dir (never the default `~/.claude`).
    pub config_dir: PathBuf,
    /// `claudeAiOauth.scopes`.
    pub scopes: Vec<String>,
    /// `claudeAiOauth.expiresAt`, epoch milliseconds.
    pub expires_at_ms: Option<i64>,
    /// `oauthAccount.organizationUuid` of the dir's `.claude.json`.
    pub organization_uuid: Option<String>,
}

impl AccountLogin {
    /// The required scopes the login lacks, in [`REQUIRED_SCOPES`] order.
    pub fn missing_scopes(&self) -> Vec<&'static str> {
        REQUIRED_SCOPES
            .iter()
            .copied()
            .filter(|needed| !self.scopes.iter().any(|s| s == needed))
            .collect()
    }

    /// Whether the access token is past its expiry at `now_ms`.
    pub fn is_expired(&self, now_ms: i64) -> bool {
        self.expires_at_ms.is_some_and(|expires| now_ms >= expires)
    }
}

/// Why an account's login cannot be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LoginError {
    /// The label is not configured or has no login material.
    #[error("no login for account {account}: {detail}")]
    Missing {
        /// The account label.
        account: String,
        /// Where it was looked for; never a token value.
        detail: String,
    },
    /// The config dir resolves to the default `~/.claude`, which the launcher
    /// never uses (CLD-AREQ6).
    #[error("account {account} resolves to the default Claude config dir, which is never used")]
    DefaultConfigDir {
        /// The account label.
        account: String,
    },
    /// The account's held login could not be materialized into its dir.
    #[error("the held login of account {account} cannot be used: {detail}")]
    Unavailable {
        /// The account label.
        account: String,
        /// Why, with the credential store's code; never a token value.
        detail: String,
    },
}

/// The source of every account's login material.
pub trait AccountLogins: Send + Sync {
    /// The login of `account`.
    fn login(&self, account: &str) -> Result<AccountLogin, LoginError>;
}

/// [`AccountLogins`] over per-account config dirs on this host: the dir
/// configured for the label (`cloud.accounts.<label>.claude-config-dir`),
/// else `<root>/<label>`.
#[derive(Debug, Clone)]
pub struct ConfigDirLogins {
    root: PathBuf,
    configured: BTreeMap<String, PathBuf>,
    default_dir: Option<PathBuf>,
}

impl ConfigDirLogins {
    /// Logins under `root` (`<data dir>/agent-harbor/cloud-accounts`), with
    /// the dirs `configured` per label. `home` is the user's home, so the
    /// default `~/.claude` can be refused.
    pub fn new(root: PathBuf, configured: BTreeMap<String, PathBuf>, home: Option<&Path>) -> Self {
        Self {
            root,
            configured,
            default_dir: home.map(|h| h.join(".claude")),
        }
    }

    /// The config dir of `account`.
    pub fn config_dir(&self, account: &str) -> PathBuf {
        self.configured.get(account).cloned().unwrap_or_else(|| self.root.join(account))
    }

    /// The config dir of `account`, refused when it is the default
    /// `~/.claude` (CLD-AREQ6). A caller that writes a login into the dir
    /// asks this first.
    pub fn usable_dir(&self, account: &str) -> Result<PathBuf, LoginError> {
        let dir = self.config_dir(account);
        if self.default_dir.as_ref().is_some_and(|default| same_dir(default, &dir)) {
            return Err(LoginError::DefaultConfigDir {
                account: account.to_owned(),
            });
        }
        Ok(dir)
    }
}

impl AccountLogins for ConfigDirLogins {
    fn login(&self, account: &str) -> Result<AccountLogin, LoginError> {
        read_login(account, &self.usable_dir(account)?)
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Reads the login facts of the config dir `dir` (never the token).
pub fn read_login(account: &str, dir: &Path) -> Result<AccountLogin, LoginError> {
    let missing = |detail: String| LoginError::Missing {
        account: account.to_owned(),
        detail,
    };
    let credentials = dir.join(CREDENTIALS_FILE);
    let text = std::fs::read_to_string(&credentials).map_err(|e| {
        missing(format!(
            "{} cannot be read: {}",
            credentials.display(),
            e.kind()
        ))
    })?;
    // The parse error is not shown: the file holds secrets.
    let value: Value = serde_json::from_str(&text)
        .map_err(|_| missing(format!("{} is not valid JSON", credentials.display())))?;
    let oauth = value.get("claudeAiOauth").ok_or_else(|| {
        missing(format!(
            "{} has no claudeAiOauth login",
            credentials.display()
        ))
    })?;
    if oauth.get("accessToken").and_then(Value::as_str).is_none_or(str::is_empty) {
        return Err(missing(format!(
            "{} has no claudeAiOauth.accessToken",
            credentials.display()
        )));
    }
    let scopes = match oauth.get("scopes") {
        Some(Value::Array(items)) => {
            items.iter().filter_map(Value::as_str).map(str::to_owned).collect()
        }
        Some(Value::String(s)) => s.split_whitespace().map(str::to_owned).collect(),
        _ => Vec::new(),
    };
    let expires_at_ms = oauth.get("expiresAt").and_then(|v| match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    });
    let organization_uuid = std::fs::read_to_string(dir.join(ACCOUNT_FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|v| v.pointer("/oauthAccount/organizationUuid")?.as_str().map(str::to_owned))
        .filter(|uuid| is_organization_uuid(uuid));
    Ok(AccountLogin {
        account: account.to_owned(),
        config_dir: dir.to_path_buf(),
        scopes,
        expires_at_ms,
        organization_uuid,
    })
}

/// Whether `uuid` is one plain path segment (`^[\w-]+$`), the form the CLI
/// accepts before it puts the organization in a URL.
pub fn is_organization_uuid(uuid: &str) -> bool {
    !uuid.is_empty()
        && uuid.len() <= 128
        && uuid.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// An in-memory [`AccountLogins`] (tests; module docs).
#[derive(Debug, Clone, Default)]
pub struct StaticLogins {
    logins: BTreeMap<String, AccountLogin>,
}

impl StaticLogins {
    /// No logins.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `login` under its account.
    pub fn with(mut self, login: AccountLogin) -> Self {
        self.logins.insert(login.account.clone(), login);
        self
    }
}

impl AccountLogins for StaticLogins {
    fn login(&self, account: &str) -> Result<AccountLogin, LoginError> {
        self.logins.get(account).cloned().ok_or_else(|| LoginError::Missing {
            account: account.to_owned(),
            detail: "no such account".to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_dir(dir: &Path, scopes: &[&str], org: Option<&str>) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join(CREDENTIALS_FILE),
            serde_json::json!({"claudeAiOauth": {
                "accessToken": "sk-ant-oat01-test", "refreshToken": "r",
                "expiresAt": 1_900_000_000_000_i64, "scopes": scopes}})
            .to_string(),
        )
        .unwrap();
        if let Some(org) = org {
            std::fs::write(
                dir.join(ACCOUNT_FILE),
                serde_json::json!({"oauthAccount": {"organizationUuid": org}}).to_string(),
            )
            .unwrap();
        }
    }

    #[test]
    fn reads_scopes_expiry_and_organization_but_not_the_token() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("accounts");
        write_dir(
            &root.join("acct-a"),
            &["user:profile", "user:inference"],
            Some("org-1"),
        );
        let logins = ConfigDirLogins::new(root, BTreeMap::new(), Some(tmp.path()));
        let login = logins.login("acct-a").unwrap();
        assert_eq!(login.missing_scopes(), vec!["user:sessions:claude_code"]);
        assert_eq!(login.organization_uuid.as_deref(), Some("org-1"));
        assert!(!login.is_expired(1_000));
        assert!(login.is_expired(1_900_000_000_000));
        assert!(!format!("{login:?}").contains("sk-ant"));
        assert!(matches!(
            logins.login("acct-b"),
            Err(LoginError::Missing { .. })
        ));
    }

    #[test]
    fn the_default_config_dir_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        write_dir(&tmp.path().join(".claude"), &REQUIRED_SCOPES, Some("o"));
        let configured = BTreeMap::from([("me".to_owned(), tmp.path().join(".claude"))]);
        let logins = ConfigDirLogins::new(tmp.path().join("root"), configured, Some(tmp.path()));
        assert!(matches!(
            logins.login("me"),
            Err(LoginError::DefaultConfigDir { .. })
        ));
    }

    #[test]
    fn an_organization_that_is_not_one_segment_is_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        write_dir(tmp.path(), &REQUIRED_SCOPES, Some("../x"));
        assert_eq!(read_login("a", tmp.path()).unwrap().organization_uuid, None);
    }
}
