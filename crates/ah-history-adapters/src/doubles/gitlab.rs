// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The deterministic GitLab double: scripted issues and merge requests per
//! project with their discussions, paged a fixed number at a time, every
//! call recorded.

use std::collections::HashMap;
use std::sync::Mutex;

use chrono::{DateTime, Utc};

use crate::error::AdapterError;
use crate::gitlab::{GitlabApi, GitlabDiscussion, GitlabItem, GitlabKind, GitlabPage, GitlabUser};

/// A call the adapter made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitlabCall {
    /// `GET /user`.
    Me,
    /// A listing.
    Items {
        /// The project.
        project: String,
        /// Issues or merge requests.
        kind: GitlabKind,
        /// `updated_after`.
        since: Option<DateTime<Utc>>,
        /// The page.
        next: Option<String>,
    },
    /// An item's discussions.
    Discussions(String, GitlabKind, u64),
}

/// The double.
#[derive(Debug, Default)]
pub struct MockGitlabApi {
    me: GitlabUser,
    items: HashMap<(String, GitlabKind), Vec<GitlabItem>>,
    discussions: HashMap<(String, GitlabKind, u64), Vec<GitlabDiscussion>>,
    per_page: usize,
    calls: Mutex<Vec<GitlabCall>>,
}

impl MockGitlabApi {
    /// The user `username` (`id`).
    pub fn new(id: u64, username: &str) -> Self {
        Self {
            me: GitlabUser {
                id,
                username: username.to_string(),
                name: None,
                bot: None,
            },
            per_page: 1,
            ..Self::default()
        }
    }

    /// Add an item to `project`'s `kind` listing.
    pub fn with_item(mut self, project: &str, kind: GitlabKind, item: GitlabItem) -> Self {
        let list = self.items.entry((project.to_string(), kind)).or_default();
        list.push(item);
        list.sort_by_key(|item| item.updated_at);
        self
    }

    /// Set an item's discussions.
    pub fn with_discussions(
        mut self,
        project: &str,
        kind: GitlabKind,
        iid: u64,
        discussions: Vec<GitlabDiscussion>,
    ) -> Self {
        self.discussions.insert((project.to_string(), kind, iid), discussions);
        self
    }

    /// The calls so far.
    pub fn calls(&self) -> Vec<GitlabCall> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }

    fn record(&self, call: GitlabCall) {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(call);
        }
    }
}

#[async_trait::async_trait]
impl GitlabApi for MockGitlabApi {
    async fn me(&self) -> Result<GitlabUser, AdapterError> {
        self.record(GitlabCall::Me);
        Ok(self.me.clone())
    }

    async fn items(
        &self,
        project: &str,
        kind: GitlabKind,
        since: Option<DateTime<Utc>>,
        next: Option<&str>,
    ) -> Result<GitlabPage<GitlabItem>, AdapterError> {
        self.record(GitlabCall::Items {
            project: project.to_string(),
            kind,
            since,
            next: next.map(str::to_string),
        });
        let all: Vec<GitlabItem> = self
            .items
            .get(&(project.to_string(), kind))
            .map(|items| {
                items
                    .iter()
                    .filter(|i| since.is_none_or(|since| i.updated_at > since))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let start: usize = next.and_then(|n| n.rsplit('=').next()?.parse().ok()).unwrap_or(0);
        let end = (start + self.per_page).min(all.len());
        Ok(GitlabPage {
            items: all.get(start..end).map(<[GitlabItem]>::to_vec).unwrap_or_default(),
            next: (end < all.len()).then(|| format!("https://gitlab.invalid/next?page={end}")),
        })
    }

    async fn discussions(
        &self,
        project: &str,
        kind: GitlabKind,
        iid: u64,
    ) -> Result<Vec<GitlabDiscussion>, AdapterError> {
        self.record(GitlabCall::Discussions(project.to_string(), kind, iid));
        Ok(self
            .discussions
            .get(&(project.to_string(), kind, iid))
            .cloned()
            .unwrap_or_default())
    }
}
