// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The coarse session lifecycle feed (Federated-Remote-Daemon M2,
//! `specs/Remote-Mode.md` §3.1 and §3.2).
//!
//! `GET /api/v1/session-lifecycle/events` is a Server-Sent Events stream of
//! every session lifecycle change the caller's tenant may see: a session was
//! created, changed status, or reached a terminal status, or was deleted. A
//! local daemon keeps one such stream open per connected server and builds
//! its index of remote sessions from it; it costs a few bytes per change,
//! which is what lets the daemon follow a whole fleet without streaming every
//! session's events.
//!
//! # Frames
//!
//! | SSE `event` | `id`     | `data`                       |
//! | ----------- | -------- | ---------------------------- |
//! | `lifecycle` | cursor   | [`SessionLifecycleEvent`]    |
//! | `resync`    | (none)   | [`SessionLifecycleResync`]   |
//! | `caught_up` | (none)   | [`SessionLifecycleCaughtUp`] |
//!
//! # Resume cursor and diff recovery
//!
//! Every `lifecycle` frame carries a [`SessionLifecycleCursor`] as its SSE
//! `id`. A client that reconnects passes the last one it applied (`?after=`,
//! or the standard `Last-Event-ID` header) and the server replays exactly the
//! changes after it, then sends `caught_up` and continues live. The server
//! keeps a bounded window of recent changes in memory, so a cursor can be
//! too old (it fell out of the window), or name another epoch (the server
//! restarted, or the client reached another replica). The server then sends
//! `resync` first instead of a replay: the client lists the sessions
//! (`GET /api/v1/sessions`) to rebuild its view, and keeps reading the same
//! stream, which continues with the changes after the cursor that `resync`
//! names. A client with no cursor at all gets the same `resync` frame, so
//! the first connection and a lost cursor share one code path.

use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::types::{Session, SessionStatus, redact_remote_url};

/// The path of the lifecycle feed (relative to the server's base URL).
pub const SESSION_LIFECYCLE_EVENTS_PATH: &str = "/api/v1/session-lifecycle/events";

/// The SSE event type of a [`SessionLifecycleEvent`] frame.
pub const SESSION_LIFECYCLE_SSE_EVENT: &str = "lifecycle";

/// The SSE event type of a [`SessionLifecycleResync`] frame.
pub const SESSION_LIFECYCLE_RESYNC_SSE_EVENT: &str = "resync";

/// The SSE event type of a [`SessionLifecycleCaughtUp`] frame.
pub const SESSION_LIFECYCLE_CAUGHT_UP_SSE_EVENT: &str = "caught_up";

/// What happened to a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionLifecycleKind {
    /// The server learned of a new session.
    SessionCreated,
    /// A session's status changed to a non-terminal status, or the
    /// enrolled executor it runs on (`executor`) changed while its status
    /// stayed the same (`previousStatus` equals `status`): the session was
    /// placed or routed after it was created.
    SessionStatusChanged,
    /// A session reached a terminal status ([`SessionStatus::is_terminal`]);
    /// `status` says which (completed, failed, cancelled, stopped, ...).
    SessionCompleted,
    /// The session was deleted.
    SessionRemoved,
}

impl SessionLifecycleKind {
    /// The kind of a change from `previous` (`None`: the session is new) to
    /// `current`.
    pub fn classify(previous: Option<&SessionStatus>, current: &SessionStatus) -> Self {
        match previous {
            None => Self::SessionCreated,
            Some(_) if current.is_terminal() => Self::SessionCompleted,
            Some(_) => Self::SessionStatusChanged,
        }
    }
}

/// One lifecycle change of one session: the session's coarse state after it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionLifecycleEvent {
    pub kind: SessionLifecycleKind,
    pub session_id: String,
    /// The status after the change (for a removal, the last one known).
    pub status: SessionStatus,
    /// The status before the change; absent for a new session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_status: Option<SessionStatus>,
    /// The agent software (`claude`, `codex`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The repository URL, without credentials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
    /// The enrolled executor the server routes the session to, when it runs
    /// on one (absent for a server-resident session, and while a session is
    /// not placed yet). Not recorded in the journal: the feed fills it in when
    /// it sends the frame, exactly as `GET /api/v1/sessions/{id}/info` reports
    /// its `executorId` (the session's executor route, else the executor its
    /// placement assigned it to), so a replayed
    /// change names where the session runs now. Lets a federated daemon show
    /// a session's origin (server and executor) from the coarse feed alone
    /// (Self-Hosted-Fleet.md §3.8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<String>,
    /// The front-end the session was started from
    /// ([`crate::Session::origin_front_end`], FES-AREQ10). On every frame,
    /// `session_removed` included; a frame from an older server that omits
    /// it reads `unknown`.
    #[serde(default)]
    #[cfg_attr(feature = "utoipa", schema(value_type = String, example = "cli"))]
    pub origin_front_end: ah_domain_types::OriginFrontEnd,
    /// The machine the session runs on ([`crate::Session`]'s
    /// `workspace.host`), when known: what a direct registration names, or
    /// the daemon's own device name for a session it runs. Lets a federated
    /// daemon show where a fleet session runs, not only which server lists
    /// it (FES-AREQ10; `specs/Session-Lifecycle.md` § Every Session on the
    /// Lifecycle Feed, "Through the local daemon").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// What a front-end shows a session as, so a federated daemon lists a
    /// fleet session as its server does, not as a host and an id
    /// (FES-AREQ9; `specs/REST-Service/API.md` § Session Lifecycle Feed).
    /// The title is the prompt's first line, at most
    /// [`SESSION_TITLE_MAX_CHARS`] characters; absent when the prompt is
    /// withheld or empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<crate::SessionHandleView>,
    /// The session's branch, as `vcs.branch` names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The fields the session's machine withholds ([`crate::Session`]'s
    /// `withheld`), so a reader can tell "withheld" from "not known".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub withheld: Vec<String>,
    /// When the server recorded the change.
    pub at: DateTime<Utc>,
}

/// The longest title a lifecycle frame carries, in characters.
pub const SESSION_TITLE_MAX_CHARS: usize = 160;

/// The title `session` is shown with: its prompt's first non-empty line, at
/// most [`SESSION_TITLE_MAX_CHARS`] characters (cut at a character, with `…`);
/// `None` when the prompt is withheld or empty.
pub fn session_title(session: &Session) -> Option<String> {
    if session.withholds(crate::SESSION_WITHHELD_PROMPT) {
        return None;
    }
    let line = session.task.prompt.lines().map(str::trim).find(|line| !line.is_empty())?;
    if line.chars().count() <= SESSION_TITLE_MAX_CHARS {
        return Some(line.to_string());
    }
    let mut title: String = line.chars().take(SESSION_TITLE_MAX_CHARS - 1).collect();
    title.push('…');
    Some(title)
}

impl SessionLifecycleEvent {
    /// The change `kind` of `session`, whose status was `previous` before it.
    /// The repository URL is reduced to its credential-free form, as the
    /// session list serializes it.
    pub fn of_session(
        kind: SessionLifecycleKind,
        session: &Session,
        previous: Option<SessionStatus>,
        at: DateTime<Utc>,
    ) -> Self {
        Self {
            kind,
            session_id: session.id.clone(),
            status: session.status.clone(),
            previous_status: previous,
            agent: Some(session.agent.agent.software.to_string()),
            repo: session.vcs.repo_url.as_deref().and_then(redact_remote_url),
            created_at: Some(session.created_at),
            updated_at: Some(session.updated_at),
            ended_at: session.ended_at,
            executor: None,
            origin_front_end: session.origin_front_end.clone(),
            host: session.workspace.host.clone(),
            title: session_title(session),
            description: session.description.clone(),
            handle: session.handle.clone(),
            branch: session.vcs.branch.clone(),
            withheld: session.withheld.clone(),
            at,
        }
    }
}

/// Why the server asks the client to rebuild its view from the session list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionLifecycleResyncReason {
    /// The request carried no cursor (a first connection).
    NoCursor,
    /// The cursor does not parse.
    InvalidCursor,
    /// The cursor names another epoch: the server restarted, or this is
    /// another replica.
    UnknownEpoch,
    /// The cursor is older than the server's replay window.
    CursorExpired,
    /// The client read the live stream too slowly and changes were dropped
    /// past the replay window.
    Lagged,
}

/// `resync` frame: list the sessions, then continue with the changes after
/// `cursor`, which this stream delivers next.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionLifecycleResync {
    pub cursor: String,
    pub reason: SessionLifecycleResyncReason,
}

/// `caught_up` frame: the replay after the client's cursor is complete;
/// everything after this is live.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionLifecycleCaughtUp {
    pub cursor: String,
    /// How many changes the replay delivered.
    pub replayed: u64,
}

/// A position in one server process's lifecycle feed: `<epoch>-<seq>`.
///
/// `epoch` identifies the feed instance (it changes when the server
/// restarts); `seq` counts the changes it recorded, from 1. Sequence 0 is the
/// position before the first change.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SessionLifecycleCursor {
    pub epoch: String,
    pub seq: u64,
}

impl fmt::Display for SessionLifecycleCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.epoch, self.seq)
    }
}

/// A cursor that does not parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidSessionLifecycleCursor;

impl fmt::Display for InvalidSessionLifecycleCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid session lifecycle cursor")
    }
}

impl std::error::Error for InvalidSessionLifecycleCursor {}

impl FromStr for SessionLifecycleCursor {
    type Err = InvalidSessionLifecycleCursor;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (epoch, seq) = value.trim().rsplit_once('-').ok_or(InvalidSessionLifecycleCursor)?;
        // The epoch is an opaque token the server minted; accept only the
        // characters it uses, so a cursor never smuggles anything else into
        // a log line or a comparison.
        if epoch.is_empty()
            || epoch.len() > 64
            || !epoch.bytes().all(|byte| byte.is_ascii_alphanumeric())
        {
            return Err(InvalidSessionLifecycleCursor);
        }
        let seq = seq.parse::<u64>().map_err(|_| InvalidSessionLifecycleCursor)?;
        Ok(Self {
            epoch: epoch.to_string(),
            seq,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors_round_trip_and_reject_malformed_values() {
        let cursor = SessionLifecycleCursor {
            epoch: "a1b2c3".to_string(),
            seq: 42,
        };
        assert_eq!(cursor.to_string(), "a1b2c3-42");
        assert_eq!("a1b2c3-42".parse::<SessionLifecycleCursor>(), Ok(cursor));
        for bad in [
            "", "42", "-42", "a1b2-", "a1b2-x", "a-b-1", "a\n-1", "a1b2--1",
        ] {
            assert!(
                bad.parse::<SessionLifecycleCursor>().is_err(),
                "{bad:?} must not parse"
            );
        }
    }

    #[test]
    fn changes_are_classified_by_their_previous_and_current_status() {
        use SessionLifecycleKind::*;
        assert_eq!(
            SessionLifecycleKind::classify(None, &SessionStatus::Queued),
            SessionCreated
        );
        assert_eq!(
            SessionLifecycleKind::classify(None, &SessionStatus::Completed),
            SessionCreated
        );
        assert_eq!(
            SessionLifecycleKind::classify(Some(&SessionStatus::Queued), &SessionStatus::Running),
            SessionStatusChanged
        );
        assert_eq!(
            SessionLifecycleKind::classify(Some(&SessionStatus::Running), &SessionStatus::Failed),
            SessionCompleted
        );
    }

    /// A frame's title is the prompt's first non-empty line, cut to
    /// SESSION_TITLE_MAX_CHARS characters with an ellipsis; a withheld or
    /// empty prompt gives none.
    ///
    /// @tag front-end-surfaces
    /// @spec specs/REST-Service/API.md#session-lifecycle-feed-federated-remote-daemon-m2
    #[test]
    fn a_session_title_is_the_prompts_first_line_bounded() {
        let mut session: Session = serde_json::from_value(serde_json::json!({
            "id": "s-1",
            "task": {"prompt": "\n  fix the parser  \nthen the lexer"},
            "agent": {"agent": {"software": "claude", "version": "latest"}, "model": "m"},
            "runtime": {"type": "local"},
            "workspace": {"snapshotProvider": "git", "mountPath": "/w"},
            "vcs": {},
            "status": "running",
            "createdAt": "2026-11-27T00:00:00Z",
            "updatedAt": "2026-11-27T00:00:00Z",
            "links": {"self": "/s", "events": "/e", "logs": "/l"}
        }))
        .expect("a session");
        assert_eq!(session_title(&session).as_deref(), Some("fix the parser"));
        session.task.prompt = "é".repeat(SESSION_TITLE_MAX_CHARS + 5);
        let title = session_title(&session).expect("title");
        assert_eq!(title.chars().count(), SESSION_TITLE_MAX_CHARS);
        assert!(title.ends_with('…'));
        session.withheld = vec![crate::SESSION_WITHHELD_PROMPT.to_string()];
        assert_eq!(session_title(&session), None);
        session.withheld.clear();
        session.task.prompt = "  \n ".to_string();
        assert_eq!(session_title(&session), None);
    }

    #[test]
    fn lifecycle_events_serialize_in_camel_case_with_snake_case_kinds() {
        let event = SessionLifecycleEvent {
            kind: SessionLifecycleKind::SessionStatusChanged,
            session_id: "s-1".to_string(),
            status: SessionStatus::Running,
            previous_status: Some(SessionStatus::Queued),
            agent: Some("claude".to_string()),
            repo: None,
            created_at: None,
            updated_at: None,
            ended_at: None,
            executor: Some("exec-1".to_string()),
            origin_front_end: ah_domain_types::OriginFrontEnd::AhLite,
            host: None,
            title: None,
            description: None,
            handle: None,
            branch: None,
            withheld: Vec::new(),
            at: DateTime::<Utc>::from_timestamp(1_700_000_000, 0).expect("timestamp"),
        };
        let json = serde_json::to_value(&event).expect("serialize");
        assert_eq!(json["kind"], "session_status_changed");
        assert_eq!(json["sessionId"], "s-1");
        assert_eq!(json["previousStatus"], "queued");
        assert_eq!(json["executor"], "exec-1");
        assert_eq!(json["originFrontEnd"], "ah-lite");
        assert!(json.get("repo").is_none());
        // A frame without an executor (an older server, a server-resident
        // session) still decodes.
        let mut without = json.clone();
        without.as_object_mut().expect("object").remove("executor");
        let decoded: SessionLifecycleEvent = serde_json::from_value(without).expect("decode");
        assert_eq!(decoded.executor, None);
        // A frame without an origin (a server from before FES-M2) reads
        // `unknown`.
        let mut without = serde_json::to_value(&event).expect("serialize");
        without.as_object_mut().expect("object").remove("originFrontEnd");
        let decoded: SessionLifecycleEvent = serde_json::from_value(without).expect("decode");
        assert_eq!(
            decoded.origin_front_end,
            ah_domain_types::OriginFrontEnd::Unknown
        );
        let back: SessionLifecycleEvent = serde_json::from_value(json).expect("deserialize");
        assert_eq!(back, event);
    }
}
