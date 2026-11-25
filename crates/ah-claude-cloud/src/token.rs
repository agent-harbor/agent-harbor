// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where the access token comes from (spec § Access token).
//!
//! The token is taken from `CLAUDE_CODE_OAUTH_TOKEN` when no
//! `--claude-config-dir` is given, or from `<config dir>/.credentials.json` →
//! `claudeAiOauth.accessToken`, where the config dir is `--claude-config-dir`,
//! else `CLAUDE_CONFIG_DIR`, else `~/.claude`. An explicit config dir always
//! reads its own credentials file: it names the account, so an ambient token
//! of another account is never used under that directory's label. A token past its `expiresAt` is refused with `login_expired`
//! before any request. **The client never refreshes a login**: refreshing
//! rotates the refresh token, which belongs to its holder (CLD-AREQ6,
//! CLD-AREQ13). The refresh token is never read into memory here.
//!
//! The process environment is read in one place, [`CloudEnv::from_process`],
//! so tests pass a [`CloudEnv`] of their own and never see the host's login.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::error::CloudError;

/// The environment variable holding an access token.
pub const OAUTH_TOKEN_ENV: &str = "CLAUDE_CODE_OAUTH_TOKEN";
/// The environment variable naming the Claude config dir.
pub const CONFIG_DIR_ENV: &str = "CLAUDE_CONFIG_DIR";
/// The environment variable overriding the API base URL
/// ([`crate::client::base_url_from_override`]).
pub const BASE_URL_ENV: &str = "AH_CLAUDE_CLOUD_BASE_URL";
/// The credentials file inside the config dir.
pub const CREDENTIALS_FILE: &str = ".credentials.json";
/// The account file (`oauthAccount.emailAddress`); [`account_file`] says
/// where it is.
pub const ACCOUNT_FILE: &str = ".claude.json";

/// An OAuth access token. `Debug` and `Display` print `[redacted]`; the value
/// is reachable only through [`AccessToken::expose_secret`], which the client
/// calls to build its `Authorization` header and to cut the token out of a
/// server message.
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

/// The environment facts the token source and the base URL depend on. Read
/// from the process by [`CloudEnv::from_process`]; built by hand in tests.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CloudEnv {
    /// `CLAUDE_CODE_OAUTH_TOKEN`, if set and non-empty.
    pub oauth_token: Option<String>,
    /// `CLAUDE_CONFIG_DIR`, if set and non-empty.
    pub config_dir: Option<PathBuf>,
    /// The user's home directory.
    pub home: Option<PathBuf>,
    /// `AH_CLAUDE_CLOUD_BASE_URL`, if set and non-empty.
    pub base_url: Option<String>,
}

impl fmt::Debug for CloudEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CloudEnv")
            .field(
                "oauth_token",
                &self.oauth_token.as_ref().map(|_| "[redacted]"),
            )
            .field("config_dir", &self.config_dir)
            .field("home", &self.home)
            .field("base_url", &self.base_url)
            .finish()
    }
}

impl CloudEnv {
    /// Reads the process environment. The only place this crate reads it.
    pub fn from_process() -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        Self {
            oauth_token: var(OAUTH_TOKEN_ENV),
            config_dir: std::env::var_os(CONFIG_DIR_ENV)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            home: dirs::home_dir(),
            base_url: var(BASE_URL_ENV),
        }
    }
}

/// The Claude config dir: `--claude-config-dir`, else `CLAUDE_CONFIG_DIR`,
/// else `~/.claude`. `None` only when no home directory is known either.
pub fn resolve_config_dir(cli_arg: Option<&Path>, env: &CloudEnv) -> Option<PathBuf> {
    cli_arg
        .map(Path::to_path_buf)
        .or_else(|| env.config_dir.clone())
        .or_else(|| env.home.as_ref().map(|h| h.join(".claude")))
}

/// Where the client's access token comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenSource {
    /// `CLAUDE_CODE_OAUTH_TOKEN`. Its expiry is unknown, so only a 401 shows
    /// it expired.
    Env(AccessToken),
    /// `<config dir>/.credentials.json`, read when the token is asked for.
    CredentialsFile(PathBuf),
}

impl TokenSource {
    /// The source the spec names: the credentials file of `cli_config_dir`
    /// (`--claude-config-dir`) when one is given, else
    /// `CLAUDE_CODE_OAUTH_TOKEN` when it is set, else the credentials file of
    /// `CLAUDE_CONFIG_DIR` or `~/.claude`.
    pub fn resolve(cli_config_dir: Option<&Path>, env: &CloudEnv) -> Result<Self, CloudError> {
        if let Some(dir) = cli_config_dir {
            return Ok(Self::CredentialsFile(dir.join(CREDENTIALS_FILE)));
        }
        if let Some(token) = &env.oauth_token {
            return Ok(Self::Env(AccessToken::new(token.clone())));
        }
        let dir =
            resolve_config_dir(cli_config_dir, env).ok_or_else(|| CloudError::LoginMissing {
                detail: format!("{OAUTH_TOKEN_ENV} is not set and no home directory is known"),
            })?;
        Ok(Self::CredentialsFile(dir.join(CREDENTIALS_FILE)))
    }

    /// Reads the token and checks its expiry against the current time.
    pub fn load(&self) -> Result<LoadedToken, CloudError> {
        self.load_at(now_ms())
    }

    /// Reads the token and checks its expiry against `now_ms` (epoch ms).
    pub fn load_at(&self, now_ms: i64) -> Result<LoadedToken, CloudError> {
        let loaded = match self {
            Self::Env(token) => LoadedToken {
                token: token.clone(),
                expires_at_ms: None,
            },
            Self::CredentialsFile(path) => read_credentials_file(path)?,
        };
        loaded.check_not_expired(now_ms)?;
        Ok(loaded)
    }
}

/// A token as read, with its expiry when the source gives one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedToken {
    pub token: AccessToken,
    /// `claudeAiOauth.expiresAt`, epoch milliseconds.
    pub expires_at_ms: Option<i64>,
}

impl LoadedToken {
    /// `login_expired` when `now_ms` is at or past the expiry.
    pub fn check_not_expired(&self, now_ms: i64) -> Result<(), CloudError> {
        match self.expires_at_ms {
            Some(expires) if now_ms >= expires => Err(CloudError::LoginExpired {
                detail: format!("the access token expired at {expires} ms since the epoch"),
            }),
            _ => Ok(()),
        }
    }
}

fn read_credentials_file(path: &Path) -> Result<LoadedToken, CloudError> {
    let shown = path.display();
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(CloudError::LoginMissing {
                detail: format!("{OAUTH_TOKEN_ENV} is not set and {shown} does not exist"),
            });
        }
        Err(e) => {
            return Err(CloudError::LoginMissing {
                detail: format!("{shown} could not be read: {}", e.kind()),
            });
        }
    };
    // The parse error is not shown: it is positional only, but the file holds
    // secrets and nothing of its content belongs in an error.
    let value: Value = serde_json::from_str(&text).map_err(|_| CloudError::LoginMissing {
        detail: format!("{shown} is not valid JSON"),
    })?;
    let oauth = value.get("claudeAiOauth");
    let token = oauth
        .and_then(|o| o.get("accessToken"))
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| CloudError::LoginMissing {
            detail: format!("{shown} has no claudeAiOauth.accessToken"),
        })?;
    let expires_at_ms = oauth.and_then(|o| o.get("expiresAt")).and_then(|v| match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    });
    Ok(LoadedToken {
        token: AccessToken::new(token),
        expires_at_ms,
    })
}

/// Where Claude Code keeps its `.claude.json` (spec § Access token): with an
/// explicit config dir (`--claude-config-dir`, else `CLAUDE_CONFIG_DIR`)
/// `<dir>/.claude.json`; with the default dir `~/.claude`, the file sits
/// beside it as `~/.claude.json`, and `~/.claude/.claude.json` is read only
/// when that is absent. The returned path is the first that exists, `None`
/// when none does.
pub fn account_file(cli_config_dir: Option<&Path>, env: &CloudEnv) -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = match cli_config_dir.or(env.config_dir.as_deref()) {
        Some(dir) => vec![dir.join(ACCOUNT_FILE)],
        None => {
            let home = env.home.as_ref()?;
            vec![
                home.join(ACCOUNT_FILE),
                home.join(".claude").join(ACCOUNT_FILE),
            ]
        }
    };
    candidates.into_iter().find(|path| path.exists())
}

/// The account label: `oauthAccount.emailAddress` of the [`account_file`],
/// or `None` when no file exists or the field is missing. The CLI falls back
/// to `default`.
pub fn account_label(cli_config_dir: Option<&Path>, env: &CloudEnv) -> Option<String> {
    let text = std::fs::read_to_string(account_file(cli_config_dir, env)?).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value
        .get("oauthAccount")?
        .get("emailAddress")?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The current time in epoch milliseconds.
pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "sk-ant-oat01-UNITTEST-secret";

    fn write(dir: &Path, name: &str, body: &str) {
        std::fs::write(dir.join(name), body).unwrap();
    }

    #[test]
    fn config_dir_precedence() {
        let env = CloudEnv {
            config_dir: Some("/env/dir".into()),
            home: Some("/home/u".into()),
            ..CloudEnv::default()
        };
        assert_eq!(
            resolve_config_dir(Some(Path::new("/arg")), &env),
            Some(PathBuf::from("/arg"))
        );
        assert_eq!(
            resolve_config_dir(None, &env),
            Some(PathBuf::from("/env/dir"))
        );
        let home_only = CloudEnv {
            home: Some("/home/u".into()),
            ..CloudEnv::default()
        };
        assert_eq!(
            resolve_config_dir(None, &home_only),
            Some(PathBuf::from("/home/u/.claude"))
        );
        assert_eq!(resolve_config_dir(None, &CloudEnv::default()), None);
    }

    #[test]
    fn env_token_wins_and_has_no_expiry() {
        let env = CloudEnv {
            oauth_token: Some(SECRET.into()),
            home: Some("/nonexistent".into()),
            ..CloudEnv::default()
        };
        let source = TokenSource::resolve(None, &env).unwrap();
        let loaded = source.load_at(i64::MAX).unwrap();
        assert_eq!(loaded.token.expose_secret(), SECRET);
        assert_eq!(loaded.expires_at_ms, None);
        assert!(!format!("{source:?} {env:?} {loaded:?}").contains(SECRET));
    }

    #[test]
    fn explicit_config_dir_wins_over_the_env_token() {
        let dir = tempfile::tempdir().unwrap();
        let env = CloudEnv {
            oauth_token: Some(SECRET.into()),
            config_dir: Some("/env/dir".into()),
            home: Some("/home/u".into()),
            ..CloudEnv::default()
        };
        // `--claude-config-dir` given: that dir's file, never the env token.
        assert_eq!(
            TokenSource::resolve(Some(dir.path()), &env).unwrap(),
            TokenSource::CredentialsFile(dir.path().join(CREDENTIALS_FILE))
        );
        // Not given: the env token wins over `CLAUDE_CONFIG_DIR` and `~/.claude`.
        assert_eq!(
            TokenSource::resolve(None, &env).unwrap(),
            TokenSource::Env(AccessToken::new(SECRET))
        );
        // Neither: `CLAUDE_CONFIG_DIR`'s file.
        let no_token = CloudEnv {
            oauth_token: None,
            ..env
        };
        assert_eq!(
            TokenSource::resolve(None, &no_token).unwrap(),
            TokenSource::CredentialsFile(PathBuf::from("/env/dir").join(CREDENTIALS_FILE))
        );
    }

    #[test]
    fn credentials_file_reads_token_and_expiry() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            CREDENTIALS_FILE,
            &format!(
                r#"{{"claudeAiOauth":{{"accessToken":"{SECRET}","refreshToken":"r","expiresAt":5000}}}}"#
            ),
        );
        let source = TokenSource::resolve(Some(dir.path()), &CloudEnv::default()).unwrap();
        let loaded = source.load_at(4999).unwrap();
        assert_eq!(loaded.token.expose_secret(), SECRET);
        assert_eq!(loaded.expires_at_ms, Some(5000));
        let err = source.load_at(5000).unwrap_err();
        assert_eq!(err.code(), "login_expired");
        assert!(!format!("{err} {err:?}").contains(SECRET));
    }

    #[test]
    fn missing_or_malformed_credentials_are_login_missing() {
        let dir = tempfile::tempdir().unwrap();
        let source = TokenSource::resolve(Some(dir.path()), &CloudEnv::default()).unwrap();
        assert_eq!(source.load_at(0).unwrap_err().code(), "login_missing");
        write(
            dir.path(),
            CREDENTIALS_FILE,
            &format!("{{not json {SECRET}"),
        );
        let err = source.load_at(0).unwrap_err();
        assert_eq!(err.code(), "login_missing");
        assert!(!err.to_string().contains(SECRET));
        write(dir.path(), CREDENTIALS_FILE, r#"{"claudeAiOauth":{}}"#);
        assert_eq!(source.load_at(0).unwrap_err().code(), "login_missing");
    }

    fn email(address: &str) -> String {
        format!(r#"{{"oauthAccount":{{"emailAddress":"{address}"}}}}"#)
    }

    #[test]
    fn account_label_with_an_explicit_dir_reads_that_dir() {
        let home = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        write(home.path(), ACCOUNT_FILE, &email("home@example.invalid"));
        let env = CloudEnv {
            home: Some(home.path().to_path_buf()),
            ..CloudEnv::default()
        };
        // The dir has no `.claude.json`: no label, never the home's.
        assert_eq!(account_label(Some(dir.path()), &env), None);
        write(dir.path(), ACCOUNT_FILE, &email("dir@example.invalid"));
        assert_eq!(
            account_label(Some(dir.path()), &env).as_deref(),
            Some("dir@example.invalid")
        );
        // `CLAUDE_CONFIG_DIR` is an explicit dir too.
        let env_dir = CloudEnv {
            config_dir: Some(dir.path().to_path_buf()),
            ..env
        };
        assert_eq!(
            account_label(None, &env_dir).as_deref(),
            Some("dir@example.invalid")
        );
    }

    #[test]
    fn account_label_with_the_default_dir_reads_home_claude_json() {
        let home = tempfile::tempdir().unwrap();
        let env = CloudEnv {
            home: Some(home.path().to_path_buf()),
            ..CloudEnv::default()
        };
        assert_eq!(account_label(None, &env), None);
        // Only `~/.claude/.claude.json`: the fallback is read.
        std::fs::create_dir(home.path().join(".claude")).unwrap();
        write(
            &home.path().join(".claude"),
            ACCOUNT_FILE,
            &email("inner@example.invalid"),
        );
        assert_eq!(
            account_label(None, &env).as_deref(),
            Some("inner@example.invalid")
        );
        // `~/.claude.json` present: it wins.
        write(home.path(), ACCOUNT_FILE, &email("home@example.invalid"));
        assert_eq!(
            account_file(None, &env),
            Some(home.path().join(ACCOUNT_FILE))
        );
        assert_eq!(
            account_label(None, &env).as_deref(),
            Some("home@example.invalid")
        );
        // Present without the field: no label, the fallback is not consulted.
        write(home.path(), ACCOUNT_FILE, "{}");
        assert_eq!(account_label(None, &env), None);
        assert_eq!(account_label(None, &CloudEnv::default()), None);
    }

    #[test]
    fn token_debug_and_display_are_redacted() {
        let t = AccessToken::new(SECRET);
        assert_eq!(format!("{t}"), "[redacted]");
        assert!(!format!("{t:?}").contains(SECRET));
    }
}
