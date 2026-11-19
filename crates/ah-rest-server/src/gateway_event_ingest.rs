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

use std::sync::Arc;

use ah_local_db::{
    AdmitOutcome, AppendOutcome, Backpressure, DataClass, EventAppendStore, EventFrame, FrameId,
    SpoolCounters, SpoolMarks,
};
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
        | SessionEvent::FleetFence(_)
        | SessionEvent::SessionStarted(_)
        | SessionEvent::SessionAwaitingInput(_)
        | SessionEvent::SessionResumed(_)
        | SessionEvent::SessionEnded(_)
        | SessionEvent::SessionLeadershipMigrated(_)
        | SessionEvent::SessionWaitingForRateLimitReset(_)
        | SessionEvent::SessionRateLimitWaitCompleted(_)
        | SessionEvent::SessionAccountSwitched(_) => DataClass::Lifecycle,
        // Command/tool outcomes + errors — never dropped (audit/command-outcome).
        SessionEvent::ToolResult(_) | SessionEvent::Error(_) | SessionEvent::TurnComplete(_) => {
            DataClass::CommandOutcome
        }
        // LLM request capture is audit-grade.
        SessionEvent::LlmRequest(_) => DataClass::Audit,
        // Diff / file edits / reads underpin required recording + reconstruction;
        // treat as required recording so they pause rather than silently drop.
        SessionEvent::Diff(_) | SessionEvent::FileEdit(_) | SessionEvent::FileRead(_) => {
            DataClass::RequiredRecording
        }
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
        .advance_ack(session_id, EVENT_STREAM_ID, producer_epoch, sequence_number)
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

/// The gateway-side drop-policy gate for one recorder-connection (one
/// session-runner generation) — the production wiring of the §4 bounded-spool
/// drop policy into the real ingest path.
///
/// The executor (session runner) holds the authoritative
/// [`ah_local_db::ExecutorSpool`] copy and applies the SAME drop policy on its
/// own disk; this gate is the GATEWAY mirror that gates the durable append at
/// the gateway's ingest boundary (`handle_recorder_connection`) so the gateway
/// never blindly appends past the bound. On the hard mark it reproduces the §4
/// data-class decision:
///
/// - audit / command-outcome / lifecycle: NEVER dropped — appended even past the
///   hard mark (the append-ack invariant is preserved: ack only after a durable
///   append);
/// - required AHR/PTY recording: the session **pauses (or safely stops)** rather
///   than silently dropping required data — surfaced as
///   [`AdmitOutcome::PauseSession`] so the caller invokes the existing
///   `pause_task` mechanism. The frame is NOT appended/acked while paused; when
///   the spool drains it is re-offered and admitted (a backpressure stall, not
///   data loss);
/// - best-effort metric / reconstructable UI: dropped with a counter
///   ([`SpoolCounters::dropped_best_effort`] /
///   [`SpoolCounters::dropped_reconstructable_ui`]), rebuilt later from durable
///   sources.
///
/// This mirrors [`ah_local_db::ExecutorSpool::offer`]'s admission logic on the
/// gateway side, keyed off a running per-session byte estimate, so the policy is
/// enforced regardless of whether the executor's authoritative spool is
/// co-resident.
pub struct GatewayIngestGate {
    marks: SpoolMarks,
    /// Whether this session mandates AHR/PTY recording. When true, a
    /// required-recording frame at the hard mark pauses the session instead of
    /// being dropped; when false there is nothing to mandate and the frame is
    /// treated as a droppable reconstructable projection.
    required_recording: bool,
    /// Running estimate of the bytes the executor holds unacked for this session.
    /// Advanced on every admitted (durably appended) frame and is the gateway's
    /// proxy for the executor spool fill that drives the marks.
    session_bytes: i64,
    counters: Arc<SpoolCounters>,
}

impl GatewayIngestGate {
    /// Open a gate with the given marks. `required_recording` reflects whether
    /// the session mandates AHR/PTY recording (so required-recording frames
    /// pause rather than drop at the hard mark).
    pub fn new(marks: SpoolMarks, required_recording: bool, counters: Arc<SpoolCounters>) -> Self {
        Self {
            marks,
            required_recording,
            session_bytes: 0,
            counters,
        }
    }

    /// The drop counters this gate increments (metrics surface — the §4 "with
    /// counters" requirement).
    pub fn counters(&self) -> &Arc<SpoolCounters> {
        &self.counters
    }

    /// Current running per-session byte estimate.
    pub fn session_bytes(&self) -> i64 {
        self.session_bytes
    }

    /// The backpressure level the gateway would signal to the executor given the
    /// running fill (gateway→executor backpressure propagation, §4).
    pub fn backpressure(&self) -> Backpressure {
        self.marks.backpressure_for(self.session_bytes, 0)
    }

    /// Apply the data-class drop policy to a frame of `byte_len` bytes WITHOUT
    /// mutating fill (the durable append happens separately so the ack invariant
    /// stays intact). Mirrors [`ah_local_db::ExecutorSpool::offer`]'s hard-mark
    /// branch. The caller advances fill via [`admitted`](Self::admitted) only
    /// after a durable append.
    pub fn admit(&self, data_class: DataClass, byte_len: i64) -> AdmitOutcome {
        if self.marks.at_hard_mark(self.session_bytes, byte_len) && !data_class.is_never_dropped() {
            match data_class {
                DataClass::RequiredRecording => {
                    if self.required_recording {
                        // Mandatory recording: pause rather than drop.
                        self.counters
                            .session_paused
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        return AdmitOutcome::PauseSession;
                    }
                    // No recording mandate: treat as a droppable projection.
                    self.counters
                        .dropped_reconstructable_ui
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    return AdmitOutcome::Dropped(DataClass::ReconstructableUi);
                }
                DataClass::BestEffortMetric => {
                    self.counters
                        .dropped_best_effort
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    return AdmitOutcome::Dropped(DataClass::BestEffortMetric);
                }
                DataClass::ReconstructableUi => {
                    self.counters
                        .dropped_reconstructable_ui
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    return AdmitOutcome::Dropped(DataClass::ReconstructableUi);
                }
                _ => unreachable!("never-dropped classes handled above"),
            }
        }
        AdmitOutcome::Spooled
    }

    /// Record that `byte_len` bytes were durably appended (admitted), advancing
    /// the running fill estimate. Called by the caller ONLY after a successful
    /// durable append, so the gate's fill tracks durable, acked-or-acking bytes.
    pub fn admitted(&mut self, byte_len: i64) {
        self.session_bytes += byte_len;
    }

    /// Release `byte_len` bytes from the running fill estimate when a cumulative
    /// ack drains the executor's spool (the recovery drain). Saturates at zero.
    pub fn drained(&mut self, byte_len: i64) {
        self.session_bytes = (self.session_bytes - byte_len).max(0);
    }
}

/// The result of admitting + (conditionally) durably ingesting one frame through
/// the [`GatewayIngestGate`] on the real recorder path.
#[derive(Debug, Clone)]
pub struct AdmittedIngest {
    /// The admission decision the gate made (drop policy at the hard mark).
    pub admit: AdmitOutcome,
    /// The append outcome when the frame was admitted + durably appended; `None`
    /// when the frame was paused or dropped (no append, no ack — preserving the
    /// ack-only-after-durable-append invariant).
    pub append: Option<AppendOutcome>,
}

/// Drop-policy-gated durable ingest on the REAL recorder path: consult the
/// [`GatewayIngestGate`]'s data-class drop policy first, and ONLY on
/// [`AdmitOutcome::Spooled`] perform the durable append + cumulative ack via
/// [`ingest_durably`] and advance the gate's fill estimate.
///
/// Append-ack invariant: a paused or dropped frame is NEVER appended and NEVER
/// advances the ack (no half-acked event); an admitted frame is durably appended
/// and only THEN acked, exactly as [`ingest_durably`] guarantees. The byte
/// estimate advances only after the durable append so the gate's fill tracks
/// durable bytes.
pub async fn ingest_durably_gated(
    gate: &mut GatewayIngestGate,
    pool: &AnyPool,
    session_id: &str,
    producer_epoch: i64,
    sequence_number: i64,
    event: &SessionEvent,
) -> anyhow::Result<AdmittedIngest> {
    let data_class = classify(event);
    let frame = EventFrame {
        id: frame_id(session_id, producer_epoch, sequence_number),
        data_class,
        kind: session_event_kind(event).to_string(),
        payload: serde_json::to_string(event).ok(),
    };
    let byte_len = frame.byte_len();
    let admit = gate.admit(data_class, byte_len);
    match admit {
        AdmitOutcome::Spooled => {
            // Admitted: durable append + cumulative ack (the invariant lives in
            // ingest_durably), then advance the running fill.
            let append =
                ingest_durably(pool, session_id, producer_epoch, sequence_number, event).await?;
            gate.admitted(byte_len);
            Ok(AdmittedIngest {
                admit,
                append: Some(append),
            })
        }
        // Paused / dropped: no durable append, no ack — the frame is held back at
        // the gateway boundary. Required recording pauses upstream; droppable
        // classes were already counted by `admit`.
        AdmitOutcome::PauseSession | AdmitOutcome::Dropped(_) => Ok(AdmittedIngest {
            admit,
            append: None,
        }),
    }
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
        SessionEvent::SessionStarted(_) => "session_started",
        SessionEvent::SessionAwaitingInput(_) => "session_awaiting_input",
        SessionEvent::SessionResumed(_) => "session_resumed",
        SessionEvent::SessionEnded(_) => "session_ended",
        SessionEvent::ProxyCredentialRotated(_) => "proxy_credential_rotated",
        SessionEvent::ProxyRateLimitAbsorbed(_) => "proxy_rate_limit_absorbed",
        SessionEvent::SpendWarning(_) => "spend_warning",
        SessionEvent::BudgetCircuitBreakerTripped(_) => "budget_circuit_breaker_tripped",
        SessionEvent::BudgetOverrideApproved(_) => "budget_override_approved",
        SessionEvent::DispatcherRestarted(_) => "dispatcher_restarted",
        SessionEvent::AntiHaltingResumeConfirmed(_) => "anti_halting_resume_confirmed",
        SessionEvent::SessionLeadershipMigrated(_) => "session_leadership_migrated",
        SessionEvent::AgentQuestion(_) => "agent_question",
        SessionEvent::Participant(_) => "participant",
        SessionEvent::ContextInjection(_) => "context_injection",
        SessionEvent::LoginRequired(_) => "login_required",
        SessionEvent::ApprovalRequired(_) => "approval_required",
        SessionEvent::LinkSpans(_) => "link_spans",
        SessionEvent::IdentifierSpans(_) => "identifier_spans",
        SessionEvent::SessionWaitingForRateLimitReset(_) => "session_waiting_for_rate_limit_reset",
        SessionEvent::SessionRateLimitWaitCompleted(_) => "session_rate_limit_wait_completed",
        SessionEvent::SessionAccountSwitched(_) => "session_account_switched",
        SessionEvent::PriorityChanged(_) => "priority_changed",
        SessionEvent::LlmTraffic(_) => "llm_traffic",
        SessionEvent::LlmTrafficCapReached(_) => "llm_traffic_cap_reached",
        SessionEvent::ProxySilence(_) => "proxy_silence",
        SessionEvent::InvestigationVerdict(_) => "investigation_verdict",
        SessionEvent::SessionActivityObservation(_) => "session_activity_observation",
        SessionEvent::SessionAwaitingInputKind(_) => "session_awaiting_input_kind",
        SessionEvent::SessionGitCommitAttributed(_) => "session_git_commit_attributed",
        SessionEvent::SessionPullRequestAttributed(_) => "session_pull_request_attributed",
        SessionEvent::SessionRepoInventorySample(_) => "session_repo_inventory_sample",
        SessionEvent::SessionDeepResearchCompleted(_) => "session_deep_research_completed",
        SessionEvent::SessionGitCommitPatchId(_) => "session_git_commit_patch_id",
        SessionEvent::SessionGitCommitMessageDigest(_) => "session_git_commit_message_digest",
        SessionEvent::SessionPullRequestMergeObserved(_) => "session_pull_request_merge_observed",
        SessionEvent::SessionPullRequestBaseBranch(_) => "session_pull_request_base_branch",
        SessionEvent::AgentCacheReport(_) => "agent_cache_report",
        SessionEvent::LlmUsage(_) => "llm_usage",
        SessionEvent::AgentSessionReport(_) => "agent_session_report",
        SessionEvent::LlmUsageTiming(_) => "llm_usage_timing",
    }
}
