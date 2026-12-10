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

/// Whether `event` is a **derived publication** — state this process computed
/// from a session's events and republished on the session's live channel, as
/// opposed to a source event a producer recorded.
///
/// Today that is the prevented-halts level
/// (`specs/Prevented-Halts-Metric.md` PHM-AREQ1): the count is folded once by
/// `ah_analytics::SessionPreventedHalts` in whichever process hosts the
/// session and published onto the SSE stream so the UIs only display it. A
/// publication is a *level*, not an increment, and is re-sent whenever the
/// fold changes, so it is reconstructable at any time from the source events
/// that are durable.
///
/// Such a frame must NEVER become a durable row: the durable timeline is the
/// record of what *happened*, and a derived level in it would be a second,
/// staler copy of a number the host recomputes on every stream open. The
/// ingest boundary therefore refuses it rather than appending it (see
/// [`ingest_durably`] / [`ingest_durably_gated`]). Refusing costs nothing: no
/// consumer needs it from the store, and nothing can recount it — the
/// selection rule (`PreventedHaltsDerivation::episode_of`) matches only the
/// five *source* event kinds and returns `None` for a publication, so a
/// publication can never be folded back into the count even if one reached a
/// derivation.
pub fn is_derived_publication(event: &SessionEvent) -> bool {
    matches!(event, SessionEvent::PreventedHalts(_))
}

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
        | SessionEvent::SessionAccountSwitched(_)
        | SessionEvent::SessionAccountHandoff(_) => DataClass::Lifecycle,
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
    // A derived publication is refused BEFORE the append and before the ack:
    // neither happens, so there is no partial state to undo and the store
    // never holds computed state (see `is_derived_publication`). The caller on
    // the recorder path logs and carries on; the frame's sequence number is
    // released for the next frame, exactly as a dropped frame's is.
    if is_derived_publication(event) {
        warn!(
            session = %session_id,
            seq = sequence_number,
            kind = session_event_kind(event),
            "gateway ingest: refusing to durably append a derived publication"
        );
        anyhow::bail!(
            "refusing to durably append the derived publication `{}` for session {session_id}: \
             it is computed state republished on the live stream, never part of the durable timeline",
            session_event_kind(event),
        );
    }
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
    // Refused before the gate is even consulted: a derived publication is not
    // a frame the spool policy chooses between keeping and dropping, it is a
    // frame that must not be durable at all. Reported as
    // `Dropped(ReconstructableUi)` — the class a reconstructable projection
    // already uses on this path — with `append: None`, so the caller releases
    // the sequence number and neither the append nor the ack runs. No drop
    // counter advances: this is not spool pressure, and counting it would
    // overstate data loss on a frame nothing needs from the store.
    if is_derived_publication(event) {
        warn!(
            session = %session_id,
            seq = sequence_number,
            kind = session_event_kind(event),
            "gateway ingest: refusing to durably append a derived publication"
        );
        return Ok(AdmittedIngest {
            admit: AdmitOutcome::Dropped(DataClass::ReconstructableUi),
            append: None,
        });
    }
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
        SessionEvent::BudgetConstraintExpired(_) => "budget_constraint_expired",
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
        SessionEvent::ProxyRateLimitAbsorbedReason(_) => "proxy_rate_limit_absorbed_reason",
        SessionEvent::SessionResumedKind(_) => "session_resumed_kind",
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
        SessionEvent::PreventedHalts(_) => "prevented_halts",
        SessionEvent::RunnerReport(_) => "runner_report",
        SessionEvent::ProxyOverloadHold(_) => "proxy_overload_hold",
        SessionEvent::OverloadResume(_) => "overload_resume",
        SessionEvent::SessionAccountHandoff(_) => "session_account_handoff",
        SessionEvent::CommandHandedToPerson(_) => "command_handed_to_person",
        SessionEvent::CommandReturned(_) => "command_returned",
        SessionEvent::SessionSupervision(_) => "session_supervision",
    }
}

#[cfg(test)]
mod derived_publication_ingest_tests {
    //! The ingest boundary refuses a **derived publication**
    //! (`specs/Prevented-Halts-Metric.md` PHM-AREQ1's prevented-halts level):
    //! computed state republished on a session's live channel must never
    //! become a durable row, and refusing it must not disturb the frames
    //! around it.
    //!
    //! Layer: the real [`ingest_durably`] / [`ingest_durably_gated`] helpers
    //! against a real [`EventAppendStore`] on an in-memory database — the same
    //! wiring the executor→gateway recorder path uses. Nothing is mocked.

    use super::*;
    use ah_local_db::{Database, SpoolCounters, SpoolMarks};
    use ah_rest_api_contract::{SessionLogLevel, SessionStatus};

    /// A source event that IS durable (session lifecycle).
    fn source_event(ts: u64) -> SessionEvent {
        SessionEvent::status(SessionStatus::Running, ts)
    }

    /// The derived publication the hosts send on the live stream: `count`
    /// episodes, all in one leaf.
    fn publication(count: u64, ts: u64) -> SessionEvent {
        SessionEvent::prevented_halts(
            vec![ah_rest_api_contract::SessionPreventedHaltLeafCount::new(
                "stall.deadlock",
                count,
            )],
            ts,
        )
    }

    /// `ingest_durably` refuses the publication, appends no row, advances no
    /// ack — and the NEXT frame, a legitimate one reusing the sequence number
    /// the refusal released, is appended and acked normally.
    #[tokio::test]
    async fn a_derived_publication_is_refused_and_the_next_frame_is_unaffected() {
        let db = Database::open_in_memory().await.expect("db");
        let pool = db.pool();
        let store = EventAppendStore::new(pool);
        let session = "sess-derived-1";

        // A source event at seq 1 is durable.
        ingest_durably(pool, session, 1, 1, &source_event(1))
            .await
            .expect("source event appended");
        assert_eq!(store.row_count(session, EVENT_STREAM_ID).await.unwrap(), 1);

        // The publication offered at seq 2 is refused: an error, no row, and
        // the ack still stands at 1 (nothing half-acked).
        let refused = ingest_durably(pool, session, 1, 2, &publication(3, 2)).await;
        let error = refused.expect_err("a derived publication must be refused");
        let message = error.to_string();
        assert!(
            message.contains("prevented_halts") && message.contains("never part of the durable"),
            "the refusal must name the frame and say why: {message}"
        );
        assert_eq!(
            store.row_count(session, EVENT_STREAM_ID).await.unwrap(),
            1,
            "the refused publication must not be stored"
        );
        assert_eq!(
            store.acked_sequence(session, EVENT_STREAM_ID, 1).await.unwrap(),
            1,
            "a refused frame must not advance the cumulative ack"
        );

        // The frame AFTER the refusal takes the released sequence number and is
        // appended + acked normally: a refusal drops nothing but itself.
        assert_eq!(
            ingest_durably(pool, session, 1, 2, &source_event(3))
                .await
                .expect("the following source event is appended"),
            AppendOutcome::Appended,
            "reusing the released sequence number is a first append, not a dedup"
        );
        assert_eq!(store.row_count(session, EVENT_STREAM_ID).await.unwrap(), 2);
        assert_eq!(
            store.acked_sequence(session, EVENT_STREAM_ID, 1).await.unwrap(),
            2
        );

        // No stored row is a publication: the durable timeline holds source
        // events only, so nothing can serve a stale level to a late joiner.
        let kinds = store
            .read_after(session, EVENT_STREAM_ID, 1, 0)
            .await
            .expect("durable frames")
            .into_iter()
            .map(|frame| frame.kind)
            .collect::<Vec<_>>();
        assert!(
            !kinds.iter().any(|kind| kind == "prevented_halts"),
            "no derived publication may be in the durable timeline: {kinds:?}"
        );
    }

    /// The gated path refuses it too, reporting `Dropped` with no append, so
    /// the caller releases the sequence number; a legitimate frame offered
    /// right after it is still admitted and appended.
    #[tokio::test]
    async fn the_gated_path_refuses_a_derived_publication_without_dropping_its_neighbour() {
        let db = Database::open_in_memory().await.expect("db");
        let pool = db.pool();
        let store = EventAppendStore::new(pool);
        let session = "sess-derived-2";
        let counters = Arc::new(SpoolCounters::default());
        let mut gate = GatewayIngestGate::new(SpoolMarks::default(), false, counters.clone());

        let refused = ingest_durably_gated(&mut gate, pool, session, 1, 1, &publication(2, 1))
            .await
            .expect("the gated refusal is not an error");
        assert!(
            matches!(
                refused.admit,
                AdmitOutcome::Dropped(DataClass::ReconstructableUi)
            ),
            "expected a refusal reported as a dropped reconstructable projection, got {:?}",
            refused.admit
        );
        assert!(refused.append.is_none(), "nothing may be appended");
        assert_eq!(store.row_count(session, EVENT_STREAM_ID).await.unwrap(), 0);
        // Not spool pressure: the drop counters must not move, or a refusal
        // would read as data loss on the metrics surface.
        assert_eq!(
            counters.dropped_reconstructable_ui.load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        assert_eq!(gate.session_bytes(), 0, "a refused frame occupies no fill");

        // The neighbour frame is admitted and durable.
        let log = SessionEvent::log(SessionLogLevel::Info, "after the refusal".into(), None, 2);
        let admitted = ingest_durably_gated(&mut gate, pool, session, 1, 1, &log)
            .await
            .expect("ingest");
        assert!(matches!(admitted.admit, AdmitOutcome::Spooled));
        assert_eq!(admitted.append, Some(AppendOutcome::Appended));
        assert_eq!(store.row_count(session, EVENT_STREAM_ID).await.unwrap(), 1);
    }
}
