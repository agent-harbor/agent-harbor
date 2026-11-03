// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! History adapters for communication tools (Sensitive Data Sources SDS9;
//! `specs/Sensitive-Data-Sources.md` § "History adapters on the conversation
//! model" and § "History adapters as implemented (SDS9)").
//!
//! A history adapter enumerates one account's conversations on one platform
//! and fetches each one whole, as the normalized model of
//! `ah_domain_types::conversation`. It implements
//! `ah_local_db::history::HistoryAdapter`, whose driver
//! (`ah_local_db::history::sync_adapter`) writes each page with its sync
//! cursor. Adapters run in the daemon, outside every sandbox, with
//! credentials the daemon resolves from the vault: an agent never touches a
//! platform API, a token or a client's local store, and reads the result only
//! through `ah history`, governed, budgeted, masked and audited.
//!
//! | Family | Adapter | Source | Partition |
//! | ------ | ------- | ------ | --------- |
//! | Team chat | [`slack`] (Web API, user token), [`exports::slack`] (workspace export), [`exports::discord`] (data package) | `messages` | `slack:<team>.<user>`, `discord:<account>` |
//! | Personal messaging | [`exports::telegram`] (Telegram Desktop export), [`exports::whatsapp`] (chat export), [`apple_messages`] (the local store, through a helper process) | `messages` | `telegram:<account>`, `whatsapp:<account>`, `imessage:<account>` |
//! | E-mail | [`email::gmail`] (Gmail API), [`email::outlook`] (Microsoft Graph), [`email::imap`] (any IMAP server) | `email` | `gmail:<address>`, `outlook:<user id>`, `imap:<login>` |
//! | Forums and issue trackers | [`github`] (issues, pull requests and reviews, discussions), [`gitlab`] (issues, merge requests and their discussions) | `forums` | `github:<user id>`, `gitlab:<user id>` |
//!
//! Each API adapter is generic over a small trait of the platform calls it
//! makes, with a real implementation over [`http::ApiClient`] (back-off on
//! throttling, the credential kept to its hosts, bounded responses) and a
//! deterministic double in [`doubles`] (feature `test-doubles`), following
//! the adapter mock contract of `specs/External-Conversation-Routing.md`.
//! Extraction is shared: [`markdown`] renders rich text, [`model`] threads
//! replies and cuts channels into days, [`attachments`] reads attachment
//! text.
//!
//! [`run_sync`] is what the daemon calls: it builds the adapter of a
//! configured account, signs in, and syncs it from its cursor.

pub mod apple_messages;
pub mod attachments;
#[cfg(any(test, feature = "test-doubles"))]
pub mod doubles;
pub mod email;
pub mod error;
pub mod exports;
pub mod github;
pub mod gitlab;
pub mod http;
pub mod markdown;
pub mod model;
pub mod oauth;
pub mod slack;

use std::sync::Arc;

use ah_config_types::data_sources::history_accounts::{HistoryAccount, HistoryPlatform};
use ah_local_db::history::{HistoryAdapter, HistoryError, HistoryStore, sync_adapter};
use serde::{Deserialize, Serialize};

pub use error::{AdapterError, split_adapter_error};
pub use http::{RecordingSleeper, Secret, Sleeper, TokioSleeper};

/// What an adapter needs besides its account and credential.
#[derive(Debug, Clone)]
pub struct AdapterOptions {
    /// How it waits (back-off, pacing).
    pub sleeper: Arc<dyn Sleeper>,
    /// Whether API clients pace themselves to the platform's documented rate
    /// (production; tests turn it off).
    pub paced: bool,
    /// The helper process that reads the Apple Messages store
    /// ([`apple_messages`]); `None` refuses an Apple Messages account.
    pub apple_messages_helper: Option<apple_messages::HelperCommand>,
}

impl Default for AdapterOptions {
    fn default() -> Self {
        Self {
            sleeper: Arc::new(TokioSleeper),
            paced: true,
            apple_messages_helper: None,
        }
    }
}

/// Build the adapter of `account`, signing in where the platform has an
/// identity call. `credential` is the vault secret the account's
/// `credential` reference names (for the API adapters).
///
/// # Errors
///
/// A missing credential, the platform's refusal, an account that is not the
/// pinned one, or an export that cannot be read.
pub async fn build_adapter(
    account: &HistoryAccount,
    credential: Option<Secret>,
    options: &AdapterOptions,
) -> Result<Box<dyn HistoryAdapter>, AdapterError> {
    let need_credential = || {
        credential.clone().ok_or_else(|| {
            AdapterError::Config(format!(
                "history account {} needs its vault credential",
                account.name
            ))
        })
    };
    let api_base = || {
        account.api_base.clone().ok_or_else(|| {
            AdapterError::Config(format!("history account {} has no api-base", account.name))
        })
    };
    let path = || {
        account.path.clone().ok_or_else(|| {
            AdapterError::Config(format!("history account {} has no path", account.name))
        })
    };
    let named = || {
        account.account.clone().ok_or_else(|| {
            AdapterError::Config(format!("history account {} has no account", account.name))
        })
    };
    let expected = account.account.as_deref();
    let sleeper = Arc::clone(&options.sleeper);
    Ok(match account.platform {
        HistoryPlatform::Slack => {
            let mut api = slack::RealSlackApi::new(&api_base()?, need_credential()?, sleeper)?;
            if options.paced {
                api = api.paced();
            }
            Box::new(slack::SlackAdapter::connect(api, expected).await?)
        }
        HistoryPlatform::Gmail => {
            let token =
                email::gmail::access_token(need_credential()?, Arc::clone(&sleeper)).await?;
            let api = email::gmail::RealGmailApi::new(&api_base()?, token, sleeper)?;
            Box::new(email::gmail::GmailAdapter::connect(api, expected).await?)
        }
        HistoryPlatform::Outlook => {
            let token =
                email::outlook::access_token(need_credential()?, Arc::clone(&sleeper)).await?;
            let api = email::outlook::RealOutlookApi::new(&api_base()?, token, sleeper)?;
            Box::new(email::outlook::OutlookAdapter::connect(api, expected).await?)
        }
        HistoryPlatform::Gitlab => {
            let api = gitlab::RealGitlabApi::new(&api_base()?, need_credential()?, sleeper)?;
            Box::new(
                gitlab::GitlabAdapter::connect(api, account.repositories.clone(), expected).await?,
            )
        }
        HistoryPlatform::Imap => {
            let server = account.imap.clone().ok_or_else(|| {
                AdapterError::Config(format!(
                    "history account {} has no IMAP server",
                    account.name
                ))
            })?;
            let api = email::imap::RealImapApi::new(server.clone(), need_credential()?);
            Box::new(email::imap::ImapAdapter::new(api, &server, expected)?)
        }
        HistoryPlatform::Github => {
            let api = github::RealGithubApi::new(&api_base()?, need_credential()?, sleeper)?;
            Box::new(
                github::GithubAdapter::connect(api, account.repositories.clone(), expected).await?,
            )
        }
        HistoryPlatform::SlackExport => Box::new(exports::ExportAdapter::new(
            exports::slack::SlackExport,
            path()?,
            &named()?,
            account.self_names.clone(),
        )),
        HistoryPlatform::DiscordExport => Box::new(exports::ExportAdapter::new(
            exports::discord::DiscordExport,
            path()?,
            &named()?,
            account.self_names.clone(),
        )),
        HistoryPlatform::TelegramExport => Box::new(exports::ExportAdapter::new(
            exports::telegram::TelegramExport,
            path()?,
            &named()?,
            account.self_names.clone(),
        )),
        HistoryPlatform::WhatsappExport => Box::new(exports::ExportAdapter::new(
            exports::whatsapp::WhatsappExport,
            path()?,
            &named()?,
            account.self_names.clone(),
        )),
        HistoryPlatform::AppleMessages => {
            let helper = options.apple_messages_helper.clone().ok_or_else(|| {
                AdapterError::Config(format!(
                    "history account {}: this daemon has no Apple Messages reader",
                    account.name
                ))
            })?;
            Box::new(apple_messages::AppleMessagesAdapter::new(
                helper,
                path()?,
                &named()?,
            ))
        }
    })
}

/// The outcome of one sync of one account: no content, no secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncReport {
    /// The account's name.
    pub account: String,
    /// Its adapter.
    pub platform: String,
    /// The source it writes.
    pub source: String,
    /// The partition it writes, once the adapter signed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition: Option<String>,
    /// `synced` or `failed`.
    pub status: String,
    /// The failure's kind (`auth`, `rate-limited`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<String>,
    /// The failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Conversations written by this sync (a conversation written twice
    /// counts twice).
    pub written: u64,
    /// Conversations the account's cursor has written in all.
    pub synced_conversations: u64,
    /// Whether the last pass reached the end.
    pub complete: bool,
}

/// Sync `account` into `store`: build its adapter, reopen a complete cursor
/// for an incremental pass, and fetch at most the account's `max-pages`
/// pages from the cursor (`ah_local_db::history::sync_adapter`). A failure is
/// reported, not returned: the cursor stays after the last page written.
pub async fn run_sync(
    store: &dyn HistoryStore,
    account: &HistoryAccount,
    credential: Option<Secret>,
    options: &AdapterOptions,
) -> SyncReport {
    let mut report = SyncReport {
        account: account.name.clone(),
        platform: account.platform.as_str().to_string(),
        source: account.source().to_string(),
        partition: None,
        status: "failed".to_string(),
        error_kind: None,
        error: None,
        written: 0,
        synced_conversations: 0,
        complete: false,
    };
    let adapter = match build_adapter(account, credential, options).await {
        Ok(adapter) => adapter,
        Err(error) => {
            report.error_kind = Some(error.kind().to_string());
            report.error = Some(error.to_string());
            return report;
        }
    };
    let partition = adapter.partition().map(str::to_string);
    report.partition = partition.clone();
    let before = match store.sync_cursor(adapter.source(), partition.as_deref()).await {
        Ok(cursor) => cursor,
        Err(error) => {
            report.error_kind = Some("store".to_string());
            report.error = Some(error.to_string());
            return report;
        }
    };
    if before.as_ref().is_some_and(|cursor| cursor.complete) {
        if let Err(error) = store.reopen_sync_cursor(adapter.source(), partition.as_deref()).await {
            report.error_kind = Some("store".to_string());
            report.error = Some(error.to_string());
            return report;
        }
    }
    let synced_before = before.as_ref().map_or(0, |cursor| cursor.synced_conversations);
    let pages = usize::try_from(account.max_pages).unwrap_or(usize::MAX);
    match sync_adapter(store, adapter.as_ref(), pages).await {
        Ok(cursor) => {
            report.status = "synced".to_string();
            report.written = cursor.synced_conversations.saturating_sub(synced_before);
            report.synced_conversations = cursor.synced_conversations;
            report.complete = cursor.complete;
        }
        Err(error) => {
            let (kind, message) = match &error {
                HistoryError::Adapter(text) => {
                    let (kind, message) = split_adapter_error(text);
                    (kind.to_string(), message.to_string())
                }
                other => ("store".to_string(), other.to_string()),
            };
            report.error_kind = Some(kind);
            report.error = Some(message);
            if let Ok(Some(cursor)) =
                store.sync_cursor(adapter.source(), partition.as_deref()).await
            {
                report.written = cursor.synced_conversations.saturating_sub(synced_before);
                report.synced_conversations = cursor.synced_conversations;
                report.complete = cursor.complete;
            }
        }
    }
    report
}
