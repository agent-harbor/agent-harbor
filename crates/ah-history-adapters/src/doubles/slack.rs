// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The deterministic Slack double: scripted conversations, histories,
//! threads, users and files, served a fixed page size at a time, with every
//! call recorded and failures injectable (the recording-proxy contract of
//! `specs/External-Conversation-Routing.md` § "Adapter Mock impl contract").

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use crate::error::AdapterError;
use crate::slack::{
    SlackApi, SlackChannel, SlackFile, SlackIdentity, SlackMessage, SlackPage, SlackUser,
};

/// A call the adapter made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlackCall {
    /// `auth.test`.
    AuthTest,
    /// `users.conversations` from `cursor`.
    Conversations {
        /// The cursor.
        cursor: Option<String>,
    },
    /// `conversations.history`.
    History {
        /// The channel.
        channel: String,
        /// `oldest`.
        oldest: Option<String>,
        /// The cursor.
        cursor: Option<String>,
    },
    /// `conversations.replies`.
    Replies {
        /// The channel.
        channel: String,
        /// The root.
        ts: String,
    },
    /// `users.info`.
    User {
        /// The user.
        id: String,
    },
    /// A file's text.
    FileText {
        /// The file.
        id: String,
    },
}

/// Which call a scripted failure replaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlackCallKind {
    /// `auth.test`.
    AuthTest,
    /// `users.conversations`.
    Conversations,
    /// `conversations.history`.
    History,
    /// `conversations.replies`.
    Replies,
    /// `users.info`.
    User,
    /// A file's text.
    FileText,
}

/// The double.
#[derive(Debug, Default)]
pub struct MockSlackApi {
    identity: SlackIdentity,
    /// `users.conversations`, one entry per page.
    channel_pages: Vec<Vec<SlackChannel>>,
    /// Each channel's messages, newest first as Slack lists them.
    history: HashMap<String, Vec<SlackMessage>>,
    /// Each thread's messages, root first.
    replies: HashMap<(String, String), Vec<SlackMessage>>,
    users: HashMap<String, SlackUser>,
    file_texts: HashMap<String, String>,
    page_size: usize,
    calls: Mutex<Vec<SlackCall>>,
    failures: Mutex<VecDeque<(SlackCallKind, AdapterError)>>,
}

impl MockSlackApi {
    /// A workspace `team` where the user is `user`.
    pub fn new(team: &str, user: &str) -> Self {
        Self {
            identity: SlackIdentity {
                team_id: team.to_string(),
                user_id: user.to_string(),
                team: Some("Fixture Workspace".to_string()),
                user: Some("fixture.self".to_string()),
                url: Some("https://fixture.slack.invalid/".to_string()),
            },
            page_size: 2,
            ..Self::default()
        }
    }

    /// The same double serving `size` messages per history page.
    pub fn with_page_size(mut self, size: usize) -> Self {
        self.page_size = size.max(1);
        self
    }

    /// Add a page of `users.conversations`.
    pub fn with_channel_page(mut self, channels: Vec<SlackChannel>) -> Self {
        self.channel_pages.push(channels);
        self
    }

    /// Set a channel's messages (any order; served newest first).
    pub fn with_history(mut self, channel: &str, mut messages: Vec<SlackMessage>) -> Self {
        messages.sort_by(|a, b| b.ts.cmp(&a.ts));
        self.history.insert(channel.to_string(), messages);
        self
    }

    /// Set a thread's messages (root first).
    pub fn with_thread(mut self, channel: &str, root: &str, messages: Vec<SlackMessage>) -> Self {
        self.replies.insert((channel.to_string(), root.to_string()), messages);
        self
    }

    /// Add a user.
    pub fn with_user(mut self, user: SlackUser) -> Self {
        self.users.insert(user.id.clone(), user);
        self
    }

    /// Give file `id` its text.
    pub fn with_file_text(mut self, id: &str, text: &str) -> Self {
        self.file_texts.insert(id.to_string(), text.to_string());
        self
    }

    /// Make the next call of `kind` fail with `error`.
    pub fn fail_next(&self, kind: SlackCallKind, error: AdapterError) {
        if let Ok(mut failures) = self.failures.lock() {
            failures.push_back((kind, error));
        }
    }

    /// The calls so far.
    pub fn calls(&self) -> Vec<SlackCall> {
        self.calls.lock().map(|calls| calls.clone()).unwrap_or_default()
    }

    fn record(&self, call: SlackCall, kind: SlackCallKind) -> Result<(), AdapterError> {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(call);
        }
        let mut failures = self
            .failures
            .lock()
            .map_err(|_| AdapterError::Config("the Slack double's lock is poisoned".to_string()))?;
        if let Some(index) = failures.iter().position(|(k, _)| *k == kind) {
            if let Some((_, error)) = failures.remove(index) {
                return Err(error);
            }
        }
        Ok(())
    }

    fn paged<T: Clone>(
        &self,
        items: &[T],
        cursor: Option<&str>,
    ) -> Result<SlackPage<T>, AdapterError> {
        let start: usize = match cursor {
            None => 0,
            Some(cursor) => {
                cursor.strip_prefix("page-").and_then(|n| n.parse().ok()).ok_or_else(|| {
                    AdapterError::Status {
                        platform: "slack",
                        status: "error".to_string(),
                        detail: "invalid_cursor".to_string(),
                    }
                })?
            }
        };
        let end = (start + self.page_size).min(items.len());
        Ok(SlackPage {
            items: items.get(start..end).map(<[T]>::to_vec).unwrap_or_default(),
            next_cursor: (end < items.len()).then(|| format!("page-{end}")),
        })
    }
}

#[async_trait::async_trait]
impl SlackApi for MockSlackApi {
    async fn auth_test(&self) -> Result<SlackIdentity, AdapterError> {
        self.record(SlackCall::AuthTest, SlackCallKind::AuthTest)?;
        Ok(self.identity.clone())
    }

    async fn conversations(
        &self,
        cursor: Option<&str>,
    ) -> Result<SlackPage<SlackChannel>, AdapterError> {
        self.record(
            SlackCall::Conversations {
                cursor: cursor.map(str::to_string),
            },
            SlackCallKind::Conversations,
        )?;
        let index: usize = match cursor {
            None => 0,
            Some(cursor) => {
                cursor.strip_prefix("list-").and_then(|n| n.parse().ok()).ok_or_else(|| {
                    AdapterError::Status {
                        platform: "slack",
                        status: "error".to_string(),
                        detail: "invalid_cursor".to_string(),
                    }
                })?
            }
        };
        Ok(SlackPage {
            items: self.channel_pages.get(index).cloned().unwrap_or_default(),
            next_cursor: (index + 1 < self.channel_pages.len())
                .then(|| format!("list-{}", index + 1)),
        })
    }

    async fn history(
        &self,
        channel: &str,
        oldest: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<SlackPage<SlackMessage>, AdapterError> {
        self.record(
            SlackCall::History {
                channel: channel.to_string(),
                oldest: oldest.map(str::to_string),
                cursor: cursor.map(str::to_string),
            },
            SlackCallKind::History,
        )?;
        let newer: Vec<SlackMessage> = self
            .history
            .get(channel)
            .map(|messages| {
                messages
                    .iter()
                    .filter(|m| oldest.is_none_or(|oldest| m.ts.as_str() > oldest))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        self.paged(&newer, cursor)
    }

    async fn replies(
        &self,
        channel: &str,
        ts: &str,
        cursor: Option<&str>,
    ) -> Result<SlackPage<SlackMessage>, AdapterError> {
        self.record(
            SlackCall::Replies {
                channel: channel.to_string(),
                ts: ts.to_string(),
            },
            SlackCallKind::Replies,
        )?;
        let thread = self
            .replies
            .get(&(channel.to_string(), ts.to_string()))
            .cloned()
            .unwrap_or_default();
        self.paged(&thread, cursor)
    }

    async fn user(&self, id: &str) -> Result<Option<SlackUser>, AdapterError> {
        self.record(SlackCall::User { id: id.to_string() }, SlackCallKind::User)?;
        Ok(self.users.get(id).cloned())
    }

    async fn file_text(&self, file: &SlackFile) -> Result<Option<String>, AdapterError> {
        self.record(
            SlackCall::FileText {
                id: file.id.clone(),
            },
            SlackCallKind::FileText,
        )?;
        Ok(self.file_texts.get(&file.id).cloned())
    }
}
