// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GraphQL query construction + response parsing for Linear.
//!
//! Linear's GraphQL schema lets us fetch an issue + every comment in
//! one round-trip.  The parser builds a [`BoundedThread`] preserving
//! the parent → tree structure: each comment carries an optional
//! `parent.id`, and the truncation policy keeps the triggering
//! comment's full ancestor chain even when older comments are dropped.

use serde_json::Value;

use super::client::LinearError;
use crate::conversational_channel::{BoundedThread, InboundMessage};

/// Default truncation budget for [`parse_thread_response`].
pub const DEFAULT_THREAD_BUDGET: usize = 50;

/// GraphQL query: an issue + every comment + cycle/project context
/// (Linear-Channel M2).  Project + cycle fields are optional in
/// Linear's schema; when an issue has neither, the response simply
/// elides those nodes.
pub const ISSUE_QUERY: &str = r#"
query IssueWithComments($id: String!) {
  issue(id: $id) {
    id
    identifier
    title
    description
    state { name }
    assignee { id name }
    project { id name targetDate lead { id name } }
    cycle { id name endsAt }
    comments(first: 100) {
      nodes {
        id
        body
        user { id name }
        createdAt
        parent { id }
      }
    }
  }
}
"#;

/// Build the JSON body for the issue-with-comments query.
pub fn build_issue_query(issue_id: &str) -> Value {
    serde_json::json!({
        "query": ISSUE_QUERY,
        "variables": { "id": issue_id },
    })
}

/// Parse a GraphQL response into a [`BoundedThread`].
///
/// `budget` caps the comment count.  The issue body is always kept
/// verbatim.  The truncation policy keeps the most-recent `budget`
/// comments while preserving the full ancestor chain of
/// `triggering_comment_id` when supplied.
pub fn parse_thread_response(
    value: &Value,
    budget: usize,
    triggering_comment_id: Option<&str>,
) -> Result<BoundedThread, LinearError> {
    if let Some(errors) = value.get("errors").and_then(Value::as_array) {
        if !errors.is_empty() {
            let msg = errors
                .iter()
                .filter_map(|e| e.get("message").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(LinearError::Api {
                message: format!("GraphQL errors: {msg}"),
            });
        }
    }

    let issue = value
        .pointer("/data/issue")
        .ok_or_else(|| LinearError::Http("GraphQL response missing data.issue node".into()))?;

    let title = issue.get("title").and_then(Value::as_str).unwrap_or("").to_string();
    let body = issue.get("description").and_then(Value::as_str).unwrap_or("").to_string();
    let state = issue.pointer("/state/name").and_then(Value::as_str).unwrap_or("").to_string();
    let identifier = issue.get("identifier").and_then(Value::as_str).unwrap_or("").to_string();
    let assignee_name = issue
        .pointer("/assignee/name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let assignee_id =
        issue.pointer("/assignee/id").and_then(Value::as_str).unwrap_or("").to_string();

    #[derive(Debug, Clone)]
    struct FlatComment {
        id: String,
        parent_id: Option<String>,
        body: String,
        author_id: String,
        author_name: String,
        created_at_ts: i64,
    }

    let raw_comments = issue
        .pointer("/comments/nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut flat: Vec<FlatComment> = raw_comments
        .iter()
        .map(|c| FlatComment {
            id: c.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
            parent_id: c
                .pointer("/parent/id")
                .and_then(Value::as_str)
                .map(String::from)
                .filter(|s| !s.is_empty()),
            body: c.get("body").and_then(Value::as_str).unwrap_or("").to_string(),
            author_id: c.pointer("/user/id").and_then(Value::as_str).unwrap_or("").to_string(),
            author_name: c.pointer("/user/name").and_then(Value::as_str).unwrap_or("").to_string(),
            created_at_ts: c
                .get("createdAt")
                .and_then(Value::as_str)
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.timestamp())
                .unwrap_or(0),
        })
        .collect();
    flat.sort_by_key(|c| c.created_at_ts);

    let total = flat.len();
    let kept: Vec<FlatComment> = if total <= budget {
        flat
    } else if let Some(trig_id) = triggering_comment_id {
        // Build the ancestor chain of the triggering comment from a
        // parent map, then keep that chain + the most-recent
        // (budget - chain_size) comments.
        let parent_lookup: std::collections::HashMap<String, Option<String>> =
            flat.iter().map(|c| (c.id.clone(), c.parent_id.clone())).collect();
        let mut chain: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut cursor = Some(trig_id.to_string());
        while let Some(cur) = cursor {
            chain.insert(cur.clone());
            cursor = parent_lookup.get(&cur).cloned().flatten();
        }
        // Partition: chain-members are always kept; remaining slots go
        // to the most-recent non-chain comments.
        let mut keep: Vec<FlatComment> =
            flat.iter().filter(|c| chain.contains(&c.id)).cloned().collect();
        let chain_count = keep.len();
        let remaining = budget.saturating_sub(chain_count);
        let non_chain: Vec<FlatComment> =
            flat.iter().filter(|c| !chain.contains(&c.id)).cloned().collect();
        let start = non_chain.len().saturating_sub(remaining);
        keep.extend(non_chain.into_iter().skip(start));
        keep.sort_by_key(|c| c.created_at_ts);
        keep
    } else {
        flat.into_iter().skip(total - budget).collect()
    };

    let latest_message = triggering_comment_id
        .map(String::from)
        .or_else(|| kept.last().map(|c| c.id.clone()));

    let comments: Vec<InboundMessage> = kept
        .iter()
        .map(|c| InboundMessage {
            channel_type: super::client::LINEAR_CHANNEL_TYPE.to_string(),
            platform_message_id: c.id.clone(),
            platform_chat_id: String::new(),
            platform_user_id: c.author_id.clone(),
            author_display: Some(c.author_name.clone()),
            body: c.body.clone(),
            timestamp: c.created_at_ts,
            // Preserve parent threading via thread_ref.
            thread_ref: c.parent_id.clone(),
        })
        .collect();

    let mut metadata = std::collections::HashMap::new();
    metadata.insert("kind".to_string(), "linear_issue".to_string());
    if !identifier.is_empty() {
        metadata.insert("identifier".to_string(), identifier);
    }
    if !state.is_empty() {
        metadata.insert("state".to_string(), state);
    }
    if !assignee_name.is_empty() {
        metadata.insert("assignee".to_string(), assignee_name);
    }
    if !assignee_id.is_empty() {
        metadata.insert("assignee_id".to_string(), assignee_id);
    }

    // Linear-Channel M2: cycle + project awareness.  Folded into
    // metadata when present so the agent's invocation prompt can
    // surface "this issue is in cycle X (5 days remaining) under
    // project Y".
    if let Some(project) = issue.get("project").filter(|v| !v.is_null()) {
        if let Some(name) = project.get("name").and_then(Value::as_str) {
            if !name.is_empty() {
                metadata.insert("project_name".to_string(), name.to_string());
            }
        }
        if let Some(id) = project.get("id").and_then(Value::as_str) {
            if !id.is_empty() {
                metadata.insert("project_id".to_string(), id.to_string());
            }
        }
        if let Some(target) = project.get("targetDate").and_then(Value::as_str) {
            if !target.is_empty() {
                metadata.insert("project_target_date".to_string(), target.to_string());
            }
        }
        if let Some(lead_name) = project.pointer("/lead/name").and_then(Value::as_str) {
            if !lead_name.is_empty() {
                metadata.insert("project_lead".to_string(), lead_name.to_string());
            }
        }
        if let Some(lead_id) = project.pointer("/lead/id").and_then(Value::as_str) {
            if !lead_id.is_empty() {
                metadata.insert("project_lead_id".to_string(), lead_id.to_string());
            }
        }
    }
    if let Some(cycle) = issue.get("cycle").filter(|v| !v.is_null()) {
        if let Some(name) = cycle.get("name").and_then(Value::as_str) {
            if !name.is_empty() {
                metadata.insert("cycle_name".to_string(), name.to_string());
            }
        }
        if let Some(id) = cycle.get("id").and_then(Value::as_str) {
            if !id.is_empty() {
                metadata.insert("cycle_id".to_string(), id.to_string());
            }
        }
        if let Some(ends_at) = cycle.get("endsAt").and_then(Value::as_str) {
            if !ends_at.is_empty() {
                metadata.insert("cycle_ends_at".to_string(), ends_at.to_string());
            }
        }
    }

    // Surface the parent-id map as JSON so downstream consumers can
    // walk the tree.
    let parent_map: Vec<serde_json::Value> = comments
        .iter()
        .filter_map(|c| {
            c.thread_ref.as_ref().map(|p| {
                serde_json::json!({
                    "id": c.platform_message_id.clone(),
                    "parent_id": p,
                })
            })
        })
        .collect();
    if !parent_map.is_empty() {
        metadata.insert(
            "parent_tree".to_string(),
            serde_json::to_string(&parent_map).unwrap_or_else(|_| "[]".to_string()),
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
