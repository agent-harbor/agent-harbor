// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The deterministic Microsoft Graph mail double: a scripted mailbox of MIME
//! messages, listed a fixed number per page, every call recorded.

use std::sync::Mutex;

use chrono::{DateTime, Utc};

use crate::email::outlook::{OutlookApi, OutlookMessageRef, OutlookPage, OutlookUser};
use crate::error::AdapterError;

/// A call the adapter made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutlookCall {
    /// `GET /me`.
    Me,
    /// A message listing.
    Messages {
        /// `receivedDateTime gt`.
        after: Option<DateTime<Utc>>,
        /// The next link.
        next_link: Option<String>,
    },
    /// `GET /me/messages/{id}/$value`.
    Mime(String),
}

/// The double.
#[derive(Debug, Default)]
pub struct MockOutlookApi {
    user: Option<OutlookUser>,
    /// (message, MIME), oldest first.
    messages: Vec<(OutlookMessageRef, Vec<u8>)>,
    per_page: usize,
    calls: Mutex<Vec<OutlookCall>>,
}

impl MockOutlookApi {
    /// The mailbox of user `id` at `address`.
    pub fn new(id: &str, address: &str) -> Self {
        Self {
            user: Some(OutlookUser {
                id: id.to_string(),
                mail: Some(address.to_string()),
                user_principal_name: None,
            }),
            per_page: 1,
            ..Self::default()
        }
    }

    /// Add message `id` of `conversation`, received at `received`.
    pub fn with_message(
        mut self,
        id: &str,
        conversation: &str,
        received: DateTime<Utc>,
        mime: &str,
    ) -> Self {
        self.messages.push((
            OutlookMessageRef {
                id: id.to_string(),
                conversation_id: Some(conversation.to_string()),
                received: Some(received),
            },
            mime.as_bytes().to_vec(),
        ));
        self.messages.sort_by_key(|(m, _)| m.received);
        self
    }

    /// Messages per page.
    pub fn with_per_page(mut self, per_page: usize) -> Self {
        self.per_page = per_page.max(1);
        self
    }

    /// The calls so far.
    pub fn calls(&self) -> Vec<OutlookCall> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }

    fn record(&self, call: OutlookCall) {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(call);
        }
    }
}

#[async_trait::async_trait]
impl OutlookApi for MockOutlookApi {
    async fn me(&self) -> Result<OutlookUser, AdapterError> {
        self.record(OutlookCall::Me);
        self.user.clone().ok_or_else(|| AdapterError::Auth {
            platform: "outlook",
            detail: "401 InvalidAuthenticationToken".to_string(),
        })
    }

    async fn messages(
        &self,
        after: Option<DateTime<Utc>>,
        next_link: Option<&str>,
    ) -> Result<OutlookPage, AdapterError> {
        self.record(OutlookCall::Messages {
            after,
            next_link: next_link.map(str::to_string),
        });
        let (after, start) = match next_link {
            Some(link) => {
                let mut parts = link.rsplit('/');
                let start: usize = parts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
                let after = parts
                    .next()
                    .filter(|a| *a != "none")
                    .and_then(|a| a.parse::<i64>().ok())
                    .and_then(|s| DateTime::<Utc>::from_timestamp(s, 0));
                (after, start)
            }
            None => (after, 0),
        };
        let matching: Vec<&(OutlookMessageRef, Vec<u8>)> = self
            .messages
            .iter()
            .filter(|(m, _)| after.is_none_or(|after| m.received.is_some_and(|r| r > after)))
            .collect();
        let end = (start + self.per_page).min(matching.len());
        let after_key = after.map_or_else(|| "none".to_string(), |a| a.timestamp().to_string());
        Ok(OutlookPage {
            messages: matching
                .get(start..end)
                .map(|page| page.iter().map(|(m, _)| m.clone()).collect())
                .unwrap_or_default(),
            next_link: (end < matching.len())
                .then(|| format!("https://graph.invalid/next/{after_key}/{end}")),
        })
    }

    async fn mime(&self, id: &str) -> Result<Vec<u8>, AdapterError> {
        self.record(OutlookCall::Mime(id.to_string()));
        self.messages
            .iter()
            .find(|(m, _)| m.id == id)
            .map(|(_, mime)| mime.clone())
            .ok_or_else(|| AdapterError::Status {
                platform: "outlook",
                status: "404".to_string(),
                detail: "ErrorItemNotFound".to_string(),
            })
    }
}
