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
