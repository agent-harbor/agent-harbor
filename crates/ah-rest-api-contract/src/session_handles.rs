// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session handles on the wire (`specs/Session-Handles.md`).
//!
//! A session's handle is its name in a scope, written in full as
//! `<qualifier>:<name>` (SH-AREQ1). The REST `Session` and
//! `InboxSessionSummary` carry it as [`SessionHandleView`] (SH-AREQ6), and
//! `GET /api/v1/sessions/resolve?ref=` reads a reference typed or quoted by a
//! person into one session, or lists every candidate when it names more than
//! one (SH-AREQ7, [`AmbiguousSessionReference`]).

use ah_domain_types::session_handle::{HandleScopeKind, SessionHandle};
use serde::{Deserialize, Serialize};

/// A session's handle as the API shows it (SH-AREQ6).
///
/// `display` is always the full form, `<qualifier>:<name>`: a client that
/// knows it shows sessions of one scope only may shorten it to `@<name>`.
/// A child session (`<parent>.<suffix>`, an `ah review` reviewer) has no
/// handle of its own; it is shown as its parent's handle followed by
/// `.<suffix>` (SH-AREQ1), so its `name` is the parent's name with the
/// suffix appended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionHandleView {
    /// The kind of scope the name is unique in: `host`, `workspace`,
    /// `project` or `org` (SH-AREQ4).
    #[cfg_attr(feature = "utoipa", schema(value_type = String, example = "host"))]
    pub scope: HandleScopeKind,
    /// Which instance of the scope: the device name for `host`.
    pub qualifier: String,
    /// The name (for a child session, the parent's name and `.<suffix>`).
    pub name: String,
    /// The full form, `<qualifier>:<name>`.
    pub display: String,
    /// `true` when the session no longer holds this handle: it moved to
    /// another session (`--replace`) or was claimed after the session ended,
    /// and the session keeps it in its record marked superseded (SH-AREQ5).
    /// Omitted while the session holds it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub superseded: bool,
}

impl SessionHandleView {
    /// The view of a session's own handle, which it holds.
    #[must_use]
    pub fn of(handle: &SessionHandle) -> Self {
        Self {
            scope: handle.scope,
            qualifier: handle.qualifier.clone(),
            name: handle.name.to_string(),
            display: handle.full(),
            superseded: false,
        }
    }

    /// The view of a child session whose parent holds `parent` and whose id
    /// ends in `.<suffix>` (SH-AREQ1).
    #[must_use]
    pub fn of_child(parent: &SessionHandle, suffix: &str) -> Self {
        let name = format!("{}.{suffix}", parent.name);
        Self {
            scope: parent.scope,
            qualifier: parent.qualifier.clone(),
            display: format!("{}:{name}", parent.qualifier),
            name,
            superseded: false,
        }
    }

    /// This view, marked as a handle the session no longer holds.
    #[must_use]
    pub fn superseded(mut self, superseded: bool) -> Self {
        self.superseded = superseded;
        self
    }

    /// The short form, `@<name>`.
    #[must_use]
    pub fn short(&self) -> String {
        format!("@{}", self.name)
    }
}

/// The query of `GET /api/v1/sessions/resolve`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema, utoipa::IntoParams))]
pub struct ResolveSessionQuery {
    /// The reference: an exact session id, a full handle
    /// `<qualifier>:<name>`, a short handle `@<name>` (or a bare name that
    /// holds an `@`), or a session id prefix of at least
    /// [`SESSION_ID_PREFIX_MIN_LEN`] characters, tried in that order.
    #[serde(rename = "ref")]
    pub reference: String,
}

/// The shortest session id prefix a reference may be
/// (`specs/CLI/session.md` § Session id prefixes).
pub const SESSION_ID_PREFIX_MIN_LEN: usize = 4;

/// The `code` of the `409` answer to a reference that names more than one
/// session.
pub const AMBIGUOUS_SESSION_REFERENCE_CODE: &str = "ambiguous_session_reference";

/// One session an ambiguous reference names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionReferenceCandidate {
    pub id: String,
    /// The candidate's handle; absent for a session that has none (an id
    /// prefix can match one written before handles existed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<SessionHandleView>,
}

/// The body of the `409` answer to a reference that names more than one
/// session (SH-AREQ7): every candidate, so a client can list them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AmbiguousSessionReference {
    /// Always [`AMBIGUOUS_SESSION_REFERENCE_CODE`].
    pub code: String,
    pub message: String,
    pub candidates: Vec<SessionReferenceCandidate>,
}

impl AmbiguousSessionReference {
    /// The answer listing `candidates`.
    #[must_use]
    pub fn new(candidates: Vec<SessionReferenceCandidate>) -> Self {
        Self {
            code: AMBIGUOUS_SESSION_REFERENCE_CODE.to_string(),
            message: format!(
                "the reference names {} sessions; use a full handle or the session id",
                candidates.len()
            ),
            candidates,
        }
    }
}

/// The `200` answer of `GET /api/v1/sessions/resolve`: the session, as
/// `GET /api/v1/sessions/{id}` shows it, and whether the handle that named it
/// has moved on to another session or been released (SH-AREQ7: a handle with
/// no live holder resolves to the session that held it last).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedSession {
    #[serde(flatten)]
    pub view: crate::SessionView,
    /// `true` when the reference was a handle that names no live session
    /// through this one: the handle was released, or this session has ended.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub superseded: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::session_handle::SessionName;

    fn handle() -> SessionHandle {
        SessionHandle {
            scope: HandleScopeKind::Host,
            qualifier: "nixos-ci-bare-002".to_string(),
            name: SessionName::parse("review-2").unwrap(),
        }
    }

    /// The wire form is the spec's: camelCase, a lowercase scope, and the
    /// full form as `display`; a child shows its parent's handle and suffix.
    #[test]
    fn sh_areq6_handle_view_wire_form() {
        let view = SessionHandleView::of(&handle());
        let wire = serde_json::to_value(&view).unwrap();
        // The log holds the wire form, for a failure to be read against.
        let dir = std::path::PathBuf::from("target/test-logs/ah-rest-api-contract");
        std::fs::create_dir_all(&dir).expect("create test log directory");
        let log = dir.join(format!("sh-areq6-handle-view-{}.log", std::process::id()));
        std::fs::write(&log, format!("{wire}\n")).expect("write test log");
        assert_eq!(
            wire,
            serde_json::json!({
                "scope": "host",
                "qualifier": "nixos-ci-bare-002",
                "name": "review-2",
                "display": "nixos-ci-bare-002:review-2",
            }),
            "test log: {}",
            log.display()
        );
        let child = SessionHandleView::of_child(&handle(), "corner-cases");
        assert_eq!(child.display, "nixos-ci-bare-002:review-2.corner-cases");
        assert_eq!(child.short(), "@review-2.corner-cases");
    }
}
