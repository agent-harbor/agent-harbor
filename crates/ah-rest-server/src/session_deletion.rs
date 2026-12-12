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
//!   session ([`recording_marked_deleted`]). The marker is a file beside the
//!   recording rather than an in-memory set because the deletion must hold
//!   across a restart of the server, and rather than a removal of the
//!   recording because the session was deleted, not its record.
//!   No writer creates a row under a deleted id: the one route that inserts a
//!   row under an id its caller chose, a direct session's registration,
//!   refuses a marked id with `410 Gone` (`session_deleted`), and so do the
//!   recording's append and finalize ([`refuse_deleted`]); every other route
//!   that creates a row mints a fresh id.
//! - **It leaves the session index.** Its entry, which session search and the
//!   chat history read, is removed ([`forget_index_entry`]), and the index's
//!   catch-up does not build it again from the recording.
//! - **Its origin is told.** A direct session (one another machine's daemon
//!   registered here) is also deleted on that machine: the deletion is kept
//!   for the origin ([`record_for_origin`], before the session's row and its
//!   origin with it go), sent down the origin's reverse stream at once when
//!   it is live ([`tell_the_origin`]) and on every later stream
//!   ([`tell_the_origin_what_it_missed`]), and forgotten once the origin
//!   answers `204` (operator decision, 2026-11-12,
//!   `specs/Session-Activity-States.md` § How an execution ends, decision 6).
//! - **A sub-session's parent is told.** The parent (the first of the row's
//!   `parent_session_ids`) receives the sub-session's `session.finished`,
//!   "deleted", with the reason quoted as unverified text, when the deleting
//!   caller can see that parent ([`tell_the_parent`]).

use std::path::{Path, PathBuf};

use ah_rest_api_contract::{DeleteSessionRequest, Session, SessionStatus};
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use tracing::{info, warn};

use crate::ahr_events;
use crate::error::{ServerError, ServerResult};
use crate::state::AppState;

/// Record that the origin of `session_id` must be told of its deletion, when
/// `session_id` is a direct session; returns that origin. Called before the
/// session's row is deleted, because its origin is deleted with it (the
/// `direct_sessions` row cascades). `None` for any other session, and on a
/// multi-tenant server, which holds no direct sessions.
pub(crate) async fn record_for_origin(
    state: &AppState,
    tenant: &ah_local_db::TenantContext,
    session_id: &str,
) -> ServerResult<Option<String>> {
    let Some(direct) =
        crate::handlers::direct_sessions::direct_session(state, tenant, session_id).await?
    else {
        return Ok(None);
    };
    let org_id = tenant.org_id().as_str();
    let mut tx = state.db.begin_tenant_tx(org_id).await?;
    ah_local_db::DirectSessionDeletions::record(
        tx.as_mut(),
        org_id,
        session_id,
        &direct.origin_device_id,
    )
    .await?;
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    Ok(Some(direct.origin_device_id))
}

/// How many `sessionDeleted` requests to one origin wait for answers at
/// once. A daemon that predates the kind never answers one, so each costs a
/// full answer timeout: in turn, a backlog of deletions would take that many
/// timeouts to get through.
const DELETIONS_IN_FLIGHT: usize = 8;

/// Send `origin` a `sessionDeleted` request for each of `session_ids`, in a
/// task of its own, at most [`DELETIONS_IN_FLIGHT`] awaiting answers at once,
/// and forget each deletion the origin answers `204`. Any other answer, or
/// none, leaves it for the origin's next stream.
///
/// With `stream` (the generation of the stream the requests are meant for),
/// a request is not sent once that stream is gone or replaced: the newer
/// stream sends every deletion still unacknowledged itself, so carrying on
/// would only send the origin each one twice.
pub(crate) fn tell_the_origin(
    state: &AppState,
    org_id: &str,
    origin: &str,
    session_ids: Vec<String>,
    stream: Option<u64>,
) {
    use futures::StreamExt as _;
    if session_ids.is_empty() {
        return;
    }
    let state = state.clone();
    let org_id = org_id.to_string();
    let origin = origin.to_string();
    tokio::spawn(async move {
        let (state, org_id, origin) = (&state, &org_id, &origin);
        let tell = |session_id: String| async move {
            if stream.is_some_and(|generation| {
                state.daemon_channels.generation_of(org_id, origin) != Some(generation)
            }) {
                return;
            }
            let answer =
                state.daemon_channels.request_session_deleted(org_id, origin, &session_id).await;
            let loggable = crate::handlers::direct_sessions::loggable_id(&session_id);
            match answer {
                Ok(answer) if answer.status == 204 => {
                    acknowledge(state, org_id, origin, &session_id).await;
                    info!(
                        component = "daemon-channel",
                        event = "direct_session_deletion_acknowledged",
                        origin_device_id = %origin,
                        session_id = %loggable,
                        "the origin of a deleted direct session deleted its copy"
                    );
                }
                Ok(answer) => warn!(
                    component = "daemon-channel",
                    event = "direct_session_deletion_not_acknowledged",
                    origin_device_id = %origin,
                    session_id = %loggable,
                    status = answer.status,
                    "the origin of a deleted direct session did not delete its copy; it is \
                     asked again on its next stream"
                ),
                Err(crate::daemon_channel::ChannelError::OriginUnreachable) => {}
                Err(error) => warn!(
                    component = "daemon-channel",
                    event = "direct_session_deletion_not_acknowledged",
                    origin_device_id = %origin,
                    session_id = %loggable,
                    reason = %error,
                    "the origin of a deleted direct session did not answer; it is asked again \
                     on its next stream"
                ),
            }
        };
        futures::stream::iter(session_ids)
            .for_each_concurrent(DELETIONS_IN_FLIGHT, tell)
            .await;
    });
}

/// Send `origin`, whose reverse stream of generation `stream` just opened,
/// every deletion it has not acknowledged ([`tell_the_origin`]). A store
/// that cannot be read is logged; the next stream tries again.
pub(crate) async fn tell_the_origin_what_it_missed(
    state: &AppState,
    org_id: &str,
    origin: &str,
    stream: u64,
) {
    let pending: anyhow::Result<Vec<String>> = async {
        let mut tx = state.db.begin_tenant_tx(org_id).await?;
        let pending =
            ah_local_db::DirectSessionDeletions::unacknowledged(tx.as_mut(), org_id, origin)
                .await?;
        tx.commit().await.map_err(ah_local_db::Error::from)?;
        Ok(pending)
    }
    .await;
    match pending {
        Ok(pending) => tell_the_origin(state, org_id, origin, pending, Some(stream)),
        Err(error) => warn!(
            component = "daemon-channel",
            origin_device_id = %origin,
            "cannot read the deletions this origin has not acknowledged: {error:#}"
        ),
    }
}

/// Forget the deletion of `session_id` recorded for `origin`
/// ([`record_for_origin`]) because the session's row was not deleted after
/// all: its origin must not delete its copy. A failure is logged; the origin
/// would then be told of a session this server still holds.
pub(crate) async fn forget_for_origin(
    state: &AppState,
    org_id: &str,
    origin: &str,
    session_id: &str,
) {
    acknowledge(state, org_id, origin, session_id).await;
}

/// Forget the deletion of `session_id` that `origin` acknowledged. A failure
/// is logged: the deletion is then sent again, which the origin answers
/// `204` again, holding no copy.
async fn acknowledge(state: &AppState, org_id: &str, origin: &str, session_id: &str) {
    let result: anyhow::Result<()> = async {
        let mut tx = state.db.begin_tenant_tx(org_id).await?;
        ah_local_db::DirectSessionDeletions::acknowledge(tx.as_mut(), org_id, session_id, origin)
            .await?;
        tx.commit().await.map_err(ah_local_db::Error::from)?;
        Ok(())
    }
    .await;
    if let Err(error) = result {
        warn!(
            component = "daemon-channel",
            origin_device_id = %origin,
            session_id = %crate::handlers::direct_sessions::loggable_id(session_id),
            "cannot forget an acknowledged deletion: {error:#}"
        );
    }
}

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
/// a session the store holds. No route creates a row under a deleted id (see
/// the module docs), so a marked id has none.
pub fn recording_marked_deleted(recordings_dir: &Path, session_id: &str) -> bool {
    marker_path(recordings_dir, session_id).is_some_and(|marker| {
        std::fs::symlink_metadata(marker).is_ok_and(|metadata| metadata.is_file())
    })
}

/// Whether `session_id` is a deleted session's on `state`'s server: its
/// recording directory carries the deletion marker, or the server keeps a
/// durable record of the deletion (`session_deletions`, a single-user server,
/// whether or not it keeps recordings).
pub(crate) fn deleted_on(state: &AppState, session_id: &str) -> bool {
    state.session_store.recorded_deleted(session_id)
        || state
            .config
            .recordings_dir
            .as_deref()
            .is_some_and(|recordings_dir| recording_marked_deleted(recordings_dir, session_id))
}

/// The answer to a write that would bring a deleted session back (a direct
/// session's registration, or its recording's append or finalize): `410 Gone`
/// with the stable code `session_deleted`. An origin daemon that reads it
/// stops replicating the session for good.
pub(crate) fn session_deleted_response() -> Response {
    (
        StatusCode::GONE,
        Json(serde_json::json!({
            "code": "session_deleted",
            "message": "this session was deleted on this server and is not accepted again",
        })),
    )
        .into_response()
}

/// Refuse, as [`session_deleted_response`], a write for `session_id` when the
/// session was deleted and the store holds no row for it. Nothing is created.
pub(crate) async fn refuse_deleted(state: &AppState, session_id: &str) -> Result<(), Response> {
    if !deleted_on(state, session_id) {
        return Ok(());
    }
    let has_row = state
        .session_store
        .get_session(session_id)
        .await
        .map_err(|error| {
            ServerError::Internal(format!("failed to look up session: {error}")).into_response()
        })?
        .is_some();
    if has_row {
        return Ok(());
    }
    warn!(
        target: "ah_audit",
        event = "deleted_session_write_refused",
        session_id = %crate::handlers::direct_sessions::loggable_id(session_id),
        "a write for a deleted session was refused"
    );
    Err(session_deleted_response())
}

/// Remove `session_id`'s entry from the session index, which session search
/// and the chat history read. Best-effort, after the deletion: a failure is
/// logged, and the readers skip a marked session's entry anyway.
pub(crate) async fn forget_index_entry(state: &AppState, org_id: &str, session_id: &str) {
    let result: anyhow::Result<()> = async {
        let mut tx = state.db.begin_tenant_tx(org_id).await?;
        crate::session_index::delete_entry(state, tx.as_mut(), org_id, session_id).await?;
        tx.commit().await.map_err(ah_local_db::Error::from)?;
        Ok(())
    }
    .await;
    if let Err(error) = result {
        warn!(
            session_id = %session_id,
            "could not remove a deleted session's session-index entry: {error:#}"
        );
    }
}

/// Mark `session_id`'s recording directory as a deleted session's, creating
/// the directory when it does not exist yet (a recording uploaded after the
/// deletion lands beside the marker and stays unlisted).
///
/// The marker records when the session was deleted and the reason given with
/// it, for whoever looks at the recording later. Written to a temporary file
/// of its own and renamed, so a reader never sees half of it.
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
    // A staging name of its own: two deletions of one session racing must
    // not write into, or rename away, each other's half-written file.
    let staging = marker.with_file_name(format!(
        "{DELETION_MARKER}.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let directory = marker.parent().map(Path::to_path_buf).unwrap_or_default();
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&directory)?;
        std::fs::write(&staging, contents)?;
        std::fs::rename(&staging, &marker)
    })
    .await
    .map_err(std::io::Error::other)?
}

/// The outcome a deleted session's `session.finished` reports: its own final
/// outcome when it had reached one (`completed` → succeeded, `failed` →
/// failed), else `cancelled`, the deletion having ended it (running, or
/// stopped, interrupted or in any other status that is not an outcome).
fn outcome_of_deleted(status: &SessionStatus) -> ah_notification_routing::TerminalOutcome {
    use ah_notification_routing::TerminalOutcome;
    match status {
        SessionStatus::Completed => TerminalOutcome::Succeeded,
        SessionStatus::Failed => TerminalOutcome::Failed,
        _ => TerminalOutcome::Cancelled,
    }
}

/// How long `session` ran: from its start to its end when it had ended, else
/// to now (the deletion ended it).
fn elapsed_of(session: &Session) -> std::time::Duration {
    let Some(started) = session.started_at else {
        return std::time::Duration::ZERO;
    };
    let ended = session.ended_at.unwrap_or_else(chrono::Utc::now);
    (ended - started).to_std().unwrap_or_default()
}

/// Whether the caller in `team` may see `session_id`, by the scope rules the
/// session list applies (its organization, its active team).
async fn visible_to(state: &AppState, team: &ah_local_db::TeamContext, session_id: &str) -> bool {
    let org_id = team.org_id().as_str();
    match state
        .session_store
        .existing_session_ids_for_team(
            &[session_id.to_string()],
            org_id,
            team.team().map(|team| team.as_str()),
            crate::handlers::sessions::allow_unscoped_sessions(state),
        )
        .await
    {
        Ok(visible) => visible.contains(session_id),
        Err(error) => {
            warn!(
                session_id = %session_id,
                "could not resolve whether the parent of a deleted sub-session is visible; \
                 it is not told: {error:#}"
            );
            false
        }
    }
}

/// Tell the agent that launched `session` that it was deleted: the
/// sub-session's `session.finished` (its own final outcome, or `cancelled`
/// when the deletion ended it; "deleted"; and `reason`), published into the
/// queue of the first of its `parent_session_ids` and mirrored into that
/// session's workspace feed, as every `session.finished` is. Its
/// `correlation_id` is the sub-session's id, so it replaces a
/// `session.finished` the parent was already told for it, and reaches the
/// parent wherever its cursor is
/// (`AgentSessionProgress::publish_finished`).
///
/// The parent is told only when the deleting caller (`team`) can see it by
/// the session list's scope rules: the reason is text the caller chose, and
/// a parent in a scope the caller cannot see is not one it may write into.
///
/// Nothing for a session with no parent, or on a server with no notification
/// store. Best-effort: the session is already deleted when this runs, so a
/// failure is logged rather than failing the deletion.
pub(crate) async fn tell_the_parent(
    state: &AppState,
    team: &ah_local_db::TeamContext,
    session: &Session,
    reason: Option<&str>,
) {
    let org_id = team.org_id().as_str();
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
    if !visible_to(state, team, parent).await {
        warn!(
            target: "ah_audit",
            event = "deleted_sub_session_parent_not_visible",
            session_id = %session.id,
            parent_session_id = parent,
            "the parent of a deleted sub-session is outside the deleting caller's scope; it is \
             not told"
        );
        return;
    }
    let finished = ah_notification_routing::FinishedRun::session(
        &session.id,
        "session",
        outcome_of_deleted(&session.status),
        elapsed_of(session),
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
        let leftovers: Vec<_> = std::fs::read_dir(dir.path().join("s-1"))
            .expect("the session's directory")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name())
            .filter(|name| name != DELETION_MARKER)
            .collect();
        assert!(
            leftovers.is_empty(),
            "no staging file is left: {leftovers:?}"
        );

        mark_recording_deleted(dir.path(), "../escape", None).await.expect("no-op");
        assert!(!recording_marked_deleted(dir.path(), "../escape"));
        assert!(!dir.path().parent().unwrap().join("escape").exists());

        std::fs::create_dir_all(dir.path().join("s-2").join(DELETION_MARKER)).unwrap();
        assert!(!recording_marked_deleted(dir.path(), "s-2"));
    }
}
