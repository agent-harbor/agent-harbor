// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GraphQL query construction + response parsing for
//! `fetch_thread`-style calls.
//!
//! The M1 query unifies issues and pull requests under
//! `repository.issueOrPullRequest(number)`.  GitHub's GraphQL schema
//! lets us fetch the body, the author, the createdAt, and the latest
//! 100 comments in a single round-trip; the comment node's
//! `databaseId` matches the numeric id propagated by REST webhooks
//! (so the dispatcher can correlate the triggering comment).
//!
//! Discussions go through a separate query because GraphQL doesn't
//! conflate them with issues/PRs at the union-type level.
//!
//! ## Truncation policy
//!
//! When the total comment count exceeds the configured budget, the
//! adapter:
//!
//! 1. Always keeps the issue / PR body (it's the primary context).
//! 2. Keeps the most-recent N-1 comments.
//! 3. Keeps the comment whose `databaseId` matches the dispatcher's
//!    `triggering_comment_id` (so the agent sees the comment that
//!    prompted the invocation, even if it's older than the budget).
//!
//! The policy lives in [`apply_truncation`] and is unit-tested with
//! the M1 contract.

use serde_json::Value;

use super::client::GitHubError;
use super::events::GitHubThreadKind;
use crate::conversational_channel::{BoundedThread, InboundMessage};

/// Build the JSON body for an issue-or-pull-request GraphQL query.
pub fn build_issue_or_pull_request_query(owner: &str, repo: &str, number: u32) -> Value {
    serde_json::json!({
        "query": ISSUE_OR_PULL_REQUEST_QUERY,
        "variables": {
            "owner": owner,
            "name": repo,
            "number": number,
        },
    })
}

/// Build the JSON body for a discussion GraphQL query.
pub fn build_discussion_query(owner: &str, repo: &str, number: u32) -> Value {
    serde_json::json!({
        "query": DISCUSSION_QUERY,
        "variables": {
            "owner": owner,
            "name": repo,
            "number": number,
        },
    })
}

/// M3: build the JSON body for a paginated issue-or-pull-request
/// query.  When `after` is `Some`, the GraphQL `comments(first: 100,
/// after: <cursor>)` form is used; otherwise the first page is
/// requested.
pub fn build_issue_or_pull_request_query_paginated(
    owner: &str,
    repo: &str,
    number: u32,
    after: Option<&str>,
) -> Value {
    let after_val = after.map(|s| s.to_string()).map(Value::String).unwrap_or(Value::Null);
    serde_json::json!({
        "query": ISSUE_OR_PULL_REQUEST_PAGINATED_QUERY,
        "variables": {
            "owner": owner,
            "name": repo,
            "number": number,
            "after": after_val,
        },
    })
}

/// M3: build the JSON body for a paginated discussion query.
pub fn build_discussion_query_paginated(
    owner: &str,
    repo: &str,
    number: u32,
    after: Option<&str>,
) -> Value {
    let after_val = after.map(|s| s.to_string()).map(Value::String).unwrap_or(Value::Null);
    serde_json::json!({
        "query": DISCUSSION_PAGINATED_QUERY,
        "variables": {
            "owner": owner,
            "name": repo,
            "number": number,
            "after": after_val,
        },
    })
}

/// The unified issue-or-pull-request query.  GitHub returns the
/// matching union member under
/// `data.repository.issueOrPullRequest`.
pub const ISSUE_OR_PULL_REQUEST_QUERY: &str = r#"
query IssueOrPullRequest($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    issueOrPullRequest(number: $number) {
      ... on Issue {
        title
        body
        state
        url
        createdAt
        author { login }
        comments(first: 100) {
          nodes { body author { login } createdAt databaseId }
        }
      }
      ... on PullRequest {
        title
        body
        state
        url
        createdAt
        author { login }
        comments(first: 100) {
          nodes { body author { login } createdAt databaseId }
        }
      }
    }
  }
}
"#;

/// The discussion query.
pub const DISCUSSION_QUERY: &str = r#"
query Discussion($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    discussion(number: $number) {
      title
      body
      url
      createdAt
      author { login }
      id
      comments(first: 100) {
        nodes { body author { login } createdAt databaseId id }
      }
    }
  }
}
"#;

/// M3: paginated variant of [`ISSUE_OR_PULL_REQUEST_QUERY`].  Adds
/// `pageInfo { hasNextPage, endCursor }` + an `$after` variable so the
/// caller can walk all pages.
pub const ISSUE_OR_PULL_REQUEST_PAGINATED_QUERY: &str = r#"
query IssueOrPullRequestPaginated($owner: String!, $name: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    issueOrPullRequest(number: $number) {
      ... on Issue {
        title
        body
        state
        url
        createdAt
        author { login }
        comments(first: 100, after: $after) {
          nodes { body author { login } createdAt databaseId }
          pageInfo { hasNextPage endCursor }
        }
      }
      ... on PullRequest {
        title
        body
        state
        url
        createdAt
        author { login }
        comments(first: 100, after: $after) {
          nodes { body author { login } createdAt databaseId }
          pageInfo { hasNextPage endCursor }
        }
      }
    }
  }
}
"#;

/// M3: paginated discussion query.  Same extension as
/// [`ISSUE_OR_PULL_REQUEST_PAGINATED_QUERY`].
pub const DISCUSSION_PAGINATED_QUERY: &str = r#"
query DiscussionPaginated($owner: String!, $name: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    discussion(number: $number) {
      title
      body
      url
      createdAt
      author { login }
      id
      comments(first: 100, after: $after) {
        nodes { body author { login } createdAt databaseId id }
        pageInfo { hasNextPage endCursor }
      }
    }
  }
}
"#;

/// Type alias for the [`extract_page`] return value: `(comment_nodes, Some((has_next, end_cursor)))`.
pub type ExtractedPage = (Vec<Value>, Option<(bool, Option<String>)>);

/// M3: extract one page's comments + page info from a paginated
/// GraphQL response.  Returns `(comment_nodes, Some((has_next, end_cursor)))`
/// on success, or an error string when the response shape is
/// unexpected.
pub fn extract_page(value: &Value, kind: GitHubThreadKind) -> Result<ExtractedPage, String> {
    // Surface GraphQL errors.
    if let Some(errors) = value.get("errors").and_then(Value::as_array) {
        if !errors.is_empty() {
            let msg = errors
                .iter()
                .filter_map(|e| e.get("message").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(format!("GraphQL errors: {msg}"));
        }
    }

    let node = match kind {
        GitHubThreadKind::Discussion => value.pointer("/data/repository/discussion"),
        _ => value.pointer("/data/repository/issueOrPullRequest"),
    };
    let node = node.ok_or_else(|| "extract_page: missing thread node".to_string())?;
    let nodes = node
        .pointer("/comments/nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let page_info = node.pointer("/comments/pageInfo").map(|pi| {
        let has_next = pi.get("hasNextPage").and_then(Value::as_bool).unwrap_or(false);
        let end_cursor = pi.get("endCursor").and_then(Value::as_str).map(String::from);
        (has_next, end_cursor)
    });
    Ok((nodes, page_info))
}

/// M3: parse a thread response using the supplied comments vector
/// (typically the concatenation of all paginated pages).  The first
/// argument's `comments.nodes` field is ignored — the caller has
/// already concatenated pages outside the response.
pub fn parse_thread_response_with_comments(
    value: &Value,
    kind: GitHubThreadKind,
    triggering_comment_id: Option<u64>,
    budget: usize,
    comments: Vec<Value>,
) -> Result<BoundedThread, GitHubError> {
    parse_thread_response_impl(value, kind, triggering_comment_id, budget, Some(comments))
}

/// Parse a GraphQL response into a [`BoundedThread`].
///
/// `kind` carries the thread variant so the metadata's `"kind"`
/// entry is set correctly.  `triggering_comment_id`, when `Some`,
/// pins one comment as the dispatcher's target — the truncation
/// policy preserves it even when older comments are dropped.
/// `budget` caps the comment count (use [`super::client::DEFAULT_THREAD_BUDGET`]
/// for production).
pub fn parse_thread_response(
    value: &Value,
    kind: GitHubThreadKind,
    triggering_comment_id: Option<u64>,
    budget: usize,
) -> Result<BoundedThread, GitHubError> {
    parse_thread_response_impl(value, kind, triggering_comment_id, budget, None)
}

fn parse_thread_response_impl(
    value: &Value,
    kind: GitHubThreadKind,
    triggering_comment_id: Option<u64>,
    budget: usize,
    comments_override: Option<Vec<Value>>,
) -> Result<BoundedThread, GitHubError> {
    // Surface any top-level GraphQL `errors` array as a GitHubError.
    if let Some(errors) = value.get("errors").and_then(Value::as_array) {
        if !errors.is_empty() {
            let msg = errors
                .iter()
                .filter_map(|e| e.get("message").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(GitHubError::Api {
                status: 200,
                message: format!("GraphQL errors: {msg}"),
            });
        }
    }

    let node = match kind {
        GitHubThreadKind::Discussion => value.pointer("/data/repository/discussion"),
        _ => value.pointer("/data/repository/issueOrPullRequest"),
    };
    let node =
        node.ok_or_else(|| GitHubError::Http("GraphQL response missing thread node".into()))?;

    let title = node.get("title").and_then(Value::as_str).unwrap_or("").to_string();
    let body = node.get("body").and_then(Value::as_str).unwrap_or("").to_string();
    let state = node.get("state").and_then(Value::as_str).unwrap_or("").to_string();
    let url = node.get("url").and_then(Value::as_str).unwrap_or("").to_string();
    let author = node.pointer("/author/login").and_then(Value::as_str).unwrap_or("").to_string();
    let created_at = node.get("createdAt").and_then(Value::as_str).unwrap_or("").to_string();

    let comments_nodes = comments_override.unwrap_or_else(|| {
        node.pointer("/comments/nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    });

    let mut all_comments: Vec<(u64, InboundMessage)> = comments_nodes
        .iter()
        .map(|c| {
            let database_id = c.get("databaseId").and_then(Value::as_u64).unwrap_or(0);
            let body = c.get("body").and_then(Value::as_str).unwrap_or("").to_string();
            let author =
                c.pointer("/author/login").and_then(Value::as_str).unwrap_or("").to_string();
            let ts = c
                .get("createdAt")
                .and_then(Value::as_str)
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.timestamp())
                .unwrap_or(0);
            (
                database_id,
                InboundMessage {
                    channel_type: "github".to_string(),
                    platform_message_id: database_id.to_string(),
                    platform_chat_id: String::new(),
                    platform_user_id: author.clone(),
                    author_display: Some(author),
                    body,
                    timestamp: ts,
                    thread_ref: None,
                },
            )
        })
        .collect();

    let truncated = apply_truncation(&mut all_comments, triggering_comment_id, budget);
    let comments: Vec<InboundMessage> = truncated.into_iter().map(|(_, m)| m).collect();

    let latest_message = comments.last().map(|m| m.platform_message_id.clone());

    let mut metadata = std::collections::HashMap::new();
    metadata.insert("kind".to_string(), kind.as_str().to_string());
    if !state.is_empty() {
        metadata.insert("state".to_string(), state);
    }
    if !author.is_empty() {
        metadata.insert("author".to_string(), author);
    }
    if !url.is_empty() {
        metadata.insert("html_url".to_string(), url);
    }
    if !created_at.is_empty() {
        metadata.insert("created_at".to_string(), created_at);
    }
    if let Some(id) = node.get("id").and_then(Value::as_str) {
        metadata.insert("node_id".to_string(), id.to_string());
    }

    Ok(BoundedThread {
        title,
        body,
        comments,
        metadata,
        latest_message,
    })
}

/// Apply the M1 truncation policy:
///
/// - When `comments.len() <= budget`, return everything as-is
///   (sorted ascending by id, the GraphQL order).
/// - With a triggering id: keep the latest `budget - 1` comments +
///   the triggering comment (so the agent always sees the comment
///   that prompted the invocation, even if it's older than the
///   budget window).  The triggering comment is inserted at its
///   sorted position so the ordering remains monotonic.
/// - Without a triggering id: keep the latest `budget` comments.
///
/// Returns the kept `(id, message)` tuples in ascending id order.
pub fn apply_truncation(
    comments: &mut Vec<(u64, InboundMessage)>,
    triggering_comment_id: Option<u64>,
    budget: usize,
) -> Vec<(u64, InboundMessage)> {
    comments.sort_by_key(|(id, _)| *id);

    if comments.len() <= budget {
        return std::mem::take(comments);
    }

    // How many "latest" comments do we keep?  Reserve a slot for the
    // triggering comment when set, so the total never exceeds budget.
    let keep_latest = if triggering_comment_id.is_some() {
        budget.saturating_sub(1)
    } else {
        budget
    };
    let split_at = comments.len().saturating_sub(keep_latest);
    let mut older = comments.drain(..split_at).collect::<Vec<_>>();
    let latest = std::mem::take(comments);

    // If the triggering comment is in the older set, pull it forward
    // so the agent sees it; otherwise just return `latest`.
    let mut kept: Vec<(u64, InboundMessage)> = latest;
    if let Some(target) = triggering_comment_id {
        if let Some(idx) = older.iter().position(|(id, _)| *id == target) {
            let entry = older.remove(idx);
            kept.insert(0, entry);
            // Re-sort so the triggering comment lives at its id-ordered
            // position rather than always at the front.
            kept.sort_by_key(|(id, _)| *id);
        }
    }
    kept
}
