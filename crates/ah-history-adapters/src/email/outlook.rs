// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Outlook and Microsoft 365 mail through Microsoft Graph
//! (<https://learn.microsoft.com/en-us/graph/api/resources/mail-api-overview>),
//! into the `email` source.
//!
//! The adapter reads the signed-in user (`GET /me`), lists the mailbox's
//! messages oldest first (`GET /me/messages?$select=id,conversationId,
//! receivedDateTime&$orderby=receivedDateTime asc`, paged by the
//! `@odata.nextLink` Graph returns, which is followed only on the API's
//! host), and reads each message whole as MIME (`GET
//! /me/messages/{id}/$value`), which [`super::parse_mail`] parses like any
//! other mail. Graph's `conversationId` is the conversation's.
//!
//! **Credential.** An access token with the `Mail.Read` delegated
//! permission, or a refresh-token JSON object exchanged at the Microsoft
//! identity platform's token endpoint
//! (`https://login.microsoftonline.com/common/oauth2/v2.0/token`, or the
//! object's `token_uri`; [`crate::oauth`]).
//!
//! **Position.** The next link, and the newest `receivedDateTime` seen; the
//! next pass lists only messages received after it (`$filter`).
//!
//! **Account.** The partition is `outlook:<user id>` (Graph's stable id of
//! the user), labelled with the user's address.

use std::sync::Arc;

use ah_domain_types::conversation::EMAIL_SOURCE;
use ah_local_db::history::{AdapterPage, HistoryAdapter, SyncAccount};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{ParsedMail, parse_mail, readable, threads_of};
use crate::error::AdapterError;
use crate::http::{ApiClient, Secret, Sleeper};
use crate::model::{decode_position, encode_position};

/// The platform name.
pub const PLATFORM: &str = "outlook";
/// The Microsoft identity platform's token endpoint for any tenant.
pub const MICROSOFT_TOKEN_URI: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/token";
/// Messages per page.
pub const MESSAGES_PER_PAGE: u32 = 50;

/// The signed-in user.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct OutlookUser {
    /// Graph's id of the user.
    pub id: String,
    /// The primary address.
    #[serde(default)]
    pub mail: Option<String>,
    /// The sign-in name.
    #[serde(default, rename = "userPrincipalName")]
    pub user_principal_name: Option<String>,
}

/// A message of the listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlookMessageRef {
    /// Its id.
    pub id: String,
    /// Its conversation.
    #[serde(default, rename = "conversationId")]
    pub conversation_id: Option<String>,
    /// When it was received.
    #[serde(default, rename = "receivedDateTime")]
    pub received: Option<DateTime<Utc>>,
}

/// A page of the listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlookPage {
    /// The messages.
    pub messages: Vec<OutlookMessageRef>,
    /// The next page (`@odata.nextLink`).
    pub next_link: Option<String>,
}

/// The Graph calls the adapter makes.
#[async_trait::async_trait]
pub trait OutlookApi: Send + Sync {
    /// `GET /me`.
    async fn me(&self) -> Result<OutlookUser, AdapterError>;
    /// The first page of messages received after `after`, or the page at
    /// `next_link`.
    async fn messages(
        &self,
        after: Option<DateTime<Utc>>,
        next_link: Option<&str>,
    ) -> Result<OutlookPage, AdapterError>;
    /// `GET /me/messages/{id}/$value`: the message's MIME.
    async fn mime(&self, id: &str) -> Result<Vec<u8>, AdapterError>;
}

/// Graph over HTTP.
#[derive(Debug)]
pub struct RealOutlookApi {
    client: ApiClient,
}

impl RealOutlookApi {
    /// A client of `api_base` (`https://graph.microsoft.com/v1.0`) with an
    /// access token.
    ///
    /// # Errors
    ///
    /// When the client cannot be built.
    pub fn new(
        api_base: &str,
        access_token: Secret,
        sleeper: Arc<dyn Sleeper>,
    ) -> Result<Self, AdapterError> {
        Ok(Self {
            client: ApiClient::new(PLATFORM, api_base, Some(access_token), sleeper)?,
        })
    }
}

/// An access token for `secret` ([`crate::oauth`]), exchanged at the
/// Microsoft identity platform by default.
///
/// # Errors
///
/// As [`crate::oauth::access_token`].
pub async fn access_token(
    secret: Secret,
    sleeper: Arc<dyn Sleeper>,
) -> Result<Secret, AdapterError> {
    crate::oauth::access_token(PLATFORM, secret, MICROSOFT_TOKEN_URI, sleeper).await
}

#[async_trait::async_trait]
impl OutlookApi for RealOutlookApi {
    async fn me(&self) -> Result<OutlookUser, AdapterError> {
        self.client
            .get("me", &[("$select", "id,mail,userPrincipalName")])
            .await?
            .json(PLATFORM)
    }

    async fn messages(
        &self,
        after: Option<DateTime<Utc>>,
        next_link: Option<&str>,
    ) -> Result<OutlookPage, AdapterError> {
        #[derive(Deserialize)]
        struct Listing {
            #[serde(default)]
            value: Vec<OutlookMessageRef>,
            #[serde(default, rename = "@odata.nextLink")]
            next_link: Option<String>,
        }
        let response = match next_link {
            Some(link) => {
                let url = url::Url::parse(link)
                    .map_err(|error| AdapterError::malformed(PLATFORM, error))?;
                self.client.get_url(&url).await?
            }
            None => {
                let top = MESSAGES_PER_PAGE.to_string();
                let filter = after.map(|at| {
                    format!(
                        "receivedDateTime gt {}",
                        at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                    )
                });
                let mut query = vec![
                    ("$select", "id,conversationId,receivedDateTime"),
                    ("$orderby", "receivedDateTime asc"),
                    ("$top", top.as_str()),
                ];
                if let Some(filter) = filter.as_deref() {
                    query.push(("$filter", filter));
                }
                self.client.get("me/messages", &query).await?
            }
        };
        let listing: Listing = response.json(PLATFORM)?;
        Ok(OutlookPage {
            messages: listing.value,
            next_link: listing.next_link.filter(|l| !l.is_empty()),
        })
    }

    async fn mime(&self, id: &str) -> Result<Vec<u8>, AdapterError> {
        let mut url = self.client.url("me/messages", &[])?;
        url.path_segments_mut()
            .map_err(|()| AdapterError::Config("the Graph base cannot take a path".to_string()))?
            .push(id)
            .push("$value");
        Ok(self.client.get_url(&url).await?.body)
    }
}

/// Where an Outlook sync stands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutlookPosition {
    /// The next page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_link: Option<String>,
    /// List only messages received after this, in this pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<DateTime<Utc>>,
    /// The newest receipt seen in this pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest_seen: Option<DateTime<Utc>>,
}

/// The Outlook history adapter.
pub struct OutlookAdapter<A: OutlookApi> {
    api: A,
    address: Option<String>,
    account: SyncAccount,
    partition: String,
}

impl<A: OutlookApi> std::fmt::Debug for OutlookAdapter<A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutlookAdapter")
            .field("partition", &self.partition)
            .finish_non_exhaustive()
    }
}

impl<A: OutlookApi> OutlookAdapter<A> {
    /// Read the user and check its id (or address) against `expected`.
    ///
    /// # Errors
    ///
    /// The API's, or [`AdapterError::AccountMismatch`].
    pub async fn connect(api: A, expected: Option<&str>) -> Result<Self, AdapterError> {
        let user = api.me().await?;
        if user.id.is_empty() || user.id.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(AdapterError::malformed(PLATFORM, "/me named no usable id"));
        }
        let address = user
            .mail
            .clone()
            .or(user.user_principal_name.clone())
            .map(|a| a.trim().to_ascii_lowercase())
            .filter(|a| !a.is_empty());
        if let Some(expected) = expected {
            let matches = expected.eq_ignore_ascii_case(&user.id)
                || address.as_deref().is_some_and(|a| expected.eq_ignore_ascii_case(a));
            if !matches {
                return Err(AdapterError::AccountMismatch {
                    platform: PLATFORM,
                    expected: expected.to_string(),
                    actual: user.id,
                });
            }
        }
        let account = SyncAccount {
            platform: PLATFORM.to_string(),
            account_id: user.id.clone(),
            label: address.clone(),
        };
        Ok(Self {
            partition: account.partition(),
            api,
            address,
            account,
        })
    }

    /// The API the adapter calls (a test reads a double's recorded calls).
    pub fn api(&self) -> &A {
        &self.api
    }

    /// One page (see the module documentation).
    ///
    /// # Errors
    ///
    /// The API's, a malformed message, or a foreign position.
    pub async fn page(&self, position: Option<&str>) -> Result<AdapterPage, AdapterError> {
        let mut position: OutlookPosition = decode_position(PLATFORM, position)?;
        let listing = self.api.messages(position.after, position.next_link.as_deref()).await?;
        let mut mails: Vec<(String, ParsedMail)> = Vec::new();
        for message in &listing.messages {
            // Graph's receive time marks the pass even for a message that is
            // then skipped as unreadable, so the next pass does not list it
            // again.
            if let Some(received) = message.received {
                if position.newest_seen.is_none_or(|newest| received > newest) {
                    position.newest_seen = Some(received);
                }
            }
            let parsed = match self.api.mime(&message.id).await {
                Ok(raw) => parse_mail(PLATFORM, &raw, &message.id, message.received),
                Err(error) => Err(error),
            };
            let Some(mail) = readable(PLATFORM, &message.id, parsed)? else {
                continue;
            };
            let key = message.conversation_id.clone().unwrap_or_else(|| mail.thread.clone());
            mails.push((key, mail));
        }
        let conversations = threads_of(&self.account, self.address.as_deref(), mails, &|_| None);
        let complete = listing.next_link.is_none();
        let next = if complete {
            let mark = position.newest_seen.or(position.after);
            OutlookPosition {
                next_link: None,
                after: mark,
                newest_seen: mark,
            }
        } else {
            OutlookPosition {
                next_link: listing.next_link,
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
impl<A: OutlookApi> HistoryAdapter for OutlookAdapter<A> {
    fn source(&self) -> &str {
        EMAIL_SOURCE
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
