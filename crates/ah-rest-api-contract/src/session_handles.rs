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

    /// The handle as a listing shows it (SH-AREQ6): in full when `full`,
    /// else short, followed by ` (superseded)` when the session no longer
    /// holds it (SH-AREQ5: it keeps the name in its record).
    #[must_use]
    pub fn shown(&self, full: bool) -> String {
        let written = if full {
            self.display.clone()
        } else {
            self.short()
        };
        if self.superseded {
            format!("{written} (superseded)")
        } else {
            written
        }
    }

    /// Whether a listing of `handles` shows them in full (SH-AREQ6): when
    /// they are of more than one scope. A short handle is as unambiguous
    /// among handles of one scope, and is what people type.
    pub fn listing_is_full<'a>(handles: impl IntoIterator<Item = &'a SessionHandleView>) -> bool {
        let mut scopes =
            handles.into_iter().map(|handle| (handle.scope, handle.qualifier.as_str()));
        match scopes.next() {
            Some(first) => scopes.any(|scope| scope != first),
            None => false,
        }
    }
}

/// One binding in a session's handle history (`specs/Session-Handles.md`
/// SH-AREQ5, SH-AREQ8): a name the session held, from when, and, once it gave
/// the name up, when and why. `GET /api/v1/sessions/{id}` lists them oldest
/// first as `handleHistory`, so `ah session show` can print every move.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionHandleHistoryEntry {
    /// The handle the session held.
    pub handle: SessionHandleView,
    /// `true` when the session asked for the name (`--name`, a rename);
    /// `false` for a generated one (SH-AREQ3).
    pub requested: bool,
    /// When the session took the name (RFC 3339).
    pub bound_at: String,
    /// When the session gave the name up (RFC 3339); omitted while it holds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released_at: Option<String>,
    /// Why it gave the name up: `replaced` (another session took it with
    /// `--replace`), `holder_ended` (it was claimed after this session
    /// ended) or `renamed` (SH-AREQ8). Omitted while it holds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_reason: Option<String>,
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

/// The `code` of a refused `responsibility:<label>` reference whose label
/// is bound to nothing and found in no other source (`404`, SH-AREQ9).
pub const RESPONSIBILITY_NOT_BOUND_CODE: &str = "responsibility_not_bound";
/// The `code` of a refused `responsibility:<label>` reference whose bound
/// handle no live session holds (`410`, SH-AREQ7's exception, SH-AREQ10).
pub const RESPONSIBILITY_WITHOUT_LIVE_HOLDER_CODE: &str = "responsibility_without_live_holder";
/// The `code` of a refused `responsibility:<label>` reference whose label is
/// found in more than one source (`409`, SH-AREQ9).
pub const AMBIGUOUS_RESPONSIBILITY_CODE: &str = "ambiguous_responsibility";
/// The `code` of a refused `responsibility:<label>` reference whose label
/// names only a person (`422`, SH-AREQ9).
pub const RESPONSIBILITY_NAMES_A_PERSON_CODE: &str = "responsibility_names_a_person";

/// The session that held a bound handle last, when no live session holds it
/// (SH-AREQ10): what the hub knows of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ResponsibilityLastHolder {
    /// The session's id.
    pub id: String,
    /// The handle it held, marked superseded: it no longer holds it live.
    pub handle: SessionHandleView,
    /// When the session ended, when the hub recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
}

/// One holder of a label found in several sources (SH-AREQ9): the source,
/// and the session's handle and id, or the person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ResponsibilityCandidate {
    /// Where the label was found: `binding` (the operator's binding, the
    /// explicit directory entry), `standing_agent` (a Delegated Agent's
    /// purpose or a Scheduled-Task's owner role) or `person` (`org.toml`).
    pub source: String,
    /// The session's id, when the candidate is a session that is live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The handle in full, `<qualifier>:<name>`: for a binding, the bound
    /// handle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// The person's account id, for a person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
    /// How the source names the candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

/// The body of a refused `responsibility:<label>` reference (SH-AREQ9):
/// `404` ([`RESPONSIBILITY_NOT_BOUND_CODE`]), `409`
/// ([`AMBIGUOUS_RESPONSIBILITY_CODE`], with every candidate), `410`
/// ([`RESPONSIBILITY_WITHOUT_LIVE_HOLDER_CODE`], with the bound handle and
/// its last holder) or `422` ([`RESPONSIBILITY_NAMES_A_PERSON_CODE`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ResponsibilityRefusal {
    /// One of the four codes above.
    pub code: String,
    pub message: String,
    /// The label as referenced.
    pub label: String,
    /// The handle the label is bound to, in full.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// For `410`: the session that held the handle last; absent when none
    /// ever did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_holder: Option<ResponsibilityLastHolder>,
    /// For `409` and `422`: every holder of the label found.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<ResponsibilityCandidate>,
}

impl ResponsibilityRefusal {
    /// The HTTP status a refusal of `code` is answered with.
    #[must_use]
    pub fn status_for_code(code: &str) -> Option<u16> {
        match code {
            RESPONSIBILITY_NOT_BOUND_CODE => Some(404),
            AMBIGUOUS_RESPONSIBILITY_CODE => Some(409),
            RESPONSIBILITY_WITHOUT_LIVE_HOLDER_CODE => Some(410),
            RESPONSIBILITY_NAMES_A_PERSON_CODE => Some(422),
            _ => None,
        }
    }

    /// Read `text` as a refusal: `None` for any other body, including
    /// another `409` ([`AmbiguousSessionReference`]).
    #[must_use]
    pub fn from_body(text: &str) -> Option<Self> {
        serde_json::from_str::<Self>(text)
            .ok()
            .filter(|refusal| Self::status_for_code(&refusal.code).is_some())
    }
}

/// The live session holding a bound handle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ResponsibilityHolder {
    pub id: String,
    pub handle: SessionHandleView,
}

/// One responsibility binding as `GET /api/v1/responsibilities` lists it
/// (SH-AREQ9, SH-AREQ10): the label, the handle it is bound to, and the
/// live holder or, with none, what the hub knows of the last one. An ended
/// session is never shown as the holder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ResponsibilityBindingView {
    pub label: String,
    /// The bound handle in full, `<qualifier>:<name>`.
    pub handle: String,
    /// `hub` for a binding made with `ah session responsibility bind`,
    /// `configuration` for one declared under
    /// `[session-directory.responsibilities]`.
    pub source: String,
    /// When it was bound (a hub binding only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_at: Option<String>,
    /// The live session holding the handle now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<ResponsibilityHolder>,
    /// With no live holder, the session that held the handle last; absent
    /// when there is a live holder or none ever held it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_holder: Option<ResponsibilityLastHolder>,
}

/// The answer of `GET /api/v1/responsibilities`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ResponsibilityBindingList {
    pub bindings: Vec<ResponsibilityBindingView>,
}

/// The body of `PUT /api/v1/responsibilities/{label}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BindResponsibilityRequest {
    /// The full handle, `<qualifier>:<name>`, the label is bound to.
    pub handle: String,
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
