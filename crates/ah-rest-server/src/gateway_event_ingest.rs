// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Gateway-side durable event ingest — Durable-Execution-State-and-HA M8c (§4).
//!
//! This is the **gateway** half of the executor event-spool append-ack
//! contract. The executor (session runner) holds the authoritative copy of every
//! event frame in its bounded local [`ah_local_db::ExecutorSpool`] until the
//! frame is durably acked. As frames stream in on the recorder/task-manager
//! socket (the real executor→gateway event path in [`crate::executor`]), the
//! gateway:
//!
//! 1. assigns the frame its canonical identity tuple
//!    `(session_id, stream_id, producer_epoch, sequence_number)`,
//! 2. **durably appends** it to [`ah_local_db::EventAppendStore`] (uniqueness on
//!    the full tuple → a replayed frame is a deduped no-op, never a second row),
//!    and
//! 3. advances the **cumulative ack** for the stream ONLY after the append store
//!    row is durable — gateway memory is never the sole durable copy of an acked
//!    event.
//!
//! On reconnect the executor reads the durable ack via
//! [`ah_local_db::EventAppendStore::acked_sequence`] and resumes from
//! `acked_sequence + 1`, deleting its spool segments past the ack. A gateway
//! that dies after a durable append but before signalling the ack causes a
//! deduped replay (step 2 sees the existing row); a gateway that dies after
//! receiving a frame but before the durable append leaves the frame unacked, so
//! the executor still holds it and replays it — no acked-event loss.

use ah_local_db::{AppendOutcome, DataClass, EventAppendStore, EventFrame, FrameId};
use ah_rest_api_contract::SessionEvent;
use sqlx::AnyPool;
use tracing::warn;

/// The canonical stream id for structured session events on the recorder path.
/// PTY and AHR streams carry their own ids; this module ingests the structured
/// event stream.
pub const EVENT_STREAM_ID: &str = "events";

/// Classify a structured [`SessionEvent`] into its durability [`DataClass`].
///
/// The hard-mark drop policy (§4) keys off this: audit/lifecycle/command-outcome
/// classes are never dropped; required recording pauses the session; best-effort
/// metrics and reconstructable UI projections are droppable.
pub fn classify(event: &SessionEvent) -> DataClass {
    match event {
        // Session lifecycle — never dropped.
        SessionEvent::Status(_)
        | SessionEvent::Workspace(_)
        | SessionEvent::Delegation(_)
        | SessionEvent::SubAgent(_)
        | SessionEvent::FleetFence(_) => DataClass::Lifecycle,
        // Command/tool outcomes + errors — never dropped (audit/command-outcome).
        SessionEvent::ToolResult(_)
        | SessionEvent::Error(_)
        | SessionEvent::TurnComplete(_) => DataClass::CommandOutcome,
        // LLM request capture is audit-grade.
        SessionEvent::LlmRequest(_) => DataClass::Audit,
        // Diff / file edits / reads underpin required recording + reconstruction;
        // treat as required recording so they pause rather than silently drop.
        SessionEvent::Diff(_)
        | SessionEvent::FileEdit(_)
        | SessionEvent::FileRead(_) => DataClass::RequiredRecording,
        // Everything else (logs, thoughts, tool-use start, plan, context files,
        // orchestration, fleet-host, user input) is reconstructable UI/projection.
        _ => DataClass::ReconstructableUi,
    }
}

/// Build the frame identity for a structured event on a session/producer stream.
pub fn frame_id(session_id: &str, producer_epoch: i64, sequence_number: i64) -> FrameId {
    FrameId::new(
        session_id.to_string(),
        EVENT_STREAM_ID.to_string(),
        producer_epoch,
        sequence_number,
    )
}

/// Durably append one structured event frame and advance the cumulative ack
/// (the gateway's durability point). Returns the [`AppendOutcome`] so the caller
/// can distinguish a first durable append from a deduped replay.
///
/// The cumulative ack is advanced ONLY after [`EventAppendStore::append`]
/// returns — i.e. only after the append store row is durable — satisfying the §4
/// requirement that gateway memory is never the sole durable copy of an acked
/// event.
pub async fn ingest_durably(
    pool: &AnyPool,
    session_id: &str,
    producer_epoch: i64,
    sequence_number: i64,
    event: &SessionEvent,
) -> anyhow::Result<AppendOutcome> {
    let store = EventAppendStore::new(pool);
    let frame = EventFrame {
        id: frame_id(session_id, producer_epoch, sequence_number),
        data_class: classify(event),
        kind: session_event_kind(event).to_string(),
        payload: serde_json::to_string(event).ok(),
    };
    let outcome = store.append(&frame).await?;
    // Cumulative ack ONLY after the durable append (step 3). Monotonic; a
    // deduped replay still advances/reaffirms the watermark harmlessly.
    store
        .advance_ack(
            session_id,
            EVENT_STREAM_ID,
            producer_epoch,
            sequence_number,
        )
        .await?;
    if matches!(outcome, AppendOutcome::Deduped) {
        warn!(
            session = %session_id,
            seq = sequence_number,
            "gateway ingest: deduped replayed event frame on full tuple"
        );
    }
    Ok(outcome)
}

/// A stable string tag for a structured event kind (the `kind` column).
pub fn session_event_kind(event: &SessionEvent) -> &'static str {
    match event {
        SessionEvent::Status(_) => "status",
        SessionEvent::Log(_) => "log",
        SessionEvent::Error(_) => "error",
        SessionEvent::Thought(_) => "thought",
        SessionEvent::ToolUse(_) => "tool_use",
        SessionEvent::ToolResult(_) => "tool_result",
        SessionEvent::FileEdit(_) => "file_edit",
        SessionEvent::FileRead(_) => "file_read",
        SessionEvent::Diff(_) => "diff",
        SessionEvent::UserInput(_) => "user_input",
        SessionEvent::Plan(_) => "plan",
        SessionEvent::TurnComplete(_) => "turn_complete",
        SessionEvent::Workspace(_) => "workspace",
        SessionEvent::SubAgent(_) => "sub_agent",
        SessionEvent::Delegation(_) => "delegation",
        SessionEvent::Orchestration(_) => "orchestration",
        SessionEvent::LlmRequest(_) => "llm_request",
        SessionEvent::ContextFiles(_) => "context_files",
        SessionEvent::FleetFence(_) => "fleet_fence",
        SessionEvent::FleetHost(_) => "fleet_host",
    }
}
