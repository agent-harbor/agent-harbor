// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Batch K2c-1: a guest-mode host forwards every session-scoped verb into the
//! session's guest and serves none of them itself; a guest-mode host without
//! a usable runtime refuses sessions and reports `bare`
//! (`specs/Executor-Enrollment.md` §3.1.1, D3; Batch K2c-1 in the phased
//! plan).
//!
//! The router is driven exactly as the enrollment daemon drives it: through
//! the pull-RPC dispatcher and the result-retention wrapper. The host's own
//! services are a tripwire that panics if any session-scoped method reaches
//! it.

#[path = "common/failure_log.rs"]
mod failure_log;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cli::server::agent_result_retention::{
    AgentResultRetention, RetainingLocalServices, RetentionPolicy,
};
use ah_cli::server::guest_sessions::provisioner::FakeGuestProvisioner;
use ah_cli::server::guest_sessions::transport::{GuestTransport, GuestTransportError};
use ah_cli::server::guest_sessions::{
    GuestReadiness, GuestRoute, GuestSessionOptions, GuestSessionServices, GuestTransportFactory,
    advertised_session_shape, config::GuestRuntimeConfig, guest_route,
    withdraw_guest_unsupported_features,
};
use ah_cli::server::pull_rpc_dispatcher::{ExecuteAgentRequest, LocalServices, dispatch};
use ah_executor_control_proto::guest::{
    GUEST_PROTOCOL_MISMATCH_CODE, GUEST_PROTOCOL_VERSION, GUEST_RUNTIME_UNAVAILABLE_CODE,
    GUEST_SESSION_NOT_FOUND_CODE, GUEST_SESSION_UNSUPPORTED_CODE, GuestRecordingToken, GuestReply,
    GuestRequest, GuestStatus, SessionBundle,
};
use ah_executor_control_proto::*;
use async_trait::async_trait;
use failure_log::FailureLog;

const SESSION: &str = "guest-forward-session";

/// What the fake guest saw.
#[derive(Default)]
struct Seen {
    requests: Vec<GuestRequest>,
    bundles: Vec<SessionBundle>,
}

/// A guest that records every request and answers each pull-RPC with an error
/// that says it came from the guest.
struct RecordingGuest {
    seen: Arc<Mutex<Seen>>,
}

#[async_trait]
impl GuestTransport for RecordingGuest {
    async fn call(
        &self,
        request: &GuestRequest,
        _: Duration,
    ) -> Result<GuestReply, GuestTransportError> {
        self.seen.lock().unwrap().requests.push(request.clone());
        Ok(match request {
            GuestRequest::Hello { .. } => GuestReply::Hello {
                protocol: GUEST_PROTOCOL_VERSION,
                ah_version: "test".to_string(),
            },
            GuestRequest::Rpc(rpc) => GuestReply::Rpc(PullRpcResponse::Error(PullRpcError {
                code: "served_by_the_guest".to_string(),
                message: rpc.method_name().to_string(),
            })),
            GuestRequest::Status => GuestReply::Status(GuestStatus {
                session_id: Some(SESSION.to_string()),
                serving: true,
                recording_token_expires_at: None,
            }),
            GuestRequest::RefreshRecordingToken(_)
            | GuestRequest::Shutdown
            | GuestRequest::ApplyStartingPoint { .. } => GuestReply::Ack,
        })
    }

    async fn install_bundle(
        &self,
        bundle: &SessionBundle,
    ) -> Result<GuestReply, GuestTransportError> {
        self.seen.lock().unwrap().bundles.push(bundle.clone());
        Ok(GuestReply::Ack)
    }

    async fn start_runner(&self) -> Result<GuestReply, GuestTransportError> {
        Ok(GuestReply::Ack)
    }
}

struct RecordingFactory(Arc<Mutex<Seen>>);

impl GuestTransportFactory for RecordingFactory {
    fn transport_for(
        &self,
        _: &ah_cli::server::guest_sessions::provisioner::GuestHandle,
    ) -> Arc<dyn GuestTransport> {
        Arc::new(RecordingGuest {
            seen: self.0.clone(),
        })
    }
}

/// The host's own services: any session-scoped call is a test failure.
#[derive(Default)]
struct Tripwire {
    host_verbs: Mutex<Vec<String>>,
}

macro_rules! trip {
    ($verb:expr) => {
        panic!("a guest-mode host served {} on the host", $verb)
    };
}

#[async_trait]
impl LocalServices for Tripwire {
    async fn get_session_diff(&self, _: &str) -> Result<SessionDiffPayload, PullRpcError> {
        trip!("get_session_diff")
    }
    async fn get_session_diff_path(
        &self,
        _: &str,
        _: &str,
    ) -> Result<SessionDiffPathPayload, PullRpcError> {
        trip!("get_session_diff_path")
    }
    async fn read_session_file(
        &self,
        _: &str,
        _: &str,
    ) -> Result<SessionFilePayload, PullRpcError> {
        trip!("read_session_file")
    }
    async fn list_branches(&self, _: Option<&str>) -> Result<BranchesPayload, PullRpcError> {
        trip!("list_branches")
    }
    async fn branch_status(&self, _: &str) -> Result<BranchStatusPayload, PullRpcError> {
        trip!("branch_status")
    }
    async fn branch_diff(
        &self,
        _: &str,
        _: Option<&str>,
    ) -> Result<BranchDiffPayload, PullRpcError> {
        trip!("branch_diff")
    }
    async fn read_branch_file(&self, _: &str, _: &str) -> Result<BranchFilePayload, PullRpcError> {
        trip!("read_branch_file")
    }
    async fn write_branch_file(
        &self,
        _: &str,
        _: &str,
        _: Vec<u8>,
    ) -> Result<BranchFileWrittenPayload, PullRpcError> {
        trip!("write_branch_file")
    }
    async fn get_session_logs(
        &self,
        _: &str,
        _: Option<u64>,
        _: Option<u64>,
        _: Option<u32>,
    ) -> Result<SessionLogsPayload, PullRpcError> {
        trip!("get_session_logs")
    }
    async fn get_recording_moments(&self, _: &str) -> Result<RecordingRpcPayload, PullRpcError> {
        trip!("get_recording_moments")
    }
    async fn recording_seek(&self, _: &str, _: &str) -> Result<RecordingRpcPayload, PullRpcError> {
        trip!("recording_seek")
    }
    async fn get_recording_history(
        &self,
        _: &str,
        _: &str,
    ) -> Result<RecordingRpcPayload, PullRpcError> {
        trip!("get_recording_history")
    }
    async fn on_heartbeat(&self, _: &str) {
        self.host_verbs.lock().unwrap().push("heartbeat".to_string());
    }
    async fn on_goodbye(&self, _: &str, _: &str) {
        self.host_verbs.lock().unwrap().push("goodbye".to_string());
    }
    async fn execute_agent(
        &self,
        _: ExecuteAgentRequest<'_>,
    ) -> Result<AgentExitPayload, PullRpcError> {
        trip!("execute_agent")
    }
    async fn await_agent_result(&self, _: &str) -> Result<AgentExitPayload, PullRpcError> {
        trip!("await_agent_result")
    }
    async fn workspace(
        &self,
        _: &str,
        _: &str,
        _: WorkspaceOp,
    ) -> Result<WorkspaceResult, PullRpcError> {
        trip!("workspace")
    }
    async fn execute_operation(
        &self,
        _: OperationExecutionRequest,
    ) -> Result<OperationExitPayload, PullRpcError> {
        trip!("execute_operation")
    }
    async fn cancel_operation(&self, _: &str) -> Result<(), PullRpcError> {
        trip!("cancel_operation")
    }
    async fn resume_agent(
        &self,
        _: ResumeAgentRequest,
    ) -> Result<ResumeAgentPayload, PullRpcError> {
        trip!("resume_agent")
    }
}

/// One sample of every verb. The match in [`verb_name`] has no wildcard, so a
/// new verb does not compile until it is sampled here.
fn samples(workspace: &str) -> Vec<PullRpcRequest> {
    let s = SESSION.to_string();
    vec![
        PullRpcRequest::ExecuteAgent {
            session_id: Some(s.clone()),
            agent: "sh".to_string(),
            prompt: Some("true".to_string()),
            cwd: Some(workspace.to_string()),
            model: None,
            acp_agent_cmd: None,
            non_interactive: true,
            fs_snapshots: None,
            credential_files: vec![AgentCredentialFile {
                relative_path: ".config/agent/auth.json".to_string(),
                contents_utf8: "{}".to_string(),
            }],
            credential_env: vec![AgentCredentialEnv {
                name: "AH_SDK_TOKEN".to_string(),
                value: "redeemed-by-the-host".to_string(),
            }],
            credential_reference: None,
            credential_projection: None,
            output_files: Vec::new(),
            prompt_snapshot: None,
            session_deadline_unix: None,
        },
        PullRpcRequest::GetSessionDiff {
            session_id: s.clone(),
        },
        PullRpcRequest::GetSessionDiffPath {
            session_id: s.clone(),
            path: "a".to_string(),
        },
        PullRpcRequest::ReadSessionFile {
            session_id: s.clone(),
            path: "a".to_string(),
        },
        PullRpcRequest::GetSessionLogs {
            session_id: s.clone(),
            since: None,
            until: None,
            limit: Some(5),
        },
        PullRpcRequest::GetRecordingMoments {
            session_id: s.clone(),
        },
        PullRpcRequest::RecordingSeek {
            session_id: s.clone(),
            request_json: "{}".to_string(),
        },
        PullRpcRequest::GetRecordingHistory {
            session_id: s.clone(),
            query_json: "{}".to_string(),
        },
        PullRpcRequest::Workspace {
            session_id: s.clone(),
            root: workspace.to_string(),
            op: WorkspaceOp::SnapshotCreate { name: None },
        },
        PullRpcRequest::AwaitAgentResult {
            session_id: s.clone(),
        },
        PullRpcRequest::Heartbeat {
            executor_id: "e".to_string(),
        },
        PullRpcRequest::Goodbye {
            executor_id: "e".to_string(),
            reason: "r".to_string(),
        },
        PullRpcRequest::ListBranches {
            workspace_path: None,
        },
        PullRpcRequest::BranchStatus {
            branch_id: "b".to_string(),
        },
        PullRpcRequest::BranchDiff {
            branch_id: "b".to_string(),
            against: None,
        },
        PullRpcRequest::ReadBranchFile {
            branch_id: "b".to_string(),
            path: "a".to_string(),
        },
        PullRpcRequest::WriteBranchFile {
            branch_id: "b".to_string(),
            path: "a".to_string(),
            bytes_b64: String::new(),
        },
        PullRpcRequest::StreamSessionEvents {
            session_id: s.clone(),
        },
        PullRpcRequest::ExecuteOperation(sample_operation(&s)),
        PullRpcRequest::CancelOperation {
            session_id: s.clone(),
        },
        PullRpcRequest::ResumeAgent(sample_resume(&s)),
        // Last: it ends the session's guest.
        PullRpcRequest::EndSession {
            session_id: s.clone(),
        },
    ]
}

fn sample_operation(session_id: &str) -> OperationExecutionRequest {
    OperationExecutionRequest {
        session_id: session_id.to_string(),
        task_id: "task".to_string(),
        operation_id: "op".to_string(),
        operation_key: "key".to_string(),
        attempt: 1,
        program: OperationProgram::Script {
            path: "run.sh".to_string(),
            interpreter: "sh".to_string(),
            content: "true".to_string(),
            digest: "d".to_string(),
        },
        input: serde_json::Value::Null,
        cwd: "/tmp".to_string(),
        timeout_seconds: None,
        sandbox: None,
        credential_env: Vec::new(),
        credential_reference: None,
    }
}

fn sample_resume(session_id: &str) -> ResumeAgentRequest {
    ResumeAgentRequest {
        session_id: session_id.to_string(),
        agent: "claude".to_string(),
        source: ResumeSource::Archived {
            session_id: "old".to_string(),
        },
        prompt: "go on".to_string(),
        cwd: None,
        prompt_snapshot: None,
        credential_env: Vec::new(),
        credential_reference: None,
    }
}

/// Every verb's name; exhaustive by construction.
fn verb_name(request: &PullRpcRequest) -> &'static str {
    match request {
        PullRpcRequest::GetSessionDiff { .. }
        | PullRpcRequest::GetSessionDiffPath { .. }
        | PullRpcRequest::ReadSessionFile { .. }
        | PullRpcRequest::ListBranches { .. }
        | PullRpcRequest::BranchStatus { .. }
        | PullRpcRequest::BranchDiff { .. }
        | PullRpcRequest::ReadBranchFile { .. }
        | PullRpcRequest::WriteBranchFile { .. }
        | PullRpcRequest::GetSessionLogs { .. }
        | PullRpcRequest::GetRecordingMoments { .. }
        | PullRpcRequest::RecordingSeek { .. }
        | PullRpcRequest::GetRecordingHistory { .. }
        | PullRpcRequest::StreamSessionEvents { .. }
        | PullRpcRequest::Heartbeat { .. }
        | PullRpcRequest::Goodbye { .. }
        | PullRpcRequest::ExecuteAgent { .. }
        | PullRpcRequest::AwaitAgentResult { .. }
        | PullRpcRequest::Workspace { .. }
        | PullRpcRequest::ExecuteOperation(_)
        | PullRpcRequest::CancelOperation { .. }
        | PullRpcRequest::ResumeAgent(_)
        | PullRpcRequest::EndSession { .. } => request.method_name(),
    }
}

/// How many variants [`verb_name`] lists.
const VERB_COUNT: usize = 22;

fn without_credentials(request: &PullRpcRequest) -> PullRpcRequest {
    let mut request = request.clone();
    if let PullRpcRequest::ExecuteAgent {
        credential_env,
        credential_files,
        ..
    } = &mut request
    {
        credential_env.clear();
        credential_files.clear();
    }
    request
}

/// What the guest receives for `request`: no credentials, and, for an
/// `ExecuteAgent`, the guest's own deadline (Batch K2c-2, D5: with no
/// deadline from the server, the host's maximum lifetime from now), which
/// `seen` (what the guest received) must carry.
fn as_forwarded(request: &PullRpcRequest, seen: &[&PullRpcRequest]) -> PullRpcRequest {
    let mut request = without_credentials(request);
    if let PullRpcRequest::ExecuteAgent {
        session_deadline_unix,
        ..
    } = &mut request
    {
        let told = seen.iter().find_map(|rpc| match rpc {
            PullRpcRequest::ExecuteAgent {
                session_deadline_unix,
                ..
            } => *session_deadline_unix,
            _ => None,
        });
        let now = chrono::Utc::now().timestamp();
        assert!(
            told.is_some_and(|deadline| deadline > now && deadline <= now + 24 * 60 * 60 + 60),
            "the guest is told its deadline: {told:?}"
        );
        *session_deadline_unix = told;
    }
    request
}

async fn router(
    guests: &std::path::Path,
    seen: Arc<Mutex<Seen>>,
    host: Arc<Tripwire>,
    provisioner: FakeGuestProvisioner,
) -> Arc<GuestSessionServices> {
    let _ = guests;
    let mut options = GuestSessionOptions::without_runtime(GuestRuntimeConfig::default());
    options.provisioner = Some(Arc::new(provisioner));
    options.transports = Arc::new(RecordingFactory(seen));
    options.host = host;
    GuestSessionServices::start(options).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guest_session_forwards_every_session_scoped_verb() {
    let mut log = FailureLog::new("guest-sessions", "forwards-every-verb");
    let guests = tempfile::tempdir().expect("guests");
    let provisioner = FakeGuestProvisioner::local(guests.path(), env!("CARGO_BIN_EXE_ah"));
    let workspace = provisioner.layout(SESSION).workspaces().join("repo");
    let seen = Arc::new(Mutex::new(Seen::default()));
    let host = Arc::new(Tripwire::default());
    let guest_router = router(guests.path(), seen.clone(), host.clone(), provisioner).await;
    assert_eq!(guest_router.readiness(), &GuestReadiness::Ready);
    let services = RetainingLocalServices::new(
        guest_router.clone(),
        Arc::new(AgentResultRetention::new(RetentionPolicy::default())),
    );

    let samples = samples(&workspace.display().to_string());
    let names: BTreeSet<&str> = samples.iter().map(verb_name).collect();
    assert_eq!(
        names.len(),
        VERB_COUNT,
        "every verb is sampled exactly once"
    );

    for request in samples {
        let name = verb_name(&request);
        let before = seen.lock().unwrap().requests.len();
        let response = dispatch(&services, request.clone()).await;
        let forwarded: Vec<GuestRequest> = seen.lock().unwrap().requests[before..].to_vec();
        log.note(&format!("{name}: {response:?}\n  guest saw: {forwarded:?}"));
        match guest_route(&request) {
            GuestRoute::Forward => {
                assert!(
                    matches!(&response, PullRpcResponse::Error(e) if e.code == "served_by_the_guest" && e.message == name),
                    "{name} must be answered by the guest: {response:?}; log: {}",
                    log.path().display()
                );
                let rpcs: Vec<&PullRpcRequest> = forwarded
                    .iter()
                    .filter_map(|r| match r {
                        GuestRequest::Rpc(rpc) => Some(&**rpc),
                        _ => None,
                    })
                    .collect();
                assert_eq!(
                    rpcs,
                    vec![&as_forwarded(&request, &rpcs)],
                    "{name} reaches the guest unchanged, without credentials; log: {}",
                    log.path().display()
                );
            }
            GuestRoute::Refuse => {
                assert!(
                    matches!(&response, PullRpcResponse::Error(e)
                        if e.code == GUEST_SESSION_UNSUPPORTED_CODE || e.code == "not_implemented"),
                    "{name} is refused: {response:?}"
                );
                assert!(forwarded.is_empty(), "{name} never reaches a guest");
            }
            GuestRoute::Host => {
                assert!(
                    !forwarded.iter().any(|r| matches!(r, GuestRequest::Rpc(_))),
                    "{name} stays on the host: {forwarded:?}"
                );
            }
        }
    }
    assert_eq!(
        host.host_verbs.lock().unwrap().clone(),
        vec!["heartbeat", "goodbye"]
    );

    // The bundle carried what the host redeemed; the forwarded run did not.
    let bundles = seen.lock().unwrap().bundles.clone();
    assert_eq!(bundles.len(), 1, "one bundle per guest");
    assert_eq!(bundles[0].session_id, SESSION);
    assert_eq!(bundles[0].credential_env[0].value, "redeemed-by-the-host");
    assert_eq!(bundles[0].credential_files.len(), 1);

    // A session with no guest is refused, not served on the host.
    let response = dispatch(
        &services,
        PullRpcRequest::GetSessionDiff {
            session_id: "a-session-with-no-guest".to_string(),
        },
    )
    .await;
    assert!(
        matches!(&response, PullRpcResponse::Error(e) if e.code == GUEST_SESSION_NOT_FOUND_CODE),
        "{response:?}"
    );
    // The last sample, EndSession, ended the guest.
    assert!(guest_router.live_sessions().await.is_empty());
}

/// Launch `session_id`'s guest through the dispatcher.
async fn launch(services: &RetainingLocalServices, session_id: &str, workspace: &std::path::Path) {
    let response = dispatch(
        services,
        PullRpcRequest::ExecuteAgent {
            session_id: Some(session_id.to_string()),
            agent: "sh".to_string(),
            prompt: Some("true".to_string()),
            cwd: Some(workspace.display().to_string()),
            model: None,
            acp_agent_cmd: None,
            non_interactive: true,
            fs_snapshots: None,
            credential_files: Vec::new(),
            credential_env: Vec::new(),
            credential_reference: None,
            credential_projection: None,
            output_files: Vec::new(),
            prompt_snapshot: None,
            session_deadline_unix: None,
        },
    )
    .await;
    assert!(
        matches!(&response, PullRpcResponse::Error(e) if e.code == "served_by_the_guest"),
        "{response:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn end_session_tears_down_the_guest() {
    let mut log = FailureLog::new("guest-sessions", "end-session-tears-down");
    let guests = tempfile::tempdir().expect("guests");
    let provisioner = FakeGuestProvisioner::local(guests.path(), env!("CARGO_BIN_EXE_ah"));
    let guest_dir = provisioner.guest_dir(SESSION);
    let workspace = provisioner.layout(SESSION).workspaces().join("repo");
    let seen = Arc::new(Mutex::new(Seen::default()));
    let guest_router = router(
        guests.path(),
        seen.clone(),
        Arc::new(Tripwire::default()),
        provisioner,
    )
    .await;
    let services = RetainingLocalServices::new(
        guest_router.clone(),
        Arc::new(AgentResultRetention::new(RetentionPolicy::default())),
    );
    launch(&services, SESSION, &workspace).await;
    assert!(
        guest_dir.exists(),
        "the guest exists while its session runs"
    );

    let ended = dispatch(
        &services,
        PullRpcRequest::EndSession {
            session_id: SESSION.to_string(),
        },
    )
    .await;
    log.note(&format!(
        "end: {ended:?}; guest saw {:?}",
        seen.lock().unwrap().requests
    ));
    assert_eq!(ended, PullRpcResponse::Ack, "log: {}", log.path().display());
    assert!(
        !guest_dir.exists(),
        "the guest, its disk and its key are gone"
    );
    assert!(guest_router.live_sessions().await.is_empty());
    assert!(
        matches!(
            seen.lock().unwrap().requests.last(),
            Some(GuestRequest::Shutdown)
        ),
        "the runner was asked to stop"
    );
    // A redelivered EndSession is no error, and the session is not served again.
    assert_eq!(
        dispatch(
            &services,
            PullRpcRequest::EndSession {
                session_id: SESSION.to_string()
            }
        )
        .await,
        PullRpcResponse::Ack
    );
    let after = dispatch(
        &services,
        PullRpcRequest::GetSessionDiff {
            session_id: SESSION.to_string(),
        },
    )
    .await;
    assert!(
        matches!(&after, PullRpcResponse::Error(e) if e.code == GUEST_SESSION_NOT_FOUND_CODE),
        "{after:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_guest_past_its_deadline_is_torn_down_without_end_session() {
    let mut log = FailureLog::new("guest-sessions", "deadline-backstop");
    let guests = tempfile::tempdir().expect("guests");
    let provisioner = FakeGuestProvisioner::local(guests.path(), env!("CARGO_BIN_EXE_ah"));
    let guest_dir = provisioner.guest_dir(SESSION);
    let workspace = provisioner.layout(SESSION).workspaces().join("repo");
    let seen = Arc::new(Mutex::new(Seen::default()));
    let config = GuestRuntimeConfig {
        max_session_lifetime: Duration::from_secs(2),
        ..GuestRuntimeConfig::default()
    };
    let mut options = GuestSessionOptions::without_runtime(config);
    options.provisioner = Some(Arc::new(provisioner));
    options.transports = Arc::new(RecordingFactory(seen.clone()));
    options.host = Arc::new(Tripwire::default());
    options.deadline_sweep_interval = Duration::from_millis(200);
    let guest_router = GuestSessionServices::start(options).await;
    let services = RetainingLocalServices::new(
        guest_router.clone(),
        Arc::new(AgentResultRetention::new(RetentionPolicy::default())),
    );
    launch(&services, SESSION, &workspace).await;
    assert!(guest_dir.exists());
    let started = std::time::Instant::now();
    while guest_dir.exists() && started.elapsed() < Duration::from_secs(20) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    log.note(&format!("gone after {:?}", started.elapsed()));
    assert!(
        !guest_dir.exists(),
        "no EndSession came, and the deadline ended the guest; log: {}",
        log.path().display()
    );
    assert!(guest_router.live_sessions().await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guest_mode_without_a_runtime_refuses_sessions_and_reports_bare() {
    let mut log = FailureLog::new("guest-sessions", "no-runtime-refuses");
    let guests = tempfile::tempdir().expect("guests");
    let seen = Arc::new(Mutex::new(Seen::default()));
    let host = Arc::new(Tripwire::default());
    let workspace = guests.path().join("workspace");

    // No usable runtime: a provisioner whose probe fails, no provisioner at
    // all (the K2c-1 production shape), and a misspelled runtime key.
    let failing = FakeGuestProvisioner::local(guests.path(), env!("CARGO_BIN_EXE_ah"))
        .unavailable("/dev/kvm is missing");
    let mut no_provisioner = GuestSessionOptions::without_runtime(GuestRuntimeConfig::default());
    no_provisioner.transports = Arc::new(RecordingFactory(seen.clone()));
    no_provisioner.host = host.clone();
    let mut misconfigured = GuestSessionOptions::without_runtime(GuestRuntimeConfig::default());
    misconfigured.provisioner = Some(Arc::new(FakeGuestProvisioner::local(
        guests.path(),
        env!("CARGO_BIN_EXE_ah"),
    )));
    misconfigured.misconfigured = Some("enrollment.session-runtime is \"gues\"".to_string());
    misconfigured.transports = Arc::new(RecordingFactory(seen.clone()));
    misconfigured.host = host.clone();
    let routers = vec![
        (
            "probe fails",
            router(guests.path(), seen.clone(), host.clone(), failing).await,
        ),
        (
            "no provisioner",
            GuestSessionServices::start(no_provisioner).await,
        ),
        (
            "misconfigured",
            GuestSessionServices::start(misconfigured).await,
        ),
    ];
    for (case, guest_router) in routers {
        assert!(
            matches!(guest_router.readiness(), GuestReadiness::Unavailable(_)),
            "{case}"
        );
        assert_eq!(
            advertised_session_shape(
                &ah_cli::server::guest_sessions::config::SessionRuntime::Guest,
                Some(guest_router.readiness())
            )
            .as_str(),
            "bare",
            "{case}: a host whose guest runtime is not usable reports bare"
        );
        let services = RetainingLocalServices::new(
            guest_router.clone(),
            Arc::new(AgentResultRetention::new(RetentionPolicy::default())),
        );
        for request in samples(&workspace.display().to_string()) {
            if guest_route(&request) != GuestRoute::Forward {
                continue;
            }
            let name = verb_name(&request);
            let response = dispatch(&services, request).await;
            log.note(&format!("{case} {name}: {response:?}"));
            assert!(
                matches!(&response, PullRpcResponse::Error(e) if e.code == GUEST_RUNTIME_UNAVAILABLE_CODE),
                "{case}: {name} is refused, never run on the host: {response:?}; log: {}",
                log.path().display()
            );
        }
        assert!(guest_router.live_sessions().await.is_empty());
    }
    assert!(
        seen.lock().unwrap().requests.is_empty(),
        "no guest was ever reached"
    );
    assert!(
        std::fs::read_dir(guests.path()).unwrap().next().is_none(),
        "no guest was created"
    );

    // A guest-mode host's Hello also withdraws what it cannot serve yet.
    let mut features = vec![
        feature(OPERATION_PROGRAM_FEATURE),
        feature(SESSION_RESUME_FEATURE),
        feature(PROMPT_SNAPSHOT_FEATURE),
    ];
    withdraw_guest_unsupported_features(&mut features);
    let left: Vec<&str> = features.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(left, vec![PROMPT_SNAPSHOT_FEATURE]);
}

fn feature(name: &str) -> ah_domain_types::executor_features::FeatureDescriptor {
    use ah_domain_types::executor_features::{
        FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
    };
    FeatureDescriptor {
        name: FeatureName::new(name).expect("a feature name"),
        version: "1.0.0".to_string(),
        attributes: Default::default(),
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    }
}

/// A guest whose runner speaks another protocol version.
struct OtherVersionGuest {
    seen: Arc<Mutex<Seen>>,
}

#[async_trait]
impl GuestTransport for OtherVersionGuest {
    async fn call(
        &self,
        request: &GuestRequest,
        _: Duration,
    ) -> Result<GuestReply, GuestTransportError> {
        self.seen.lock().unwrap().requests.push(request.clone());
        Ok(match request {
            GuestRequest::Hello { .. } => GuestReply::Hello {
                protocol: GUEST_PROTOCOL_VERSION + 1,
                ah_version: "from-the-future".to_string(),
            },
            _ => GuestReply::Ack,
        })
    }

    async fn install_bundle(
        &self,
        bundle: &SessionBundle,
    ) -> Result<GuestReply, GuestTransportError> {
        self.seen.lock().unwrap().bundles.push(bundle.clone());
        Ok(GuestReply::Ack)
    }

    async fn start_runner(&self) -> Result<GuestReply, GuestTransportError> {
        Ok(GuestReply::Ack)
    }
}

struct OtherVersionFactory(Arc<Mutex<Seen>>);

impl GuestTransportFactory for OtherVersionFactory {
    fn transport_for(
        &self,
        _: &ah_cli::server::guest_sessions::provisioner::GuestHandle,
    ) -> Arc<dyn GuestTransport> {
        Arc::new(OtherVersionGuest {
            seen: self.0.clone(),
        })
    }
}

/// Review of K2c-1: the version handshake, end to end through the dispatcher
/// and the router (the unit test only covers `check_protocol`). A guest that
/// answers the `Hello` with another protocol version is refused before it is
/// sent anything else: no bundle (so no credential), no runner, no forwarded
/// run; the guest is destroyed and the session has no guest afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_guest_on_another_protocol_version_is_refused_at_the_router() {
    let mut log = FailureLog::new("guest-sessions", "protocol-version-at-router");
    let guests = tempfile::tempdir().expect("guests");
    let provisioner = FakeGuestProvisioner::local(guests.path(), env!("CARGO_BIN_EXE_ah"));
    let guest_dir = provisioner.guest_dir(SESSION);
    let workspace = provisioner.layout(SESSION).workspaces().join("repo");
    let seen = Arc::new(Mutex::new(Seen::default()));
    let mut options = GuestSessionOptions::without_runtime(GuestRuntimeConfig::default());
    options.provisioner = Some(Arc::new(provisioner));
    options.transports = Arc::new(OtherVersionFactory(seen.clone()));
    options.host = Arc::new(Tripwire::default());
    let guest_router = GuestSessionServices::start(options).await;
    let services = RetainingLocalServices::new(
        guest_router.clone(),
        Arc::new(AgentResultRetention::new(RetentionPolicy::default())),
    );
    let response = dispatch(
        &services,
        PullRpcRequest::ExecuteAgent {
            session_id: Some(SESSION.to_string()),
            agent: "sh".to_string(),
            prompt: Some("true".to_string()),
            cwd: Some(workspace.display().to_string()),
            model: None,
            acp_agent_cmd: None,
            non_interactive: true,
            fs_snapshots: None,
            credential_files: Vec::new(),
            credential_env: vec![AgentCredentialEnv {
                name: "AH_SDK_TOKEN".to_string(),
                value: "must-not-reach-the-guest".to_string(),
            }],
            credential_reference: None,
            credential_projection: None,
            output_files: Vec::new(),
            prompt_snapshot: None,
            session_deadline_unix: None,
        },
    )
    .await;
    let requests = seen.lock().unwrap().requests.clone();
    log.note(&format!("response: {response:?}\nguest saw: {requests:?}"));
    assert!(
        matches!(&response, PullRpcResponse::Error(e) if e.code == GUEST_PROTOCOL_MISMATCH_CODE),
        "{response:?}; log: {}",
        log.path().display()
    );
    assert!(
        matches!(requests.as_slice(), [GuestRequest::Hello { .. }]),
        "the handshake is the only exchange: {requests:?}"
    );
    assert!(
        seen.lock().unwrap().bundles.is_empty(),
        "no bundle (no credential) went to a guest on another protocol"
    );
    assert!(!guest_dir.exists(), "the guest was destroyed");
    assert!(guest_router.live_sessions().await.is_empty());
    let after = dispatch(
        &services,
        PullRpcRequest::GetSessionDiff {
            session_id: SESSION.to_string(),
        },
    )
    .await;
    assert!(
        matches!(&after, PullRpcResponse::Error(e) if e.code == GUEST_SESSION_NOT_FOUND_CODE),
        "{after:?}"
    );
}

/// A guest whose `Status` answer the test chooses per session: what a daemon
/// that restarted finds when it asks the guests a previous run left.
struct StatusGuest {
    session_id: String,
    serving: bool,
    seen: Arc<Mutex<Seen>>,
}

#[async_trait]
impl GuestTransport for StatusGuest {
    async fn call(
        &self,
        request: &GuestRequest,
        _: Duration,
    ) -> Result<GuestReply, GuestTransportError> {
        self.seen.lock().unwrap().requests.push(request.clone());
        Ok(match request {
            GuestRequest::Status => GuestReply::Status(GuestStatus {
                session_id: Some(self.session_id.clone()),
                serving: self.serving,
                recording_token_expires_at: None,
            }),
            GuestRequest::Rpc(rpc) => GuestReply::Rpc(PullRpcResponse::Error(PullRpcError {
                code: "served_by_the_guest".to_string(),
                message: format!("{} in {}", rpc.method_name(), self.session_id),
            })),
            _ => GuestReply::Ack,
        })
    }

    async fn install_bundle(&self, _: &SessionBundle) -> Result<GuestReply, GuestTransportError> {
        Ok(GuestReply::Ack)
    }

    async fn start_runner(&self) -> Result<GuestReply, GuestTransportError> {
        Ok(GuestReply::Ack)
    }
}

/// `serving` per session; a session absent from it answers as another one.
struct StatusFactory {
    serving: std::collections::HashMap<String, bool>,
    seen: Arc<Mutex<Seen>>,
}

impl GuestTransportFactory for StatusFactory {
    fn transport_for(
        &self,
        handle: &ah_cli::server::guest_sessions::provisioner::GuestHandle,
    ) -> Arc<dyn GuestTransport> {
        let (session_id, serving) = match self.serving.get(&handle.session_id) {
            Some(serving) => (handle.session_id.clone(), *serving),
            None => ("another-session".to_string(), true),
        };
        Arc::new(StatusGuest {
            session_id,
            serving,
            seen: self.seen.clone(),
        })
    }
}

fn guest_spec(
    provisioner: &FakeGuestProvisioner,
    session_id: &str,
    deadline_unix: i64,
) -> ah_cli::server::guest_sessions::provisioner::GuestSpec {
    use ah_cli::server::guest_sessions::provisioner::{
        GuestSpec, StartingPoint, StartingPointImage, StartingPointLayer,
    };
    GuestSpec {
        session_id: session_id.to_string(),
        starting_point: StartingPoint {
            image: StartingPointImage {
                layer: StartingPointLayer::AhBase,
                reference: String::new(),
            },
            workspace_path: provisioner.layout(session_id).workspaces().join("repo"),
            delta: None,
        },
        deadline_unix,
    }
}

/// Review of K2c-1: a daemon that restarts re-adopts every guest its previous
/// run left that is within its deadline and still serves its own session,
/// and destroys every other one: one past its deadline, one whose runner is
/// not serving, and one that answers for another session. Only the adopted
/// guest is served afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restarted_daemon_adopts_live_guests_and_destroys_the_rest() {
    use ah_cli::server::guest_sessions::provisioner::GuestProvisioner as _;
    let mut log = FailureLog::new("guest-sessions", "adopt-or-reap");
    let guests = tempfile::tempdir().expect("guests");
    let provisioner = FakeGuestProvisioner::local(guests.path(), env!("CARGO_BIN_EXE_ah"));
    let now = chrono::Utc::now().timestamp();
    let later = now + 3600;
    // What the previous daemon left.
    for (session_id, deadline) in [
        ("adopted", later),
        ("expired", now - 1),
        ("not-serving", later),
        ("impostor", later),
    ] {
        provisioner
            .provision(&guest_spec(&provisioner, session_id, deadline))
            .await
            .expect("a guest the previous daemon left");
    }
    let dirs: Vec<(&str, std::path::PathBuf)> = ["adopted", "expired", "not-serving", "impostor"]
        .into_iter()
        .map(|session_id| (session_id, provisioner.guest_dir(session_id)))
        .collect();
    let provisioner = Arc::new(provisioner);
    let seen = Arc::new(Mutex::new(Seen::default()));
    let mut options = GuestSessionOptions::without_runtime(GuestRuntimeConfig::default());
    options.provisioner = Some(provisioner.clone());
    options.transports = Arc::new(StatusFactory {
        serving: [
            ("adopted".to_string(), true),
            ("expired".to_string(), true),
            ("not-serving".to_string(), false),
        ]
        .into_iter()
        .collect(),
        seen: seen.clone(),
    });
    options.host = Arc::new(Tripwire::default());
    let issuer = Arc::new(CountingIssuer::default());
    options.recording_tokens = Some(issuer.clone());
    let guest_router = GuestSessionServices::start(options).await;
    // The adopted guest's token is of unknown age: a fresh one goes in at
    // once, not an interval later.
    let pushed = || {
        seen.lock()
            .unwrap()
            .requests
            .iter()
            .filter(|request| matches!(request, GuestRequest::RefreshRecordingToken(_)))
            .count()
    };
    for _ in 0..100 {
        if pushed() > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(pushed(), 1, "a fresh token for the adopted guest only");
    assert_eq!(
        issuer
            .issued
            .lock()
            .unwrap()
            .iter()
            .map(|(session_id, _)| session_id.as_str())
            .collect::<Vec<_>>(),
        vec!["adopted"]
    );
    log.note(&format!(
        "live: {:?}; guest saw: {:?}",
        guest_router.live_sessions().await,
        seen.lock().unwrap().requests
    ));
    assert_eq!(
        guest_router.live_sessions().await,
        vec!["adopted".to_string()],
        "log: {}",
        log.path().display()
    );
    for (session_id, dir) in &dirs {
        assert_eq!(
            dir.exists(),
            *session_id == "adopted",
            "{session_id}: only the live guest is kept; log: {}",
            log.path().display()
        );
    }
    assert_eq!(provisioner.list().await.len(), 1);

    let services = RetainingLocalServices::new(
        guest_router.clone(),
        Arc::new(AgentResultRetention::new(RetentionPolicy::default())),
    );
    let served = dispatch(
        &services,
        PullRpcRequest::GetSessionDiff {
            session_id: "adopted".to_string(),
        },
    )
    .await;
    assert!(
        matches!(&served, PullRpcResponse::Error(e) if e.code == "served_by_the_guest" && e.message.ends_with("in adopted")),
        "{served:?}"
    );
    for gone in ["expired", "not-serving", "impostor"] {
        let refused = dispatch(
            &services,
            PullRpcRequest::GetSessionDiff {
                session_id: gone.to_string(),
            },
        )
        .await;
        assert!(
            matches!(&refused, PullRpcResponse::Error(e) if e.code == GUEST_SESSION_NOT_FOUND_CODE),
            "{gone}: {refused:?}"
        );
    }
}

/// Issues numbered tokens and records when (on Tokio's clock) it was asked.
/// The calls numbered in `refuse` (1-based) are refused, as a hub that cannot
/// be reached would.
#[derive(Default)]
struct CountingIssuer {
    issued: Mutex<Vec<(String, tokio::time::Instant)>>,
    refuse: Vec<usize>,
}

#[async_trait]
impl ah_cli::server::recording_credentials::GuestRecordingTokenIssuer for CountingIssuer {
    async fn issue(&self, session_id: &str) -> Result<GuestRecordingToken, String> {
        let mut issued = self.issued.lock().unwrap();
        issued.push((session_id.to_string(), tokio::time::Instant::now()));
        if self.refuse.contains(&issued.len()) {
            return Err("the hub is unreachable".to_string());
        }
        Ok(GuestRecordingToken {
            token: format!("token-{}", issued.len()),
            expires_at: None,
        })
    }
}

/// Review of K2c-1 (D7): the host pushes a fresh recording-upload token into
/// each guest on the configured interval (40 minutes by default; a token
/// lives an hour), and stops when the guest is torn down. Driven on Tokio's
/// paused clock, so two hours pass in no time.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_host_pushes_a_fresh_recording_token_every_interval() {
    let mut log = FailureLog::new("guest-sessions", "recording-token-refresh");
    let guests = tempfile::tempdir().expect("guests");
    let provisioner = FakeGuestProvisioner::local(guests.path(), env!("CARGO_BIN_EXE_ah"));
    let workspace = provisioner.layout(SESSION).workspaces().join("repo");
    let seen = Arc::new(Mutex::new(Seen::default()));
    let issuer = Arc::new(CountingIssuer::default());
    let config = GuestRuntimeConfig::default();
    assert_eq!(
        config.recording_refresh_interval,
        Duration::from_secs(40 * 60),
        "the default interval"
    );
    let mut options = GuestSessionOptions::without_runtime(config);
    options.provisioner = Some(Arc::new(provisioner));
    options.transports = Arc::new(RecordingFactory(seen.clone()));
    options.host = Arc::new(Tripwire::default());
    options.recording_tokens = Some(issuer.clone());
    options.deadline_sweep_interval = Duration::from_secs(24 * 60 * 60);
    let guest_router = GuestSessionServices::start(options).await;
    let services = RetainingLocalServices::new(
        guest_router.clone(),
        Arc::new(AgentResultRetention::new(RetentionPolicy::default())),
    );
    let launched = tokio::time::Instant::now();
    launch(&services, SESSION, &workspace).await;
    assert_eq!(issuer.issued.lock().unwrap().len(), 1, "the bundle's token");
    assert_eq!(
        seen.lock().unwrap().bundles[0]
            .recording_token
            .as_ref()
            .map(|t| t.token.clone())
            .as_deref(),
        Some("token-1")
    );

    // Let a little over three intervals pass.
    tokio::time::sleep(Duration::from_secs(3 * 40 * 60 + 60)).await;
    let issued: Vec<Duration> = issuer
        .issued
        .lock()
        .unwrap()
        .iter()
        .map(|(_, at)| at.duration_since(launched))
        .collect();
    let pushed: Vec<String> = seen
        .lock()
        .unwrap()
        .requests
        .iter()
        .filter_map(|request| match request {
            GuestRequest::RefreshRecordingToken(token) => Some(token.token.clone()),
            _ => None,
        })
        .collect();
    log.note(&format!("issued at {issued:?}; pushed {pushed:?}"));
    assert_eq!(
        pushed,
        vec!["token-2", "token-3", "token-4"],
        "one push per interval, each a fresh token; log: {}",
        log.path().display()
    );
    for (n, at) in issued.iter().enumerate().skip(1) {
        let due = Duration::from_secs(40 * 60) * u32::try_from(n).unwrap();
        assert!(
            *at >= due && *at < due + Duration::from_secs(60),
            "refresh {n} at {at:?}, due at {due:?}; log: {}",
            log.path().display()
        );
    }

    // Once the guest is torn down, nothing is pushed any more.
    guest_router.teardown_session(SESSION, "test end").await.expect("teardown");
    tokio::time::sleep(Duration::from_secs(2 * 40 * 60)).await;
    assert_eq!(
        issuer.issued.lock().unwrap().len(),
        4,
        "no refresh after teardown"
    );
}

/// Review of K2c-1 (D7): a token push that fails (the hub unreachable) is
/// tried again within a minute, not an interval later, when the guest's
/// hour-long token would already have expired; the interval resumes after.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_failed_recording_token_push_is_retried_soon() {
    let mut log = FailureLog::new("guest-sessions", "recording-token-retry");
    let guests = tempfile::tempdir().expect("guests");
    let provisioner = FakeGuestProvisioner::local(guests.path(), env!("CARGO_BIN_EXE_ah"));
    let workspace = provisioner.layout(SESSION).workspaces().join("repo");
    let seen = Arc::new(Mutex::new(Seen::default()));
    // Call 1 is the bundle's token; call 2, the first refresh, is refused.
    let issuer = Arc::new(CountingIssuer {
        refuse: vec![2],
        ..CountingIssuer::default()
    });
    let mut options = GuestSessionOptions::without_runtime(GuestRuntimeConfig::default());
    options.provisioner = Some(Arc::new(provisioner));
    options.transports = Arc::new(RecordingFactory(seen.clone()));
    options.host = Arc::new(Tripwire::default());
    options.recording_tokens = Some(issuer.clone());
    options.deadline_sweep_interval = Duration::from_secs(24 * 60 * 60);
    let guest_router = GuestSessionServices::start(options).await;
    let services = RetainingLocalServices::new(
        guest_router.clone(),
        Arc::new(AgentResultRetention::new(RetentionPolicy::default())),
    );
    let launched = tokio::time::Instant::now();
    launch(&services, SESSION, &workspace).await;
    tokio::time::sleep(Duration::from_secs(2 * 40 * 60 + 2 * 60)).await;
    let issued: Vec<Duration> = issuer
        .issued
        .lock()
        .unwrap()
        .iter()
        .map(|(_, at)| at.duration_since(launched))
        .collect();
    log.note(&format!("issued at {issued:?}"));
    let minutes = |d: &Duration| d.as_secs() / 60;
    assert_eq!(
        issued.iter().map(minutes).collect::<Vec<_>>(),
        vec![0, 40, 41, 81],
        "the refused refresh at 40 min is retried at 41, then every 40; log: {}",
        log.path().display()
    );
    guest_router.teardown_session(SESSION, "test end").await.expect("teardown");
}

/// The fake provisioner, slowed down and with a teardown that can fail: what
/// a real hypervisor does under load.
struct UnreliableProvisioner {
    inner: FakeGuestProvisioner,
    provisions: std::sync::atomic::AtomicUsize,
    provision_delay: Duration,
    fail_next_teardown: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl ah_cli::server::guest_sessions::provisioner::GuestProvisioner for UnreliableProvisioner {
    async fn probe(&self) -> Result<(), String> {
        self.inner.probe().await
    }

    async fn provision(
        &self,
        spec: &ah_cli::server::guest_sessions::provisioner::GuestSpec,
    ) -> Result<ah_cli::server::guest_sessions::provisioner::GuestHandle, PullRpcError> {
        self.provisions.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        tokio::time::sleep(self.provision_delay).await;
        self.inner.provision(spec).await
    }

    async fn teardown(
        &self,
        handle: &ah_cli::server::guest_sessions::provisioner::GuestHandle,
    ) -> Result<(), String> {
        if self.fail_next_teardown.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err("the hypervisor is busy".to_string());
        }
        self.inner.teardown(handle).await
    }

    async fn list(&self) -> Vec<ah_cli::server::guest_sessions::provisioner::GuestHandle> {
        self.inner.list().await
    }
}

fn unreliable(
    guests: &std::path::Path,
    provision_delay: Duration,
    fail_next_teardown: bool,
) -> Arc<UnreliableProvisioner> {
    Arc::new(UnreliableProvisioner {
        inner: FakeGuestProvisioner::local(guests, env!("CARGO_BIN_EXE_ah")),
        provisions: std::sync::atomic::AtomicUsize::new(0),
        provision_delay,
        fail_next_teardown: std::sync::atomic::AtomicBool::new(fail_next_teardown),
    })
}

/// Review of K2c-1: a guest whose destruction fails stays on the router's
/// books, so the redelivered `EndSession` (or the deadline sweep) destroys
/// it. Dropping it from the books first would leave a VM nothing destroys
/// before the daemon restarts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_guest_whose_teardown_fails_is_torn_down_on_the_retry() {
    let mut log = FailureLog::new("guest-sessions", "teardown-retry");
    let guests = tempfile::tempdir().expect("guests");
    let provisioner = unreliable(guests.path(), Duration::ZERO, true);
    let guest_dir = provisioner.inner.guest_dir(SESSION);
    let workspace = provisioner.inner.layout(SESSION).workspaces().join("repo");
    let seen = Arc::new(Mutex::new(Seen::default()));
    let mut options = GuestSessionOptions::without_runtime(GuestRuntimeConfig::default());
    options.provisioner = Some(provisioner.clone());
    options.transports = Arc::new(RecordingFactory(seen.clone()));
    options.host = Arc::new(Tripwire::default());
    let guest_router = GuestSessionServices::start(options).await;
    let services = RetainingLocalServices::new(
        guest_router.clone(),
        Arc::new(AgentResultRetention::new(RetentionPolicy::default())),
    );
    launch(&services, SESSION, &workspace).await;
    let end = || {
        dispatch(
            &services,
            PullRpcRequest::EndSession {
                session_id: SESSION.to_string(),
            },
        )
    };
    let first = end().await;
    log.note(&format!("first EndSession: {first:?}"));
    assert!(
        matches!(&first, PullRpcResponse::Error(_)),
        "a failed teardown is reported, so the command is retried: {first:?}"
    );
    assert!(guest_dir.exists(), "the guest is still there");
    assert_eq!(
        guest_router.live_sessions().await,
        vec![SESSION.to_string()],
        "and still on the books; log: {}",
        log.path().display()
    );
    let retried = end().await;
    log.note(&format!("retried EndSession: {retried:?}"));
    assert_eq!(
        retried,
        PullRpcResponse::Ack,
        "log: {}",
        log.path().display()
    );
    assert!(!guest_dir.exists(), "the retry destroyed the guest");
    assert!(guest_router.live_sessions().await.is_empty());
}

/// Review of K2c-1: two launches of one session never both provision. They
/// would share one VM directory, and the loser's cleanup destroyed the
/// winner's guest. The router serializes them per session: the second finds
/// the first's guest. (The retention wrapper deduplicates a redelivered
/// `ExecuteAgent` before it reaches the router; this drives the router
/// directly, as a run the wrapper does not retain does.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_launches_of_one_session_provision_one_guest() {
    let mut log = FailureLog::new("guest-sessions", "concurrent-launch");
    let guests = tempfile::tempdir().expect("guests");
    let provisioner = unreliable(guests.path(), Duration::from_millis(300), false);
    let guest_dir = provisioner.inner.guest_dir(SESSION);
    let workspace = provisioner.inner.layout(SESSION).workspaces().join("repo");
    let seen = Arc::new(Mutex::new(Seen::default()));
    let mut options = GuestSessionOptions::without_runtime(GuestRuntimeConfig::default());
    options.provisioner = Some(provisioner.clone());
    options.transports = Arc::new(RecordingFactory(seen.clone()));
    options.host = Arc::new(Tripwire::default());
    let guest_router = GuestSessionServices::start(options).await;
    let request = PullRpcRequest::ExecuteAgent {
        session_id: Some(SESSION.to_string()),
        agent: "sh".to_string(),
        prompt: Some("true".to_string()),
        cwd: Some(workspace.display().to_string()),
        model: None,
        acp_agent_cmd: None,
        non_interactive: true,
        fs_snapshots: None,
        credential_files: Vec::new(),
        credential_env: Vec::new(),
        credential_reference: None,
        credential_projection: None,
        output_files: Vec::new(),
        prompt_snapshot: None,
        session_deadline_unix: None,
    };
    let (one, two) = tokio::join!(
        dispatch(guest_router.as_ref(), request.clone()),
        dispatch(guest_router.as_ref(), request.clone())
    );
    log.note(&format!(
        "{one:?}\n{two:?}\nprovisions: {}",
        provisioner.provisions.load(std::sync::atomic::Ordering::SeqCst)
    ));
    for response in [&one, &two] {
        assert!(
            matches!(response, PullRpcResponse::Error(e) if e.code == "served_by_the_guest"),
            "both runs reach the guest: {response:?}; log: {}",
            log.path().display()
        );
    }
    assert_eq!(
        provisioner.provisions.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "one guest per session; log: {}",
        log.path().display()
    );
    assert!(guest_dir.exists(), "the session's guest survived");
    assert_eq!(
        guest_router.live_sessions().await,
        vec![SESSION.to_string()]
    );
    assert_eq!(seen.lock().unwrap().bundles.len(), 1, "primed once");
}

/// Batch K2c-2, finished-guest capacity: a host at its maximum suspends its
/// least recently used finished guest to admit a new session (a suspended
/// guest does not count toward `max-guests`), a call for a suspended
/// session resumes it (suspending another finished guest to make room), the
/// idle sweep suspends a finished guest that has had no call, and ending a
/// suspended session destroys its guest. A guest's session is never ended by
/// any of this.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_host_suspends_its_least_recently_used_finished_guest() {
    let mut log = FailureLog::new("guest-sessions", "capacity-suspend");
    let guests = tempfile::tempdir().expect("guests");
    let provisioner = FakeGuestProvisioner::local(guests.path(), env!("CARGO_BIN_EXE_ah"));
    let (one, two) = ("capacity-one", "capacity-two");
    let workspace_one = provisioner.layout(one).workspaces().join("repo");
    let workspace_two = provisioner.layout(two).workspaces().join("repo");
    let dir_one = provisioner.guest_dir(one);
    let seen = Arc::new(Mutex::new(Seen::default()));
    let mut options = GuestSessionOptions::without_runtime(GuestRuntimeConfig {
        max_guests: 1,
        // Every finished guest is idle enough; the sweep runs only when the
        // test calls it.
        suspend_idle: Some(Duration::ZERO),
        ..GuestRuntimeConfig::default()
    });
    options.provisioner = Some(Arc::new(provisioner));
    options.transports = Arc::new(RecordingFactory(seen.clone()));
    options.host = Arc::new(Tripwire::default());
    options.deadline_sweep_interval = Duration::from_secs(3600);
    let guest_router = GuestSessionServices::start(options).await;
    let services = RetainingLocalServices::new(
        guest_router.clone(),
        Arc::new(AgentResultRetention::new(RetentionPolicy::default())),
    );

    // One's run finished; at the maximum of one guest, two's launch
    // suspends one's guest rather than being refused.
    launch(&services, one, &workspace_one).await;
    launch(&services, two, &workspace_two).await;
    log.note(&format!(
        "after two's launch: live {:?} suspended {:?}",
        guest_router.live_sessions().await,
        guest_router.suspended_sessions().await
    ));
    assert_eq!(guest_router.live_sessions().await, vec![two.to_string()]);
    assert_eq!(
        guest_router.suspended_sessions().await,
        vec![one.to_string()]
    );
    let handle = std::fs::read_to_string(dir_one.join("handle.json")).expect("one's handle");
    assert!(
        handle.contains("\"suspended\": true"),
        "the suspension is persisted: {handle}"
    );

    // A call for one resumes it, suspending two (finished) to make room.
    let diff = dispatch(
        &services,
        PullRpcRequest::GetSessionDiff {
            session_id: one.to_string(),
        },
    )
    .await;
    log.note(&format!("one's diff after its suspension: {diff:?}"));
    assert!(
        matches!(&diff, PullRpcResponse::Error(e) if e.code == "served_by_the_guest" && e.message == "get_session_diff"),
        "the call reached one's resumed guest: {diff:?}; log: {}",
        log.path().display()
    );
    assert_eq!(guest_router.live_sessions().await, vec![one.to_string()]);
    assert_eq!(
        guest_router.suspended_sessions().await,
        vec![two.to_string()]
    );

    // The idle sweep suspends a finished guest with no call.
    assert_eq!(guest_router.suspend_idle_once().await, 1);
    assert!(guest_router.live_sessions().await.is_empty());
    assert_eq!(
        guest_router.suspended_sessions().await,
        vec![one.to_string(), two.to_string()]
    );

    // Ending a suspended session destroys its guest.
    assert_eq!(
        dispatch(
            &services,
            PullRpcRequest::EndSession {
                session_id: one.to_string()
            }
        )
        .await,
        PullRpcResponse::Ack
    );
    assert!(!dir_one.exists(), "the suspended guest's directory is gone");
    assert_eq!(
        guest_router.suspended_sessions().await,
        vec![two.to_string()]
    );
}
