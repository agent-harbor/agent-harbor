// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The deterministic IMAP double: scripted mailboxes of raw messages by UID,
//! with a settable `UIDVALIDITY`, every command recorded.

use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::email::MAX_MESSAGE_BYTES;
use crate::email::imap::{ImapApi, MailboxState};
use crate::error::AdapterError;

/// A command the adapter issued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImapCall {
    /// `EXAMINE`.
    Examine(String),
    /// `UID SEARCH UID <after+1>:*`.
    Search(u32),
    /// `UID FETCH <uids> (UID RFC822.SIZE)`.
    Sizes(Vec<u32>),
    /// `UID FETCH <uid>` of one message's body.
    Fetch(u32),
}

#[derive(Debug, Default)]
struct Mailbox {
    uid_validity: u32,
    messages: BTreeMap<u32, Vec<u8>>,
}

/// The double.
#[derive(Debug, Default)]
pub struct MockImapApi {
    mailboxes: Mutex<BTreeMap<String, Mailbox>>,
    selected: Mutex<Option<String>>,
    calls: Mutex<Vec<ImapCall>>,
}

impl MockImapApi {
    /// An empty server.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add message `uid` to `mailbox` (validity 1 unless set).
    pub fn with_message(self, mailbox: &str, uid: u32, raw: &str) -> Self {
        if let Ok(mut boxes) = self.mailboxes.lock() {
            let entry = boxes.entry(mailbox.to_string()).or_insert_with(|| Mailbox {
                uid_validity: 1,
                ..Mailbox::default()
            });
            entry.messages.insert(uid, raw.as_bytes().to_vec());
        }
        self
    }

    /// Reassign a mailbox's UIDs: a new `UIDVALIDITY`.
    pub fn set_uid_validity(&self, mailbox: &str, validity: u32) {
        if let Ok(mut boxes) = self.mailboxes.lock() {
            boxes.entry(mailbox.to_string()).or_default().uid_validity = validity;
        }
    }

    /// The commands so far.
    pub fn calls(&self) -> Vec<ImapCall> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }

    fn record(&self, call: ImapCall) {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(call);
        }
    }

    fn with_selected<T>(&self, run: impl FnOnce(&Mailbox) -> T) -> Result<T, AdapterError> {
        let selected = self.selected.lock().ok().and_then(|s| s.clone()).ok_or_else(|| {
            AdapterError::Status {
                platform: "imap",
                status: "BAD".to_string(),
                detail: "no mailbox selected".to_string(),
            }
        })?;
        let boxes = self
            .mailboxes
            .lock()
            .map_err(|_| AdapterError::Config("the IMAP double's lock is poisoned".to_string()))?;
        let empty = Mailbox::default();
        Ok(run(boxes.get(&selected).unwrap_or(&empty)))
    }
}

#[async_trait::async_trait]
impl ImapApi for MockImapApi {
    async fn examine(&self, mailbox: &str) -> Result<MailboxState, AdapterError> {
        self.record(ImapCall::Examine(mailbox.to_string()));
        if let Ok(mut selected) = self.selected.lock() {
            *selected = Some(mailbox.to_string());
        }
        self.with_selected(|m| MailboxState {
            uid_validity: m.uid_validity,
            exists: u32::try_from(m.messages.len()).unwrap_or(u32::MAX),
        })
    }

    async fn uids_after(&self, after: u32) -> Result<Vec<u32>, AdapterError> {
        self.record(ImapCall::Search(after));
        self.with_selected(|m| m.messages.keys().copied().filter(|uid| *uid > after).collect())
    }

    async fn sizes(&self, uids: &[u32]) -> Result<BTreeMap<u32, u32>, AdapterError> {
        self.record(ImapCall::Sizes(uids.to_vec()));
        self.with_selected(|m| {
            uids.iter()
                .filter_map(|uid| {
                    let raw = m.messages.get(uid)?;
                    Some((*uid, u32::try_from(raw.len()).unwrap_or(u32::MAX)))
                })
                .collect()
        })
    }

    async fn fetch(&self, uid: u32, _size: u32) -> Result<Option<Vec<u8>>, AdapterError> {
        self.record(ImapCall::Fetch(uid));
        // As a server answers `BODY.PEEK[]<0.N>`: at most the bound.
        self.with_selected(|m| {
            m.messages.get(&uid).map(|raw| raw[..raw.len().min(MAX_MESSAGE_BYTES)].to_vec())
        })
    }
}
