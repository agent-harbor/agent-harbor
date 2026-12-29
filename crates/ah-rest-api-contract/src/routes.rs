// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: Apache-2.0

//! The routes a client drives a session with, as the published contract
//! declares them (`specs/REST-Service/API.md` § Health and Version, the
//! proposed amendment of 2026-11-30).
//!
//! Each function only documents its route: it has no body and is never
//! called. The handlers live in `ah-rest-server`, which this crate does not
//! depend on, so the published contract (`public-repo/api/openapi.json`,
//! dumped from [`crate::openapi_schema`]) is generated without building the
//! server. `ah-rest-server`'s test `contract_routes_are_mounted` checks that
//! each route declared here is mounted.

#![allow(dead_code)]

use crate::{
    CreateTaskRequest, CreateTaskResponse, FeedbackTagsChange, FeedbackTagsResponse, InboxResponse,
    PreventedHaltLeafTable, ProblemDetails, RespondToFeedbackRequest, RespondToFeedbackResponse,
    Session, SessionEvent, SessionLifecycleEvent, SessionListResponse, SessionPromptRequest,
    SessionPromptResponse,
};

/// Create a task: one session per agent the request names.
#[utoipa::path(
    post,
    path = "/api/v1/tasks",
    tag = "sessions",
    request_body = CreateTaskRequest,
    responses(
        (status = 201, description = "The task and its sessions were created", body = CreateTaskResponse),
        (status = 400, description = "Invalid request", body = ProblemDetails),
        (status = 409, description = "Fleet requirements cannot be satisfied", body = ProblemDetails),
        (status = 423, description = "The vault is locked, so the task's one-off provider key cannot be held for the session's recovery; the problem's `code` is `vault-locked` and nothing was created", body = ProblemDetails)
    )
)]
pub fn create_task() {}

/// The sessions the caller may list, newest first, one page at a time.
#[utoipa::path(
    get,
    path = "/api/v1/sessions",
    tag = "sessions",
    params(
        ("status" = Option<String>, Query, description = "One status, or several separated by commas"),
        ("projectId" = Option<String>, Query, description = "Only the sessions of this project"),
        ("page" = Option<u32>, Query, description = "The page, from 1"),
        ("perPage" = Option<u32>, Query, description = "Sessions per page")
    ),
    responses(
        (status = 200, description = "A page of sessions", body = SessionListResponse),
        (status = 400, description = "An unknown status or a malformed parameter", body = ProblemDetails)
    )
)]
pub fn list_sessions() {}

/// One session: its status, workspace summary, recent events and change
/// statistics.
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{id}",
    tag = "sessions",
    params(("id" = String, Path, description = "The session id")),
    responses(
        (status = 200, description = "The session", body = Session),
        (status = 404, description = "No such session for the caller", body = ProblemDetails)
    )
)]
pub fn get_session() {}

/// The session's event stream (SSE): its timeline from the start, or after
/// the id a client names (`?after=` or `Last-Event-ID`), then live. Each
/// timeline frame carries an id.
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{id}/events",
    tag = "sessions",
    params(
        ("id" = String, Path, description = "The session id"),
        ("after" = Option<String>, Query, description = "Resume after this frame id"),
        ("Last-Event-ID" = Option<String>, Header, description = "Resume after this frame id")
    ),
    responses(
        (status = 200, description = "A `text/event-stream` of the session's events", content_type = "text/event-stream", body = SessionEvent),
        (status = 404, description = "No such session for the caller", body = ProblemDetails)
    )
)]
pub fn stream_session_events() {}

/// A page of the session's past events, newest first.
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{id}/events/history",
    tag = "sessions",
    params(
        ("id" = String, Path, description = "The session id"),
        ("limit" = Option<u32>, Query, description = "Events per page"),
        ("before" = Option<u64>, Query, description = "Only events before this time, in Unix milliseconds")
    ),
    responses(
        (status = 200, description = "`{\"events\": [SessionEvent], \"has_more\", \"oldest_timestamp\", \"total_count\"}`"),
        (status = 404, description = "No such session for the caller", body = ProblemDetails)
    )
)]
pub fn get_session_events_history() {}

/// Send a prompt to a session. It is committed to the session's delivery
/// inbox and delivered whether the session runs or not (a session that is
/// not running is resumed).
#[utoipa::path(
    post,
    path = "/api/v1/sessions/{id}/prompt",
    tag = "sessions",
    params(("id" = String, Path, description = "The session id")),
    request_body = SessionPromptRequest,
    responses(
        (status = 200, description = "The durable delivery outcome", body = SessionPromptResponse),
        (status = 400, description = "Invalid request", body = ProblemDetails),
        (status = 404, description = "No such session for the caller", body = ProblemDetails)
    )
)]
pub fn prompt_session() {}

/// Answer a question or permission gate the session is held on (a
/// feedback request, or a question its recorder parked).
#[utoipa::path(
    post,
    path = "/api/v1/sessions/{id}/feedback/{request}/respond",
    tag = "sessions",
    params(
        ("id" = String, Path, description = "The session id"),
        ("request" = String, Path, description = "The request the session is held on")
    ),
    request_body = RespondToFeedbackRequest,
    responses(
        (status = 200, description = "The answer was delivered", body = RespondToFeedbackResponse),
        (status = 404, description = "No such session or request for the caller", body = ProblemDetails),
        (status = 409, description = "The request was already answered", body = ProblemDetails)
    )
)]
pub fn respond_to_session_question() {}

/// Change the tags of a feedback request a session raised
/// (`specs/Agent-Feedback.md` § Tags): `clear` or `set`, then `remove`, then
/// `add`, the result normalized. A change that leaves the tags as they are
/// writes nothing. On a daemon, a connected server's session has its change
/// forwarded to that server.
#[utoipa::path(
    patch,
    path = "/api/v1/sessions/{id}/feedback/{request}/tags",
    tag = "sessions",
    params(
        ("id" = String, Path, description = "The session id"),
        ("request" = String, Path, description = "The feedback request's id, as the inbox item's `requestId`")
    ),
    request_body = FeedbackTagsChange,
    responses(
        (status = 200, description = "The tags the request carries after the change", body = FeedbackTagsResponse),
        (status = 400, description = "Not a tags change, or a tag the rules refuse", body = ProblemDetails),
        (status = 403, description = "A restricted Manager token (not on its allowlist)", body = ProblemDetails),
        (status = 404, description = "No such feedback request of that session for the caller", body = ProblemDetails)
    )
)]
pub fn patch_session_feedback_tags() {}

/// Change the tags of a feedback request of a task (`specs/Agent-Feedback.md`
/// § Tags), as [`patch_session_feedback_tags`] does by its session.
#[utoipa::path(
    patch,
    path = "/api/v1/tasks/{id}/feedback/{fid}/tags",
    tag = "feedback",
    params(
        ("id" = String, Path, description = "The task id"),
        ("fid" = String, Path, description = "The feedback request's id")
    ),
    request_body = FeedbackTagsChange,
    responses(
        (status = 200, description = "The tags the request carries after the change", body = FeedbackTagsResponse),
        (status = 400, description = "Not a tags change, or a tag the rules refuse", body = ProblemDetails),
        (status = 403, description = "A restricted Manager token (not on its allowlist)", body = ProblemDetails),
        (status = 404, description = "No such feedback request of that task for the caller", body = ProblemDetails)
    )
)]
pub fn patch_feedback_tags() {}

/// Ask the session's agent to wrap up and stop.
#[utoipa::path(
    post,
    path = "/api/v1/sessions/{id}/stop",
    tag = "sessions",
    params(("id" = String, Path, description = "The session id")),
    responses(
        (status = 200, description = "The stop was requested"),
        (status = 404, description = "No such session for the caller", body = ProblemDetails)
    )
)]
pub fn stop_session() {}

/// Every lifecycle change of the sessions the caller may list (SSE), from
/// the cursor a client names, then live.
#[utoipa::path(
    get,
    path = "/api/v1/session-lifecycle/events",
    tag = "sessions",
    params(("after" = Option<String>, Query, description = "Resume after this cursor")),
    responses(
        (status = 200, description = "A `text/event-stream` of lifecycle frames", content_type = "text/event-stream", body = SessionLifecycleEvent)
    )
)]
pub fn stream_session_lifecycle() {}

/// Every item waiting for the operator, in the next-item selector's order.
#[utoipa::path(
    get,
    path = "/api/v1/inbox",
    tag = "inbox",
    params(
        ("org_id" = Option<String>, Query, description = "Only this organization's sessions"),
        ("project_id" = Option<String>, Query, description = "Only this project's sessions"),
        ("q" = Option<String>, Query, description = "A search (`specs/Inbox-Prioritization.md` § Searching the inbox): `tag:<value>`, `session:<value>` and bare terms; only the matching items, each keeping its `position` in the whole inbox"),
        ("tag" = Option<String>, Query, description = "Adds the term `tag:<tag>` to the search"),
        ("session" = Option<String>, Query, description = "Adds the term `session:<session>` to the search")
    ),
    responses(
        (status = 200, description = "The waiting items, in order", body = InboxResponse)
    )
)]
pub fn get_inbox() {}

/// The names of the prevented-halt leaves, their groups and the groups'
/// notes, from the one table in code (`specs/Prevented-Halts-Metric.md`
/// § "Leaf counters and their names"; `specs/REST-Service/API.md`
/// § "Prevented-Halt Leaf Names"). A surface that cannot link Rust joins a
/// session's published `leaves` (keys and counts) to it by key.
#[utoipa::path(
    get,
    path = "/api/v1/analytics/prevented-halt-leaves",
    tag = "analytics",
    responses(
        (status = 200, description = "Every leaf in the table's order, and the groups", body = PreventedHaltLeafTable)
    )
)]
pub fn get_prevented_halt_leaves() {}
