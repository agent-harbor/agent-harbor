// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What deleting a session (`DELETE /api/v1/sessions/{id}`) does beyond
//! cancelling it and removing its store row, by operator decision NI-OD6
//! (`specs/Session-Activity-States.md` § "Abandoning a session is deleting
//! it"):
//!
//! - **Its body.** An optional `{ "reason": "..." }`
//!   ([`DeleteSessionRequest`]); no body, an empty one or `{}` is a deletion
//!   without a reason ([`parse_delete_body`]).
//! - **Its recording stays out of every listing.** The server lists, and
//!   counts as inbox candidates, sessions it holds only as a recording (a
//!   recorded or uploaded direct session with no store row), and a deleted
//!   session's recording stays on disk. So the deletion leaves a marker,
//!   `deleted.json`, in the session's recording directory
//!   ([`mark_recording_deleted`]); a recording that carries one is not a
//!   session unless the store holds a row with its id again
//!   ([`recording_marked_deleted`]). The marker is a file beside the
//!   recording rather than an in-memory set because the deletion must hold
//!   across a restart of the server, and rather than a removal of the
//!   recording because the operator deleted the session, not its record.
//! - **A sub-session's parent is told.** The parent (the first of the row's
//!   `parent_session_ids`) receives the sub-session's `session.finished`,
//!   `cancelled` and "deleted by the operator", with the reason quoted as the
//!   operator's ([`tell_the_parent`]).

use std::path::{Path, PathBuf};

use ah_rest_api_contract::{DeleteSessionRequest, Session};
use tracing::warn;

use crate::ahr_events;
use crate::error::{ServerError, ServerResult};
use crate::state::AppState;

/// The file that marks a recording directory as a deleted session's.
const DELETION_MARKER: &str = "deleted.json";

/// The reason a `DELETE /api/v1/sessions/{id}` body gives, if any.
///
/// No body, a body of only whitespace, `{}`, `{"reason": null}` and a reason
/// of only whitespace are each a deletion without a reason. Anything else
/// that is not a [`DeleteSessionRequest`] (not JSON, a field it does not
/// have, a `reason` that is not a string) is refused with `400`, before
/// anything is deleted: a client that believes it said why must be told the
/// server did not read it.
pub(crate) fn parse_delete_body(body: &[u8]) -> ServerResult<Option<String>> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    let refused = |error: &dyn std::fmt::Display| {
        ServerError::BadRequest(format!(
            "the body of a session deletion must be {{\"reason\": \"...\"}} or empty: {error}"
        ))
    };
    let value: serde_json::Value = serde_json::from_slice(body).map_err(|error| refused(&error))?;
    // Serde would also read a struct from an array (`[]`, `["why"]`); only
    // the documented object is a deletion body.
    if !value.is_object() {
        return Err(refused(&"not a JSON object"));
    }
    let request: DeleteSessionRequest =
        serde_json::from_value(value).map_err(|error| refused(&error))?;
    Ok(request.reason.filter(|reason| !reason.trim().is_empty()))
}

/// The marker [`mark_recording_deleted`] writes for `session_id`, or `None`
/// for an id that is not a single safe path component (such an id has no
/// recording directory of its own: `ahr_events::events_ahr_path`).
fn marker_path(recordings_dir: &Path, session_id: &str) -> Option<PathBuf> {
    ahr_events::is_safe_session_id_component(session_id)
        .then(|| recordings_dir.join(session_id).join(DELETION_MARKER))
}

/// Whether `session_id`'s recording directory carries a deletion marker:
/// its recording, if any, is not a session of its own.
///
/// Consulted only where a session is found by its recording alone, never for
/// a session the store holds, so a session registered again under the same
/// id after its deletion is served from its row, recording and all.
pub(crate) fn recording_marked_deleted(recordings_dir: &Path, session_id: &str) -> bool {
    marker_path(recordings_dir, session_id).is_some_and(|marker| {
        std::fs::symlink_metadata(marker).is_ok_and(|metadata| metadata.is_file())
    })
}

/// Mark `session_id`'s recording directory as a deleted session's, creating
/// the directory when it does not exist yet (a recording uploaded after the
/// deletion lands beside the marker and stays unlisted).
///
/// The marker records when the session was deleted and the operator's reason,
/// for whoever looks at the recording later. Written to a temporary file and
/// renamed, so a reader never sees half of it.
pub(crate) async fn mark_recording_deleted(
    recordings_dir: &Path,
    session_id: &str,
    reason: Option<&str>,
) -> std::io::Result<()> {
    let Some(marker) = marker_path(recordings_dir, session_id) else {
        return Ok(());
    };
    let contents = serde_json::json!({
        "deleted_at": chrono::Utc::now().to_rfc3339(),
        "reason": reason,
    })
    .to_string();
    let staging = marker.with_extension("json.tmp");
    let directory = marker.parent().map(Path::to_path_buf).unwrap_or_default();
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&directory)?;
        std::fs::write(&staging, contents)?;
        std::fs::rename(&staging, &marker)
    })
    .await
    .map_err(std::io::Error::other)?
}

/// Tell the agent that launched `session` that the operator deleted it: the
/// sub-session's `session.finished` (`cancelled`, "deleted by the operator"
/// and `reason`), published into the queue of the first of its
/// `parent_session_ids` and mirrored into that session's workspace feed, as
/// every `session.finished` is. Its `correlation_id` is the sub-session's id,
/// so it replaces a `session.finished` the parent was already told for it.
///
/// Nothing for a session with no parent, or on a server with no notification
/// store. Best-effort: the session is already deleted when this runs, so a
/// failure is logged rather than failing the deletion.
pub(crate) async fn tell_the_parent(
    state: &AppState,
    org_id: &str,
    session: &Session,
    reason: Option<&str>,
) {
    let Some(parent) =
        session.parent_session_ids.iter().map(|id| id.trim()).find(|id| !id.is_empty())
    else {
        return;
    };
    let Some(store) = state.notification_routes.as_ref() else {
        warn!(
            session_id = %session.id,
            parent_session_id = parent,
            "no notification store: the parent of a deleted sub-session is not told"
        );
        return;
    };
    let elapsed = session
        .started_at
        .and_then(|started| (chrono::Utc::now() - started).to_std().ok())
        .unwrap_or_default();
    let finished = ah_notification_routing::FinishedRun::session(
        &session.id,
        "session",
        ah_notification_routing::TerminalOutcome::Cancelled,
        elapsed,
    )
    .with_operator_deletion(reason);
    let event = match ah_notification_routing::operator_deletion_publisher(store)
        .publish_finished(org_id, parent, &finished)
        .await
    {
        Ok(event) => event,
        Err(error) => {
            warn!(
                session_id = %session.id,
                parent_session_id = parent,
                "could not tell the parent of a deleted sub-session: {error:#}"
            );
            return;
        }
    };
    let observed_at = event.ts.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let notification = ah_local_db::SessionNotification {
        org_id,
        recipient_session: parent,
        event_id: event.id,
        kind: event.kind.as_str(),
        summary: &event.summary,
        subject: event.correlation_id.as_deref(),
        observed_at: &observed_at,
    };
    if let Err(error) =
        ah_local_db::workspace_feed::record_session_notification(state.db.pool(), &notification)
            .await
    {
        warn!(
            session_id = %session.id,
            parent_session_id = parent,
            "could not mirror a deleted sub-session's session.finished into the workspace feed: \
             {error:#}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The body forms a deletion accepts, and the ones it refuses.
    #[test]
    fn a_deletion_body_is_empty_or_a_reason() {
        for (body, reason) in [
            ("", None),
            ("  \n", None),
            ("{}", None),
            (r#"{"reason": null}"#, None),
            (r#"{"reason": "  "}"#, None),
            (r#"{"reason": "superseded"}"#, Some("superseded")),
        ] {
            assert_eq!(
                parse_delete_body(body.as_bytes()).expect(body).as_deref(),
                reason,
                "{body:?}"
            );
        }
        for body in [
            "not json",
            r#"{"reason": 7}"#,
            r#"{"reason": "x", "force": true}"#,
            "[]",
        ] {
            assert!(
                matches!(
                    parse_delete_body(body.as_bytes()),
                    Err(ServerError::BadRequest(_))
                ),
                "{body:?}"
            );
        }
    }

    /// A marked recording directory reads as deleted; an unmarked one, an id
    /// that is not a path component and a marker that is not a file do not.
    #[tokio::test]
    async fn a_marked_recording_reads_as_deleted() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(!recording_marked_deleted(dir.path(), "s-1"));
        mark_recording_deleted(dir.path(), "s-1", Some("why")).await.expect("mark");
        assert!(recording_marked_deleted(dir.path(), "s-1"));
        let marker: serde_json::Value = serde_json::from_slice(
            &std::fs::read(dir.path().join("s-1").join(DELETION_MARKER)).expect("marker"),
        )
        .expect("marker json");
        assert_eq!(marker["reason"], "why");
        assert!(!dir.path().join("s-1").join("deleted.json.tmp").exists());

        mark_recording_deleted(dir.path(), "../escape", None).await.expect("no-op");
        assert!(!recording_marked_deleted(dir.path(), "../escape"));
        assert!(!dir.path().parent().unwrap().join("escape").exists());

        std::fs::create_dir_all(dir.path().join("s-2").join(DELETION_MARKER)).unwrap();
        assert!(!recording_marked_deleted(dir.path(), "s-2"));
    }
}
