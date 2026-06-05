// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub webhook envelope parser.
//!
//! GitHub publishes per-event JSON envelopes whose shape varies by
//! `X-GitHub-Event` header.  M1 scope:
//!
//! - `issue_comment` with `action == "created"` — a new comment on
//!   an issue OR a PR (GitHub conflates them at this level; the
//!   `issue.pull_request` field distinguishes).
//! - `pull_request_review_comment` with `action == "created"` — a
//!   review comment on a PR (file path + line position attached).
//! - `discussion_comment` with `action == "created"` — a comment on
//!   a discussion (GraphQL node id, no REST endpoint).
//!
//! M2 adds the maintenance-event surface, parsed via
//! [`parse_management_event`]:
//!
//! - `repository.renamed` / `repository.transferred` — update the
//!   binding's display path (numeric id is durable).
//! - `installation_repositories.added` / `installation_repositories.removed`
//!   — refresh the install's repo allowlist; for `removed`, also
//!   revoke any matching project bindings.
//!
//! Every other event kind / action returns `None` from
//! [`parse_inbound`]; the webhook handler 200-OKs them to suppress
//! retries (GitHub treats anything in `[200, 299]` as a successful
//! delivery and never retries it).

use serde_json::Value;

use super::client::GITHUB_CHANNEL_TYPE;

/// The thread variants M1 handles.  Each maps to a different fetch +
/// post code path on the API client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitHubThreadKind {
    /// Issue (a `/repos/{o}/{r}/issues/{n}` resource).  Comments live
    /// at `/repos/{o}/{r}/issues/{n}/comments`.
    Issue,
    /// Pull request (a `/repos/{o}/{r}/pulls/{n}` resource).  Review
    /// comments live at `/repos/{o}/{r}/pulls/{n}/comments`; plain
    /// "issue comments" on a PR use the issue endpoint.
    PullRequest,
    /// Discussion (GraphQL-only; the `discussion.node_id` is the
    /// canonical handle).
    Discussion,
}

impl GitHubThreadKind {
    /// String form used in [`crate::ChatInboundMessage::thread_ref`]
    /// composite ids (`"issue"`/`"pull_request"`/`"discussion"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Issue => "issue",
            Self::PullRequest => "pull_request",
            Self::Discussion => "discussion",
        }
    }
}

/// Parsed GitHub webhook event.  Carries every field the dispatcher
/// needs to:
///
/// - look up `chat_project_bindings` by `repo_id`,
/// - mint an installation token via `installation_id`,
/// - fetch the full thread (issue / PR / discussion),
/// - and post a reply on the right resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedGitHubEvent {
    /// Numeric repository id (`repository.id`).  This is the durable
    /// key used in `chat_project_bindings.platform_project_id`.
    pub repo_id: String,
    /// Display-friendly repo owner (`repository.owner.login` for
    /// REST; `repository.owner.{login or name}` for GraphQL).
    pub repo_owner: String,
    /// Display-friendly repo name (`repository.name`).
    pub repo_name: String,
    /// Which sub-resource the comment lives under.
    pub thread_kind: GitHubThreadKind,
    /// Numeric issue / PR number (for discussions: the discussion
    /// number; the GraphQL node id lives in
    /// [`Self::discussion_node_id`]).
    pub thread_number: u32,
    /// Numeric comment id (`comment.id` for REST; `comment.databaseId`
    /// for GraphQL).
    pub comment_id: u64,
    /// Comment body in GFM (`comment.body`).
    pub comment_body: String,
    /// Comment author login (`comment.user.login`).
    pub commenter: String,
    /// Installation id (`installation.id`).  Used to mint a token.
    pub installation_id: u64,
    /// `X-GitHub-Delivery` UUID propagated by the webhook handler.
    /// Empty when the parser is invoked without header context.
    pub delivery_id: String,
    /// Optional discussion node id (`discussion.node_id`); set only
    /// for `discussion_comment` envelopes.  GraphQL replies need this
    /// because the discussion-comment mutation works in node-id
    /// space, not numeric.
    pub discussion_node_id: Option<String>,
    /// For `pull_request_review_comment` envelopes only: the SHA of
    /// the commit the comment is anchored to.
    pub commit_sha: Option<String>,
    /// For `pull_request_review_comment` envelopes only: the path of
    /// the file the comment is anchored to.
    pub file_path: Option<String>,
    /// For `pull_request_review_comment` envelopes only: the
    /// position-line within the file.
    pub line: Option<u32>,
    /// Channel type identifier (`"github"`).
    pub channel_type: &'static str,
    /// Unix-seconds timestamp parsed from `comment.created_at`.
    /// Falls back to `0` when the field is missing or unparseable.
    pub timestamp: u64,
}

/// Parse one of the inbound GitHub webhook envelopes M1 handles.
///
/// `event_type` is the value of the `X-GitHub-Event` request header
/// (`"issue_comment"`, `"pull_request_review_comment"`,
/// `"discussion_comment"`, ...).  `delivery_id` is the value of
/// `X-GitHub-Delivery` and is recorded into the returned event so the
/// dispatcher can dedup and propagate.  `raw` is the body as JSON.
///
/// Returns `None` for unhandled event_type / action combinations.
pub fn parse_inbound(
    event_type: &str,
    delivery_id: &str,
    raw: &Value,
) -> Option<ParsedGitHubEvent> {
    let action = raw.get("action").and_then(Value::as_str).unwrap_or("");

    match (event_type, action) {
        ("issue_comment", "created") => parse_issue_comment(delivery_id, raw),
        ("pull_request_review_comment", "created") => parse_pr_review_comment(delivery_id, raw),
        ("discussion_comment", "created") => parse_discussion_comment(delivery_id, raw),
        _ => None,
    }
}

fn parse_issue_comment(delivery_id: &str, raw: &Value) -> Option<ParsedGitHubEvent> {
    let repo = raw.get("repository")?;
    let issue = raw.get("issue")?;
    let comment = raw.get("comment")?;
    let installation = raw.get("installation")?;

    // GitHub conflates "issue comment on a PR" with "issue comment on
    // an issue" at this endpoint; the discriminator is
    // `issue.pull_request` (an object on PRs, missing on plain issues).
    let thread_kind = if issue.get("pull_request").is_some() {
        GitHubThreadKind::PullRequest
    } else {
        GitHubThreadKind::Issue
    };

    let timestamp = parse_rfc3339(comment.get("created_at").and_then(Value::as_str).unwrap_or(""));

    Some(ParsedGitHubEvent {
        repo_id: repo.get("id").map(|v| v.to_string()).unwrap_or_default(),
        repo_owner: repo.pointer("/owner/login").and_then(Value::as_str).unwrap_or("").to_string(),
        repo_name: repo.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
        thread_kind,
        thread_number: issue.get("number").and_then(Value::as_u64).unwrap_or(0) as u32,
        comment_id: comment.get("id").and_then(Value::as_u64).unwrap_or(0),
        comment_body: comment.get("body").and_then(Value::as_str).unwrap_or("").to_string(),
        commenter: comment.pointer("/user/login").and_then(Value::as_str).unwrap_or("").to_string(),
        installation_id: installation.get("id").and_then(Value::as_u64).unwrap_or(0),
        delivery_id: delivery_id.to_string(),
        discussion_node_id: None,
        commit_sha: None,
        file_path: None,
        line: None,
        channel_type: GITHUB_CHANNEL_TYPE,
        timestamp,
    })
}

fn parse_pr_review_comment(delivery_id: &str, raw: &Value) -> Option<ParsedGitHubEvent> {
    let repo = raw.get("repository")?;
    let pr = raw.get("pull_request")?;
    let comment = raw.get("comment")?;
    let installation = raw.get("installation")?;

    let timestamp = parse_rfc3339(comment.get("created_at").and_then(Value::as_str).unwrap_or(""));

    Some(ParsedGitHubEvent {
        repo_id: repo.get("id").map(|v| v.to_string()).unwrap_or_default(),
        repo_owner: repo.pointer("/owner/login").and_then(Value::as_str).unwrap_or("").to_string(),
        repo_name: repo.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
        thread_kind: GitHubThreadKind::PullRequest,
        thread_number: pr.get("number").and_then(Value::as_u64).unwrap_or(0) as u32,
        comment_id: comment.get("id").and_then(Value::as_u64).unwrap_or(0),
        comment_body: comment.get("body").and_then(Value::as_str).unwrap_or("").to_string(),
        commenter: comment.pointer("/user/login").and_then(Value::as_str).unwrap_or("").to_string(),
        installation_id: installation.get("id").and_then(Value::as_u64).unwrap_or(0),
        delivery_id: delivery_id.to_string(),
        discussion_node_id: None,
        commit_sha: comment.get("commit_id").and_then(Value::as_str).map(String::from),
        file_path: comment.get("path").and_then(Value::as_str).map(String::from),
        line: comment.get("line").and_then(Value::as_u64).map(|v| v as u32).or_else(|| {
            // GitHub historically used `original_line` / `position`.
            comment
                .get("original_line")
                .and_then(Value::as_u64)
                .or_else(|| comment.get("position").and_then(Value::as_u64))
                .map(|v| v as u32)
        }),
        channel_type: GITHUB_CHANNEL_TYPE,
        timestamp,
    })
}

fn parse_discussion_comment(delivery_id: &str, raw: &Value) -> Option<ParsedGitHubEvent> {
    let repo = raw.get("repository")?;
    let discussion = raw.get("discussion")?;
    let comment = raw.get("comment")?;
    let installation = raw.get("installation")?;

    let timestamp = parse_rfc3339(comment.get("created_at").and_then(Value::as_str).unwrap_or(""));

    Some(ParsedGitHubEvent {
        repo_id: repo.get("id").map(|v| v.to_string()).unwrap_or_default(),
        repo_owner: repo.pointer("/owner/login").and_then(Value::as_str).unwrap_or("").to_string(),
        repo_name: repo.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
        thread_kind: GitHubThreadKind::Discussion,
        thread_number: discussion.get("number").and_then(Value::as_u64).unwrap_or(0) as u32,
        comment_id: comment.get("id").and_then(Value::as_u64).unwrap_or(0),
        comment_body: comment.get("body").and_then(Value::as_str).unwrap_or("").to_string(),
        commenter: comment.pointer("/user/login").and_then(Value::as_str).unwrap_or("").to_string(),
        installation_id: installation.get("id").and_then(Value::as_u64).unwrap_or(0),
        delivery_id: delivery_id.to_string(),
        discussion_node_id: discussion.get("node_id").and_then(Value::as_str).map(String::from),
        commit_sha: None,
        file_path: None,
        line: None,
        channel_type: GITHUB_CHANNEL_TYPE,
        timestamp,
    })
}

/// Parse an RFC 3339 timestamp into Unix-seconds.  Returns 0 on any
/// failure (the dispatcher tolerates `0` — it falls back to its own
/// clock — so M1 doesn't need to surface the parse error).
fn parse_rfc3339(input: &str) -> u64 {
    chrono::DateTime::parse_from_rfc3339(input)
        .map(|dt| dt.timestamp() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// M2: maintenance-event surface (rename / transfer / install-repos)
// ---------------------------------------------------------------------------

/// GitHub-Channel M2: a parsed maintenance event.  These are events
/// that update the dispatcher's caches (project bindings + install
/// metadata) rather than triggering an agent invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedGitHubManagementEvent {
    /// `repository.renamed` or `repository.transferred` — the numeric
    /// `repo_id` is durable; the display `new_full_name` should be
    /// stamped into `chat_project_bindings.platform_project_path`.
    RepositoryRenamed {
        /// Numeric repo id (`repository.id`).
        repo_id: String,
        /// New display-friendly path (`repository.full_name`).
        new_full_name: String,
        /// Installation id, when carried (`installation.id`).
        installation_id: Option<u64>,
    },
    /// `installation_repositories.added` — repos newly accessible to the
    /// install.  Updates the install's cached allowlist.
    InstallationRepositoriesAdded {
        /// Installation id.
        installation_id: u64,
        /// Repos added in this event.
        repositories_added: Vec<GitHubInstallRepoRef>,
    },
    /// `installation_repositories.removed` — repos the install lost
    /// access to.  Bindings on these repos are revoked.
    InstallationRepositoriesRemoved {
        /// Installation id.
        installation_id: u64,
        /// Repos removed in this event.
        repositories_removed: Vec<GitHubInstallRepoRef>,
    },
    /// GitHub-Channel M3: `installation.deleted` — the installer
    /// revoked the App.  The supervisor marks the matching
    /// `chat_org_installs` row as `revoked_at = now()` and revokes
    /// every `chat_project_bindings` row scoped to that install's
    /// repos.
    InstallationDeleted {
        /// Installation id.
        installation_id: u64,
        /// Repos last known to be accessible to this install (carried
        /// on the delete envelope so the dispatcher can revoke
        /// bindings without re-querying).
        repositories: Vec<GitHubInstallRepoRef>,
    },
}

/// GitHub-Channel M2: lightweight reference to a repo carried inside
/// an `installation_repositories` event.  Same shape as the install
/// metadata's `repos[]` entries.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GitHubInstallRepoRef {
    /// Numeric repo id (durable).
    pub id: u64,
    /// Display-friendly name.
    pub name: String,
    /// Display-friendly `owner/name` path.
    pub full_name: String,
}

/// GitHub-Channel M2: parse a maintenance-event envelope.  Returns
/// `None` for any `(event_type, action)` combination M2 does not
/// handle.
pub fn parse_management_event(
    event_type: &str,
    raw: &serde_json::Value,
) -> Option<ParsedGitHubManagementEvent> {
    let action = raw.get("action").and_then(serde_json::Value::as_str).unwrap_or("");
    match (event_type, action) {
        ("repository", "renamed") | ("repository", "transferred") => parse_repo_renamed(raw),
        ("installation_repositories", "added") => parse_install_repos_added(raw),
        ("installation_repositories", "removed") => parse_install_repos_removed(raw),
        ("installation", "deleted") => parse_installation_deleted(raw),
        _ => None,
    }
}

fn parse_installation_deleted(raw: &serde_json::Value) -> Option<ParsedGitHubManagementEvent> {
    let installation_id = raw.pointer("/installation/id").and_then(serde_json::Value::as_u64)?;
    let repos = raw
        .get("repositories")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    Some(ParsedGitHubManagementEvent::InstallationDeleted {
        installation_id,
        repositories: repos.iter().map(parse_repo_ref).collect(),
    })
}

fn parse_repo_renamed(raw: &serde_json::Value) -> Option<ParsedGitHubManagementEvent> {
    let repo = raw.get("repository")?;
    let repo_id = repo.get("id").map(|v| v.to_string())?;
    let new_full_name = repo
        .get("full_name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    let installation_id = raw.pointer("/installation/id").and_then(serde_json::Value::as_u64);
    Some(ParsedGitHubManagementEvent::RepositoryRenamed {
        repo_id,
        new_full_name,
        installation_id,
    })
}

fn parse_install_repos_added(raw: &serde_json::Value) -> Option<ParsedGitHubManagementEvent> {
    let installation_id = raw.pointer("/installation/id").and_then(serde_json::Value::as_u64)?;
    let repos = raw
        .get("repositories_added")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    Some(ParsedGitHubManagementEvent::InstallationRepositoriesAdded {
        installation_id,
        repositories_added: repos.iter().map(parse_repo_ref).collect(),
    })
}

fn parse_install_repos_removed(raw: &serde_json::Value) -> Option<ParsedGitHubManagementEvent> {
    let installation_id = raw.pointer("/installation/id").and_then(serde_json::Value::as_u64)?;
    let repos = raw
        .get("repositories_removed")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    Some(
        ParsedGitHubManagementEvent::InstallationRepositoriesRemoved {
            installation_id,
            repositories_removed: repos.iter().map(parse_repo_ref).collect(),
        },
    )
}

fn parse_repo_ref(value: &serde_json::Value) -> GitHubInstallRepoRef {
    GitHubInstallRepoRef {
        id: value.get("id").and_then(serde_json::Value::as_u64).unwrap_or(0),
        name: value.get("name").and_then(serde_json::Value::as_str).unwrap_or("").to_string(),
        full_name: value
            .get("full_name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string(),
    }
}
