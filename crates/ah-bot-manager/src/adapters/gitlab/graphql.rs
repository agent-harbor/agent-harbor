// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GraphQL query construction + response parsing for
//! [`super::client::GitLabApiClient::fetch_issue`]-style calls.
//!
//! GitLab's GraphQL schema lets us fetch an issue + its discussions
//! (each containing notes) in a single round-trip.  The query selects
//! the body, author, createdAt, and the first 50 discussions; each
//! discussion's `nodes.notes.nodes` carries every note in the
//! discussion.
//!
//! Discussions are GitLab's resolvable sub-threads — every note
//! belongs to exactly one discussion (top-level notes form their own
//! single-note discussion).  AH preserves the discussion structure in
//! the [`crate::BoundedThread::metadata`] JSON under the
//! `discussions` key so the agent can highlight the triggering
//! discussion.
//!
//! ## Truncation policy
//!
//! When the total note count across all discussions exceeds the
//! configured budget, the parser:
//!
//! 1. Always keeps the issue / MR body (it's the primary context).
//! 2. Keeps the most-recent N notes across the union of all
//!    discussions (sorted by `createdAt`).
//! 3. Preserves the per-discussion grouping in the `metadata` JSON
//!    so the agent can still see which note belongs to which sub-
//!    thread.

use serde_json::Value;

use super::client::GitLabError;
use crate::conversational_channel::{BoundedThread, InboundMessage};

/// Build the JSON body for an issue GraphQL query.
///
/// `project_full_path` is GitLab's `path_with_namespace` (e.g.
/// `acme/demo`).  `iid` is the issue's project-internal id (string-
/// encoded for the GraphQL `ID!` scalar).
pub fn build_issue_query(project_full_path: &str, iid: u32) -> Value {
    serde_json::json!({
        "query": ISSUE_QUERY,
        "variables": {
            "projectPath": project_full_path,
            "iid": iid.to_string(),
        },
    })
}

/// GraphQL query: an issue + its discussions + each discussion's
/// notes.
pub const ISSUE_QUERY: &str = r#"
query Issue($projectPath: ID!, $iid: String!) {
  project(fullPath: $projectPath) {
    issue(iid: $iid) {
      title
      description
      state
      webUrl
      createdAt
      author { username }
      discussions(first: 50) {
        nodes {
          id
          resolved
          notes(first: 100) {
            nodes {
              id
              body
              author { username }
              createdAt
              resolvable
              resolved
            }
          }
        }
      }
    }
  }
}
"#;

/// Parse a GraphQL response into a [`BoundedThread`].
///
/// `budget` caps the total note count across all discussions (use
/// [`super::client::DEFAULT_THREAD_BUDGET`] for production).  The
/// issue body is always kept verbatim.  The per-discussion grouping
/// is surfaced in [`BoundedThread::metadata`] under
/// `metadata["discussions"]` as a JSON-string array of
/// `{id, resolved, note_ids}` objects.
pub fn parse_thread_response(value: &Value, budget: usize) -> Result<BoundedThread, GitLabError> {
    // Surface any top-level GraphQL `errors` array as a GitLabError.
    if let Some(errors) = value.get("errors").and_then(Value::as_array) {
        if !errors.is_empty() {
            let msg = errors
                .iter()
                .filter_map(|e| e.get("message").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(GitLabError::Api {
                status: 200,
                message: format!("GraphQL errors: {msg}"),
            });
        }
    }

    let issue = value
        .pointer("/data/project/issue")
        .ok_or_else(|| GitLabError::Http("GraphQL response missing project.issue node".into()))?;

    let title = issue.get("title").and_then(Value::as_str).unwrap_or("").to_string();
    let body = issue.get("description").and_then(Value::as_str).unwrap_or("").to_string();
    let state = issue.get("state").and_then(Value::as_str).unwrap_or("").to_string();
    let web_url = issue.get("webUrl").and_then(Value::as_str).unwrap_or("").to_string();
    let author = issue
        .pointer("/author/username")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let created_at = issue.get("createdAt").and_then(Value::as_str).unwrap_or("").to_string();

    // Flatten every note across all discussions; remember which
    // discussion each came from so we can rebuild the grouping after
    // truncation.
    let discussions = issue
        .pointer("/discussions/nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    #[derive(Debug, Clone)]
    struct FlatNote {
        discussion_id: String,
        platform_note_id: String,
        body: String,
        author: String,
        created_at_ts: i64,
    }

    let mut flat: Vec<FlatNote> = Vec::new();
    let mut discussion_meta: Vec<(String, bool)> = Vec::new();
    for d in &discussions {
        let did = d.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        let resolved = d.get("resolved").and_then(Value::as_bool).unwrap_or(false);
        discussion_meta.push((did.clone(), resolved));
        let notes =
            d.pointer("/notes/nodes").and_then(Value::as_array).cloned().unwrap_or_default();
        for n in notes {
            flat.push(FlatNote {
                discussion_id: did.clone(),
                platform_note_id: n.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
                body: n.get("body").and_then(Value::as_str).unwrap_or("").to_string(),
                author: n
                    .pointer("/author/username")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                created_at_ts: n
                    .get("createdAt")
                    .and_then(Value::as_str)
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| dt.timestamp())
                    .unwrap_or(0),
            });
        }
    }

    // Sort by createdAt ascending so the comments vector is monotonic.
    flat.sort_by_key(|n| n.created_at_ts);

    // Apply truncation: keep the latest `budget` notes.  When the
    // count fits within budget, no-op.
    let total = flat.len();
    let kept: Vec<FlatNote> = if total <= budget {
        flat
    } else {
        flat.into_iter().skip(total - budget).collect()
    };

    let latest_message = kept.last().map(|n| n.platform_note_id.clone());

    let comments: Vec<InboundMessage> = kept
        .iter()
        .map(|n| InboundMessage {
            channel_type: super::client::GITLAB_CHANNEL_TYPE.to_string(),
            platform_message_id: n.platform_note_id.clone(),
            platform_chat_id: String::new(),
            platform_user_id: n.author.clone(),
            author_display: Some(n.author.clone()),
            body: n.body.clone(),
            timestamp: n.created_at_ts,
            thread_ref: Some(n.discussion_id.clone()),
        })
        .collect();

    let mut metadata = std::collections::HashMap::new();
    metadata.insert("kind".to_string(), "issue".to_string());
    if !state.is_empty() {
        metadata.insert("state".to_string(), state);
    }
    if !author.is_empty() {
        metadata.insert("author".to_string(), author);
    }
    if !web_url.is_empty() {
        metadata.insert("web_url".to_string(), web_url);
    }
    if !created_at.is_empty() {
        metadata.insert("created_at".to_string(), created_at);
    }

    // Surface the per-discussion grouping as a JSON string in
    // metadata["discussions"].  Each entry: `{ id, resolved, note_ids }`.
    let mut discussions_json = Vec::new();
    for (did, resolved) in &discussion_meta {
        let note_ids: Vec<String> = kept
            .iter()
            .filter(|n| &n.discussion_id == did)
            .map(|n| n.platform_note_id.clone())
            .collect();
        discussions_json.push(serde_json::json!({
            "id": did,
            "resolved": resolved,
            "note_ids": note_ids,
        }));
    }
    if !discussions_json.is_empty() {
        metadata.insert(
            "discussions".to_string(),
            serde_json::to_string(&discussions_json).unwrap_or_else(|_| "[]".to_string()),
        );
    }

    Ok(BoundedThread {
        title,
        body,
        comments,
        metadata,
        latest_message,
    })
}
