// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The headless passthrough recording's session events: each is run
//! through the recording's overload-resume rule (HD-AREQ6), recorded in
//! the passthrough recording and sent to the session's event sink (the REST
//! task-manager socket), followed on both routes by the batches the
//! recording's annotation stage yields for it
//! (`specs/Clickable-Identifiers.md` § "The annotation stage"). Split out of
//! the recorder, which reaches it through `super`.

use ah_recorder::format::EVENT_TAG_AGENT_MESSAGE;
use ah_rest_api_contract::SessionEvent;
use anyhow::{Context, Result};
use tokio::sync::mpsc;
use tracing::warn;

use super::{PassthroughFeed, annotation_batches_of};

/// [`forward_passthrough_session_event`] of an agent-activity event.
pub(super) async fn forward_passthrough_activity(
    feed: &PassthroughFeed,
    events: Option<&mpsc::Sender<SessionEvent>>,
    event: SessionEvent,
) -> Result<()> {
    forward_passthrough_session_event(feed, events, event, EVENT_TAG_AGENT_MESSAGE).await
}

/// Record `event` in the passthrough recording (under `event_kind_tag`) and
/// send it to the session's event sink (the REST task-manager socket).
pub(super) async fn forward_passthrough_session_event(
    feed: &PassthroughFeed,
    events: Option<&mpsc::Sender<SessionEvent>>,
    event: SessionEvent,
    event_kind_tag: u8,
) -> Result<()> {
    // HD-AREQ6: a turn that ends after an overload hand-off opens an
    // overload-resume episode, recorded right after the event that ended it
    // and that event's annotation batches (`ah_recorder::overload_resume`).
    let episode = feed.overload_resume.observe(&event);
    send_passthrough_session_event(feed, events, event, event_kind_tag).await?;
    if let Some(episode) = episode {
        let tag = ah_recorder::format::session_event_kind_tag(&episode);
        send_passthrough_session_event(feed, events, episode, tag).await?;
    }
    Ok(())
}

/// Record the overload-resume closes `closed` (HD-AREQ6) in the passthrough
/// recording and send them to the session's event sink.
pub(super) async fn forward_overload_resume_closes(
    feed: &PassthroughFeed,
    events: Option<&mpsc::Sender<SessionEvent>>,
    closed: impl IntoIterator<Item = SessionEvent>,
) {
    for event in closed {
        let tag = ah_recorder::format::session_event_kind_tag(&event);
        if let Err(error) = forward_passthrough_session_event(feed, events, event, tag).await {
            warn!(%error, "Failed to record an overload-resume close");
        }
    }
}

/// [`forward_passthrough_session_event`]'s recording and sending of one
/// event, and then of the annotation stage's batches for it, so a reader
/// correlates them with it.
async fn send_passthrough_session_event(
    feed: &PassthroughFeed,
    events: Option<&mpsc::Sender<SessionEvent>>,
    event: SessionEvent,
    event_kind_tag: u8,
) -> Result<()> {
    // OpenTelemetry (M3): every event the passthrough recording records
    // drives the session's turn model and prevented-halts count, as
    // `write_session_event_record` does on the foreground path. The stage's
    // batches are marks of the event, not events of the session, so only the
    // event itself is shown.
    if let Some(telemetry) = feed.telemetry.as_ref() {
        telemetry.observe_session_event(&event);
    }
    let batches = annotation_batches_of(feed, &event);
    let mut outgoing = Vec::with_capacity(1 + batches.len());
    outgoing.push((event, event_kind_tag));
    outgoing.extend(batches.into_iter().map(|batch| {
        let tag = ah_recorder::format::session_event_kind_tag(&batch);
        (batch, tag)
    }));
    for (event, event_kind_tag) in outgoing {
        feed.sender
            .send(ah_recorder::passthrough_recorder::SessionEventFeed {
                tool_use_id: None,
                event_kind_tag,
                payload: serde_json::to_vec(&event)?,
                expects_snapshot: false,
            })
            .await
            .context("Passthrough activity feed closed")?;
        if let Some(events) = events {
            events.send(event).await.context("Passthrough daemon event feed closed")?;
        }
    }
    Ok(())
}
