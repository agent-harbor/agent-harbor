// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Gmail through its REST API (<https://developers.google.com/gmail/api/reference/rest>),
//! into the `email` source.
//!
//! The adapter lists the mailbox's threads (`users.threads.list`, paged by
//! `pageToken`), lists each thread's messages (`users.threads.get`,
//! `format=minimal`), and reads each message whole (`users.messages.get`,
//! `format=raw`, base64url RFC 5322), which [`super::parse_mail`] parses like
//! any other mail. Gmail's own thread id is the conversation's.
//!
//! **Credential.** The vault credential is either an OAuth 2.0 access token
//! (scope `https://www.googleapis.com/auth/gmail.readonly`), or a JSON
//! object `{"client_id", "client_secret", "refresh_token"[, "token_uri"]}`,
//! which the adapter exchanges for an access token at the token endpoint
//! (RFC 6749 § 6; Google's is `https://oauth2.googleapis.com/token`). The
//! endpoint must be https, or a loopback host.
//!
//! **Position.** A page is one page of the thread list. When the list ends,
//! the final position names the newest receive time seen (Gmail's `internalDate`,
//! never a message's own `Date` header, which its sender writes), and the next pass
//! lists only threads with a message after it (`q=after:<unix time>`),
//! reading each such thread whole (the store merges it).
//!
//! **Account.** The partition is `gmail:<address>`, the profile's
//! `emailAddress`.

use std::sync::Arc;

use ah_domain_types::conversation::EMAIL_SOURCE;
use ah_local_db::history::{AdapterPage, HistoryAdapter, SyncAccount};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use super::{ParsedMail, parse_mail, readable, threads_of};
use crate::error::AdapterError;
use crate::http::{ApiClient, Secret, Sleeper};
use crate::model::{decode_position, encode_position, instant_of};

/// The platform name.
pub const PLATFORM: &str = "gmail";
/// Google's OAuth 2.0 token endpoint.
pub const GOOGLE_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
/// Threads per page.
pub const THREADS_PER_PAGE: u32 = 25;

/// A message of a thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GmailMessageRef {
    /// Its id.
    pub id: String,
    /// When Gmail received it (Unix milliseconds, as text).
    #[serde(default, rename = "internalDate")]
    pub internal_date: Option<String>,
}

/// A page of the thread list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GmailThreadPage {
    /// The thread ids.
    pub threads: Vec<String>,
    /// The next page's token.
    pub next_page_token: Option<String>,
}

/// The Gmail API calls the adapter makes.
#[async_trait::async_trait]
pub trait GmailApi: Send + Sync {
    /// `users.getProfile`: the mailbox's address.
    async fn profile_address(&self) -> Result<String, AdapterError>;
    /// `users.threads.list`.
    async fn threads(
        &self,
        page_token: Option<&str>,
        query: Option<&str>,
    ) -> Result<GmailThreadPage, AdapterError>;
    /// `users.threads.get` (`format=minimal`): the thread's messages.
    async fn thread_messages(&self, thread: &str) -> Result<Vec<GmailMessageRef>, AdapterError>;
    /// `users.messages.get` (`format=raw`): the message's RFC 5322 bytes.
    async fn raw_message(&self, id: &str) -> Result<Vec<u8>, AdapterError>;
}

/// The Gmail API over HTTP.
#[derive(Debug)]
pub struct RealGmailApi {
    client: ApiClient,
}

/// An access token for `secret` (see the module documentation and
/// [`crate::oauth`]), exchanged at Google's token endpoint by default.
///
/// # Errors
///
/// As [`crate::oauth::access_token`].
pub async fn access_token(
    secret: Secret,
    sleeper: Arc<dyn Sleeper>,
) -> Result<Secret, AdapterError> {
    crate::oauth::access_token(PLATFORM, secret, GOOGLE_TOKEN_URI, sleeper).await
}

impl RealGmailApi {
    /// A client of `api_base` (`https://gmail.googleapis.com`) with an access
    /// token.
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

/// A path segment of a Gmail id: ids are URL-safe already, anything else is
/// refused rather than escaped into another path.
fn id_segment(id: &str) -> Result<&str, AdapterError> {
    if !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        Ok(id)
    } else {
        Err(AdapterError::malformed(
            PLATFORM,
            "a Gmail id is not URL-safe",
        ))
    }
}

#[async_trait::async_trait]
impl GmailApi for RealGmailApi {
    async fn profile_address(&self) -> Result<String, AdapterError> {
        #[derive(Deserialize)]
        struct Profile {
            #[serde(rename = "emailAddress")]
            email_address: String,
        }
        let profile: Profile =
            self.client.get("gmail/v1/users/me/profile", &[]).await?.json(PLATFORM)?;
        Ok(profile.email_address.trim().to_ascii_lowercase())
    }

    async fn threads(
        &self,
        page_token: Option<&str>,
        query: Option<&str>,
    ) -> Result<GmailThreadPage, AdapterError> {
        #[derive(Deserialize)]
        struct Thread {
            id: String,
        }
        #[derive(Deserialize)]
        struct List {
            #[serde(default)]
            threads: Vec<Thread>,
            #[serde(default, rename = "nextPageToken")]
            next_page_token: Option<String>,
        }
        let per_page = THREADS_PER_PAGE.to_string();
        let mut params = vec![("maxResults", per_page.as_str())];
        if let Some(token) = page_token {
            params.push(("pageToken", token));
        }
        if let Some(query) = query {
            params.push(("q", query));
        }
        let list: List =
            self.client.get("gmail/v1/users/me/threads", &params).await?.json(PLATFORM)?;
        Ok(GmailThreadPage {
            threads: list.threads.into_iter().map(|t| t.id).collect(),
            next_page_token: list.next_page_token.filter(|t| !t.is_empty()),
        })
    }

    async fn thread_messages(&self, thread: &str) -> Result<Vec<GmailMessageRef>, AdapterError> {
        #[derive(Deserialize)]
        struct Thread {
            #[serde(default)]
            messages: Vec<GmailMessageRef>,
        }
        let path = format!("gmail/v1/users/me/threads/{}", id_segment(thread)?);
        let thread: Thread =
            self.client.get(&path, &[("format", "minimal")]).await?.json(PLATFORM)?;
        Ok(thread.messages)
    }

    async fn raw_message(&self, id: &str) -> Result<Vec<u8>, AdapterError> {
        #[derive(Deserialize)]
        struct Raw {
            raw: String,
        }
        let path = format!("gmail/v1/users/me/messages/{}", id_segment(id)?);
        let raw: Raw = self.client.get(&path, &[("format", "raw")]).await?.json(PLATFORM)?;
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(raw.raw.trim_end_matches('=').as_bytes())
            .map_err(|error| AdapterError::malformed(PLATFORM, error))
    }
}

/// Where a Gmail sync stands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GmailPosition {
    /// The next page of the thread list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_token: Option<String>,
    /// List only threads with a message after this Unix time, in this pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<i64>,
    /// The newest message time seen in this pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest_seen: Option<i64>,
}

/// The Gmail history adapter.
pub struct GmailAdapter<A: GmailApi> {
    api: A,
    address: String,
    account: SyncAccount,
    partition: String,
}

impl<A: GmailApi> std::fmt::Debug for GmailAdapter<A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GmailAdapter")
            .field("partition", &self.partition)
            .finish_non_exhaustive()
    }
}

impl<A: GmailApi> GmailAdapter<A> {
    /// Read the profile and check its address against `expected`.
    ///
    /// # Errors
    ///
    /// The API's, or [`AdapterError::AccountMismatch`].
    pub async fn connect(api: A, expected: Option<&str>) -> Result<Self, AdapterError> {
        let address = api.profile_address().await?;
        if address.is_empty() {
            return Err(AdapterError::malformed(
                PLATFORM,
                "the profile has no address",
            ));
        }
        if let Some(expected) = expected {
            if !expected.eq_ignore_ascii_case(&address) {
                return Err(AdapterError::AccountMismatch {
                    platform: PLATFORM,
                    expected: expected.to_string(),
                    actual: address,
                });
            }
        }
        let account = SyncAccount {
            platform: PLATFORM.to_string(),
            account_id: address.clone(),
            label: Some(address.clone()),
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
        let mut position: GmailPosition = decode_position(PLATFORM, position)?;
        let query = position.after.map(|after| format!("after:{after}"));
        let list = self.api.threads(position.page_token.as_deref(), query.as_deref()).await?;
        let mut mails: Vec<(String, ParsedMail)> = Vec::new();
        for thread in &list.threads {
            for message in self.api.thread_messages(thread).await? {
                let received = message
                    .internal_date
                    .as_deref()
                    .and_then(|ms| ms.parse::<i64>().ok())
                    .and_then(|ms| instant_of(ms.div_euclid(1000), 0));
                let parsed = match self.api.raw_message(&message.id).await {
                    Ok(raw) => parse_mail(PLATFORM, &raw, &message.id, received),
                    Err(error) => Err(error),
                };
                let Some(mail) = readable(PLATFORM, &message.id, parsed)? else {
                    continue;
                };
                // The incremental mark is Gmail's own receive time
                // (`internalDate`, which `after:` compares), never the
                // message's `Date` header: the sender writes that, and a date
                // in the future would make every later pass ask only for mail
                // after it. Never later than now, whatever the server says.
                let seen = received.unwrap_or(mail.at).min(chrono::Utc::now()).timestamp();
                if position.newest_seen.is_none_or(|newest| seen > newest) {
                    position.newest_seen = Some(seen);
                }
                mails.push((thread.clone(), mail));
            }
        }
        let conversations = threads_of(&self.account, Some(&self.address), mails, &|thread| {
            Some(format!("https://mail.google.com/mail/u/0/#all/{thread}"))
        });
        let complete = list.next_page_token.is_none();
        let next = if complete {
            let mark = position.newest_seen.or(position.after);
            GmailPosition {
                page_token: None,
                after: mark,
                newest_seen: mark,
            }
        } else {
            GmailPosition {
                page_token: list.next_page_token,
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
impl<A: GmailApi> HistoryAdapter for GmailAdapter<A> {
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
