// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Milestone M4 verification entry
//! `test_session_supervision_completion_spool_replays_once` (Agent Session
//! Supervision §3.3, operator decision 2026-11-25; the spool's settings are
//! the `[supervision]` configuration keys, operator decision 2026-11-26).
//!
//! A runner whose execution ends while no daemon runs spools its end record;
//! once a daemon is back the record is replayed from the spool and stored
//! once: a second delivery (the runner resends its latest report after every
//! registration) changes nothing, not even the arrival time, and a heartbeat
//! of the same epoch from a runner still sending them never displaces it. So
//! the stored evidence a recovery decision reads (M5) is the end record,
//! which no stale runner can overwrite.
//!
//! Real boundaries: the runner's own spool (`RunnerReportSpool`, a real file
//! configured by the real settings type), the daemon's recording aggregator
//! on a real IPC socket with the kernel's peer attestation, and the ledger on
//! a real SQLite database. Not real, and why: the runner process is not run;
//! the test writes the frames its control link writes after reading the spool
//! (`ah-tui/src/recorder_control_link.rs`, whose test
//! `runner_reports_are_carried_kept_and_replayed` covers that the link sends
//! the spool's report first and clears it), because what is under test is
//! that the spooled record reaches the ledger once.
//!
//! Not covered here: "prevents a competing recovery launch". No recovery
//! launch path exists before M5, and what the daemon does with the stored
//! report before then is an open question of the plan; the test pins the
//! fact such a decision will read.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_core::task_manager_wire::{
    RegisterRecorderControlPayload, SessionEventSeqPayload, TaskManagerMessage,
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
use ah_server::recorder::RecordingAggregator;
use ah_session_supervision::runner_reports::RunnerReportSpool;
use ah_session_supervision::runner_settings::RunnerSupervisionSettings;
use tokio::io::AsyncWriteExt;

const NAME: &str = "test_session_supervision_completion_spool_replays_once";
const EPOCH: u64 = 3;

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

/// Register a runner control connection and wait for its acceptance.
async fn register_control(control: &mut ah_ipc::BoxedIpcStream, session_id: &str) {
    TaskManagerMessage::RegisterRecorderControl(RegisterRecorderControlPayload::new(
        session_id,
        None,
        &ah_core::recorder_control::RecorderControlCapability::mint(),
    ))
    .write_to(control)
    .await
    .expect("register the control connection");
    let verdict = tokio::time::timeout(
        Duration::from_secs(5),
        TaskManagerMessage::read_from(control),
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
}

/// The runner's side after a registration: send the spool's latest report,
/// as its control link does, and clear the spool once it is written.
async fn replay_spool(
    control: &mut ah_ipc::BoxedIpcStream,
    spool: &RunnerReportSpool,
) -> RunnerReport {
    let latest = spool.latest().expect("read the spool").expect("a spooled report");
    carrier(&latest).write_to(control).await.expect("write the spooled report");
    spool.clear().expect("clear the delivered spool");
    latest
}

#[tokio::test]
async fn test_session_supervision_completion_spool_replays_once() {
    let log = log_path();
    let mut lines = vec![format!("test={NAME}")];
    let db = Database::open_in_memory().await.expect("open the daemon database");
    let tenant = TenantContext::default();
    let session_id = "completion-spool";
    SessionStore::new(db.pool(), &tenant)
        .insert(&SessionRecord::new(
            session_id,
            "running",
            "2026-11-26T00:00:00Z",
        ))
        .await
        .expect("insert the session row");
    let store = SessionObligationStore::new(db.pool(), &tenant);
    store.admit_start(&admission(session_id)).await.expect("admit the obligation");
    let tmp = tempfile::tempdir().expect("tempdir");

    // 1. No daemon: the runner's execution ends, and its end record goes to
    //    the spool `supervision.report-spool` enables.
    let (settings, warnings) = RunnerSupervisionSettings::from_host_config(&serde_json::json!({
        "supervision": { "report-spool": true }
    }));
    assert!(warnings.is_empty(), "{warnings:?}");
    let manifest = tmp.path().join("runners").join("completion-spool.json");
    std::fs::create_dir_all(manifest.parent().unwrap()).expect("runner directory");
    let spool = RunnerReportSpool::configured(&settings, Some(&manifest), session_id)
        .expect("the spool is enabled");
    let mut beat = report(session_id, EPOCH, 10);
    spool.append(&beat).expect("spool a heartbeat");
    let mut end = report(session_id, EPOCH, 11);
    end.kind = RunnerReportKind::Ended;
    end.end = Some(serde_json::json!({ "class": "crash", "signal": 11 }));
    spool.append(&end).expect("spool the end record");
    assert_eq!(spool.latest().expect("read"), Some(end.clone()));
    assert_eq!(
        latest(&store, session_id).await,
        None,
        "stored with no daemon"
    );
    lines.push("spooled while the daemon was down".into());

    // 2. A daemon comes up; the runner registers and replays its spool.
    let recordings = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings).expect("recordings directory");
    let aggregator = RecordingAggregator::with_recordings_index_and_graces_for_tests(
        recordings,
        Some(Database::clone(&db)),
        Duration::from_millis(10),
        Duration::from_secs(3600),
    );
    let sock_path = tmp.path().join("daemon.sock");
    let mut listener = IpcListener::bind(&sock_path).expect("bind the daemon socket");
    let (mut control, server) = connect(&aggregator, &mut listener, &sock_path).await;
    register_control(&mut control, session_id).await;
    let replayed = replay_spool(&mut control, &spool).await;
    assert_eq!(replayed, end, "the spool's latest report is the end record");
    assert!(
        stored(&store, session_id, &end).await,
        "the end record was not stored"
    );
    assert!(!spool.path().exists(), "the delivered spool was left");
    let first = store.get(session_id).await.expect("read").expect("the obligation");
    lines.push(format!(
        "stored once: revision {}, at {:?}",
        first.revision, first.latest_heartbeat_at
    ));

    // 3. The runner reconnects and resends its latest report: stored once,
    //    so neither the arrival time nor the revision moves.
    control.shutdown().await.ok();
    drop(control);
    let _ = tokio::time::timeout(Duration::from_secs(10), server).await;
    // A later timestamp would tell a second write from none.
    tokio::time::sleep(Duration::from_millis(20)).await;
    let (mut control, server) = connect(&aggregator, &mut listener, &sock_path).await;
    register_control(&mut control, session_id).await;
    carrier(&end).write_to(&mut control).await.expect("resend the end record");
    // A heartbeat of the same epoch, as a runner still running would send.
    // Neither frame changes the row, so nothing marks them read: the check
    // waits a fixed half second, far above the aggregator's handling time.
    beat.sent_at_ms = 12;
    carrier(&beat).write_to(&mut control).await.expect("write a heartbeat");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let second = store.get(session_id).await.expect("read").expect("the obligation");
    lines.push(format!(
        "after the replay: revision {}, at {:?}",
        second.revision, second.latest_heartbeat_at
    ));
    assert_eq!(
        latest(&store, session_id).await,
        Some(end.clone()),
        "the end record was displaced"
    );
    assert_eq!(
        second.latest_heartbeat_at, first.latest_heartbeat_at,
        "the replayed end record was stored a second time"
    );
    assert_eq!(
        second.revision, first.revision,
        "storing a report moved the revision"
    );
    assert_ne!(
        second.desired_progress(),
        DesiredProgress::Terminal,
        "a stored end record closed the obligation (SS-6)"
    );
    control.shutdown().await.ok();
    drop(control);
    let _ = tokio::time::timeout(Duration::from_secs(10), server).await;
    lines.push("all cases passed".into());
    std::fs::write(&log, lines.join("\n")).expect("write the test log");
}
