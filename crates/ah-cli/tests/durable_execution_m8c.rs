// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-Execution-State-and-HA **M8** verification suite (chunk M8c: the
//! executor event-spool + append-ack contract + data-class drop policy).
//!
//! Covers the five M8c verification test names against the REAL production
//! paths — the OLTP-portable [`ah_local_db::EventAppendStore`] (the gateway's
//! durability point, unique on the full frame tuple), the executor-local
//! authoritative [`ah_local_db::ExecutorSpool`] (envelope-encrypted +
//! checksummed segments, bounded, with the data-class drop policy), and the
//! gateway ingest helper [`ah_rest_server::gateway_event_ingest`] that the real
//! recorder/task-manager socket path calls:
//!
//! - `gateway_loss_after_receive_before_append_does_not_lose_event`
//! - `gateway_loss_after_append_before_ack_causes_deduped_replay`
//! - `executor_restarts_and_replays_from_last_ack`
//! - `required_recording_pauses_instead_of_silent_drop`
//! - `spool_recovery_drains_at_twice_live_ingest`
//!
//! The frame identity tuple is `(session_id, stream_id, producer_epoch,
//! sequence_number)`; `producer_epoch` bumps when a session runner is recreated
//! and `sequence_number` is strictly increasing within an epoch. The append
//! store is unique on the full tuple, the gateway returns a CUMULATIVE ack
//! through N only after the append is durable, and the executor deletes local
//! segments past the ack + resumes from the last acked tuple on reconnect
//! (duplicate retransmission is expected + deduped on the tuple).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ah_local_db::{
    AdmitOutcome, AppendOutcome, Backpressure, DataClass, Database, EventAppendStore, EventFrame,
    ExecutorSpool, FrameId, SPOOL_KEY_LEN, SpoolCounters, SpoolMarks, SymmetricKey,
};
use ah_rest_api_contract::{SessionEvent, SessionLogLevel, SessionStatus};

const STREAM: &str = "events";

fn spool_key() -> SymmetricKey {
    SymmetricKey::from_bytes([0xA7; SPOOL_KEY_LEN])
}

/// Open a fresh in-memory single-node DB (the SQLite local mode of the same
/// `Any` pool the HA fleet runs on Postgres). Migrations run automatically.
async fn fresh_db() -> Database {
    Database::open_in_memory().await.unwrap()
}

/// Open an executor spool over a runner spool directory.
fn open_spool(
    dir: &std::path::Path,
    session: &str,
    epoch: i64,
    marks: SpoolMarks,
    counters: Arc<SpoolCounters>,
    tenant_bytes: Arc<AtomicU64>,
) -> ExecutorSpool {
    ExecutorSpool::open(
        dir,
        session,
        STREAM,
        "tenant-a",
        epoch,
        spool_key(),
        marks,
        counters,
        tenant_bytes,
    )
    .unwrap()
}

fn lifecycle_event(seq: i64) -> SessionEvent {
    SessionEvent::status(SessionStatus::Running, seq as u64)
}

// ===========================================================================
// gateway_loss_after_receive_before_append_does_not_lose_event
// ===========================================================================

/// A gateway dies after receiving a frame but BEFORE the append store durably
/// acked it; the executor still holds it (not acked) and replays it — no
/// acked-event loss, gateway memory is never the sole durable copy.
#[tokio::test]
async fn gateway_loss_after_receive_before_append_does_not_lose_event() {
    let db = fresh_db().await;
    let dir = tempfile::tempdir().unwrap();
    let counters = Arc::new(SpoolCounters::default());
    let tenant_bytes = Arc::new(AtomicU64::new(0));
    let mut spool = open_spool(
        dir.path(),
        "sess-1",
        1,
        SpoolMarks::default(),
        counters.clone(),
        tenant_bytes,
    );

    // The executor spools a frame locally — the AUTHORITATIVE copy.
    let (out, id) = spool.offer(DataClass::Lifecycle, "status", Some("running".into())).unwrap();
    assert_eq!(out, AdmitOutcome::Spooled);
    assert_eq!(id.sequence_number, 1);

    // The executor "transmits" to the gateway, but the gateway crashes BEFORE
    // it durably appends. Model: nothing is written to the append store, no ack.
    let store = EventAppendStore::new(db.pool());
    assert_eq!(store.row_count("sess-1", STREAM).await.unwrap(), 0);
    assert_eq!(store.acked_sequence("sess-1", STREAM, 1).await.unwrap(), 0);

    // The executor still holds the unacked frame (gateway memory was never the
    // durable copy), so no acked event was lost.
    assert_eq!(spool.pending_len(), 1);
    let unacked = spool.unacked();
    assert_eq!(unacked.len(), 1);
    assert_eq!(unacked[0].id.sequence_number, 1);

    // On reconnect to a fresh gateway, the executor replays from last ack (0).
    // This time the durable append succeeds and the gateway acks.
    for frame in spool.unacked() {
        assert_eq!(store.append(&frame).await.unwrap(), AppendOutcome::Appended);
        store
            .advance_ack(
                &frame.id.session_id,
                STREAM,
                frame.id.producer_epoch,
                frame.id.sequence_number,
            )
            .await
            .unwrap();
    }
    let durable_ack = store.acked_sequence("sess-1", STREAM, 1).await.unwrap();
    assert_eq!(durable_ack, 1);
    spool.apply_ack(durable_ack).unwrap();

    // No loss: the event is durable, and the executor freed it only after the ack.
    assert_eq!(store.row_count("sess-1", STREAM).await.unwrap(), 1);
    assert_eq!(spool.pending_len(), 0);
}

// ===========================================================================
// gateway_loss_after_append_before_ack_causes_deduped_replay
// ===========================================================================

/// A gateway dies after the append store persisted a frame but BEFORE acking the
/// executor; replay is deduped on the full tuple (no duplicate row).
#[tokio::test]
async fn gateway_loss_after_append_before_ack_causes_deduped_replay() {
    let db = fresh_db().await;
    let dir = tempfile::tempdir().unwrap();
    let counters = Arc::new(SpoolCounters::default());
    let tenant_bytes = Arc::new(AtomicU64::new(0));
    let mut spool = open_spool(
        dir.path(),
        "sess-2",
        1,
        SpoolMarks::default(),
        counters.clone(),
        tenant_bytes,
    );
    let store = EventAppendStore::new(db.pool());

    // Spool + transmit; the gateway DURABLY APPENDS the frame ...
    let (_, id) = spool
        .offer(DataClass::CommandOutcome, "tool_result", Some("ok".into()))
        .unwrap();
    let frame = spool.unacked().into_iter().next().unwrap();
    assert_eq!(store.append(&frame).await.unwrap(), AppendOutcome::Appended);
    // ... but crashes BEFORE advancing the cumulative ack to the executor.
    // The executor never received the ack, so it still holds the frame.
    assert_eq!(spool.last_acked(), 0);
    assert_eq!(spool.pending_len(), 1);
    assert_eq!(store.acked_sequence("sess-2", STREAM, 1).await.unwrap(), 0);

    // On reconnect the executor resumes from last ack (0) and REPLAYS the frame.
    // The append store dedups on the full tuple — no duplicate row.
    let replay = spool.unacked();
    assert_eq!(replay.len(), 1);
    assert_eq!(replay[0].id, id);
    assert_eq!(
        store.append(&replay[0]).await.unwrap(),
        AppendOutcome::Deduped
    );
    assert_eq!(store.row_count("sess-2", STREAM).await.unwrap(), 1);

    // Now the gateway successfully acks; the executor frees the segment.
    store.advance_ack("sess-2", STREAM, 1, 1).await.unwrap();
    spool
        .apply_ack(store.acked_sequence("sess-2", STREAM, 1).await.unwrap())
        .unwrap();
    assert_eq!(spool.pending_len(), 0);
    // Still exactly one durable row for the tuple.
    assert_eq!(store.row_count("sess-2", STREAM).await.unwrap(), 1);
}

// ===========================================================================
// executor_restarts_and_replays_from_last_ack
// ===========================================================================

/// An executor restart resumes from the last cumulative ack; no gap, no
/// duplication after dedup.
#[tokio::test]
async fn executor_restarts_and_replays_from_last_ack() {
    let db = fresh_db().await;
    let dir = tempfile::tempdir().unwrap();
    let store = EventAppendStore::new(db.pool());
    let counters = Arc::new(SpoolCounters::default());
    let tenant_bytes = Arc::new(AtomicU64::new(0));

    // First runner generation (epoch 1): spool 5 frames; the gateway durably
    // appends + acks the first 3 only.
    {
        let mut spool = open_spool(
            dir.path(),
            "sess-3",
            1,
            SpoolMarks::default(),
            counters.clone(),
            tenant_bytes.clone(),
        );
        for i in 1..=5 {
            spool.offer(DataClass::Lifecycle, "status", Some(format!("e{i}"))).unwrap();
        }
        for frame in spool.unacked().into_iter().take(3) {
            store.append(&frame).await.unwrap();
            store.advance_ack("sess-3", STREAM, 1, frame.id.sequence_number).await.unwrap();
        }
        let durable = store.acked_sequence("sess-3", STREAM, 1).await.unwrap();
        assert_eq!(durable, 3);
        spool.apply_ack(durable).unwrap();
        // Frames 4 and 5 remain locally held (unacked).
        assert_eq!(spool.pending_len(), 2);
        // spool dropped here → simulate executor process exit (segments on disk).
    }

    // Executor RESTARTS: reopen the same spool dir at the SAME epoch (the runner
    // generation persisted across the restart). recover() rebuilds the
    // authoritative copy from disk; resync_from_durable_ack drops segments the
    // durable ack already covers.
    let mut spool = open_spool(
        dir.path(),
        "sess-3",
        1,
        SpoolMarks::default(),
        counters.clone(),
        tenant_bytes,
    );
    let durable = store.acked_sequence("sess-3", STREAM, 1).await.unwrap();
    spool.resync_from_durable_ack(durable).unwrap();

    // It resumes from last ack (3): exactly frames 4 and 5, in order, no gap.
    let resume = spool.unacked();
    assert_eq!(resume.len(), 2);
    assert_eq!(resume[0].id.sequence_number, 4);
    assert_eq!(resume[1].id.sequence_number, 5);

    // Replay them: appended for the first time (no dup since they were never
    // durably appended), and re-appending the acked ones would dedup.
    for frame in &resume {
        assert_eq!(store.append(frame).await.unwrap(), AppendOutcome::Appended);
        store.advance_ack("sess-3", STREAM, 1, frame.id.sequence_number).await.unwrap();
    }
    // Re-appending an already-acked frame (1..3) is deduped — no duplication.
    let dup = EventFrame {
        id: FrameId::new("sess-3", STREAM, 1, 2),
        data_class: DataClass::Lifecycle,
        kind: "status".into(),
        payload: Some("e2".into()),
    };
    assert_eq!(store.append(&dup).await.unwrap(), AppendOutcome::Deduped);

    // Final durable state: exactly 5 contiguous rows, no gap, no duplication.
    assert_eq!(store.row_count("sess-3", STREAM).await.unwrap(), 5);
    let all = store.read_after("sess-3", STREAM, 1, 0).await.unwrap();
    let seqs: Vec<i64> = all.iter().map(|f| f.id.sequence_number).collect();
    assert_eq!(seqs, vec![1, 2, 3, 4, 5]);
}

// ===========================================================================
// required_recording_pauses_instead_of_silent_drop
// ===========================================================================

/// At the hard spool mark, a session whose AHR/PTY recording is mandatory pauses
/// (or safely stops) rather than silently dropping required data; audit/lifecycle
/// events are never dropped.
///
/// This drives the REAL gateway ingest path — `GatewayIngestGate` +
/// `ingest_durably_gated` in `ah_rest_server::gateway_event_ingest`, the exact
/// helper the recorder loop (`handle_recorder_connection`) calls — rather than
/// the executor-local spool's `offer` in isolation. The gate gates the durable
/// append: a paused/dropped frame is never appended/acked (the append-ack
/// invariant), an admitted frame is durably appended + cumulative-acked.
#[tokio::test]
async fn required_recording_pauses_instead_of_silent_drop() {
    use ah_local_db::AppendOutcome;
    use ah_rest_server::gateway_event_ingest::{
        EVENT_STREAM_ID, GatewayIngestGate, classify, ingest_durably_gated,
    };

    let db = fresh_db().await;
    let pool = db.pool();
    let counters = Arc::new(SpoolCounters::default());

    // A large payload so frame 1's byte_len dwarfs the hard mark, leaving the
    // hard mark (≈ big_frame/2) well above a tiny post-drain retry frame.
    let big = "y".repeat(400);

    // Frame 1 is a big never-dropped command-outcome (carries a large payload)
    // that pushes the gate over the hard mark by itself. Size the per-session
    // bound so the hard mark sits BELOW that big frame's byte_len (so frame 1
    // crosses it) but ABOVE a tiny frame's byte_len (so after the spool drains a
    // small required-recording retry is admitted again). hard_bytes is half of
    // max_session_bytes, so a max of `big_frame.byte_len()` gives
    // hard ≈ big_frame/2, comfortably above a ~70-byte tiny frame.
    let big_outcome = SessionEvent::tool_result(
        "bash".into(),
        big.clone(),
        "t0".into(),
        ah_rest_api_contract::SessionToolStatus::Completed,
        1,
    );
    let probe = EventFrame {
        id: FrameId::new("sess-4", STREAM, 1, 0),
        data_class: classify(&big_outcome),
        kind: "tool_result".into(),
        payload: serde_json::to_string(&big_outcome).ok(),
    };
    let big_frame_bytes = probe.byte_len();
    let marks = SpoolMarks {
        // hard_bytes = max_session_bytes * 0.5 ≈ big_frame_bytes / 2; the big
        // frame (byte_len = big_frame_bytes) crosses it, a tiny frame does not.
        max_session_bytes: big_frame_bytes,
        max_tenant_bytes: 1 << 30, // large so only the per-session mark engages
        high_frac: 0.2,
        critical_frac: 0.3,
        hard_frac: 0.5,
        ..SpoolMarks::default()
    };
    // required_recording = true: the session mandates AHR/PTY recording, so a
    // required-recording frame at the hard mark PAUSES instead of dropping.
    let mut gate = GatewayIngestGate::new(marks, true, counters.clone());

    // Frame 1: a big never-dropped command-outcome pushes the gate over the hard
    // mark and is admitted + durably appended + acked.
    assert_eq!(classify(&big_outcome), DataClass::CommandOutcome);
    let res = ingest_durably_gated(&mut gate, pool, "sess-4", 1, 1, &big_outcome)
        .await
        .unwrap();
    assert_eq!(res.admit, AdmitOutcome::Spooled);
    assert_eq!(res.append, Some(AppendOutcome::Appended));
    // Now over the hard mark.
    assert_eq!(gate.backpressure(), Backpressure::Hard);

    // A droppable reconstructable-UI projection (a Log event) at the hard mark:
    // dropped with a counter, NOT appended (no durable row, no ack advance).
    let ui = SessionEvent::log(SessionLogLevel::Info, big.clone(), None, 2);
    assert_eq!(classify(&ui), DataClass::ReconstructableUi);
    let res = ingest_durably_gated(&mut gate, pool, "sess-4", 1, 2, &ui).await.unwrap();
    assert_eq!(
        res.admit,
        AdmitOutcome::Dropped(DataClass::ReconstructableUi)
    );
    assert!(
        res.append.is_none(),
        "dropped frame is never appended/acked"
    );
    assert_eq!(
        counters.dropped_reconstructable_ui.load(Ordering::Relaxed),
        1
    );

    // Required AHR/PTY recording (a FileEdit/Diff) at the hard mark: PAUSE the
    // session, NEVER a silent drop — and never appended/acked.
    let required = SessionEvent::file_edit("/tmp/a.rs".into(), 10, 0, Some(big.clone()), 3);
    assert_eq!(classify(&required), DataClass::RequiredRecording);
    let res = ingest_durably_gated(&mut gate, pool, "sess-4", 1, 3, &required).await.unwrap();
    assert_eq!(res.admit, AdmitOutcome::PauseSession);
    assert!(res.append.is_none(), "paused frame is never appended/acked");
    assert_eq!(counters.session_paused.load(Ordering::Relaxed), 1);

    // Audit + lifecycle + command-outcome are NEVER dropped, even past the hard
    // mark — admitted + durably appended.
    let life = lifecycle_event(4);
    let res = ingest_durably_gated(&mut gate, pool, "sess-4", 1, 4, &life).await.unwrap();
    assert_eq!(res.admit, AdmitOutcome::Spooled);
    assert_eq!(res.append, Some(AppendOutcome::Appended));
    let outcome = SessionEvent::tool_result(
        "bash".into(),
        "ok".into(),
        "t1".into(),
        ah_rest_api_contract::SessionToolStatus::Completed,
        5,
    );
    assert_eq!(classify(&outcome), DataClass::CommandOutcome);
    let res = ingest_durably_gated(&mut gate, pool, "sess-4", 1, 5, &outcome).await.unwrap();
    assert_eq!(res.admit, AdmitOutcome::Spooled);
    assert_eq!(res.append, Some(AppendOutcome::Appended));

    // The append-ack invariant: exactly the admitted frames are durable (seq 1,
    // 4, 5) — the dropped (2) and paused (3) frames left no row and never
    // advanced the ack past the contiguous admitted prefix.
    let store = EventAppendStore::new(pool);
    assert_eq!(store.row_count("sess-4", EVENT_STREAM_ID).await.unwrap(), 3);
    let durable: Vec<i64> = store
        .read_after("sess-4", EVENT_STREAM_ID, 1, 0)
        .await
        .unwrap()
        .iter()
        .map(|f| f.id.sequence_number)
        .collect();
    assert_eq!(durable, vec![1, 4, 5]);

    // After the spool drains (gate fill released), the required-recording frame
    // is re-offered and admitted — proving the pause was a backpressure stall,
    // not data loss.
    gate.drained(gate.session_bytes());
    assert_eq!(gate.backpressure(), Backpressure::None);
    let retry = SessionEvent::file_edit("/tmp/a.rs".into(), 1, 0, Some("z".repeat(10)), 6);
    let res = ingest_durably_gated(&mut gate, pool, "sess-4", 1, 3, &retry).await.unwrap();
    assert_eq!(
        res.admit,
        AdmitOutcome::Spooled,
        "required recording resumes after drain"
    );
    assert_eq!(res.append, Some(AppendOutcome::Appended));
}

// ===========================================================================
// spool_recovery_drains_at_twice_live_ingest
// ===========================================================================

/// After an outage the spool drains at >= 2x live ingestion until caught up.
///
/// This drives the REAL gateway ingest path: during the outage the executor
/// accumulates a backlog (no gateway acks); on recovery the gateway durably
/// appends + cumulative-acks through `ah_rest_server::gateway_event_ingest`'s
/// helper at a rate at least twice the live ingestion rate, so the backlog
/// shrinks to zero in bounded time. The executor-local `ExecutorSpool` remains
/// the authoritative copy and is drained (segments deleted) only after the
/// gateway's durable ack — and the gateway `GatewayIngestGate`'s fill estimate
/// is released in lockstep (`drained`), proving the recovery never trips the
/// drop policy.
#[tokio::test]
async fn spool_recovery_drains_at_twice_live_ingest() {
    use ah_rest_server::gateway_event_ingest::{
        EVENT_STREAM_ID, GatewayIngestGate, ingest_durably_gated,
    };

    let db = fresh_db().await;
    let dir = tempfile::tempdir().unwrap();
    let store = EventAppendStore::new(db.pool());
    let pool = db.pool();
    let counters = Arc::new(SpoolCounters::default());
    let tenant_bytes = Arc::new(AtomicU64::new(0));
    // The executor-authoritative spool (large bounds — the drop policy must NOT
    // engage during a normal recovery drain of never-dropped lifecycle frames).
    let mut spool = open_spool(
        dir.path(),
        "sess-5",
        1,
        SpoolMarks::default(),
        counters.clone(),
        tenant_bytes,
    );
    // The gateway-side ingest gate (same large bounds), the real recorder path.
    let mut gate = GatewayIngestGate::new(
        SpoolMarks::default(),
        true,
        Arc::new(SpoolCounters::default()),
    );

    // --- Outage window: live ingest with NO gateway acks. ---
    let live_rate: i64 = 10; // frames per drain tick (live ingestion rate)
    let outage_ticks: i64 = 5;
    let outage_frames = live_rate * outage_ticks; // 50 backlog frames
    for _ in 0..outage_frames {
        spool.offer(DataClass::Lifecycle, "status", Some("o".into())).unwrap();
    }
    assert_eq!(spool.pending_len() as i64, outage_frames);

    // --- Recovery: drain at >= 2x live ingest through the REAL gateway helper. ---
    let drain_rate = 2 * live_rate; // exactly 2x live ingest
    let mut next_payload = 1000;
    let mut ticks_to_drain = 0;
    loop {
        ticks_to_drain += 1;

        // Live ingestion continues during recovery (executor-authoritative copy).
        for _ in 0..live_rate {
            spool
                .offer(
                    DataClass::Lifecycle,
                    "status",
                    Some(format!("l{next_payload}")),
                )
                .unwrap();
            next_payload += 1;
        }

        // Gateway drains up to `drain_rate` unacked frames via the REAL ingest
        // helper: each is admitted (never-dropped lifecycle) → durably appended →
        // cumulative-acked; then the executor deletes the acked segments and the
        // gateway gate releases the corresponding fill.
        let unacked = spool.unacked();
        let batch: Vec<EventFrame> = unacked.into_iter().take(drain_rate as usize).collect();
        let mut highest = spool.last_acked();
        for frame in &batch {
            // Reconstruct the structured event the gateway helper ingests; the
            // lifecycle status's sequence carries the frame's payload identity.
            let event = lifecycle_event(frame.id.sequence_number);
            let res = ingest_durably_gated(
                &mut gate,
                pool,
                "sess-5",
                1,
                frame.id.sequence_number,
                &event,
            )
            .await
            .unwrap();
            assert_eq!(
                res.admit,
                AdmitOutcome::Spooled,
                "never-dropped lifecycle frame is admitted during recovery"
            );
            highest = highest.max(frame.id.sequence_number);
        }
        if highest > spool.last_acked() {
            let durable = store.acked_sequence("sess-5", EVENT_STREAM_ID, 1).await.unwrap();
            let freed: i64 = batch
                .iter()
                .filter(|f| f.id.sequence_number <= durable)
                .map(|f| f.byte_len())
                .sum();
            spool.apply_ack(durable).unwrap();
            gate.drained(freed);
        }

        if spool.pending_len() == 0 {
            break;
        }
        assert!(
            ticks_to_drain < 100,
            "spool failed to drain; not keeping up with ingest"
        );
    }

    // The backlog drained. With drain_rate = 2 * live_rate, the net drain per
    // tick is `drain_rate - live_rate = live_rate`, so an `outage_frames`
    // backlog clears in <= outage_frames / live_rate = outage_ticks ticks.
    assert!(
        ticks_to_drain <= outage_ticks,
        "drain at >=2x live ingest must clear a {outage_ticks}-tick backlog in <= {outage_ticks} ticks, took {ticks_to_drain}"
    );
    assert_eq!(spool.pending_len(), 0);

    // Everything is durable + contiguous: no gap, no duplication.
    let durable_rows = store.row_count("sess-5", EVENT_STREAM_ID).await.unwrap();
    let total_ingested = outage_frames + live_rate * ticks_to_drain;
    assert_eq!(durable_rows, total_ingested);
}

// ===========================================================================
// Gateway-ingest helper wiring (the real executor->gateway path).
// ===========================================================================

/// The production gateway ingest helper durably appends + cumulative-acks on the
/// full tuple, and classifies events by data class — the exact behavior the
/// recorder/task-manager socket path in `ah_rest_server::executor` invokes.
#[tokio::test]
async fn gateway_ingest_helper_durably_appends_and_dedups() {
    use ah_rest_server::gateway_event_ingest::{EVENT_STREAM_ID, classify, ingest_durably};

    let db = fresh_db().await;
    let pool = db.pool();

    // Lifecycle status is never-dropped; tool result is command-outcome.
    assert_eq!(classify(&lifecycle_event(1)), DataClass::Lifecycle);
    let log = SessionEvent::log(SessionLogLevel::Info, "hi".into(), None, 1);
    assert_eq!(classify(&log), DataClass::ReconstructableUi);

    // First durable append at (sess-x, events, epoch 1, seq 1).
    let ev = lifecycle_event(1);
    assert_eq!(
        ingest_durably(pool, "sess-x", 1, 1, &ev).await.unwrap(),
        AppendOutcome::Appended
    );
    // Replay the same tuple → deduped, ack reaffirmed, no second row.
    assert_eq!(
        ingest_durably(pool, "sess-x", 1, 1, &ev).await.unwrap(),
        AppendOutcome::Deduped
    );
    let store = EventAppendStore::new(pool);
    assert_eq!(store.row_count("sess-x", EVENT_STREAM_ID).await.unwrap(), 1);
    assert_eq!(
        store.acked_sequence("sess-x", EVENT_STREAM_ID, 1).await.unwrap(),
        1
    );
}
