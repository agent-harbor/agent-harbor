// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Slack: the user's own conversations through the Web API with a user token
//! (`xoxp-…`), into the `messages` source.
//!
//! The adapter reads every conversation the user is a member of
//! (`users.conversations`, public and private channels, group and direct
//! messages; <https://api.slack.com/methods/users.conversations>), each one's
//! history (`conversations.history`) and the replies of each thread
//! (`conversations.replies`), resolving user ids to names (`users.info`) and
//! reading text files (`files.slack.com`, the only other host the token is
//! sent to). Every list is cursor-paginated
//! (<https://api.slack.com/apis/pagination>). The token needs the
//! `channels:history`, `groups:history`, `im:history`, `mpim:history`,
//! `channels:read`, `groups:read`, `im:read`, `mpim:read`, `users:read` and
//! `files:read` user scopes.
//!
//! **Position.** A page is one page of `users.conversations`; the position is
//! that list's next cursor, plus the newest message time seen in this pass.
//! When the list ends the pass is complete, and its final position names that
//! time as `oldest`, so the next pass (`reopen_sync_cursor`) reads only the
//! messages since. A reply posted later to a thread whose root is older than
//! `oldest` is not seen by an incremental pass (Slack's history lists roots by
//! their own time); a full pass, from a cleared cursor, reads it.
//!
//! **Account.** The partition is `slack:<team id>.<user id>`, from
//! `auth.test`.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use ah_domain_types::conversation::{
    ConversationTranscript, ConversationUnit, HistoryAuthorRole, HistoryReaction, MESSAGES_SOURCE,
};
use ah_local_db::history::{AdapterPage, HistoryAdapter, SyncAccount};
use serde::{Deserialize, Serialize};

use crate::attachments::{MAX_ATTACHMENT_BYTES, attachment, extract_text, is_text};
use crate::error::{AdapterError, scrub};
use crate::http::{ApiClient, Secret, Sleeper};
use crate::markdown::slack_to_markdown;
use crate::model::{
    ConversationHead, DraftMessage, NameCache, assemble, by_day, decode_position, encode_position,
    instant_of,
};

/// The platform name.
pub const PLATFORM: &str = "slack";
/// The host Slack serves files from, the only one besides the API's that
/// receives the token.
pub const FILES_HOST: &str = "files.slack.com";
/// Slack's Tier 3 methods allow about 50 calls a minute
/// (<https://api.slack.com/apis/rate-limits>).
pub const MIN_REQUEST_INTERVAL: Duration = Duration::from_millis(1_200);
/// The most messages of one channel one pass reads.
pub const MAX_MESSAGES_PER_CHANNEL: usize = 10_000;

/// `auth.test`'s answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackIdentity {
    /// The workspace id (`T…`).
    pub team_id: String,
    /// The user's id (`U…`).
    pub user_id: String,
    /// The workspace name.
    #[serde(default)]
    pub team: Option<String>,
    /// The user's handle.
    #[serde(default)]
    pub user: Option<String>,
    /// The workspace URL (`https://<workspace>.slack.com/`).
    #[serde(default)]
    pub url: Option<String>,
}

/// A conversation the user is a member of.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackChannel {
    /// Its id (`C…`, `G…`, `D…`).
    pub id: String,
    /// Its name (channels and group DMs).
    #[serde(default)]
    pub name: Option<String>,
    /// A direct message.
    #[serde(default)]
    pub is_im: bool,
    /// A group direct message.
    #[serde(default)]
    pub is_mpim: bool,
    /// A private channel.
    #[serde(default)]
    pub is_private: bool,
    /// The other user of a direct message.
    #[serde(default)]
    pub user: Option<String>,
}

/// An edit marker.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackEdited {
    /// When.
    #[serde(default)]
    pub ts: Option<String>,
}

/// A reaction.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackReaction {
    /// The emoji name.
    pub name: String,
    /// How many reacted.
    #[serde(default)]
    pub count: u32,
}

/// A file shared in a message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackFile {
    /// Its id.
    #[serde(default)]
    pub id: String,
    /// Its file name.
    #[serde(default)]
    pub name: Option<String>,
    /// Its title.
    #[serde(default)]
    pub title: Option<String>,
    /// Its media type.
    #[serde(default)]
    pub mimetype: Option<String>,
    /// The download URL (needs the token).
    #[serde(default)]
    pub url_private_download: Option<String>,
    /// The file's page.
    #[serde(default)]
    pub permalink: Option<String>,
    /// A snippet's or a post's text preview.
    #[serde(default)]
    pub preview: Option<String>,
    /// A post's plain text.
    #[serde(default)]
    pub plain_text: Option<String>,
}

/// A message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackMessage {
    /// Its timestamp, which is its id in the channel (`1792483200.000100`).
    pub ts: String,
    /// The author.
    #[serde(default)]
    pub user: Option<String>,
    /// A bot author.
    #[serde(default)]
    pub bot_id: Option<String>,
    /// A bot's or integration's display name.
    #[serde(default)]
    pub username: Option<String>,
    /// The text, in `mrkdwn`.
    #[serde(default)]
    pub text: String,
    /// The thread's root (`ts` of the root; equal to `ts` on the root).
    #[serde(default)]
    pub thread_ts: Option<String>,
    /// How many replies a root has.
    #[serde(default)]
    pub reply_count: Option<u32>,
    /// A system or bot message's subtype.
    #[serde(default)]
    pub subtype: Option<String>,
    /// The last edit.
    #[serde(default)]
    pub edited: Option<SlackEdited>,
    /// Reactions.
    #[serde(default)]
    pub reactions: Vec<SlackReaction>,
    /// Files.
    #[serde(default)]
    pub files: Vec<SlackFile>,
}

/// A user's profile.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackProfile {
    /// The display name the user chose.
    #[serde(default)]
    pub display_name: Option<String>,
    /// The real name.
    #[serde(default)]
    pub real_name: Option<String>,
}

/// A user.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackUser {
    /// The id.
    pub id: String,
    /// The handle.
    #[serde(default)]
    pub name: Option<String>,
    /// The real name.
    #[serde(default)]
    pub real_name: Option<String>,
    /// The profile.
    #[serde(default)]
    pub profile: SlackProfile,
}

impl SlackUser {
    /// The name a transcript shows: the display name, else the real name,
    /// else the handle.
    pub fn display(&self) -> Option<String> {
        [
            self.profile.display_name.as_deref(),
            self.profile.real_name.as_deref(),
            self.real_name.as_deref(),
            self.name.as_deref(),
        ]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|name| !name.is_empty())
        .map(str::to_string)
    }
}

/// One page of a cursor-paginated list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackPage<T> {
    /// The items.
    pub items: Vec<T>,
    /// The next page's cursor; `None` at the end.
    pub next_cursor: Option<String>,
}

/// The Slack Web API calls the adapter makes (`Real` over HTTP, the
/// deterministic double in [`crate::doubles::slack`]).
#[async_trait::async_trait]
pub trait SlackApi: Send + Sync {
    /// `auth.test`.
    async fn auth_test(&self) -> Result<SlackIdentity, AdapterError>;
    /// `users.conversations`.
    async fn conversations(
        &self,
        cursor: Option<&str>,
    ) -> Result<SlackPage<SlackChannel>, AdapterError>;
    /// `conversations.history`, newer than `oldest`.
    async fn history(
        &self,
        channel: &str,
        oldest: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<SlackPage<SlackMessage>, AdapterError>;
    /// `conversations.replies` of the thread rooted at `ts`.
    async fn replies(
        &self,
        channel: &str,
        ts: &str,
        cursor: Option<&str>,
    ) -> Result<SlackPage<SlackMessage>, AdapterError>;
    /// `users.info`; `None` for an unknown user.
    async fn user(&self, id: &str) -> Result<Option<SlackUser>, AdapterError>;
    /// The text of a text file, when it has one.
    async fn file_text(&self, file: &SlackFile) -> Result<Option<String>, AdapterError>;
}

/// The Slack Web API over HTTP.
#[derive(Debug)]
pub struct RealSlackApi {
    client: ApiClient,
}

impl RealSlackApi {
    /// A client of `api_base` (`https://slack.com/api`) with the user token.
    ///
    /// # Errors
    ///
    /// When the client cannot be built.
    pub fn new(
        api_base: &str,
        token: Secret,
        sleeper: Arc<dyn Sleeper>,
    ) -> Result<Self, AdapterError> {
        Ok(Self {
            client: ApiClient::new(PLATFORM, api_base, Some(token), sleeper)?
                .with_credential_host(FILES_HOST),
        })
    }

    /// The same client, paced to Slack's rate tier.
    pub fn paced(mut self) -> Self {
        self.client = self.client.with_min_interval(MIN_REQUEST_INTERVAL);
        self
    }

    async fn call(
        &self,
        method: &str,
        query: &[(&str, &str)],
    ) -> Result<serde_json::Value, AdapterError> {
        let response = self.client.get(method, query).await?;
        let value: serde_json::Value = response.json(PLATFORM)?;
        if value.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
            return Ok(value);
        }
        let code = value
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown_error")
            .to_string();
        Err(slack_error(&code))
    }

    fn page<T: serde::de::DeserializeOwned>(
        value: serde_json::Value,
        field: &str,
    ) -> Result<SlackPage<T>, AdapterError> {
        let items = value.get(field).cloned().ok_or_else(|| {
            AdapterError::malformed(PLATFORM, format!("no `{field}` in the answer"))
        })?;
        let items: Vec<T> = serde_json::from_value(items)
            .map_err(|error| AdapterError::malformed(PLATFORM, error))?;
        let next_cursor = value
            .pointer("/response_metadata/next_cursor")
            .and_then(serde_json::Value::as_str)
            .filter(|cursor| !cursor.is_empty())
            .map(str::to_string);
        Ok(SlackPage { items, next_cursor })
    }
}

/// A Slack `error` code as an adapter error
/// (<https://api.slack.com/web#errors>).
pub fn slack_error(code: &str) -> AdapterError {
    match code {
        "invalid_auth"
        | "not_authed"
        | "account_inactive"
        | "token_revoked"
        | "token_expired"
        | "missing_scope"
        | "not_allowed_token_type"
        | "no_permission" => AdapterError::Auth {
            platform: PLATFORM,
            detail: scrub(code),
        },
        "ratelimited" => AdapterError::RateLimited {
            platform: PLATFORM,
            attempts: 1,
            retry_after: None,
        },
        other => AdapterError::Status {
            platform: PLATFORM,
            status: "error".to_string(),
            detail: scrub(other),
        },
    }
}

#[async_trait::async_trait]
impl SlackApi for RealSlackApi {
    async fn auth_test(&self) -> Result<SlackIdentity, AdapterError> {
        let value = self.call("auth.test", &[]).await?;
        serde_json::from_value(value).map_err(|error| AdapterError::malformed(PLATFORM, error))
    }

    async fn conversations(
        &self,
        cursor: Option<&str>,
    ) -> Result<SlackPage<SlackChannel>, AdapterError> {
        let mut query = vec![
            ("types", "public_channel,private_channel,mpim,im"),
            ("exclude_archived", "false"),
            ("limit", "20"),
        ];
        if let Some(cursor) = cursor {
            query.push(("cursor", cursor));
        }
        Self::page(self.call("users.conversations", &query).await?, "channels")
    }

    async fn history(
        &self,
        channel: &str,
        oldest: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<SlackPage<SlackMessage>, AdapterError> {
        let mut query = vec![("channel", channel), ("limit", "200")];
        if let Some(oldest) = oldest {
            query.push(("oldest", oldest));
        }
        if let Some(cursor) = cursor {
            query.push(("cursor", cursor));
        }
        Self::page(
            self.call("conversations.history", &query).await?,
            "messages",
        )
    }

    async fn replies(
        &self,
        channel: &str,
        ts: &str,
        cursor: Option<&str>,
    ) -> Result<SlackPage<SlackMessage>, AdapterError> {
        let mut query = vec![("channel", channel), ("ts", ts), ("limit", "200")];
        if let Some(cursor) = cursor {
            query.push(("cursor", cursor));
        }
        Self::page(
            self.call("conversations.replies", &query).await?,
            "messages",
        )
    }

    async fn user(&self, id: &str) -> Result<Option<SlackUser>, AdapterError> {
        match self.call("users.info", &[("user", id)]).await {
            Ok(value) => {
                let user = value
                    .get("user")
                    .cloned()
                    .ok_or_else(|| AdapterError::malformed(PLATFORM, "no `user` in users.info"))?;
                Ok(Some(serde_json::from_value(user).map_err(|error| {
                    AdapterError::malformed(PLATFORM, error)
                })?))
            }
            Err(AdapterError::Status { detail, .. }) if detail == "user_not_found" => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn file_text(&self, file: &SlackFile) -> Result<Option<String>, AdapterError> {
        let name = file.name.clone().or_else(|| file.title.clone()).unwrap_or_default();
        if let Some(text) = file.plain_text.as_deref().or(file.preview.as_deref()) {
            return Ok(extract_text(&name, Some("text/plain"), text.as_bytes()));
        }
        if !is_text(&name, file.mimetype.as_deref()) {
            return Ok(None);
        }
        let Some(url) = file.url_private_download.as_deref() else {
            return Ok(None);
        };
        let url = url::Url::parse(url).map_err(|error| AdapterError::malformed(PLATFORM, error))?;
        if !self.client.may_carry_credential(&url) {
            // A file hosted elsewhere is named, not fetched with the token.
            return Ok(None);
        }
        let response = self.client.get_url(&url).await?;
        let body = &response.body[..response.body.len().min(MAX_ATTACHMENT_BYTES)];
        Ok(extract_text(&name, file.mimetype.as_deref(), body))
    }
}

/// Where a Slack sync stands (see the module documentation).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlackPosition {
    /// The next page of `users.conversations`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_cursor: Option<String>,
    /// Read only messages newer than this (`ts`), in this pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest: Option<String>,
    /// The newest message time seen in this pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest_seen: Option<String>,
}

/// The Slack history adapter over a [`SlackApi`].
pub struct SlackAdapter<A: SlackApi> {
    api: A,
    identity: SlackIdentity,
    account: SyncAccount,
    partition: String,
    names: NameCache,
    max_messages_per_channel: usize,
}

impl<A: SlackApi> std::fmt::Debug for SlackAdapter<A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlackAdapter")
            .field("partition", &self.partition)
            .finish_non_exhaustive()
    }
}

/// A Slack `ts` (`1792483200.000100`) as an instant.
pub fn ts_instant(ts: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let (seconds, fraction) = ts.split_once('.').unwrap_or((ts, "0"));
    let seconds: i64 = seconds.parse().ok()?;
    let digits: String = fraction.chars().take(6).collect();
    let micros: u32 = format!("{digits:0<6}").parse().ok()?;
    instant_of(seconds, micros)
}

/// The user ids a `mrkdwn` text mentions (`<@U…>`).
fn mentioned_users(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("<@") {
        let after = &rest[at + 2..];
        let end = after.find(['>', '|']).unwrap_or(after.len());
        let id = &after[..end];
        if !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric()) {
            out.push(id.to_string());
        }
        rest = &after[end.min(after.len())..];
    }
    out
}

/// System messages: membership, topic and naming changes.
const SYSTEM_SUBTYPES: &[&str] = &[
    "channel_join",
    "channel_leave",
    "channel_topic",
    "channel_purpose",
    "channel_name",
    "channel_archive",
    "channel_unarchive",
    "group_join",
    "group_leave",
    "group_topic",
    "group_purpose",
    "group_name",
];

impl<A: SlackApi> SlackAdapter<A> {
    /// Sign in (`auth.test`) and check the account against `expected` (the
    /// configured `account`, `<team id>.<user id>`).
    ///
    /// # Errors
    ///
    /// The platform's, or [`AdapterError::AccountMismatch`].
    pub async fn connect(api: A, expected: Option<&str>) -> Result<Self, AdapterError> {
        let identity = api.auth_test().await?;
        if identity.team_id.is_empty() || identity.user_id.is_empty() {
            return Err(AdapterError::malformed(
                PLATFORM,
                "auth.test named no team or user id",
            ));
        }
        let account_id = format!("{}.{}", identity.team_id, identity.user_id);
        if let Some(expected) = expected {
            if expected != account_id {
                return Err(AdapterError::AccountMismatch {
                    platform: PLATFORM,
                    expected: expected.to_string(),
                    actual: account_id,
                });
            }
        }
        let account = SyncAccount {
            platform: PLATFORM.to_string(),
            account_id,
            label: identity.team.clone(),
        };
        Ok(Self {
            partition: account.partition(),
            api,
            identity,
            account,
            names: NameCache::default(),
            max_messages_per_channel: MAX_MESSAGES_PER_CHANNEL,
        })
    }

    /// The same adapter with another per-channel bound (tests).
    pub fn with_max_messages_per_channel(mut self, max: usize) -> Self {
        self.max_messages_per_channel = max.max(1);
        self
    }

    /// The signed-in identity.
    pub fn identity(&self) -> &SlackIdentity {
        &self.identity
    }

    /// The API the adapter calls (a test reads a double's recorded calls).
    pub fn api(&self) -> &A {
        &self.api
    }

    async fn name_of(&self, user: &str) -> Result<Option<String>, AdapterError> {
        if let Some(known) = self.names.get(user) {
            return Ok(known);
        }
        let name = self.api.user(user).await?.and_then(|user| user.display());
        self.names.put(user, name.clone());
        Ok(name)
    }

    /// Every message of `channel` in this pass, roots and replies.
    async fn read_channel(
        &self,
        channel: &SlackChannel,
        oldest: Option<&str>,
    ) -> Result<Vec<SlackMessage>, AdapterError> {
        let mut messages = Vec::new();
        let mut cursor: Option<String> = None;
        'history: loop {
            let page = self.api.history(&channel.id, oldest, cursor.as_deref()).await?;
            for message in page.items {
                if messages.len() >= self.max_messages_per_channel {
                    break 'history;
                }
                messages.push(message);
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        let roots: Vec<String> = messages
            .iter()
            .filter(|m| m.reply_count.unwrap_or(0) > 0 && m.thread_ts.as_deref() == Some(&m.ts))
            .map(|m| m.ts.clone())
            .collect();
        let mut seen: BTreeSet<String> = messages.iter().map(|m| m.ts.clone()).collect();
        for root in roots {
            let mut cursor: Option<String> = None;
            loop {
                let page = self.api.replies(&channel.id, &root, cursor.as_deref()).await?;
                for reply in page.items {
                    if seen.insert(reply.ts.clone()) {
                        messages.push(reply);
                    }
                }
                match page.next_cursor {
                    Some(next) => cursor = Some(next),
                    None => break,
                }
            }
        }
        Ok(messages)
    }

    async fn draft(
        &self,
        message: SlackMessage,
        channels: &HashMap<String, String>,
    ) -> Result<Option<DraftMessage>, AdapterError> {
        let Some(at) = ts_instant(&message.ts) else {
            // A message without a readable time cannot be placed; Slack never
            // sends one, so it is skipped rather than failing the page.
            tracing::debug!(platform = PLATFORM, "skipping a message without a valid ts");
            return Ok(None);
        };
        for user in mentioned_users(&message.text) {
            self.name_of(&user).await?;
        }
        let author_name = match &message.user {
            Some(user) => self.name_of(user).await?,
            None => message.username.clone(),
        };
        let names = &self.names;
        let body = slack_to_markdown(&message.text, &|id| names.get(id).flatten(), &|id| {
            channels.get(id).cloned()
        });
        let role = if message.user.as_deref() == Some(self.identity.user_id.as_str()) {
            HistoryAuthorRole::SelfUser
        } else if message.bot_id.is_some()
            || message.subtype.as_deref() == Some("bot_message")
            || message.subtype.as_deref().is_some_and(|s| SYSTEM_SUBTYPES.contains(&s))
        {
            HistoryAuthorRole::Bot
        } else {
            HistoryAuthorRole::OtherHuman
        };
        let reply_of = message.thread_ts.clone().filter(|root| *root != message.ts);
        let mut attachments = Vec::new();
        for file in &message.files {
            let name = file.name.clone().or_else(|| file.title.clone()).unwrap_or_default();
            // A file's text is a best effort: a file deleted or restricted
            // since it was posted (a 403 or 404 from the file host), or one
            // whose body cannot be read, keeps its name without its text
            // rather than failing the page at it on every pass. Throttling
            // and transport failures still end the page, to be retried.
            let text = match self.api.file_text(file).await {
                Ok(text) => text,
                Err(
                    error @ (AdapterError::RateLimited { .. } | AdapterError::Transport { .. }),
                ) => return Err(error),
                Err(error) => {
                    tracing::warn!(
                        platform = PLATFORM,
                        file = %file.id,
                        kind = error.kind(),
                        "history adapter could not read a file's text"
                    );
                    None
                }
            };
            attachments.push(attachment(
                &name,
                file.mimetype.as_deref(),
                file.permalink.as_deref(),
                text,
            ));
        }
        Ok(Some(DraftMessage {
            id: message.ts.clone(),
            author_id: message
                .user
                .clone()
                .or(message.bot_id.clone())
                .unwrap_or_else(|| "unknown".to_string()),
            author_name,
            role,
            body,
            at,
            reply_to: reply_of.clone(),
            thread: reply_of,
            edited_at: message.edited.as_ref().and_then(|e| e.ts.as_deref()).and_then(ts_instant),
            reactions: message
                .reactions
                .iter()
                .map(|reaction| HistoryReaction {
                    label: format!(":{}:", reaction.name),
                    count: reaction.count,
                })
                .collect(),
            attachments,
        }))
    }

    async fn channel_title(&self, channel: &SlackChannel) -> Result<String, AdapterError> {
        if channel.is_im {
            let peer = match &channel.user {
                Some(user) => self.name_of(user).await?.unwrap_or_else(|| user.clone()),
                None => "someone".to_string(),
            };
            return Ok(format!("Direct message with {peer}"));
        }
        let name = channel.name.clone().unwrap_or_else(|| channel.id.clone());
        Ok(if channel.is_mpim {
            format!("Group message {name}")
        } else {
            format!("#{name}")
        })
    }

    async fn conversations_of(
        &self,
        channel: &SlackChannel,
        messages: Vec<SlackMessage>,
        channels: &HashMap<String, String>,
    ) -> Result<Vec<ConversationTranscript>, AdapterError> {
        let mut drafts = Vec::new();
        for message in messages {
            if let Some(draft) = self.draft(message, channels).await? {
                drafts.push(draft);
            }
        }
        let title = self.channel_title(channel).await?;
        let url = self
            .identity
            .url
            .as_deref()
            .map(|base| format!("{}/archives/{}", base.trim_end_matches('/'), channel.id));
        Ok(by_day(drafts)
            .into_iter()
            .map(|(day, messages)| {
                assemble(
                    MESSAGES_SOURCE,
                    &self.account,
                    ConversationHead {
                        platform_id: format!("{}/{day}", channel.id),
                        title: format!("{title} · {day}"),
                        unit: ConversationUnit::SlidingWindow,
                        url: url.clone(),
                        participants: Vec::new(),
                    },
                    &channel.id,
                    messages,
                )
            })
            .collect())
    }

    /// One page (see the module documentation).
    ///
    /// # Errors
    ///
    /// The API's, or a position this adapter did not write.
    pub async fn page(&self, position: Option<&str>) -> Result<AdapterPage, AdapterError> {
        let mut position: SlackPosition = decode_position(PLATFORM, position)?;
        let list = self.api.conversations(position.list_cursor.as_deref()).await?;
        let channels: HashMap<String, String> = list
            .items
            .iter()
            .filter_map(|c| c.name.clone().map(|name| (c.id.clone(), name)))
            .collect();
        let mut conversations = Vec::new();
        for channel in &list.items {
            let messages = self.read_channel(channel, position.oldest.as_deref()).await?;
            for message in &messages {
                let newer = match (&position.newest_seen, ts_instant(&message.ts)) {
                    (None, Some(_)) => true,
                    (Some(seen), Some(at)) => ts_instant(seen).is_none_or(|seen| at > seen),
                    _ => false,
                };
                if newer {
                    position.newest_seen = Some(message.ts.clone());
                }
            }
            conversations.extend(self.conversations_of(channel, messages, &channels).await?);
        }
        let complete = list.next_cursor.is_none();
        let next = if complete {
            // The final position starts the next, incremental pass.
            SlackPosition {
                list_cursor: None,
                oldest: position.newest_seen.clone().or(position.oldest.clone()),
                newest_seen: position.newest_seen.clone().or(position.oldest.clone()),
            }
        } else {
            SlackPosition {
                list_cursor: list.next_cursor,
                ..position
            }
        };
        Ok(AdapterPage {
            conversations,
            next_position: Some(encode_position(PLATFORM, &next)?),
            complete,
        })
    }
}

#[async_trait::async_trait]
impl<A: SlackApi> HistoryAdapter for SlackAdapter<A> {
    fn source(&self) -> &str {
        MESSAGES_SOURCE
    }

    fn partition(&self) -> Option<&str> {
        Some(&self.partition)
    }

    fn account(&self) -> Option<SyncAccount> {
        Some(self.account.clone())
    }

    async fn fetch_page(&self, position: Option<&str>) -> Result<AdapterPage, String> {
        self.page(position).await.map_err(AdapterError::into_seam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slack_timestamps_and_mentions_parse() {
        let at = ts_instant("1792483200.000100").expect("ts");
        assert_eq!(at.timestamp(), 1_792_483_200);
        assert_eq!(at.timestamp_subsec_micros(), 100);
        assert!(ts_instant("not-a-ts").is_none());
        assert_eq!(
            mentioned_users("hi <@U0ADA> and <@U0BEA|bea>, not <#C1> or <@bad id>"),
            ["U0ADA", "U0BEA"]
        );
    }
}
