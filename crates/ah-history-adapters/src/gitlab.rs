// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitLab issues and merge requests with their discussions, into the
//! `forums` source: each a bounded thread, fetched whole by
//! [`GitlabAdapter::fetch_thread`], with the user's own token.
//!
//! REST v4 (<https://docs.gitlab.com/api/rest/>): the user (`GET /user`);
//! each configured project's issues and merge requests, oldest update first
//! (`GET /projects/:id/issues`, `…/merge_requests`, `order_by=updated_at`,
//! paged by the `Link` header, followed only on the API's host); and each
//! one's discussions (`…/:iid/discussions`), whose notes thread under the
//! discussion's first note. System notes (label changes, merges) are `bot`
//! messages; a merge request's diff notes name their file and line. A
//! personal access token with the `read_api` scope is enough. GitLab reads
//! the configured projects only: unlike GitHub, its API has no listing of the
//! issues a user takes part in across projects.
//!
//! **Position.** The project, the kind (issues, then merge requests) and the
//! next page; when every project is read the final position names the newest
//! update seen, and the next pass reads only what changed after it
//! (`updated_after`).
//!
//! **Account.** The partition is `gitlab:<user id>`.

use std::sync::Arc;

use ah_domain_types::conversation::{
    ConversationTranscript, ConversationUnit, FORUMS_SOURCE, HistoryAuthorRole, HistoryReaction,
};
use ah_local_db::history::{AdapterPage, HistoryAdapter, SyncAccount};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::AdapterError;
use crate::github::next_link;
use crate::http::{ApiClient, MAX_THREAD_PAGES, Secret, Sleeper};
use crate::model::{
    ConversationHead, DraftMessage, assemble, bounded, decode_position, encode_position,
};

/// The platform name.
pub const PLATFORM: &str = "gitlab";
/// Items per page.
pub const ITEMS_PER_PAGE: u32 = 30;
/// The most characters of one note kept.
pub const MAX_NOTE_CHARS: usize = 128 * 1024;

/// A GitLab user.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitlabUser {
    /// The numeric id.
    #[serde(default)]
    pub id: u64,
    /// The username.
    #[serde(default)]
    pub username: String,
    /// The display name.
    #[serde(default)]
    pub name: Option<String>,
    /// Whether it is a bot user.
    #[serde(default)]
    pub bot: Option<bool>,
}

/// An issue or a merge request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitlabItem {
    /// Its project-scoped number.
    pub iid: u64,
    /// Its title.
    #[serde(default)]
    pub title: String,
    /// Its description (Markdown).
    #[serde(default)]
    pub description: Option<String>,
    /// Its author.
    #[serde(default)]
    pub author: Option<GitlabUser>,
    /// Its page.
    #[serde(default)]
    pub web_url: Option<String>,
    /// When it was opened.
    pub created_at: DateTime<Utc>,
    /// When it last changed.
    pub updated_at: DateTime<Utc>,
    /// Thumbs up.
    #[serde(default)]
    pub upvotes: u32,
    /// Thumbs down.
    #[serde(default)]
    pub downvotes: u32,
}

/// Where a diff note sits.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitlabPosition {
    /// The file.
    #[serde(default)]
    pub new_path: Option<String>,
    /// The line.
    #[serde(default)]
    pub new_line: Option<u64>,
}

/// A note of a discussion.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitlabNote {
    /// Its id.
    pub id: u64,
    /// Its body.
    #[serde(default)]
    pub body: String,
    /// Its author.
    #[serde(default)]
    pub author: Option<GitlabUser>,
    /// When it was written.
    pub created_at: DateTime<Utc>,
    /// When it was last edited.
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
    /// A system note (a label change, a merge).
    #[serde(default)]
    pub system: bool,
    /// A diff note's place.
    #[serde(default)]
    pub position: Option<GitlabPosition>,
}

/// A discussion: its notes, the first one the root.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitlabDiscussion {
    /// Its id.
    #[serde(default)]
    pub id: String,
    /// Its notes.
    #[serde(default)]
    pub notes: Vec<GitlabNote>,
}

/// Issues or merge requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitlabKind {
    /// Issues.
    Issues,
    /// Merge requests.
    MergeRequests,
}

impl GitlabKind {
    fn path(self) -> &'static str {
        match self {
            Self::Issues => "issues",
            Self::MergeRequests => "merge_requests",
        }
    }
}

/// One page of a listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitlabPage<T> {
    /// The items.
    pub items: Vec<T>,
    /// The next page (`Link` URL).
    pub next: Option<String>,
}

/// The GitLab calls the adapter makes.
#[async_trait::async_trait]
pub trait GitlabApi: Send + Sync {
    /// `GET /user`.
    async fn me(&self) -> Result<GitlabUser, AdapterError>;
    /// The first page of `project`'s `kind` updated after `since`, or the
    /// page at `next`.
    async fn items(
        &self,
        project: &str,
        kind: GitlabKind,
        since: Option<DateTime<Utc>>,
        next: Option<&str>,
    ) -> Result<GitlabPage<GitlabItem>, AdapterError>;
    /// Every discussion of item `iid`.
    async fn discussions(
        &self,
        project: &str,
        kind: GitlabKind,
        iid: u64,
    ) -> Result<Vec<GitlabDiscussion>, AdapterError>;
}

/// GitLab over HTTP.
#[derive(Debug)]
pub struct RealGitlabApi {
    client: ApiClient,
}

impl RealGitlabApi {
    /// A client of `api_base` (`https://gitlab.com/api/v4`, or a self-managed
    /// instance's) with a token.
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
            client: ApiClient::new(PLATFORM, api_base, Some(token), sleeper)?,
        })
    }

    /// `projects/<id>/<rest…>` with the project path as one encoded segment.
    fn project_url(
        &self,
        project: &str,
        rest: &[&str],
        query: &[(&str, &str)],
    ) -> Result<url::Url, AdapterError> {
        let mut url = self.client.url("projects", query)?;
        {
            let mut segments = url.path_segments_mut().map_err(|()| {
                AdapterError::Config("the GitLab base cannot take a path".to_string())
            })?;
            segments.push(project);
            for part in rest {
                segments.push(part);
            }
        }
        Ok(url)
    }
}

#[async_trait::async_trait]
impl GitlabApi for RealGitlabApi {
    async fn me(&self) -> Result<GitlabUser, AdapterError> {
        self.client.get("user", &[]).await?.json(PLATFORM)
    }

    async fn items(
        &self,
        project: &str,
        kind: GitlabKind,
        since: Option<DateTime<Utc>>,
        next: Option<&str>,
    ) -> Result<GitlabPage<GitlabItem>, AdapterError> {
        let response = match next {
            Some(next) => {
                let url = url::Url::parse(next)
                    .map_err(|error| AdapterError::malformed(PLATFORM, error))?;
                self.client.get_url(&url).await?
            }
            None => {
                let per_page = ITEMS_PER_PAGE.to_string();
                let since = since.map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
                let mut query = vec![
                    ("order_by", "updated_at"),
                    ("sort", "asc"),
                    ("scope", "all"),
                    ("per_page", per_page.as_str()),
                ];
                if let Some(since) = since.as_deref() {
                    query.push(("updated_after", since));
                }
                let url = self.project_url(project, &[kind.path()], &query)?;
                self.client.get_url(&url).await?
            }
        };
        Ok(GitlabPage {
            items: response.json(PLATFORM)?,
            next: next_link(&response),
        })
    }

    async fn discussions(
        &self,
        project: &str,
        kind: GitlabKind,
        iid: u64,
    ) -> Result<Vec<GitlabDiscussion>, AdapterError> {
        let iid = iid.to_string();
        let url = self.project_url(
            project,
            &[kind.path(), &iid, "discussions"],
            &[("per_page", "100")],
        )?;
        let mut response = self.client.get_url(&url).await?;
        let mut out = Vec::new();
        for pages in 1.. {
            let mut page: Vec<GitlabDiscussion> = response.json(PLATFORM)?;
            out.append(&mut page);
            let Some(next) = next_link(&response) else {
                break;
            };
            if pages >= MAX_THREAD_PAGES {
                tracing::warn!(
                    platform = PLATFORM,
                    pages,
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

/// Where a GitLab sync stands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitlabSyncPosition {
    /// The configured project being read.
    #[serde(default)]
    pub project: usize,
    /// Reading merge requests (after the project's issues).
    #[serde(default)]
    pub merge_requests: bool,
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

/// The GitLab history adapter.
pub struct GitlabAdapter<A: GitlabApi> {
    api: A,
    me: GitlabUser,
    projects: Vec<String>,
    account: SyncAccount,
    partition: String,
}

impl<A: GitlabApi> std::fmt::Debug for GitlabAdapter<A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitlabAdapter")
            .field("partition", &self.partition)
            .finish_non_exhaustive()
    }
}

impl<A: GitlabApi> GitlabAdapter<A> {
    /// Read the user and check its id (or username) against `expected`.
    ///
    /// # Errors
    ///
    /// The API's, [`AdapterError::AccountMismatch`], or no project.
    pub async fn connect(
        api: A,
        projects: Vec<String>,
        expected: Option<&str>,
    ) -> Result<Self, AdapterError> {
        if projects.is_empty() {
            return Err(AdapterError::Config(
                "a gitlab account reads the projects its `repositories` name".to_string(),
            ));
        }
        let me = api.me().await?;
        if me.id == 0 {
            return Err(AdapterError::malformed(PLATFORM, "/user has no id"));
        }
        let account_id = me.id.to_string();
        if let Some(expected) = expected {
            if expected != account_id && !expected.eq_ignore_ascii_case(&me.username) {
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
            label: Some(me.username.clone()),
        };
        Ok(Self {
            partition: account.partition(),
            api,
            me,
            projects,
            account,
        })
    }

    /// The API the adapter calls (a test reads a double's recorded calls).
    pub fn api(&self) -> &A {
        &self.api
    }

    fn role(&self, user: Option<&GitlabUser>, system: bool) -> HistoryAuthorRole {
        match user {
            _ if system => HistoryAuthorRole::Bot,
            Some(user) if user.id == self.me.id => HistoryAuthorRole::SelfUser,
            Some(user) if user.bot == Some(true) => HistoryAuthorRole::Bot,
            _ => HistoryAuthorRole::OtherHuman,
        }
    }

    fn draft(
        &self,
        id: String,
        user: Option<&GitlabUser>,
        body: String,
        at: DateTime<Utc>,
        edited: Option<DateTime<Utc>>,
        system: bool,
    ) -> DraftMessage {
        DraftMessage {
            id,
            author_id: user.map_or_else(|| "ghost".to_string(), |u| u.id.to_string()),
            author_name: user.map(|u| u.name.clone().unwrap_or_else(|| u.username.clone())),
            role: self.role(user, system),
            body: bounded(body.trim(), MAX_NOTE_CHARS),
            at,
            reply_to: None,
            thread: None,
            edited_at: edited.filter(|e| *e > at),
            reactions: Vec::new(),
            attachments: Vec::new(),
        }
    }

    /// One issue or merge request of `project`, whole: its description and
    /// its discussions, threaded.
    ///
    /// # Errors
    ///
    /// The API's.
    pub async fn fetch_thread(
        &self,
        project: &str,
        kind: GitlabKind,
        item: &GitlabItem,
    ) -> Result<ConversationTranscript, AdapterError> {
        let mut body = self.draft(
            "body".to_string(),
            item.author.as_ref(),
            item.description.clone().unwrap_or_default(),
            item.created_at,
            None,
            false,
        );
        body.reactions = [("thumbsup", item.upvotes), ("thumbsdown", item.downvotes)]
            .into_iter()
            .filter(|(_, n)| *n > 0)
            .map(|(label, count)| HistoryReaction {
                label: label.to_string(),
                count,
            })
            .collect();
        let mut messages = vec![body];
        for discussion in self.api.discussions(project, kind, item.iid).await? {
            let root = discussion.notes.first().map(|note| format!("n{}", note.id));
            for (index, note) in discussion.notes.into_iter().enumerate() {
                let location = match note.position.as_ref() {
                    Some(GitlabPosition {
                        new_path: Some(path),
                        new_line: Some(line),
                    }) => format!("`{path}` line {line}:\n\n"),
                    Some(GitlabPosition {
                        new_path: Some(path),
                        new_line: None,
                    }) => format!("`{path}`:\n\n"),
                    _ => String::new(),
                };
                let mut draft = self.draft(
                    format!("n{}", note.id),
                    note.author.as_ref(),
                    format!("{location}{}", note.body),
                    note.created_at,
                    note.updated_at,
                    note.system,
                );
                if index > 0 {
                    draft.reply_to = root.clone();
                    draft.thread = root.clone();
                }
                messages.push(draft);
            }
        }
        let (label, separator) = match kind {
            GitlabKind::Issues => ("Issue", "#"),
            GitlabKind::MergeRequests => ("Merge request", "!"),
        };
        let id = format!("{project}{separator}{}", item.iid);
        Ok(assemble(
            FORUMS_SOURCE,
            &self.account,
            ConversationHead {
                platform_id: id.clone(),
                title: format!("{label} {id}: {}", item.title),
                unit: ConversationUnit::BoundedThread,
                url: item.web_url.clone(),
                participants: Vec::new(),
            },
            &id,
            messages,
        ))
    }

    /// One page (see the module documentation).
    ///
    /// # Errors
    ///
    /// The API's, or a foreign position.
    pub async fn page(&self, position: Option<&str>) -> Result<AdapterPage, AdapterError> {
        let mut position: GitlabSyncPosition = decode_position(PLATFORM, position)?;
        let mut conversations = Vec::new();
        if let Some(project) = self.projects.get(position.project).cloned() {
            let kind = if position.merge_requests {
                GitlabKind::MergeRequests
            } else {
                GitlabKind::Issues
            };
            let page =
                self.api.items(&project, kind, position.since, position.next.as_deref()).await?;
            for item in &page.items {
                if position.newest_seen.is_none_or(|newest| item.updated_at > newest) {
                    position.newest_seen = Some(item.updated_at);
                }
                conversations.push(self.fetch_thread(&project, kind, item).await?);
            }
            position.next = page.next;
            if position.next.is_none() {
                if position.merge_requests {
                    position.project += 1;
                    position.merge_requests = false;
                } else {
                    position.merge_requests = true;
                }
            }
        }
        let complete = position.project >= self.projects.len();
        let next = if complete {
            let mark = position.newest_seen.or(position.since);
            GitlabSyncPosition {
                project: 0,
                merge_requests: false,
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
impl<A: GitlabApi> HistoryAdapter for GitlabAdapter<A> {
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
