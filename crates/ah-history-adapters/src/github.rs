// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub issues, pull requests with their reviews, and discussions, into the
//! `forums` source: each a bounded thread, fetched whole by
//! [`GithubAdapter::fetch_thread`] (the history side of the
//! `ConversationalChannel::fetch_thread` of
//! `specs/External-Conversation-Routing.md`, run as backfill with the user's
//! own token rather than a GitHub App installation's).
//!
//! REST (<https://docs.github.com/en/rest>): the user (`GET /user`); the
//! issues and pull requests the user takes part in (`GET /issues?filter=all`)
//! or, when repositories are configured, each repository's
//! (`GET /repos/{owner}/{repo}/issues`), oldest update first and paged by the
//! `Link` header; each one's comments, and a pull request's reviews and
//! review comments (whose `in_reply_to_id` threads them). GraphQL
//! (<https://docs.github.com/en/graphql>): a configured repository's
//! discussions with their comments and replies. A personal access token
//! needs read access to the repositories' issues, pull requests and
//! discussions (a classic token's `repo` scope, or a fine-grained token's
//! Issues, Pull requests and Discussions read permissions).
//!
//! **Position.** The repository being read, the phase (issues, then
//! discussions), and the next page (a `Link` URL on the API's host, or a
//! GraphQL cursor). When every repository is read the pass is complete and
//! its final position names the newest update seen, so the next pass reads
//! only what changed since (`since=` for issues; discussions newest first,
//! until one older than it).
//!
//! **Account.** The partition is `github:<user id>` (the numeric id, which a
//! rename does not change).

use std::collections::HashMap;
use std::sync::Arc;

use ah_domain_types::conversation::{
    ConversationTranscript, ConversationUnit, FORUMS_SOURCE, HistoryAuthorRole, HistoryReaction,
};
use ah_local_db::history::{AdapterPage, HistoryAdapter, SyncAccount};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::AdapterError;
use crate::http::{ApiClient, HttpResponse, MAX_THREAD_PAGES, Secret, Sleeper};
use crate::model::{
    ConversationHead, DraftMessage, assemble, bounded, decode_position, encode_position,
};

/// The platform name.
pub const PLATFORM: &str = "github";
/// Issues per page.
pub const ISSUES_PER_PAGE: u32 = 30;
/// The most characters of one comment kept.
pub const MAX_COMMENT_CHARS: usize = 128 * 1024;

/// A GitHub user.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubUser {
    /// The numeric id.
    #[serde(default)]
    pub id: u64,
    /// The login.
    #[serde(default)]
    pub login: String,
    /// `User`, `Bot` or `Organization`.
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
}

/// Reaction counts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubReactions {
    /// The counts by reaction.
    #[serde(flatten)]
    pub counts: HashMap<String, serde_json::Value>,
}

impl GithubReactions {
    fn summary(&self) -> Vec<HistoryReaction> {
        const KINDS: &[&str] = &[
            "+1", "-1", "laugh", "hooray", "confused", "heart", "rocket", "eyes",
        ];
        KINDS
            .iter()
            .filter_map(|kind| {
                let count = self.counts.get(*kind)?.as_u64()?;
                (count > 0).then(|| HistoryReaction {
                    label: (*kind).to_string(),
                    count: u32::try_from(count).unwrap_or(u32::MAX),
                })
            })
            .collect()
    }
}

/// The repository an issue of `/issues` belongs to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubRepositoryRef {
    /// `owner/name`.
    pub full_name: String,
}

/// An issue or a pull request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubIssue {
    /// Its number.
    pub number: u64,
    /// Its title.
    #[serde(default)]
    pub title: String,
    /// Its body (Markdown).
    #[serde(default)]
    pub body: Option<String>,
    /// Its author.
    #[serde(default)]
    pub user: Option<GithubUser>,
    /// Its page.
    #[serde(default)]
    pub html_url: Option<String>,
    /// `open` or `closed`.
    #[serde(default)]
    pub state: Option<String>,
    /// When it was opened.
    pub created_at: DateTime<Utc>,
    /// When it last changed.
    pub updated_at: DateTime<Utc>,
    /// Present on a pull request.
    #[serde(default)]
    pub pull_request: Option<serde_json::Value>,
    /// Its repository (the `/issues` listing names it).
    #[serde(default)]
    pub repository: Option<GithubRepositoryRef>,
    /// Its reactions.
    #[serde(default)]
    pub reactions: Option<GithubReactions>,
}

/// An issue comment.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubComment {
    /// Its id.
    pub id: u64,
    /// Its body.
    #[serde(default)]
    pub body: Option<String>,
    /// Its author.
    #[serde(default)]
    pub user: Option<GithubUser>,
    /// When it was written.
    pub created_at: DateTime<Utc>,
    /// When it was last edited.
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
    /// Its reactions.
    #[serde(default)]
    pub reactions: Option<GithubReactions>,
}

/// A pull request review.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubReview {
    /// Its id.
    pub id: u64,
    /// Its body.
    #[serde(default)]
    pub body: Option<String>,
    /// `APPROVED`, `CHANGES_REQUESTED`, `COMMENTED`, `DISMISSED`.
    #[serde(default)]
    pub state: Option<String>,
    /// Its author.
    #[serde(default)]
    pub user: Option<GithubUser>,
    /// When it was submitted.
    #[serde(default)]
    pub submitted_at: Option<DateTime<Utc>>,
}

/// A pull request review comment.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubReviewComment {
    /// Its id.
    pub id: u64,
    /// The review it belongs to.
    #[serde(default)]
    pub pull_request_review_id: Option<u64>,
    /// The comment it replies to.
    #[serde(default)]
    pub in_reply_to_id: Option<u64>,
    /// The file.
    #[serde(default)]
    pub path: Option<String>,
    /// The line.
    #[serde(default)]
    pub line: Option<u64>,
    /// Its body.
    #[serde(default)]
    pub body: Option<String>,
    /// Its author.
    #[serde(default)]
    pub user: Option<GithubUser>,
    /// When it was written.
    pub created_at: DateTime<Utc>,
    /// When it was last edited.
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
    /// Its reactions.
    #[serde(default)]
    pub reactions: Option<GithubReactions>,
}

/// A discussion's comment or reply.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GithubDiscussionComment {
    /// Its node id.
    pub id: String,
    /// Its body.
    pub body: String,
    /// Its author's login.
    pub author: Option<String>,
    /// When it was written.
    pub created_at: DateTime<Utc>,
    /// The comment it replies to.
    pub reply_to: Option<String>,
}

/// A discussion with its comments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubDiscussion {
    /// Its number.
    pub number: u64,
    /// Its title.
    pub title: String,
    /// Its body.
    pub body: String,
    /// Its author's login.
    pub author: Option<String>,
    /// Its page.
    pub url: Option<String>,
    /// When it was opened.
    pub created_at: DateTime<Utc>,
    /// When it last changed.
    pub updated_at: DateTime<Utc>,
    /// Its comments and their replies.
    pub comments: Vec<GithubDiscussionComment>,
}

/// One page of a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubPage<T> {
    /// The items.
    pub items: Vec<T>,
    /// The next page (a `Link` URL, or a GraphQL cursor).
    pub next: Option<String>,
}

/// Which issues a listing covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueScope<'a> {
    /// Every issue and pull request the user takes part in.
    Involved,
    /// One repository's.
    Repository(&'a str),
}

/// The GitHub calls the adapter makes.
#[async_trait::async_trait]
pub trait GithubApi: Send + Sync {
    /// `GET /user`.
    async fn me(&self) -> Result<GithubUser, AdapterError>;
    /// The first page of issues of `scope` updated since `since`, or the
    /// page at `next`.
    async fn issues(
        &self,
        scope: IssueScope<'_>,
        since: Option<DateTime<Utc>>,
        next: Option<&str>,
    ) -> Result<GithubPage<GithubIssue>, AdapterError>;
    /// Every comment of issue `number` of `repo`.
    async fn comments(&self, repo: &str, number: u64) -> Result<Vec<GithubComment>, AdapterError>;
    /// Every review of pull request `number`.
    async fn reviews(&self, repo: &str, number: u64) -> Result<Vec<GithubReview>, AdapterError>;
    /// Every review comment of pull request `number`.
    async fn review_comments(
        &self,
        repo: &str,
        number: u64,
    ) -> Result<Vec<GithubReviewComment>, AdapterError>;
    /// A page of `repo`'s discussions, most recently updated first.
    async fn discussions(
        &self,
        repo: &str,
        cursor: Option<&str>,
    ) -> Result<GithubPage<GithubDiscussion>, AdapterError>;
}

/// GitHub over HTTP.
#[derive(Debug)]
pub struct RealGithubApi {
    client: ApiClient,
    graphql: url::Url,
}

/// The `rel="next"` URL of a `Link` header (RFC 8288).
pub fn next_link(response: &HttpResponse) -> Option<String> {
    let link = response.header("link")?;
    link.split(',').find_map(|part| {
        let (target, params) = part.split_once(';')?;
        params
            .split(';')
            .any(|p| p.trim().eq_ignore_ascii_case("rel=\"next\""))
            .then(|| target.trim().trim_start_matches('<').trim_end_matches('>').to_string())
    })
}

fn repo_path(repo: &str) -> Result<&str, AdapterError> {
    let valid = repo.split_once('/').is_some_and(|(owner, name)| {
        let part = |s: &str| {
            !s.is_empty()
                && s != "."
                && s != ".."
                && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        };
        part(owner) && part(name)
    });
    if valid {
        Ok(repo)
    } else {
        Err(AdapterError::malformed(
            PLATFORM,
            "a repository name is not owner/name",
        ))
    }
}

impl RealGithubApi {
    /// A client of `api_base` (`https://api.github.com`, or a GitHub
    /// Enterprise Server's `https://<host>/api/v3`) with a token.
    ///
    /// # Errors
    ///
    /// When the client cannot be built.
    pub fn new(
        api_base: &str,
        token: Secret,
        sleeper: Arc<dyn Sleeper>,
    ) -> Result<Self, AdapterError> {
        let client = ApiClient::new(PLATFORM, api_base, Some(token), sleeper)?
            .with_header("accept", "application/vnd.github+json")
            .with_header("x-github-api-version", "2022-11-28");
        // GitHub Enterprise Server serves GraphQL at `/api/graphql` beside
        // REST's `/api/v3` (<https://docs.github.com/en/enterprise-server@latest/graphql/guides/forming-calls-with-graphql>).
        let base = client.base().clone();
        let graphql_path = match base.path().trim_end_matches('/').strip_suffix("/v3") {
            Some(api) => format!("{api}/graphql"),
            None => format!("{}graphql", base.path()),
        };
        let mut graphql = base;
        graphql.set_path(&graphql_path);
        Ok(Self { client, graphql })
    }

    async fn all_pages<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
    ) -> Result<Vec<T>, AdapterError> {
        let mut out = Vec::new();
        let mut response = self.client.get(path, &[("per_page", "100")]).await?;
        for page in 1.. {
            let mut items: Vec<T> = response.json(PLATFORM)?;
            out.append(&mut items);
            let Some(next) = next_link(&response) else {
                break;
            };
            if page >= MAX_THREAD_PAGES {
                tracing::warn!(
                    platform = PLATFORM,
                    pages = page,
                    "history adapter cut a thread at its page bound"
                );
                break;
            }
            let url =
                url::Url::parse(&next).map_err(|error| AdapterError::malformed(PLATFORM, error))?;
            response = self.client.get_url(&url).await?;
        }
        Ok(out)
    }
}

#[async_trait::async_trait]
impl GithubApi for RealGithubApi {
    async fn me(&self) -> Result<GithubUser, AdapterError> {
        self.client.get("user", &[]).await?.json(PLATFORM)
    }

    async fn issues(
        &self,
        scope: IssueScope<'_>,
        since: Option<DateTime<Utc>>,
        next: Option<&str>,
    ) -> Result<GithubPage<GithubIssue>, AdapterError> {
        let response = match next {
            Some(next) => {
                let url = url::Url::parse(next)
                    .map_err(|error| AdapterError::malformed(PLATFORM, error))?;
                self.client.get_url(&url).await?
            }
            None => {
                let since = since.map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
                let per_page = ISSUES_PER_PAGE.to_string();
                let mut query = vec![
                    ("state", "all"),
                    ("sort", "updated"),
                    ("direction", "asc"),
                    ("per_page", per_page.as_str()),
                ];
                if let Some(since) = since.as_deref() {
                    query.push(("since", since));
                }
                match scope {
                    IssueScope::Involved => {
                        query.push(("filter", "all"));
                        self.client.get("issues", &query).await?
                    }
                    IssueScope::Repository(repo) => {
                        let path = format!("repos/{}/issues", repo_path(repo)?);
                        self.client.get(&path, &query).await?
                    }
                }
            }
        };
        Ok(GithubPage {
            items: response.json(PLATFORM)?,
            next: next_link(&response),
        })
    }

    async fn comments(&self, repo: &str, number: u64) -> Result<Vec<GithubComment>, AdapterError> {
        self.all_pages(&format!(
            "repos/{}/issues/{number}/comments",
            repo_path(repo)?
        ))
        .await
    }

    async fn reviews(&self, repo: &str, number: u64) -> Result<Vec<GithubReview>, AdapterError> {
        self.all_pages(&format!(
            "repos/{}/pulls/{number}/reviews",
            repo_path(repo)?
        ))
        .await
    }

    async fn review_comments(
        &self,
        repo: &str,
        number: u64,
    ) -> Result<Vec<GithubReviewComment>, AdapterError> {
        self.all_pages(&format!(
            "repos/{}/pulls/{number}/comments",
            repo_path(repo)?
        ))
        .await
    }

    async fn discussions(
        &self,
        repo: &str,
        cursor: Option<&str>,
    ) -> Result<GithubPage<GithubDiscussion>, AdapterError> {
        let (owner, name) = repo_path(repo)?.split_once('/').unwrap_or_default();
        const QUERY: &str = "query($owner: String!, $name: String!, $after: String) { \
            repository(owner: $owner, name: $name) { \
              discussions(first: 20, after: $after, orderBy: {field: UPDATED_AT, direction: DESC}) { \
                pageInfo { hasNextPage endCursor } \
                nodes { number title body url createdAt updatedAt author { login } \
                  comments(first: 100) { nodes { id body createdAt author { login } \
                    replies(first: 100) { nodes { id body createdAt author { login } } } } } } } } }";
        let body = serde_json::json!({
            "query": QUERY,
            "variables": {"owner": owner, "name": name, "after": cursor},
        });
        let value: serde_json::Value =
            self.client.post_json(&self.graphql, &body).await?.json(PLATFORM)?;
        if let Some(errors) = value.get("errors").and_then(serde_json::Value::as_array) {
            let message = errors
                .first()
                .and_then(|e| e.get("message"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("a GraphQL error");
            return Err(AdapterError::Status {
                platform: PLATFORM,
                status: "graphql".to_string(),
                detail: crate::error::scrub(message),
            });
        }
        parse_discussions(&value)
    }
}

/// The discussions of a GraphQL answer.
fn parse_discussions(
    value: &serde_json::Value,
) -> Result<GithubPage<GithubDiscussion>, AdapterError> {
    let connection = value
        .pointer("/data/repository/discussions")
        .ok_or_else(|| AdapterError::malformed(PLATFORM, "no discussions in the answer"))?;
    let text = |node: &serde_json::Value, key: &str| {
        node.get(key).and_then(serde_json::Value::as_str).map(str::to_string)
    };
    let time = |node: &serde_json::Value, key: &str| -> Result<DateTime<Utc>, AdapterError> {
        text(node, key)
            .and_then(|raw| DateTime::parse_from_rfc3339(&raw).ok())
            .map(|at| at.with_timezone(&Utc))
            .ok_or_else(|| AdapterError::malformed(PLATFORM, format!("a discussion has no {key}")))
    };
    let login = |node: &serde_json::Value| {
        node.pointer("/author/login")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    };
    let mut items = Vec::new();
    for node in connection
        .get("nodes")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        let mut comments = Vec::new();
        for comment in node
            .pointer("/comments/nodes")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
        {
            let id = text(comment, "id").unwrap_or_default();
            comments.push(GithubDiscussionComment {
                id: id.clone(),
                body: text(comment, "body").unwrap_or_default(),
                author: login(comment),
                created_at: time(comment, "createdAt")?,
                reply_to: None,
            });
            for reply in comment
                .pointer("/replies/nodes")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
            {
                comments.push(GithubDiscussionComment {
                    id: text(reply, "id").unwrap_or_default(),
                    body: text(reply, "body").unwrap_or_default(),
                    author: login(reply),
                    created_at: time(reply, "createdAt")?,
                    reply_to: Some(id.clone()),
                });
            }
        }
        items.push(GithubDiscussion {
            number: node
                .get("number")
                .and_then(serde_json::Value::as_u64)
                .ok_or_else(|| AdapterError::malformed(PLATFORM, "a discussion has no number"))?,
            title: text(node, "title").unwrap_or_default(),
            body: text(node, "body").unwrap_or_default(),
            author: login(node),
            url: text(node, "url"),
            created_at: time(node, "createdAt")?,
            updated_at: time(node, "updatedAt")?,
            comments,
        });
    }
    let next = (connection.pointer("/pageInfo/hasNextPage").and_then(serde_json::Value::as_bool)
        == Some(true))
    .then(|| connection.pointer("/pageInfo/endCursor").and_then(serde_json::Value::as_str))
    .flatten()
    .map(str::to_string);
    Ok(GithubPage { items, next })
}

/// Where a GitHub sync stands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GithubPosition {
    /// The configured repository being read (`0` in the involved listing).
    #[serde(default)]
    pub repository: usize,
    /// Reading discussions (after the repository's issues).
    #[serde(default)]
    pub discussions: bool,
    /// The next page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    /// Read only what changed after this, in this pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<DateTime<Utc>>,
    /// The newest update seen in this pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest_seen: Option<DateTime<Utc>>,
}

/// The GitHub history adapter.
pub struct GithubAdapter<A: GithubApi> {
    api: A,
    me: GithubUser,
    repositories: Vec<String>,
    account: SyncAccount,
    partition: String,
}

impl<A: GithubApi> std::fmt::Debug for GithubAdapter<A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GithubAdapter")
            .field("partition", &self.partition)
            .finish_non_exhaustive()
    }
}

fn role_of(user: Option<&GithubUser>, me: &GithubUser) -> HistoryAuthorRole {
    match user {
        Some(user) if user.id == me.id && me.id != 0 => HistoryAuthorRole::SelfUser,
        Some(user) if user.kind.as_deref() == Some("Bot") || user.login.ends_with("[bot]") => {
            HistoryAuthorRole::Bot
        }
        _ => HistoryAuthorRole::OtherHuman,
    }
}

impl<A: GithubApi> GithubAdapter<A> {
    /// Read the user and check its id against `expected`.
    ///
    /// # Errors
    ///
    /// The API's, or [`AdapterError::AccountMismatch`].
    pub async fn connect(
        api: A,
        repositories: Vec<String>,
        expected: Option<&str>,
    ) -> Result<Self, AdapterError> {
        let me = api.me().await?;
        if me.id == 0 {
            return Err(AdapterError::malformed(PLATFORM, "/user has no id"));
        }
        let account_id = me.id.to_string();
        if let Some(expected) = expected {
            if expected != account_id && !expected.eq_ignore_ascii_case(&me.login) {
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
            label: Some(me.login.clone()),
        };
        Ok(Self {
            partition: account.partition(),
            api,
            me,
            repositories,
            account,
        })
    }

    fn draft(
        &self,
        id: String,
        user: Option<&GithubUser>,
        body: String,
        at: DateTime<Utc>,
        edited: Option<DateTime<Utc>>,
        reactions: Option<&GithubReactions>,
    ) -> DraftMessage {
        DraftMessage {
            id,
            author_id: user.map_or_else(|| "ghost".to_string(), |u| u.id.to_string()),
            author_name: user.map(|u| u.login.clone()).filter(|l| !l.is_empty()),
            role: role_of(user, &self.me),
            body: bounded(body.trim(), MAX_COMMENT_CHARS),
            at,
            reply_to: None,
            thread: None,
            edited_at: edited.filter(|e| *e > at),
            reactions: reactions.map(GithubReactions::summary).unwrap_or_default(),
            attachments: Vec::new(),
        }
    }

    /// One issue or pull request of `repo`, whole: its body, comments, and a
    /// pull request's reviews and review comments, threaded.
    ///
    /// # Errors
    ///
    /// The API's.
    pub async fn fetch_thread(
        &self,
        repo: &str,
        issue: &GithubIssue,
    ) -> Result<ConversationTranscript, AdapterError> {
        let mut messages = vec![self.draft(
            "body".to_string(),
            issue.user.as_ref(),
            issue.body.clone().unwrap_or_default(),
            issue.created_at,
            None,
            issue.reactions.as_ref(),
        )];
        for comment in self.api.comments(repo, issue.number).await? {
            messages.push(self.draft(
                format!("c{}", comment.id),
                comment.user.as_ref(),
                comment.body.clone().unwrap_or_default(),
                comment.created_at,
                comment.updated_at,
                comment.reactions.as_ref(),
            ));
        }
        let is_pull = issue.pull_request.is_some();
        if is_pull {
            for review in self.api.reviews(repo, issue.number).await? {
                let state = review.state.clone().unwrap_or_default();
                let body = review.body.clone().unwrap_or_default();
                if body.trim().is_empty() && (state == "COMMENTED" || state.is_empty()) {
                    // The container of inline comments only; they carry the
                    // content and reply to it below.
                    continue;
                }
                let label = state.to_ascii_lowercase().replace('_', " ");
                messages.push(self.draft(
                    format!("r{}", review.id),
                    review.user.as_ref(),
                    format!("**Review: {label}**\n\n{body}"),
                    review.submitted_at.unwrap_or(issue.updated_at),
                    None,
                    None,
                ));
            }
            let reviews: std::collections::HashSet<String> =
                messages.iter().map(|m| m.id.clone()).collect();
            let comments = self.api.review_comments(repo, issue.number).await?;
            let root_of: HashMap<u64, u64> =
                comments.iter().map(|c| (c.id, c.in_reply_to_id.unwrap_or(c.id))).collect();
            for comment in comments {
                let location = match (&comment.path, comment.line) {
                    (Some(path), Some(line)) => format!("`{path}` line {line}:\n\n"),
                    (Some(path), None) => format!("`{path}`:\n\n"),
                    _ => String::new(),
                };
                let mut draft = self.draft(
                    format!("rc{}", comment.id),
                    comment.user.as_ref(),
                    format!("{location}{}", comment.body.clone().unwrap_or_default()),
                    comment.created_at,
                    comment.updated_at,
                    comment.reactions.as_ref(),
                );
                draft.reply_to = match comment.in_reply_to_id {
                    Some(parent) => Some(format!("rc{parent}")),
                    None => comment
                        .pull_request_review_id
                        .map(|review| format!("r{review}"))
                        .filter(|review| reviews.contains(review)),
                };
                let root = root_of.get(&comment.id).copied().unwrap_or(comment.id);
                draft.thread = (root != comment.id).then(|| format!("rc{root}"));
                messages.push(draft);
            }
        }
        let kind = if is_pull { "Pull request" } else { "Issue" };
        Ok(assemble(
            FORUMS_SOURCE,
            &self.account,
            ConversationHead {
                platform_id: format!("{repo}#{}", issue.number),
                title: format!("{kind} {repo}#{}: {}", issue.number, issue.title),
                unit: ConversationUnit::BoundedThread,
                url: issue.html_url.clone(),
                participants: Vec::new(),
            },
            &format!("{repo}#{}", issue.number),
            messages,
        ))
    }

    fn discussion_thread(
        &self,
        repo: &str,
        discussion: GithubDiscussion,
    ) -> ConversationTranscript {
        let login_user = |login: &Option<String>| {
            login.as_ref().map(|login| GithubUser {
                id: if login.eq_ignore_ascii_case(&self.me.login) {
                    self.me.id
                } else {
                    0
                },
                login: login.clone(),
                kind: None,
            })
        };
        let mut messages = vec![self.draft(
            "body".to_string(),
            login_user(&discussion.author).as_ref(),
            discussion.body.clone(),
            discussion.created_at,
            None,
            None,
        )];
        for comment in discussion.comments {
            let user = login_user(&comment.author);
            let mut draft = self.draft(
                comment.id.clone(),
                user.as_ref(),
                comment.body,
                comment.created_at,
                None,
                None,
            );
            if let Some(user) = &user {
                draft.author_id = user.login.clone();
            }
            draft.thread = comment.reply_to.clone();
            draft.reply_to = comment.reply_to;
            messages.push(draft);
        }
        assemble(
            FORUMS_SOURCE,
            &self.account,
            ConversationHead {
                platform_id: format!("{repo}/discussions/{}", discussion.number),
                title: format!(
                    "Discussion {repo}#{}: {}",
                    discussion.number, discussion.title
                ),
                unit: ConversationUnit::BoundedThread,
                url: discussion.url,
                participants: Vec::new(),
            },
            &format!("{repo}/discussions/{}", discussion.number),
            messages,
        )
    }

    /// The API the adapter calls (a test reads a double's recorded calls).
    pub fn api(&self) -> &A {
        &self.api
    }

    /// One page (see the module documentation).
    ///
    /// # Errors
    ///
    /// The API's, or a foreign position.
    pub async fn page(&self, position: Option<&str>) -> Result<AdapterPage, AdapterError> {
        let mut position: GithubPosition = decode_position(PLATFORM, position)?;
        let mut conversations = Vec::new();
        let repo = self.repositories.get(position.repository).cloned();
        let seen = |at: DateTime<Utc>, position: &mut GithubPosition| {
            if position.newest_seen.is_none_or(|newest| at > newest) {
                position.newest_seen = Some(at);
            }
        };
        let finished_repository;
        if !position.discussions {
            let scope = match &repo {
                Some(repo) => IssueScope::Repository(repo),
                None => IssueScope::Involved,
            };
            let page = self.api.issues(scope, position.since, position.next.as_deref()).await?;
            for issue in &page.items {
                let issue_repo = match (&repo, &issue.repository) {
                    (Some(repo), _) => repo.clone(),
                    (None, Some(found)) => found.full_name.clone(),
                    (None, None) => {
                        return Err(AdapterError::malformed(
                            PLATFORM,
                            format!("issue #{} names no repository", issue.number),
                        ));
                    }
                };
                seen(issue.updated_at, &mut position);
                conversations.push(self.fetch_thread(&issue_repo, issue).await?);
            }
            position.next = page.next;
            if position.next.is_none() {
                if repo.is_some() {
                    position.discussions = true;
                    finished_repository = false;
                } else {
                    finished_repository = true;
                }
            } else {
                finished_repository = false;
            }
        } else {
            let repo = repo.clone().unwrap_or_default();
            let page = self.api.discussions(&repo, position.next.as_deref()).await?;
            let mut older_reached = false;
            for discussion in page.items {
                if position.since.is_some_and(|since| discussion.updated_at <= since) {
                    older_reached = true;
                    break;
                }
                seen(discussion.updated_at, &mut position);
                conversations.push(self.discussion_thread(&repo, discussion));
            }
            position.next = if older_reached { None } else { page.next };
            finished_repository = position.next.is_none();
        }
        if finished_repository {
            position.repository += 1;
            position.discussions = false;
            position.next = None;
        }
        let complete = position.repository >= self.repositories.len().max(1);
        let next = if complete {
            let mark = position.newest_seen.or(position.since);
            GithubPosition {
                repository: 0,
                discussions: false,
                next: None,
                since: mark,
                newest_seen: mark,
            }
        } else {
            position
        };
        Ok(AdapterPage {
            conversations,
            next_position: Some(encode_position(PLATFORM, &next)?),
            complete,
        })
    }
}

#[async_trait::async_trait]
impl<A: GithubApi> HistoryAdapter for GithubAdapter<A> {
    fn source(&self) -> &str {
        FORUMS_SOURCE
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
    fn link_headers_name_the_next_page() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "link",
            "<https://api.github.invalid/issues?page=3>; rel=\"last\", \
             <https://api.github.invalid/issues?page=2>; rel=\"next\""
                .parse()
                .expect("header"),
        );
        let response = HttpResponse {
            status: 200,
            headers,
            body: Vec::new(),
        };
        assert_eq!(
            next_link(&response).as_deref(),
            Some("https://api.github.invalid/issues?page=2")
        );
        assert!(repo_path("fixture/repo").is_ok());
        for bad in ["fixture", "../x", "a/b/c", "a/.."] {
            assert!(repo_path(bad).is_err(), "{bad}");
        }
    }
}
