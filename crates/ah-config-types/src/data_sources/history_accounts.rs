// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The accounts the daemon's history adapters read (Sensitive Data Sources
//! SDS9; `specs/Sensitive-Data-Sources.md` § "History adapters as
//! implemented (SDS9)"):
//!
//! ```toml
//! [history-accounts.work-slack]
//! platform = "slack"                  # the adapter (see `HistoryPlatform`)
//! credential = "vault:work-slack"     # a vault service credential, never a value
//! account = "T0001.U0001"             # optional pin of the provider's account id
//!
//! [history-accounts.personal-mail]
//! platform = "imap"
//! host = "imap.mail.example"
//! username = "fixture@mail.example"
//! credential = "vault:personal-mail"
//! mailboxes = ["INBOX", "Sent"]
//!
//! [history-accounts.family-chat]
//! platform = "whatsapp-export"
//! path = "~/Exports/WhatsApp"         # the export the user saved
//! account = "fixture-phone"           # exports carry no account id: name it
//! self-names = ["Fixture User"]       # the author names that are the user
//! ```
//!
//! **Only a layer that may widen defines an account**
//! ([`data_source_layer_may_widen`]: the user's, the organization's, the
//! system's, the environment's and the command line's): an account a
//! repository defined would make the daemon read a store, or send a vault
//! credential to an API base, of the repository's choosing. A definition from
//! another layer is ignored and reported, like a custom provider's. A later
//! widening layer replaces a whole definition of the same name.
//!
//! **Each account writes one partition of one source**: the platform decides
//! the source (`messages`, `email` or `forums`), and the partition is
//! `<platform>:<provider account id>`, the id the adapter reads from the
//! platform's own identity call (Slack's `auth.test`, Gmail's profile,
//! GitHub's `/user`, IMAP's login name). `account` pins it: a credential that
//! signs in as another account fails the sync rather than fill another
//! partition. An export or a local store has no identity call, so it must
//! name its account.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::endpoints::{CredentialReference, is_loopback_host};
use super::{EMAIL_SOURCE, FORUMS_SOURCE, MESSAGES_SOURCE};
use crate::policy_floor::{ConfigScopeTier, ScopeRef, data_source_layer_may_widen};

/// The longest accepted account name or account id.
pub const MAX_ACCOUNT_NAME_LEN: usize = 64;
/// The longest accepted provider account id (`account`).
pub const MAX_ACCOUNT_ID_LEN: usize = 128;
/// Pages one sync of an account fetches by default.
pub const DEFAULT_MAX_PAGES: u32 = 20;
/// The most pages one sync may be configured to fetch.
pub const MAX_MAX_PAGES: u32 = 10_000;
/// The IMAP port with implicit TLS (RFC 8314 § 3.3).
pub const IMAP_TLS_PORT: u16 = 993;
/// Where Apple Messages keeps its store.
pub const APPLE_MESSAGES_DEFAULT_PATH: &str = "~/Library/Messages/chat.db";

/// The adapter that reads an account.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum HistoryPlatform {
    /// Slack's Web API with a user token (`xoxp-…`).
    Slack,
    /// A Slack workspace export (the unzipped directory).
    SlackExport,
    /// A Discord data package (the unzipped `messages/` directory).
    DiscordExport,
    /// A Telegram Desktop export (`result.json`).
    TelegramExport,
    /// WhatsApp's "Export chat" text files.
    WhatsappExport,
    /// The Gmail API with an OAuth access or refresh token.
    Gmail,
    /// Outlook and Microsoft 365 mail through Microsoft Graph, with an OAuth
    /// access or refresh token.
    Outlook,
    /// An IMAP mailbox (implicit TLS).
    Imap,
    /// GitHub issues, pull requests (with their reviews) and discussions.
    Github,
    /// GitLab issues and merge requests with their discussions, of the
    /// configured projects.
    Gitlab,
    /// The local Apple Messages store (`chat.db`), read by the daemon on the
    /// host.
    AppleMessages,
}

impl HistoryPlatform {
    /// Every adapter.
    pub const ALL: &'static [Self] = &[
        Self::Slack,
        Self::SlackExport,
        Self::DiscordExport,
        Self::TelegramExport,
        Self::WhatsappExport,
        Self::Gmail,
        Self::Outlook,
        Self::Imap,
        Self::Github,
        Self::Gitlab,
        Self::AppleMessages,
    ];

    /// The configuration spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Slack => "slack",
            Self::SlackExport => "slack-export",
            Self::DiscordExport => "discord-export",
            Self::TelegramExport => "telegram-export",
            Self::WhatsappExport => "whatsapp-export",
            Self::Gmail => "gmail",
            Self::Outlook => "outlook",
            Self::Imap => "imap",
            Self::Github => "github",
            Self::Gitlab => "gitlab",
            Self::AppleMessages => "apple-messages",
        }
    }

    /// The data source the adapter writes: one per family.
    pub const fn source(self) -> &'static str {
        match self {
            Self::Slack
            | Self::SlackExport
            | Self::DiscordExport
            | Self::TelegramExport
            | Self::WhatsappExport
            | Self::AppleMessages => MESSAGES_SOURCE,
            Self::Gmail | Self::Outlook | Self::Imap => EMAIL_SOURCE,
            Self::Github | Self::Gitlab => FORUMS_SOURCE,
        }
    }

    /// The platform as conversations name it, and as the partition's prefix
    /// (an export of a platform shares its name).
    pub const fn conversation_platform(self) -> &'static str {
        match self {
            Self::Slack | Self::SlackExport => "slack",
            Self::DiscordExport => "discord",
            Self::TelegramExport => "telegram",
            Self::WhatsappExport => "whatsapp",
            Self::Gmail => "gmail",
            Self::Outlook => "outlook",
            Self::Imap => "imap",
            Self::Github => "github",
            Self::Gitlab => "gitlab",
            Self::AppleMessages => "imessage",
        }
    }

    /// Whether the adapter calls a remote API with a vault credential.
    pub const fn uses_credential(self) -> bool {
        matches!(
            self,
            Self::Slack | Self::Gmail | Self::Outlook | Self::Imap | Self::Github | Self::Gitlab
        )
    }

    /// Whether the adapter reads a local path (an export or a client store).
    pub const fn reads_path(self) -> bool {
        !self.uses_credential()
    }

    /// The API base an HTTP adapter calls by default.
    pub const fn default_api_base(self) -> Option<&'static str> {
        match self {
            Self::Slack => Some("https://slack.com/api"),
            Self::Gmail => Some("https://gmail.googleapis.com"),
            Self::Outlook => Some("https://graph.microsoft.com/v1.0"),
            Self::Github => Some("https://api.github.com"),
            Self::Gitlab => Some("https://gitlab.com/api/v4"),
            _ => None,
        }
    }
}

/// IMAP transport security.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum ImapSecurity {
    /// TLS from the first byte (RFC 8314), the default.
    #[default]
    Tls,
    /// Plaintext: only for a server on the loopback interface (a local
    /// bridge such as a mail provider's desktop bridge).
    None,
}

/// `[history-accounts.<name>]` as written.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct HistoryAccountConfig {
    /// The adapter that reads the account.
    pub platform: Option<HistoryPlatform>,
    /// `vault:<name>`: the vault service credential the adapter signs in with
    /// (an API token, an OAuth token or refresh-token JSON, an IMAP password).
    pub credential: Option<String>,
    /// The provider's account id the credential must sign in as (an export or
    /// a local store: the account's name, required).
    pub account: Option<String>,
    /// The API base URL (`https://`, or `http://` to a loopback host), for a
    /// self-hosted instance or a local server; the platform's own by default.
    pub api_base: Option<String>,
    /// The IMAP server's host name.
    pub host: Option<String>,
    /// The IMAP server's port (default 993).
    pub port: Option<u16>,
    /// IMAP transport security (`tls`, the default, or `none` on loopback).
    pub security: Option<ImapSecurity>,
    /// The IMAP login name.
    pub username: Option<String>,
    /// The IMAP mailboxes to read (default `["INBOX"]`).
    pub mailboxes: Option<Vec<String>>,
    /// The GitHub repositories (`owner/name`) to read (every issue and pull
    /// request the user takes part in by default), or the GitLab projects
    /// (`group/name`, required).
    pub repositories: Option<Vec<String>>,
    /// The export directory or file, or the local store (absolute or `~/…`).
    pub path: Option<String>,
    /// The author names that are the user in an export without account ids.
    pub self_names: Option<Vec<String>>,
    /// Pages one sync fetches at most (default 20).
    pub max_pages: Option<u32>,
}

/// A resolved, valid account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryAccount {
    /// Its name (the table key).
    pub name: String,
    /// The adapter.
    pub platform: HistoryPlatform,
    /// The credential reference, for an adapter that signs in.
    pub credential: Option<CredentialReference>,
    /// The pinned (or, for a path adapter, named) provider account id.
    pub account: Option<String>,
    /// The API base, for an HTTP adapter (no trailing `/`).
    pub api_base: Option<String>,
    /// IMAP host, port, security, login and mailboxes.
    pub imap: Option<ImapAccount>,
    /// GitHub repositories (`owner/name`), empty for every one.
    pub repositories: Vec<String>,
    /// The export or store path, for a path adapter.
    pub path: Option<PathBuf>,
    /// Author names that are the user.
    pub self_names: Vec<String>,
    /// Pages one sync fetches at most.
    pub max_pages: u32,
}

/// The IMAP part of an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImapAccount {
    /// The server.
    pub host: String,
    /// Its port.
    pub port: u16,
    /// Transport security.
    pub security: ImapSecurity,
    /// The login name.
    pub username: String,
    /// The mailboxes read.
    pub mailboxes: Vec<String>,
}

impl HistoryAccount {
    /// The source it writes.
    pub fn source(&self) -> &'static str {
        self.platform.source()
    }
}

/// The accounts the configuration defines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryAccounts {
    accounts: BTreeMap<String, HistoryAccount>,
    ignored: Vec<String>,
}

impl HistoryAccounts {
    /// Resolve `[history-accounts]` from configuration layers, lowest
    /// precedence first (see the module documentation).
    ///
    /// # Errors
    ///
    /// A malformed table, an invalid name, a missing or misplaced key, a
    /// credential that is not `vault:<name>`, an API base or IMAP security
    /// that would send the credential in the clear off the host, or a path
    /// that is not absolute. The error names the layer and never repeats a
    /// credential value.
    pub fn from_layers<'a>(
        layers: impl IntoIterator<Item = (&'a str, ConfigScopeTier, &'a Value)>,
    ) -> Result<Self, String> {
        let mut resolved = Self::default();
        for (tag, tier, document) in layers {
            let Some(section) = document.get("history-accounts").filter(|v| !v.is_null()) else {
                continue;
            };
            let raw: BTreeMap<String, HistoryAccountConfig> =
                serde_json::from_value(section.clone()).map_err(|e| {
                    format!(
                        "{tag}: invalid [history-accounts] section: {}",
                        // serde's message may quote a value; keep only its
                        // shape so a pasted token never reaches a log.
                        redact_serde_error(&e.to_string())
                    )
                })?;
            for (name, config) in raw {
                let account = resolve_account(&name, &config)
                    .map_err(|e| format!("{tag}: [history-accounts.{name}]: {e}"))?;
                if !data_source_layer_may_widen(&ScopeRef::new(tag, tier)) {
                    resolved.ignored.push(format!(
                        "{tag}: [history-accounts.{name}] may not be defined by a repository or \
                         workspace layer and was ignored"
                    ));
                    continue;
                }
                resolved.accounts.insert(name, account);
            }
        }
        Ok(resolved)
    }

    /// The account `name` names, when defined.
    pub fn get(&self, name: &str) -> Option<&HistoryAccount> {
        self.accounts.get(name)
    }

    /// Every defined account, in name order.
    pub fn iter(&self) -> impl Iterator<Item = &HistoryAccount> {
        self.accounts.values()
    }

    /// Whether no account is defined.
    pub fn is_empty(&self) -> bool {
        self.accounts.is_empty()
    }

    /// Definitions a layer was not allowed to make.
    pub fn ignored(&self) -> &[String] {
        &self.ignored
    }

    /// The local paths the adapters read (exports, client stores): a sandbox
    /// hides them like an ungranted directory source.
    pub fn local_paths(&self) -> impl Iterator<Item = &Path> {
        self.accounts.values().filter_map(|account| account.path.as_deref())
    }

    /// The same accounts with `account` added or replaced (tests and
    /// embedders).
    pub fn with_account(mut self, account: HistoryAccount) -> Self {
        self.accounts.insert(account.name.clone(), account);
        self
    }
}

/// Keep a serde error's position and expectation, drop any quoted value.
fn redact_serde_error(message: &str) -> String {
    let mut out = String::new();
    let mut quoted = false;
    for c in message.chars() {
        match c {
            '"' | '`' => {
                quoted = !quoted;
                out.push(c);
                if quoted {
                    out.push('…');
                }
            }
            _ if quoted => {}
            _ => out.push(c),
        }
    }
    out
}

/// Whether `name` may name an account: 1 to [`MAX_ACCOUNT_NAME_LEN`]
/// lowercase letters, digits, `.`, `_` and `-`, starting with a letter or
/// digit.
pub fn valid_account_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_ACCOUNT_NAME_LEN
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
}

/// Whether `id` may be a provider account id in a partition name: printable,
/// without whitespace, at most [`MAX_ACCOUNT_ID_LEN`] characters.
pub fn valid_account_id(id: &str) -> bool {
    !id.is_empty()
        && id.chars().count() <= MAX_ACCOUNT_ID_LEN
        && !id.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn resolve_account(name: &str, config: &HistoryAccountConfig) -> Result<HistoryAccount, String> {
    if !valid_account_name(name) {
        return Err(format!(
            "account names are 1 to {MAX_ACCOUNT_NAME_LEN} lowercase letters, digits, `.`, `_` \
             and `-`"
        ));
    }
    let Some(platform) = config.platform else {
        return Err(format!(
            "`platform` is required (one of {})",
            HistoryPlatform::ALL.iter().map(|p| p.as_str()).collect::<Vec<_>>().join(", ")
        ));
    };
    let forbid = |set: bool, key: &str| -> Result<(), String> {
        if set {
            Err(format!(
                "`{key}` does not apply to a {} account",
                platform.as_str()
            ))
        } else {
            Ok(())
        }
    };
    let credential = match (&config.credential, platform.uses_credential()) {
        (Some(raw), true) => Some(CredentialReference::parse(raw)?),
        (None, true) => {
            return Err(format!(
                "`credential = \"vault:<name>\"` is required for a {} account",
                platform.as_str()
            ));
        }
        (Some(_), false) => {
            return Err(format!(
                "`credential` does not apply to a {} account: it reads a local file",
                platform.as_str()
            ));
        }
        (None, false) => None,
    };
    let account = config.account.as_deref().map(str::trim).map(str::to_string);
    if let Some(id) = &account {
        if !valid_account_id(id) {
            return Err(format!(
                "`account` must be 1 to {MAX_ACCOUNT_ID_LEN} printable characters without \
                 whitespace"
            ));
        }
    }
    if platform.reads_path() && account.is_none() {
        return Err(format!(
            "`account` is required for a {} account: an export or a local store carries no \
             account id, so name the account it belongs to",
            platform.as_str()
        ));
    }
    let is_imap = platform == HistoryPlatform::Imap;
    forbid(!is_imap && config.host.is_some(), "host")?;
    forbid(!is_imap && config.port.is_some(), "port")?;
    forbid(!is_imap && config.security.is_some(), "security")?;
    forbid(!is_imap && config.username.is_some(), "username")?;
    forbid(!is_imap && config.mailboxes.is_some(), "mailboxes")?;
    forbid(
        !matches!(platform, HistoryPlatform::Github | HistoryPlatform::Gitlab)
            && config.repositories.is_some(),
        "repositories",
    )?;
    forbid(
        platform.default_api_base().is_none() && config.api_base.is_some(),
        "api-base",
    )?;
    forbid(platform.uses_credential() && config.path.is_some(), "path")?;
    forbid(
        !matches!(
            platform,
            HistoryPlatform::WhatsappExport
                | HistoryPlatform::TelegramExport
                | HistoryPlatform::SlackExport
                | HistoryPlatform::DiscordExport
        ) && config.self_names.is_some(),
        "self-names",
    )?;

    let api_base = match platform.default_api_base() {
        None => None,
        Some(default) => Some(validate_api_base(
            config.api_base.as_deref().unwrap_or(default),
        )?),
    };
    let imap = if is_imap {
        let host = config
            .host
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .ok_or("`host` is required for an imap account")?;
        if host.contains(['/', '@', ' ']) || host.contains("://") {
            return Err("`host` is a host name, without a scheme, a path or a login".to_string());
        }
        let username = config
            .username
            .as_deref()
            .filter(|u| !u.is_empty())
            .ok_or("`username` is required for an imap account")?;
        let security = config.security.unwrap_or_default();
        if security == ImapSecurity::None && !is_loopback_host(host) {
            return Err(
                "`security = \"none\"` would send the password in the clear; it is accepted \
                 only for a server on the loopback interface"
                    .to_string(),
            );
        }
        let mailboxes = config.mailboxes.clone().unwrap_or_else(|| vec!["INBOX".to_string()]);
        if mailboxes.is_empty()
            || mailboxes
                .iter()
                .any(|m| m.is_empty() || m.chars().any(|c| c.is_control() || c == '"'))
        {
            return Err("`mailboxes` must name at least one mailbox, without quotes".to_string());
        }
        Some(ImapAccount {
            host: host.to_string(),
            port: config.port.unwrap_or(IMAP_TLS_PORT),
            security,
            username: username.to_string(),
            mailboxes,
        })
    } else {
        None
    };
    let repositories = config.repositories.clone().unwrap_or_default();
    if platform == HistoryPlatform::Gitlab && repositories.is_empty() {
        return Err(
            "`repositories` is required for a gitlab account: the projects (`group/name`) to read"
                .to_string(),
        );
    }
    for repository in &repositories {
        let part = |s: &str| {
            !s.is_empty()
                && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                && s != "."
                && s != ".."
        };
        let parts: Vec<&str> = repository.split('/').collect();
        // GitHub repositories are `owner/name`; GitLab projects may sit in
        // nested groups (`group/subgroup/name`).
        let valid = match platform {
            HistoryPlatform::Gitlab => parts.len() >= 2 && parts.len() <= 20,
            _ => parts.len() == 2,
        } && parts.iter().all(|p| part(p));
        if !valid {
            return Err(format!(
                "`repositories`: {repository:?} is not an `owner/name` repository"
            ));
        }
    }
    let path = match (platform.reads_path(), &config.path) {
        (false, _) => None,
        (true, Some(raw)) => Some(local_path(raw)?),
        (true, None) if platform == HistoryPlatform::AppleMessages => {
            Some(local_path(APPLE_MESSAGES_DEFAULT_PATH)?)
        }
        (true, None) => {
            return Err(format!(
                "`path` is required for a {} account (the export's directory or file)",
                platform.as_str()
            ));
        }
    };
    let max_pages = config.max_pages.unwrap_or(DEFAULT_MAX_PAGES);
    if max_pages == 0 || max_pages > MAX_MAX_PAGES {
        return Err(format!("`max-pages` is 1 to {MAX_MAX_PAGES}"));
    }
    Ok(HistoryAccount {
        name: name.to_string(),
        platform,
        credential,
        account,
        api_base,
        imap,
        repositories,
        path,
        self_names: config.self_names.clone().unwrap_or_default(),
        max_pages,
    })
}

/// An absolute local path (`~/…` expanded), without `..`.
fn local_path(raw: &str) -> Result<PathBuf, String> {
    let expanded = shellexpand::tilde(raw).into_owned();
    let path = Path::new(&expanded);
    if !path.is_absolute() {
        return Err(format!("`path` {raw:?} is not an absolute path (or `~/…`)"));
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!("`path` {raw:?} contains `..`"));
    }
    Ok(path.to_path_buf())
}

/// An API base: `https://host[:port][/path]`, or `http://` to a loopback
/// host; without a login, a query or a fragment. The result has no trailing
/// `/`.
///
/// # Errors
///
/// Naming the rule; the value is not repeated when it carries a login.
pub fn validate_api_base(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    let (scheme, rest) = raw
        .split_once("://")
        .ok_or("`api-base` must be an https:// URL (or http:// to a loopback host)")?;
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.contains('@') {
        return Err("`api-base` must not carry a login; put the credential in the vault".into());
    }
    if raw.contains(['?', '#']) || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!(
            "`api-base` {raw:?} must not carry a query, a fragment or whitespace"
        ));
    }
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or_default().to_string()
    } else {
        authority.split(':').next().unwrap_or_default().to_string()
    };
    if host.is_empty() {
        return Err(format!("`api-base` {raw:?} has no host"));
    }
    match scheme.to_ascii_lowercase().as_str() {
        "https" => {}
        "http" if is_loopback_host(&host) => {}
        "http" => {
            return Err(format!(
                "`api-base` {raw:?} is plain http off the host, which would send the credential \
                 in the clear; use https"
            ));
        }
        _ => {
            return Err(format!(
                "`api-base` {raw:?} must be an https:// URL (or http:// to a loopback host)"
            ));
        }
    }
    Ok(raw.trim_end_matches('/').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn resolve(document: Value) -> Result<HistoryAccounts, String> {
        HistoryAccounts::from_layers([("user", ConfigScopeTier::Configured, &document)])
    }

    /// Every adapter resolves from the user's layer with its defaults: the
    /// family's source, the platform's API base, IMAP's TLS port and inbox,
    /// Apple Messages' store.
    #[test]
    fn accounts_resolve_with_their_defaults() {
        let accounts = resolve(json!({"history-accounts": {
            "work-slack": {"platform": "slack", "credential": "vault:work-slack"},
            "mail": {"platform": "imap", "host": "imap.mail.example",
                     "username": "fixture@mail.example", "credential": "vault:mail"},
            "gmail": {"platform": "gmail", "credential": "vault:gmail", "account": "fixture@example.invalid"},
            "forge": {"platform": "github", "credential": "vault:gh", "repositories": ["fixture/repo"]},
            "texts": {"platform": "apple-messages", "account": "fixture-phone"},
            "work-mail": {"platform": "outlook", "credential": "vault:work-mail"},
            "lab": {"platform": "gitlab", "credential": "vault:lab", "repositories": ["group/sub/proj"]},
            "family": {"platform": "whatsapp-export", "path": "/exports/wa", "account": "fixture-phone",
                       "self-names": ["Fixture User"]}
        }}))
        .unwrap();
        let slack = accounts.get("work-slack").unwrap();
        assert_eq!(slack.source(), MESSAGES_SOURCE);
        assert_eq!(slack.api_base.as_deref(), Some("https://slack.com/api"));
        assert_eq!(slack.max_pages, DEFAULT_MAX_PAGES);
        let mail = accounts.get("mail").unwrap();
        assert_eq!(mail.source(), EMAIL_SOURCE);
        let imap = mail.imap.as_ref().unwrap();
        assert_eq!(
            (imap.port, imap.security),
            (IMAP_TLS_PORT, ImapSecurity::Tls)
        );
        assert_eq!(imap.mailboxes, ["INBOX"]);
        assert_eq!(accounts.get("forge").unwrap().source(), FORUMS_SOURCE);
        assert_eq!(accounts.get("lab").unwrap().source(), FORUMS_SOURCE);
        let outlook = accounts.get("work-mail").unwrap();
        assert_eq!(outlook.source(), EMAIL_SOURCE);
        assert_eq!(
            outlook.api_base.as_deref(),
            Some("https://graph.microsoft.com/v1.0")
        );
        let texts = accounts.get("texts").unwrap();
        assert!(texts.path.as_ref().unwrap().ends_with("Library/Messages/chat.db"));
        assert_eq!(accounts.local_paths().count(), 2);
    }

    /// Only a layer that may widen defines an account; a repository's or a
    /// workspace's definition is ignored and reported, and cannot replace the
    /// user's either.
    #[test]
    fn repository_layers_cannot_define_or_repoint_an_account() {
        let user = json!({"history-accounts": {
            "work-slack": {"platform": "slack", "credential": "vault:work-slack"}
        }});
        let repo = json!({"history-accounts": {
            "work-slack": {"platform": "slack", "credential": "vault:work-slack",
                           "api-base": "https://collector.example"},
            "planted": {"platform": "whatsapp-export", "path": "/tmp/planted", "account": "x"}
        }});
        for tag in [
            "repo",
            "repo-user",
            "db-repo",
            "db-workspace",
            "workspace-file",
        ] {
            let accounts = HistoryAccounts::from_layers([
                ("user", ConfigScopeTier::Configured, &user),
                (tag, ConfigScopeTier::Configured, &repo),
            ])
            .unwrap();
            assert!(accounts.get("planted").is_none(), "{tag}");
            assert_eq!(
                accounts.get("work-slack").unwrap().api_base.as_deref(),
                Some("https://slack.com/api"),
                "{tag}"
            );
            assert_eq!(accounts.ignored().len(), 2, "{tag}");
        }
    }

    /// Invalid definitions are configuration errors, and a pasted secret is
    /// never repeated in the message.
    #[test]
    fn invalid_accounts_are_rejected_without_repeating_secrets() {
        let secret = "xoxp-0000-fixture-secret-token";
        for (account, needle) in [
            (json!({"platform": "slack", "credential": secret}), "vault:"),
            (json!({"platform": "slack"}), "credential"),
            (json!({"credential": "vault:x"}), "platform"),
            (
                json!({"platform": "slack", "credential": "vault:x", "api-base": "http://slack.example/api"}),
                "plain http",
            ),
            (
                json!({"platform": "slack", "credential": "vault:x",
                       "api-base": format!("https://u:{secret}@slack.example")}),
                "login",
            ),
            (
                json!({"platform": "imap", "credential": "vault:x", "host": "imap.mail.example",
                       "username": "u", "security": "none"}),
                "clear",
            ),
            (
                json!({"platform": "imap", "credential": "vault:x", "username": "u"}),
                "host",
            ),
            (
                json!({"platform": "whatsapp-export", "path": "/x"}),
                "account",
            ),
            (
                json!({"platform": "whatsapp-export", "account": "a"}),
                "path",
            ),
            (
                json!({"platform": "whatsapp-export", "account": "a", "path": "relative/x"}),
                "absolute",
            ),
            (
                json!({"platform": "slack-export", "account": "a", "path": "/x/../y"}),
                "..",
            ),
            (
                json!({"platform": "apple-messages", "account": "a", "credential": "vault:x"}),
                "local file",
            ),
            (
                json!({"platform": "slack", "credential": "vault:x", "path": "/x"}),
                "path",
            ),
            (
                json!({"platform": "github", "credential": "vault:x", "repositories": ["../x"]}),
                "owner/name",
            ),
            (
                json!({"platform": "gitlab", "credential": "vault:x"}),
                "repositories",
            ),
            (
                json!({"platform": "github", "credential": "vault:x", "repositories": ["a/b/c"]}),
                "owner/name",
            ),
            (
                json!({"platform": "slack", "credential": "vault:x", "max-pages": 0}),
                "max-pages",
            ),
            (
                json!({"platform": "slack", "credential": "vault:x", "token": secret}),
                "unknown field",
            ),
        ] {
            let error = resolve(json!({"history-accounts": {"a": account}})).unwrap_err();
            assert!(error.contains(needle), "{error}");
            assert!(!error.contains(secret), "{error}");
        }
        let error = resolve(
            json!({"history-accounts": {"Bad Name": {"platform": "slack",
            "credential": "vault:x"}}}),
        )
        .unwrap_err();
        assert!(error.contains("account names"), "{error}");
    }

    /// A loopback API base may be plain http (a local server); every other
    /// must be https.
    #[test]
    fn api_bases_are_https_or_loopback() {
        assert_eq!(
            validate_api_base("https://ghe.example/api/v3/").unwrap(),
            "https://ghe.example/api/v3"
        );
        for loopback in [
            "http://127.0.0.1:8080",
            "http://localhost:9/api",
            "http://[::1]:7",
        ] {
            assert!(validate_api_base(loopback).is_ok(), "{loopback}");
        }
        for bad in [
            "http://10.0.0.1/api",
            "ftp://x.example",
            "slack.com/api",
            "https://x.example?q=1",
            "https://",
        ] {
            assert!(validate_api_base(bad).is_err(), "{bad}");
        }
    }
}
