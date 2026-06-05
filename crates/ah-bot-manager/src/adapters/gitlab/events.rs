// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitLab webhook envelope parser.
//!
//! GitLab publishes per-event JSON envelopes whose shape varies by
//! `object_kind`.  M1 scope:
//!
//! - `Note Hook` (`object_kind: "note"`) — a new note on an issue, MR,
//!   or epic.  Triggers the agent invocation path.  The
//!   `object_attributes.noteable_type` field distinguishes between
//!   `Issue`, `MergeRequest`, and `Epic`.  When the note replies inside
//!   an existing discussion thread, `object_attributes.discussion_id`
//!   carries the discussion handle so the outbound reply preserves the
//!   threaded UX.
//! - `Issue Hook` / `Merge Request Hook` — currently parsed for
//!   metadata only; they do NOT invoke the agent in M1.  These exist
//!   so the dispatcher can ack other inbound payloads with a 200 OK
//!   without unknown-event-kind churn.
//!
//! Every other event kind returns `None` from [`parse_inbound`]; the
//! webhook handler 200-OKs those to suppress GitLab retries.

use serde_json::Value;

use super::client::GITLAB_CHANNEL_TYPE;

/// The thread variants M1 handles.  Each maps to a different fetch +
/// post code path on the API client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitLabThreadKind {
    /// Issue (`/projects/{id}/issues/{iid}`).  Notes live at
    /// `/projects/{id}/issues/{iid}/notes`.
    Issue,
    /// Merge request (`/projects/{id}/merge_requests/{iid}`).  Notes
    /// live at `/projects/{id}/merge_requests/{iid}/notes`.
    MergeRequest,
    /// Epic (`/groups/{group_id}/epics/{iid}`).  Notes live at
    /// `/groups/{group_id}/epics/{iid}/notes`.  Epics are group-level
    /// (not project-level).
    Epic,
}

impl GitLabThreadKind {
    /// String form used in [`crate::ChatInboundMessage::thread_ref`]
    /// composite ids (`"issue"`/`"merge_request"`/`"epic"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Issue => "issue",
            Self::MergeRequest => "merge_request",
            Self::Epic => "epic",
        }
    }

    /// Parse the `noteable_type` field GitLab emits inside a Note Hook
    /// envelope.  Returns `None` for any value M1 does not handle.
    pub fn from_noteable_type(value: &str) -> Option<Self> {
        match value {
            "Issue" => Some(Self::Issue),
            "MergeRequest" => Some(Self::MergeRequest),
            "Epic" => Some(Self::Epic),
            _ => None,
        }
    }
}

/// Parsed GitLab webhook event.  Carries every field the dispatcher
/// needs to:
///
/// - look up `chat_project_bindings` by `project_id`,
/// - fetch the full thread (issue / MR / epic),
/// - and post a reply on the right resource (preserving discussion
///   threading when `discussion_id` is set).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedGitLabEvent {
    /// Numeric project id (`project.id`).  Durable key used in
    /// `chat_project_bindings.platform_project_id`.  `0` for Epic
    /// events (no `project` field on those envelopes).
    pub project_id: u64,
    /// Display-friendly project path (`project.path_with_namespace`).
    /// Empty for Epic events.
    pub project_path: String,
    /// Group id (carried on Epic events; `0` otherwise).
    pub group_id: u64,
    /// Which sub-resource the note lives under.
    pub thread_kind: GitLabThreadKind,
    /// Numeric issue / MR / epic iid (issue-internal id, scoped to
    /// the project or group).
    pub thread_iid: u32,
    /// Numeric note id (`object_attributes.id`).
    pub note_id: u64,
    /// Note body in Markdown (`object_attributes.note`).
    pub body: String,
    /// Note author username (`user.username`).
    pub commenter: String,
    /// Note author numeric id (`user.id`).
    pub commenter_id: u64,
    /// When the note replies inside an existing discussion thread,
    /// this carries the discussion handle so the outbound reply can
    /// route to `/discussions/{discussion_id}/notes` and preserve
    /// the threaded UX.  Top-level notes leave this `None`.
    pub discussion_id: Option<String>,
    /// `webhook-id` UUID propagated by the webhook handler.  Empty
    /// when the parser is invoked without header context.
    pub delivery_id: String,
    /// Channel type identifier (`"gitlab"`).
    pub channel_type: &'static str,
    /// Unix-seconds timestamp parsed from `object_attributes.created_at`.
    /// Falls back to `0` when the field is missing or unparseable.
    pub timestamp: u64,
}

/// Parse one of the inbound GitLab webhook envelopes M1 handles.
///
/// `delivery_id` is the value of `webhook-id` and is recorded into
/// the returned event so the dispatcher can dedup and propagate.
/// `raw` is the body as JSON.
///
/// Returns `None` for unhandled `object_kind` values.
pub fn parse_inbound(delivery_id: &str, raw: &Value) -> Option<ParsedGitLabEvent> {
    let object_kind = raw.get("object_kind").and_then(Value::as_str).unwrap_or("");
    match object_kind {
        "note" => parse_note_hook(delivery_id, raw),
        // Issue Hook and Merge Request Hook are within M1's scope but
        // do not trigger an agent invocation; the dispatcher acks
        // them.  We return `None` so the webhook handler can 200 OK.
        _ => None,
    }
}

fn parse_note_hook(delivery_id: &str, raw: &Value) -> Option<ParsedGitLabEvent> {
    let attrs = raw.get("object_attributes")?;
    let noteable_type = attrs.get("noteable_type").and_then(Value::as_str).unwrap_or("");
    let thread_kind = GitLabThreadKind::from_noteable_type(noteable_type)?;

    let user = raw.get("user");
    let commenter = user
        .and_then(|u| u.get("username"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let commenter_id = user.and_then(|u| u.get("id")).and_then(Value::as_u64).unwrap_or(0);

    let note_id = attrs.get("id").and_then(Value::as_u64).unwrap_or(0);
    let body = attrs.get("note").and_then(Value::as_str).unwrap_or("").to_string();
    let timestamp =
        parse_rfc3339_loose(attrs.get("created_at").and_then(Value::as_str).unwrap_or(""));

    let discussion_id = attrs
        .get("discussion_id")
        .and_then(Value::as_str)
        .map(String::from)
        .filter(|s| !s.is_empty());

    // Per-kind: thread_iid + project/group ids live in different fields.
    let (thread_iid, project_id, project_path, group_id) = match thread_kind {
        GitLabThreadKind::Issue => {
            let issue = raw.get("issue").or_else(|| raw.get("Issue"))?;
            let iid = issue.get("iid").and_then(Value::as_u64).unwrap_or(0) as u32;
            let project = raw.get("project");
            let project_id = project.and_then(|p| p.get("id")).and_then(Value::as_u64).unwrap_or(0);
            let project_path = project
                .and_then(|p| p.get("path_with_namespace"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            (iid, project_id, project_path, 0)
        }
        GitLabThreadKind::MergeRequest => {
            let mr = raw.get("merge_request").or_else(|| raw.get("MergeRequest"))?;
            let iid = mr.get("iid").and_then(Value::as_u64).unwrap_or(0) as u32;
            let project = raw.get("project");
            let project_id = project.and_then(|p| p.get("id")).and_then(Value::as_u64).unwrap_or(0);
            let project_path = project
                .and_then(|p| p.get("path_with_namespace"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            (iid, project_id, project_path, 0)
        }
        GitLabThreadKind::Epic => {
            let epic = raw.get("epic").or_else(|| raw.get("Epic"))?;
            let iid = epic.get("iid").and_then(Value::as_u64).unwrap_or(0) as u32;
            let group = raw.get("group").or_else(|| raw.get("group_id"));
            let group_id = group
                .and_then(|g| g.get("id").and_then(Value::as_u64).or_else(|| g.as_u64()))
                .unwrap_or(0);
            (iid, 0, String::new(), group_id)
        }
    };

    Some(ParsedGitLabEvent {
        project_id,
        project_path,
        group_id,
        thread_kind,
        thread_iid,
        note_id,
        body,
        commenter,
        commenter_id,
        discussion_id,
        delivery_id: delivery_id.to_string(),
        channel_type: GITLAB_CHANNEL_TYPE,
        timestamp,
    })
}

fn parse_rfc3339_loose(input: &str) -> u64 {
    // GitLab emits timestamps without subsecond precision and
    // sometimes without timezone; try a few common forms.
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(input) {
        return dt.timestamp() as u64;
    }
    if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(input, "%Y-%m-%d %H:%M:%S UTC") {
        return dt.and_utc().timestamp() as u64;
    }
    if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(input, "%Y-%m-%d %H:%M:%S") {
        return dt.and_utc().timestamp() as u64;
    }
    0
}
