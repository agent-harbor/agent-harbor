// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision §3.3 (operator decision 2026-11-25) and M4
//! deliverable 6, the daemon's side: a runner's report (heartbeat or end
//! record) arrives as a carrier frame numbered 0 (`SessionEventSeq`,
//! `SessionEvent::RunnerReport`) and is stored in the session's obligation
//! (`latest_heartbeat_json`) only when it comes over the runner's attested
//! recorder control connection, names that connection's session, and carries
//! the obligation's execution epoch; storing it leaves the obligation's
//! `revision` alone, and a report outside its carrier is neither stored nor
//! written to the recording.
//!
//! Real boundaries: the daemon's recording aggregator serving a real IPC
//! socket, the kernel's peer attestation of that socket's client (this test
//! process, unsandboxed), and the obligation ledger on a real SQLite
//! database. Not real, and why: the runner is not run as a process; the test
//! writes the frames a runner's control link writes
//! (`ah-tui/src/recorder_control_link.rs`, whose own test
//! `runner_reports_are_carried_kept_and_replayed` covers what it sends),
//! because what is under test is what the daemon accepts.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_core::task_manager_wire::{
    RegisterRecorderControlPayload, RegisterSessionPayload, SessionEventSeqPayload,
    TaskManagerMessage,
};
use ah_domain_types::session_supervision::{
    RUNNER_REPORT_SCHEMA, RunnerContainmentState, RunnerReport, RunnerReportKind,
};
use ah_domain_types::{
    ActivationPayloadIdentity, ActivationPayloadSource, AgentSoftware, AhrImportMode,
    DesiredProgress, ObservedExecution, SessionObligationState,
};
use ah_ipc::IpcListener;
use ah_local_db::{
    Database, NativeSessionIdentities, NewSessionObligation, RedactedLaunchCapsule,
    RuntimePayloadClassification, SessionObligationStore, SessionRecord, SessionStore,
    TenantContext,
};
use ah_rest_api_contract::SessionEvent;
use ah_rest_server::ahr_events::{events_ahr_path, reconstruct_session_events};
use ah_server::recorder::RecordingAggregator;
use tokio::io::AsyncWriteExt;

const NAME: &str = "test_session_supervision_runner_report_is_stored_from_the_attested_runner";
const EPOCH: u64 = 5;

fn log_path() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-server");
    std::fs::create_dir_all(&root).expect("create the test log directory");
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
    root.join(format!("{NAME}-{}-{nonce}.log", std::process::id()))
}

fn digest(hex: char) -> String {
    format!("sha256:{}", hex.to_string().repeat(64))
}

fn admission(session_id: &str) -> NewSessionObligation {
    let state = SessionObligationState::new(
        session_id,
        EPOCH,
        DesiredProgress::Progressing,
        ObservedExecution::Live,
    )
    .expect("a valid open state");
    NewSessionObligation {
        obligation_id: format!("obligation:{session_id}"),
        session_id: session_id.to_string(),
        task_id: None,
        branch_id: None,
        owner_id: Some("developer:test".to_string()),
        launch_surface_id: "test:runner-reports".to_string(),
        state,
        profile_generation: 1,
        agent_software: AgentSoftware::Claude,
        integration_kind: "native-cli".to_string(),
        agent_version_constraint: "=fixture-1".to_string(),
        capability_revision: "fixture-revision".to_string(),
        native_identities: NativeSessionIdentities::default(),
        launch_capsule: RedactedLaunchCapsule {
            revision: format!("capsule:{session_id}:1"),
            executable_identity: digest('9'),
            runtime_identity: "runtime:nix:fixture".to_string(),
            working_directory: "/workspace/project".to_string(),
            arguments: Vec::new(),
            policy_settings: Default::default(),
            environment_key_allowlist: vec!["PATH".to_string()],
            credential_references: Vec::new(),
            sandbox_policy_digest: digest('a'),
            approval_policy_digest: digest('b'),
            tool_policy_digest: digest('c'),
            network_policy_digest: digest('d'),
            filesystem_policy_digest: digest('e'),
            secret_policy_digest: digest('f'),
            resource_policy_digest: digest('1'),
            model: None.into(),
            provider_account_reference: None,
            import_mode: AhrImportMode::Native,
            context_policy: "complete-ahr-prefix".to_string(),
            workspace_provider: "in-place".to_string(),
            runtime_payload: RuntimePayloadClassification::InstalledManaged,
            activation_payloads: vec![ActivationPayloadIdentity {
                component: "agent".to_string(),
                version: "agent-v1".to_string(),
                root: "/activation/versions/agent-v1".to_string(),
                source: ActivationPayloadSource::ActivationStoreVersion,
            }],
        },
        start_effect_root_id: format!("start-root:{session_id}"),
        prerequisite: None,
        last_event_id: None,
    }
}

fn report(session_id: &str, epoch: u64, sent_at_ms: u64) -> RunnerReport {
    RunnerReport {
        schema: RUNNER_REPORT_SCHEMA,
        kind: RunnerReportKind::Heartbeat,
        session_id: session_id.to_string(),
        execution_epoch: Some(epoch),
        runner_pid: 4242,
        host_boot_id: "boot-fixture".to_string(),
        sent_at_ms,
        containment: RunnerContainmentState {
            populated: Some(true),
            oom_kill: Some(0),
            ..RunnerContainmentState::default()
        },
        end: None,
    }
}

fn report_like(base: &RunnerReport, sent_at_ms: u64) -> RunnerReport {
    RunnerReport {
        sent_at_ms,
        ..base.clone()
    }
}

fn carrier(report: &RunnerReport) -> TaskManagerMessage {
    TaskManagerMessage::SessionEventSeq(SessionEventSeqPayload::runner_report_carrier(
        &report.to_json().expect("a valid report"),
        report.sent_at_ms,
    ))
}

/// Connect to the daemon socket and have `aggregator` serve the connection.
async fn connect(
    aggregator: &RecordingAggregator,
    listener: &mut IpcListener,
    sock_path: &Path,
) -> (ah_ipc::BoxedIpcStream, tokio::task::JoinHandle<()>) {
    let accept = listener.accept_with_peer();
    let client = ah_ipc::connect(sock_path).await.expect("connect to the daemon");
    let (stream, peer) = accept.await.expect("accept the runner");
    let served = aggregator.clone();
    let server = tokio::spawn(async move {
        let _ = served.handle_connection_from(stream, peer).await;
    });
    (client, server)
}

async fn latest(store: &SessionObligationStore, session_id: &str) -> Option<RunnerReport> {
    store
        .latest_runner_report(session_id)
        .await
        .expect("read the latest runner report")
        .map(|(report, _)| report)
}

/// Wait until the stored report is `expected`.
async fn stored(store: &SessionObligationStore, session_id: &str, expected: &RunnerReport) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if latest(store, session_id).await.as_ref() == Some(expected) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test]
async fn test_session_supervision_runner_report_is_stored_from_the_attested_runner() {
    let log = log_path();
    let mut lines = vec![format!("test={NAME}")];
    let db = Database::open_in_memory().await.expect("open the daemon database");
    let tenant = TenantContext::default();
    let session_id = "runner-reports";
    SessionStore::new(db.pool(), &tenant)
        .insert(&SessionRecord::new(
            session_id,
            "running",
            "2026-11-25T00:00:00Z",
        ))
        .await
        .expect("insert the session row");
    let store = SessionObligationStore::new(db.pool(), &tenant);
    store.admit_start(&admission(session_id)).await.expect("admit the obligation");

    let tmp = tempfile::tempdir().expect("tempdir");
    let recordings = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings).expect("recordings directory");
    let aggregator = RecordingAggregator::with_recordings_index_and_graces_for_tests(
        recordings.clone(),
        Some(Database::clone(&db)),
        Duration::from_millis(10),
        Duration::from_secs(3600),
    );
    let sock_path = tmp.path().join("daemon.sock");
    let mut listener = IpcListener::bind(&sock_path).expect("bind the daemon socket");

    // 1. An event producer, which any process may open in the session's
    //    name, cannot report.
    let (mut producer, server) = connect(&aggregator, &mut listener, &sock_path).await;
    TaskManagerMessage::RegisterSession(RegisterSessionPayload {
        session_id: session_id.as_bytes().to_vec(),
        last_event_seq: 0,
    })
    .write_to(&mut producer)
    .await
    .expect("register the producer");
    carrier(&report(session_id, EPOCH, 1))
        .write_to(&mut producer)
        .await
        .expect("write");
    producer.shutdown().await.ok();
    drop(producer);
    server.await.expect("join the producer connection");
    let after_producer = latest(&store, session_id).await;
    lines.push(format!("event producer: stored {after_producer:?}"));
    assert_eq!(
        after_producer, None,
        "a report from an event producer was stored"
    );

    // 2. The runner's control connection reports: stored.
    let (mut control, server) = connect(&aggregator, &mut listener, &sock_path).await;
    TaskManagerMessage::RegisterRecorderControl(RegisterRecorderControlPayload::new(
        session_id,
        None,
        &ah_core::recorder_control::RecorderControlCapability::mint(),
    ))
    .write_to(&mut control)
    .await
    .expect("register the control connection");
    let verdict = tokio::time::timeout(
        Duration::from_secs(5),
        TaskManagerMessage::read_from(&mut control),
    )
    .await
    .expect("a verdict in time")
    .expect("a verdict");
    assert_eq!(
        verdict,
        TaskManagerMessage::RecorderControlVerdict(
            ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED
        )
    );
    let revision_before =
        store.get(session_id).await.expect("read").expect("the obligation").revision;
    let first = report(session_id, EPOCH, 2);
    carrier(&first).write_to(&mut control).await.expect("write");
    let ok = stored(&store, session_id, &first).await;
    lines.push(format!("control connection: stored {ok}"));
    assert!(ok, "the runner's report was not stored");

    // 3. A report naming another session, a malformed one and one of another
    //    epoch are dropped; a newer valid one, written after them on the
    //    same connection, is stored, so they were read and refused.
    carrier(&report("another-session", EPOCH, 3))
        .write_to(&mut control)
        .await
        .expect("write");
    TaskManagerMessage::SessionEventSeq(SessionEventSeqPayload::runner_report_carrier(
        "{\"not\": \"a report\"}",
        4,
    ))
    .write_to(&mut control)
    .await
    .expect("write");
    carrier(&report(session_id, EPOCH + 1, 5))
        .write_to(&mut control)
        .await
        .expect("write");
    // §3.3 rule 3 (amended 2026-12-14): a report that differs from the stored
    // one in more than its time (here an OOM counter that moved) is written
    // at once.
    let mut newer = report(session_id, EPOCH, 6);
    newer.containment.oom_kill = Some(1);
    carrier(&newer).write_to(&mut control).await.expect("write");
    let ok = stored(&store, session_id, &newer).await;
    lines.push(format!("after the refused reports: newer stored {ok}"));
    assert!(ok, "the newer report was not stored");

    // 3b. The same beat again but for its time is held in memory: the stored
    //     report and its arrival time stay as they were, and the daemon still
    //     judges the runner alive. A later changed report is written, so the
    //     held one was read, not lost.
    let arrival_before =
        store.latest_runner_report(session_id).await.expect("read").expect("stored").1;
    carrier(&report_like(&newer, 5006)).write_to(&mut control).await.expect("write");
    let mut changed = report_like(&newer, 5011);
    changed.containment.populated = Some(false);
    carrier(&changed).write_to(&mut control).await.expect("write");
    assert!(
        stored(&store, session_id, &changed).await,
        "a changed report after a held one was not written"
    );
    assert_eq!(
        aggregator.runner_judgement(session_id),
        ah_session_supervision::runner_beats::Judgement::Alive,
        "a runner whose beats arrive is judged alive"
    );
    let arrival_after =
        store.latest_runner_report(session_id).await.expect("read").expect("stored").1;
    assert_ne!(
        arrival_before, arrival_after,
        "the changed report did not move the arrival time"
    );
    let newer = changed;
    lines.push("held beat: not written; changed beat after it: written".into());

    // 3c. The task executor's socket stores through the same ledger
    //     (`RunnerBeatLedger::store_carried`): a beat arriving by that path is
    //     gated identically, and the aggregator's judgement sees it.
    let executor_path = aggregator.runner_beats();
    let identical = report_like(&newer, 5016).to_json().expect("a valid report");
    let held = executor_path
        .store_carried(db.pool(), session_id, identical.as_bytes())
        .await
        .expect("store through the executor path");
    assert_eq!(
        held,
        ah_session_supervision::runner_reports::CarriedReport::Held,
        "an unchanged beat by the executor path was written"
    );
    let mut moved = report_like(&newer, 5021);
    moved.containment.oom_kill = Some(2);
    let written = executor_path
        .store_carried(
            db.pool(),
            session_id,
            moved.to_json().expect("valid").as_bytes(),
        )
        .await
        .expect("store through the executor path");
    assert_eq!(
        written,
        ah_session_supervision::runner_reports::CarriedReport::Recorded(
            ah_local_db::RunnerReportRecording::Stored
        ),
        "a changed beat by the executor path was not written"
    );
    // The mutation: the same beat for another session's connection is not
    // taken for this session's (it is refused, never held as this one's).
    let other = executor_path
        .store_carried(
            db.pool(),
            "another-session",
            moved.to_json().expect("valid").as_bytes(),
        )
        .await
        .expect("store through the executor path");
    assert!(
        matches!(
            other,
            ah_session_supervision::runner_reports::CarriedReport::OtherSession(_)
        ),
        "a report naming another session was taken: {other:?}"
    );
    let newer = moved;
    lines.push("executor path: held, written, refused alike".into());
    let row = store.get(session_id).await.expect("read").expect("the obligation");
    lines.push(format!(
        "revision {}, heartbeat at {:?}",
        row.revision, row.latest_heartbeat_at
    ));
    assert!(
        row.latest_heartbeat_at.is_some(),
        "no arrival time recorded"
    );
    assert_eq!(
        row.revision, revision_before,
        "storing a runner report changed the obligation's revision"
    );

    // 4. A report outside its carrier (as an event of its own, or under a
    //    number of its own) is neither stored nor written to the recording.
    //    A log event numbered after them is written, so the recording was
    //    read past them and their absence is observed, not assumed.
    let outside = report(session_id, EPOCH, 7);
    let outside_event =
        SessionEvent::RunnerReport(ah_rest_api_contract::SessionRunnerReportEvent {
            report_json: outside.to_json().expect("a valid report").into_bytes(),
            timestamp: 7,
        });
    TaskManagerMessage::SessionEvent(outside_event.clone())
        .write_to(&mut control)
        .await
        .expect("write");
    TaskManagerMessage::SessionEventSeq(SessionEventSeqPayload::new(1, &outside_event))
        .write_to(&mut control)
        .await
        .expect("write");
    TaskManagerMessage::SessionEventSeq(SessionEventSeqPayload::new(
        2,
        &SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            "after the misplaced reports".to_string(),
            None,
            8,
        ),
    ))
    .write_to(&mut control)
    .await
    .expect("write");
    let events_path = events_ahr_path(&recordings, session_id);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut written = Vec::new();
    while Instant::now() < deadline {
        if events_path.exists() {
            written = reconstruct_session_events(&events_path).unwrap_or_default();
            if written.iter().any(|event| matches!(event, SessionEvent::Log(_))) {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let logged = written.iter().any(|event| matches!(event, SessionEvent::Log(_)));
    let reports_written = written
        .iter()
        .filter(|event| matches!(event, SessionEvent::RunnerReport(_)))
        .count();
    lines.push(format!(
        "misplaced reports: log written {logged}, reports written {reports_written}"
    ));
    assert!(
        logged,
        "the log event after the misplaced reports was not written"
    );
    assert_eq!(
        reports_written, 0,
        "a runner report was written to the recording"
    );
    assert_eq!(
        latest(&store, session_id).await,
        Some(newer.clone()),
        "a report outside its carrier was stored"
    );
    control.shutdown().await.ok();
    drop(control);
    let _ = tokio::time::timeout(Duration::from_secs(10), server).await;
    lines.push("all cases passed".into());
    std::fs::write(&log, lines.join("\n")).expect("write the test log");
}
