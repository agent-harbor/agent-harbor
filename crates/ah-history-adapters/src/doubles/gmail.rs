// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The deterministic Gmail double: a scripted mailbox of threads of raw
//! messages, listed a fixed number of threads per page, every call recorded.

use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::email::gmail::{GmailApi, GmailMessageRef, GmailThreadPage};
use crate::error::AdapterError;

/// A call the adapter made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GmailCall {
    /// `users.getProfile`.
    Profile,
    /// `users.threads.list`.
    Threads {
        /// The page token.
        page_token: Option<String>,
        /// The query.
        query: Option<String>,
    },
    /// `users.threads.get`.
    Thread(String),
    /// `users.messages.get`.
    Message(String),
}

/// The double.
#[derive(Debug, Default)]
pub struct MockGmailApi {
    address: String,
    /// Thread id → (message id, Unix time, raw message), in list order.
    threads: BTreeMap<String, Vec<(String, i64, Vec<u8>)>>,
    per_page: usize,
    calls: Mutex<Vec<GmailCall>>,
    fail_auth: bool,
}

impl MockGmailApi {
    /// The mailbox of `address`.
    pub fn new(address: &str) -> Self {
        Self {
            address: address.to_string(),
            per_page: 1,
            ..Self::default()
        }
    }

    /// Add message `id` sent at `at` (Unix seconds) to `thread`.
    pub fn with_message(mut self, thread: &str, id: &str, at: i64, raw: &str) -> Self {
        self.threads.entry(thread.to_string()).or_default().push((
            id.to_string(),
            at,
            raw.as_bytes().to_vec(),
        ));
        self
    }

    /// Threads per page.
    pub fn with_per_page(mut self, per_page: usize) -> Self {
        self.per_page = per_page.max(1);
        self
    }

    /// Refuse the credential, as an expired token is refused.
    pub fn refusing_credentials(mut self) -> Self {
        self.fail_auth = true;
        self
    }

    /// The calls so far.
    pub fn calls(&self) -> Vec<GmailCall> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }

    fn record(&self, call: GmailCall) -> Result<(), AdapterError> {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(call);
        }
        if self.fail_auth {
            return Err(AdapterError::Auth {
                platform: "gmail",
                detail: "401 Request had invalid authentication credentials".to_string(),
            });
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl GmailApi for MockGmailApi {
    async fn profile_address(&self) -> Result<String, AdapterError> {
        self.record(GmailCall::Profile)?;
        Ok(self.address.clone())
    }

    async fn threads(
        &self,
        page_token: Option<&str>,
        query: Option<&str>,
    ) -> Result<GmailThreadPage, AdapterError> {
        self.record(GmailCall::Threads {
            page_token: page_token.map(str::to_string),
            query: query.map(str::to_string),
        })?;
        let after =
            query.and_then(|q| q.strip_prefix("after:")).and_then(|n| n.parse::<i64>().ok());
        let matching: Vec<String> = self
            .threads
            .iter()
            .filter(|(_, messages)| after.is_none_or(|after| messages.iter().any(|m| m.1 > after)))
            .map(|(id, _)| id.clone())
            .collect();
        let start: usize = page_token.and_then(|t| t.parse().ok()).unwrap_or(0);
        let end = (start + self.per_page).min(matching.len());
        Ok(GmailThreadPage {
            threads: matching.get(start..end).map(<[String]>::to_vec).unwrap_or_default(),
            next_page_token: (end < matching.len()).then(|| end.to_string()),
        })
    }

    async fn thread_messages(&self, thread: &str) -> Result<Vec<GmailMessageRef>, AdapterError> {
        self.record(GmailCall::Thread(thread.to_string()))?;
        Ok(self
            .threads
            .get(thread)
            .map(|messages| {
                messages
                    .iter()
                    .map(|(id, at, _)| GmailMessageRef {
                        id: id.clone(),
                        internal_date: Some((at * 1000).to_string()),
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn raw_message(&self, id: &str) -> Result<Vec<u8>, AdapterError> {
        self.record(GmailCall::Message(id.to_string()))?;
        self.threads
            .values()
            .flatten()
            .find(|(message, _, _)| message == id)
            .map(|(_, _, raw)| raw.clone())
            .ok_or_else(|| AdapterError::Status {
                platform: "gmail",
                status: "404".to_string(),
                detail: "Requested entity was not found.".to_string(),
            })
    }
}
