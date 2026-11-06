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
    GUEST_PROTOCOL_VERSION, GUEST_RUNTIME_UNAVAILABLE_CODE, GUEST_SESSION_NOT_FOUND_CODE,
    GUEST_SESSION_UNSUPPORTED_CODE, GuestReply, GuestRequest, GuestStatus, SessionBundle,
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
            GuestRequest::RefreshRecordingToken(_) | GuestRequest::Shutdown => GuestReply::Ack,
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
                    vec![&without_credentials(&request)],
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
            advertised_session_shape(Some(guest_router.readiness())).as_str(),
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
