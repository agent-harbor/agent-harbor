// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The deterministic GitHub double: scripted issues, pull requests with
//! reviews and review comments, and discussions, paged a fixed number at a
//! time, every call recorded.

use std::collections::HashMap;
use std::sync::Mutex;

use chrono::{DateTime, Utc};

use crate::error::AdapterError;
use crate::github::{
    GithubApi, GithubComment, GithubDiscussion, GithubIssue, GithubPage, GithubReview,
    GithubReviewComment, GithubUser, IssueScope,
};

/// A call the adapter made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GithubCall {
    /// `GET /user`.
    Me,
    /// An issue listing.
    Issues {
        /// The repository, `None` for the involved listing.
        repository: Option<String>,
        /// `since`.
        since: Option<DateTime<Utc>>,
        /// The page.
        next: Option<String>,
    },
    /// An issue's comments.
    Comments(String, u64),
    /// A pull request's reviews.
    Reviews(String, u64),
    /// A pull request's review comments.
    ReviewComments(String, u64),
    /// A repository's discussions.
    Discussions(String, Option<String>),
}

/// The double.
#[derive(Debug, Default)]
pub struct MockGithubApi {
    me: GithubUser,
    /// Issues per repository (`""`: the involved listing), oldest update
    /// first.
    issues: HashMap<String, Vec<GithubIssue>>,
    comments: HashMap<(String, u64), Vec<GithubComment>>,
    reviews: HashMap<(String, u64), Vec<GithubReview>>,
    review_comments: HashMap<(String, u64), Vec<GithubReviewComment>>,
    discussions: HashMap<String, Vec<GithubDiscussion>>,
    per_page: usize,
    calls: Mutex<Vec<GithubCall>>,
}

impl MockGithubApi {
    /// The user `login` (`id`).
    pub fn new(id: u64, login: &str) -> Self {
        Self {
            me: GithubUser {
                id,
                login: login.to_string(),
                kind: Some("User".to_string()),
            },
            per_page: 1,
            ..Self::default()
        }
    }

    /// Add an issue to `repository`'s listing (`""`: the involved one).
    pub fn with_issue(mut self, repository: &str, issue: GithubIssue) -> Self {
        let list = self.issues.entry(repository.to_string()).or_default();
        list.push(issue);
        list.sort_by_key(|issue| issue.updated_at);
        self
    }

    /// Set an issue's comments.
    pub fn with_comments(mut self, repo: &str, number: u64, comments: Vec<GithubComment>) -> Self {
        self.comments.insert((repo.to_string(), number), comments);
        self
    }

    /// Set a pull request's reviews.
    pub fn with_reviews(mut self, repo: &str, number: u64, reviews: Vec<GithubReview>) -> Self {
        self.reviews.insert((repo.to_string(), number), reviews);
        self
    }

    /// Set a pull request's review comments.
    pub fn with_review_comments(
        mut self,
        repo: &str,
        number: u64,
        comments: Vec<GithubReviewComment>,
    ) -> Self {
        self.review_comments.insert((repo.to_string(), number), comments);
        self
    }

    /// Add a discussion.
    pub fn with_discussion(mut self, repo: &str, discussion: GithubDiscussion) -> Self {
        let list = self.discussions.entry(repo.to_string()).or_default();
        list.push(discussion);
        list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        self
    }

    /// Items per page.
    pub fn with_per_page(mut self, per_page: usize) -> Self {
        self.per_page = per_page.max(1);
        self
    }

    /// The calls so far.
    pub fn calls(&self) -> Vec<GithubCall> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }

    fn record(&self, call: GithubCall) {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(call);
        }
    }

    fn page<T: Clone>(&self, items: &[T], next: Option<&str>) -> GithubPage<T> {
        let start: usize = next.and_then(|n| n.rsplit('=').next()?.parse().ok()).unwrap_or(0);
        let end = (start + self.per_page).min(items.len());
        GithubPage {
            items: items.get(start..end).map(<[T]>::to_vec).unwrap_or_default(),
            next: (end < items.len())
                .then(|| format!("https://api.github.invalid/next?page={end}")),
        }
    }
}

#[async_trait::async_trait]
impl GithubApi for MockGithubApi {
    async fn me(&self) -> Result<GithubUser, AdapterError> {
        self.record(GithubCall::Me);
        Ok(self.me.clone())
    }

    async fn issues(
        &self,
        scope: IssueScope<'_>,
        since: Option<DateTime<Utc>>,
        next: Option<&str>,
    ) -> Result<GithubPage<GithubIssue>, AdapterError> {
        let repository = match scope {
            IssueScope::Involved => None,
            IssueScope::Repository(repo) => Some(repo.to_string()),
        };
        self.record(GithubCall::Issues {
            repository: repository.clone(),
            since,
            next: next.map(str::to_string),
        });
        let all: Vec<GithubIssue> = self
            .issues
            .get(repository.as_deref().unwrap_or(""))
            .map(|issues| {
                issues
                    .iter()
                    .filter(|i| since.is_none_or(|since| i.updated_at >= since))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        Ok(self.page(&all, next))
    }

    async fn comments(&self, repo: &str, number: u64) -> Result<Vec<GithubComment>, AdapterError> {
        self.record(GithubCall::Comments(repo.to_string(), number));
        Ok(self.comments.get(&(repo.to_string(), number)).cloned().unwrap_or_default())
    }

    async fn reviews(&self, repo: &str, number: u64) -> Result<Vec<GithubReview>, AdapterError> {
        self.record(GithubCall::Reviews(repo.to_string(), number));
        Ok(self.reviews.get(&(repo.to_string(), number)).cloned().unwrap_or_default())
    }

    async fn review_comments(
        &self,
        repo: &str,
        number: u64,
    ) -> Result<Vec<GithubReviewComment>, AdapterError> {
        self.record(GithubCall::ReviewComments(repo.to_string(), number));
        Ok(self
            .review_comments
            .get(&(repo.to_string(), number))
            .cloned()
            .unwrap_or_default())
    }

    async fn discussions(
        &self,
        repo: &str,
        cursor: Option<&str>,
    ) -> Result<GithubPage<GithubDiscussion>, AdapterError> {
        self.record(GithubCall::Discussions(
            repo.to_string(),
            cursor.map(str::to_string),
        ));
        let all = self.discussions.get(repo).cloned().unwrap_or_default();
        Ok(self.page(&all, cursor))
    }
}
