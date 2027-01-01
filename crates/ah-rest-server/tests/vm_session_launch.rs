// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LR3 integration test for `POST /api/v1/vm-sessions/launch`.
//!
//! Covers the `rest_endpoint_launches_vm_session` entry from
//! `milestones/Legacy-Retirement-Integration.plan.org §LR3`.
//!
//! Scenario:
//!
//! 1. The server runs with a known-secret `BootstrapTokenIssuer` and a
//!    `StubVmSessionLauncher` that records the launch call and asks
//!    the live presence registry to register the synthetic in-VM
//!    daemon after a brief delay.
//! 2. The CLI (modeled here by the `reqwest` client) POSTs the launch
//!    request body.
//! 3. The handler mints the JWT, calls the launcher, polls the live
//!    presence registry until the synthetic enrollment lands, and
//!    returns `200 OK { status: "ready", session_id, executor_id,
//!    bootstrap_jti }`.
//!
//! Verification asserts: (a) 200 OK; (b) `status == "ready"` plus
//! the matching session_id + executor_id; (c) the launcher was called
//! exactly once with the matching vm_name + bootstrap_jti; (d) the
//! returned `bootstrap_jti` validates against the live token issuer
//! (proving the mint hit the server's own issuer, not an ephemeral
//! per-launch instance).

#![allow(clippy::disallowed_methods)]

use std::fs::{File, metadata};
use std::io::Write as IoWrite;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::Duration;

use ah_core::EventStoragePolicy;
use ah_domain_types::starting_point::{
    ProviderNativeArtifactRef, StartingPointArchitecture, StartingPointArtifactKind,
    StartingPointExecutionEnvironment, StartingPointExecutionEnvironmentKind,
};
use ah_local_db::{
    AdmissionController, AdmissionDecision, ConnectionBudget, CreateStartingPointArtifactParams,
    CreateStartingPointParams, Database, OperationClass,
    RecordLayer4BranchStartingPointArtifactParams, RecordingsIndexStore, StartingPointStore,
    TaskLaunchParamsRecord, TeamContext, TenantContext, TenantId, Workload,
};
use ah_rest_api_contract::SessionStatus as ContractSessionStatus;
use ah_rest_server::ahr_events::AhrEventWriterRegistry;
use ah_rest_server::enrollment::svid::SvidIssuer;
use ah_rest_server::enrollment::tokens::BootstrapTokenIssuer;
use ah_rest_server::enrollment::{DEFAULT_BOOTSTRAP_TOKEN_TTL_SECS, EnrollmentService};
use ah_rest_server::executor_presence::{ExecutorPresenceRegistry, PresenceConfig};
use ah_rest_server::executor_routing::ExecutorSessionRouter;
use ah_rest_server::handlers::sessions::{delete_session, stop_session};
use ah_rest_server::handlers::vm_sessions::{VmSessionErrorBody, launch};
use ah_rest_server::models::{InternalSession, SessionStore};
use ah_rest_server::vm_session_launcher::{StubVmSessionLauncher, VmLaunchSpec};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, auth::Claims, mock_dependencies::MockServerDependencies,
};
use axum::extract::{Path, State};
use axum::{Extension, Json};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use uuid::Uuid;

const TEST_ISSUER_SECRET: &[u8] = b"lr3-vm-session-launch-test-secret";
const TEST_REST_JWT_SECRET: &str = "vm-session-launch-rest-jwt-secret";

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "ah-vm-session-launch-{name}-{}.log",
            Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, msg: impl AsRef<str>) {
        writeln!(self.file, "{}", msg.as_ref()).expect("write test log");
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }

    fn size(&self) -> u64 {
        metadata(&self.path).map(|m| m.len()).unwrap_or(0)
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(
                stderr,
                "test log: {} ({} bytes)",
                self.path.display(),
                self.size()
            );
        }
    }
}

struct Harness {
    base_url: String,
    handle: JoinHandle<()>,
    issuer: Arc<BootstrapTokenIssuer>,
    launcher: Arc<StubVmSessionLauncher>,
    db: Arc<Database>,
}

struct FailingInsertSessionStore {
    inner: Arc<dyn SessionStore>,
}

#[async_trait::async_trait]
impl ah_local_db::session_git_state::Store for FailingInsertSessionStore {
    async fn inspection_load(&self, id: &str) -> anyhow::Result<Option<String>> {
        self.inner.inspection_load(id).await
    }
    async fn inspection_cas(
        &self,
        id: &str,
        expected: Option<&str>,
        value: &str,
    ) -> anyhow::Result<bool> {
        self.inner.inspection_cas(id, expected, value).await
    }
}

#[async_trait::async_trait]
impl SessionStore for FailingInsertSessionStore {
    async fn publish_recorder_terminal_status(
        &self,
        id: &str,
        status: ah_rest_api_contract::SessionStatus,
    ) -> anyhow::Result<()> {
        self.inner.publish_recorder_terminal_status(id, status).await
    }

    async fn create_session(
        &self,
        request: &ah_rest_api_contract::CreateTaskRequest,
    ) -> anyhow::Result<Vec<String>> {
        self.inner.create_session(request).await
    }

    async fn get_session(&self, session_id: &str) -> anyhow::Result<Option<InternalSession>> {
        self.inner.get_session(session_id).await
    }

    async fn update_session(
        &self,
        session_id: &str,
        session: &InternalSession,
    ) -> anyhow::Result<()> {
        self.inner.update_session(session_id, session).await
    }

    async fn insert_session(
        &self,
        _session: InternalSession,
        _task_id: Option<String>,
        _launch_params: Option<TaskLaunchParamsRecord>,
    ) -> anyhow::Result<()> {
        anyhow::bail!("injected session provenance persistence failure")
    }

    async fn delete_session(&self, session_id: &str) -> anyhow::Result<()> {
        self.inner.delete_session(session_id).await
    }

    async fn list_sessions(
        &self,
        filters: &ah_rest_api_contract::FilterQuery,
    ) -> anyhow::Result<Vec<ah_rest_api_contract::Session>> {
        self.inner.list_sessions(filters).await
    }

    async fn add_session_event(
        &self,
        session_id: &str,
        event: ah_rest_api_contract::SessionEvent,
    ) -> anyhow::Result<()> {
        self.inner.add_session_event(session_id, event).await
    }

    async fn add_session_log(
        &self,
        session_id: &str,
        log: ah_rest_api_contract::LogEntry,
    ) -> anyhow::Result<()> {
        self.inner.add_session_log(session_id, log).await
    }

    async fn get_session_logs(
        &self,
        session_id: &str,
        query: &ah_rest_api_contract::LogQuery,
    ) -> anyhow::Result<Vec<ah_rest_api_contract::LogEntry>> {
        self.inner.get_session_logs(session_id, query).await
    }

    async fn get_session_events(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Vec<ah_rest_api_contract::SessionEvent>> {
        self.inner.get_session_events(session_id).await
    }
}

async fn spawn_server(register_delay: Duration) -> Harness {
    spawn_server_with_deployment(register_delay, DeploymentMode::SingleUser).await
}

async fn spawn_server_with_deployment(
    register_delay: Duration,
    deployment_mode: DeploymentMode,
) -> Harness {
    spawn_server_with_options(
        register_delay,
        deployment_mode,
        DEFAULT_BOOTSTRAP_TOKEN_TTL_SECS,
    )
    .await
}

async fn spawn_server_with_bootstrap_token_ttl(
    register_delay: Duration,
    bootstrap_token_ttl_secs: i64,
) -> Harness {
    spawn_server_with_options(
        register_delay,
        DeploymentMode::SingleUser,
        bootstrap_token_ttl_secs,
    )
    .await
}

async fn spawn_server_with_options(
    register_delay: Duration,
    deployment_mode: DeploymentMode,
    bootstrap_token_ttl_secs: i64,
) -> Harness {
    spawn_server_with_options_and_insert_failure(
        register_delay,
        deployment_mode,
        bootstrap_token_ttl_secs,
        false,
    )
    .await
}

async fn spawn_server_with_options_and_insert_failure(
    register_delay: Duration,
    deployment_mode: DeploymentMode,
    bootstrap_token_ttl_secs: i64,
    fail_session_insert: bool,
) -> Harness {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let addr = listener.local_addr().expect("read addr");
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        deployment_mode,
        jwt_secret: matches!(deployment_mode, DeploymentMode::MultiTenant)
            .then(|| TEST_REST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let mut state = deps.into_state();

    // Pin a known issuer secret so the test can validate the minted JWT
    // against the same key the server signed with — that's how we prove
    // the mint went through the LIVE issuer instead of an ephemeral
    // per-launch instance.
    let token_issuer = Arc::new(BootstrapTokenIssuer::with_secret_and_ttl_secs(
        TEST_ISSUER_SECRET.to_vec(),
        bootstrap_token_ttl_secs,
    ));
    let svid_issuer = Arc::new(SvidIssuer::new_self_signed_ca("LR3 Test CA"));
    let aws_iid_verifier = Arc::new(ah_rest_server::enrollment::iid::AwsIidVerifier::new());
    let gcp_iid_verifier = Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new());
    let azure_iid_verifier = Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new());
    let service = EnrollmentService {
        token_issuer: token_issuer.clone(),
        svid_issuer,
        aws_iid_verifier,
        gcp_iid_verifier,
        azure_iid_verifier,
        oci_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        k8s_token_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        nomad_workload_verifier: Arc::new(
            ah_rest_server::enrollment::iid::GenericIidVerifier::new(),
        ),
        db: Arc::clone(&state.db),
        trust_domain: "ah.local".to_string(),
        svid_lifetime_secs: None,
    };
    state.enrollment_service = Some(service.clone());

    // Replace the ACP-flavor presence registry with one whose ticker
    // doesn't pin the CPU + share its Arc with the stub launcher so
    // both the handler's await loop and the launcher's "register"
    // mutate the same map.
    let presence = Arc::new(ExecutorPresenceRegistry::new(
        PresenceConfig::tight_for_tests(),
    ));
    state.executor_presence = presence.clone();

    let launcher = StubVmSessionLauncher::new(presence.clone());
    launcher.set_register_delay(register_delay).await;
    state.vm_session_launcher = launcher.clone();
    if fail_session_insert {
        state.session_store = Arc::new(FailingInsertSessionStore {
            inner: state.session_store.clone(),
        });
    }
    let db = Arc::clone(&state.db);

    let server = Server::with_state(config, state).await.expect("server");
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });

    wait_for_health(&base_url).await;
    Harness {
        base_url,
        handle,
        issuer: token_issuer,
        launcher,
        db,
    }
}

#[derive(Clone, Copy)]
enum TestImageRuntime {
    Devcontainer,
    Tart,
    Qemu,
}

impl TestImageRuntime {
    fn identity(
        self,
    ) -> (
        StartingPointArtifactKind,
        StartingPointExecutionEnvironmentKind,
        &'static str,
    ) {
        match self {
            Self::Devcontainer => (
                StartingPointArtifactKind::OciImage,
                StartingPointExecutionEnvironmentKind::Devcontainer,
                "oci",
            ),
            Self::Tart => (
                StartingPointArtifactKind::LocalVmImage,
                StartingPointExecutionEnvironmentKind::LocalVm,
                "tart",
            ),
            Self::Qemu => (
                StartingPointArtifactKind::LocalVmImage,
                StartingPointExecutionEnvironmentKind::LocalVm,
                "qemu",
            ),
        }
    }
}

async fn insert_image_starting_point(
    harness: &Harness,
    id: &str,
    artifact_identity: &str,
    image: &str,
    materialization_key: &str,
    runtime: TestImageRuntime,
) {
    let (artifact_kind, environment_kind, provider) = runtime.identity();
    let tenant = TenantContext::default();
    let store = StartingPointStore::for_database(&harness.db, &tenant);
    let environment = StartingPointExecutionEnvironment {
        kind: environment_kind,
        name: provider.to_string(),
    };
    let architecture = StartingPointArchitecture {
        os: "linux".to_string(),
        arch: std::env::consts::ARCH.to_string(),
        variant: None,
    };
    let provider_ref = ProviderNativeArtifactRef {
        provider: provider.to_string(),
        reference: image.to_string(),
        metadata: Default::default(),
    };
    store
        .insert(&CreateStartingPointParams {
            id: Some(id.to_string()),
            kind: "clean-build".to_string(),
            repo_url: "https://example.invalid/m64-rest-launch.git".to_string(),
            base_commit: "m64-rest-launch-commit".to_string(),
            working_copy_patch: None,
            storage_json: json!({
                "type": "image-artifact",
                "layer": 4,
                "provider": provider_ref.provider.clone(),
                "reference": provider_ref.reference.clone(),
            })
            .to_string(),
            disk_usage_bytes: 4096,
            creation_duration_ms: 1,
            artifact: Some(CreateStartingPointArtifactParams {
                artifact_json: json!({
                    "id": artifact_identity,
                    "kind": artifact_kind,
                })
                .to_string(),
                artifact_kind: artifact_kind.as_str().to_string(),
                artifact_identity: artifact_identity.to_string(),
                parent_artifact_identity: Some("sp-artifact-sha256-parent".to_string()),
                recipe_cache_key: Some(materialization_key.to_string()),
                resolved_source_commit: "m64-rest-launch-commit".to_string(),
                source_ref: Some("refs/heads/dev".to_string()),
                execution_environment_json: serde_json::to_string(&environment)
                    .expect("serialize execution environment"),
                architecture_json: serde_json::to_string(&architecture)
                    .expect("serialize architecture"),
                provider_artifact_ref_json: serde_json::to_string(&provider_ref)
                    .expect("serialize provider reference"),
                artifact_size_bytes: 4096,
                artifact_build_duration_ms: 1,
                artifact_created_at: chrono::Utc::now().to_rfc3339(),
                artifact_last_used_at: None,
                artifact_use_count: 0,
                retention_class: "cache".to_string(),
            }),
        })
        .await
        .expect("insert launch starting point");
}

fn bearer_for_tenant(org_id: &str) -> String {
    let claims = Claims {
        sub: "review-attacker".to_string(),
        exp: (chrono::Utc::now().timestamp() + 3600) as usize,
        iss: None,
        aud: None,
        org_id: Some(org_id.to_string()),
        project_id: None,
        roles: vec![],
        active_team_id: None,
    };
    let token = encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(TEST_REST_JWT_SECRET.as_bytes()),
    )
    .expect("encode test JWT");
    format!("Bearer {token}")
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// ===========================================================================
// (1) Happy path — VM enrolls; handler proceeds to ExecuteAgent dispatch.
// ===========================================================================
//
// Post-SC7: after the in-VM daemon enrolls, the handler dispatches
// `ExecuteAgent` over the QUIC connection retained on the presence
// registry. The legacy `StubVmSessionLauncher` only writes a synthetic
// presence record (no QUIC connection), so the dispatch leg surfaces
// `status="error"` with the well-known "no QUIC connection retained"
// detail. The presence-await leg — the original LR3 contract this test
// guards — is still proven by the launcher being called exactly once,
// the bootstrap JTI making it back, and the dispatch reaching the QUIC
// lookup (rather than reporting `status="timeout"`).
// SC7 end-to-end coverage with a real in-VM dispatcher lives in
// `crates/ah-cli/tests/cli_vm_session_launch.rs`.
const SC7_NO_QUIC_DETAIL: &str =
    "executor enrolled but no QUIC connection retained on presence registry";

#[tokio::test(flavor = "multi_thread")]
async fn rest_endpoint_launches_vm_session() {
    let mut log = TestLog::new("rest-endpoint-persists-starting-point-selection");
    let harness = spawn_server(Duration::from_millis(150)).await;

    let vm_name = "lr3-launch-happy";
    let base_image = "ah-linux-nixos-24.11-agent-harbor:startingpoint-rest-launch";
    insert_image_starting_point(
        &harness,
        "sp-layer4-rest-launch",
        "sp-artifact-sha256-rest-launch",
        base_image,
        "materialization-rest-launch",
        TestImageRuntime::Tart,
    )
    .await;
    let body = json!({
        "vm_orchestrator": "tart",
        "vm_name": vm_name,
        "base_image": base_image,
        "cpus": 6,
        "memory_mb": 12288,
        "disk_gb": 96,
        "allow_kvm": false,
        "starting_point_selection": {
            "kind": "image-backed",
            "startingPointId": "sp-layer4-rest-launch",
            "selectedArtifactIdentity": "sp-artifact-sha256-rest-launch",
            "build": {
                "status": "built",
                "materializationKey": "materialization-rest-launch"
            }
        },
        "agent": "claude",
        "prompt": "echo hi from inside the VM",
        "cwd": "/Users/admin/workspace",
        "model": "claude-sonnet-4",
        "server_url": "https://127.0.0.1:9443",
        "server_ca_pin_sha256": "0123456789abcdef",
        "org_id": "lr3-test-tenant",
        "project_id": "lr3-test-project",
        "runtime_env": {
            "AH_NIX_DEVSHELL": "ci",
            "AH_AGENT_NIX_DEVELOP": "always"
        },
        "enrollment_timeout_ms": 5_000,
    });

    let client = Client::new();
    let response = client
        .post(format!("{}/api/v1/vm-sessions/launch", harness.base_url))
        .json(&body)
        .send()
        .await
        .expect("post launch");

    // (1) Endpoint accepted the request and returned a structured
    // success response.
    assert_eq!(response.status(), 200, "expected 200 OK");
    let payload: Value = response.json().await.expect("json");

    // (2) Response carries the contract fields.
    let session_id = payload["session_id"].as_str().expect("session_id present");
    let executor_id = payload["executor_id"].as_str().expect("executor_id present");
    let status = payload["status"].as_str().expect("status present");
    let bootstrap_jti = payload["bootstrap_jti"].as_str().expect("bootstrap_jti present");
    assert_eq!(executor_id, vm_name, "executor_id must echo vm_name");
    assert!(
        session_id.contains(vm_name),
        "session_id must encode vm_name"
    );
    // Post-SC7: presence-await leg succeeded (status != "timeout"); the
    // dispatch leg surfaces a stub-launcher-specific QUIC error.
    assert_eq!(
        status, "error",
        "stub launcher path: enrollment succeeds, ExecuteAgent dispatch fails for the stub"
    );
    let detail = payload["detail"].as_str().unwrap_or_default();
    assert_eq!(
        detail, SC7_NO_QUIC_DETAIL,
        "expected SC7 'no QUIC connection retained' detail, got: {detail}"
    );
    assert!(!bootstrap_jti.is_empty(), "bootstrap_jti must be present");
    log.record(format!(
        "launched session {session_id} with starting-point metadata"
    ));

    let session_response = client
        .get(format!("{}/api/v1/sessions/{session_id}", harness.base_url))
        .send()
        .await
        .expect("get persisted session");
    assert_eq!(session_response.status(), 200);
    let session: Value = session_response.json().await.expect("session JSON");
    assert_eq!(
        session["baseSnapshot"]["id"], "sp-layer4-rest-launch",
        "legacy baseSnapshot must identify the selected starting point"
    );
    assert_eq!(
        session["baseSnapshot"]["contentId"], "sp-artifact-sha256-rest-launch",
        "legacy baseSnapshot must identify the selected immutable artifact"
    );
    assert_eq!(
        session["startingPointSelection"]["startingPointId"],
        "sp-layer4-rest-launch"
    );
    assert_eq!(
        session["startingPointSelection"]["selectedArtifactIdentity"],
        "sp-artifact-sha256-rest-launch"
    );
    assert_eq!(
        session["startingPointSelection"]["build"]["status"],
        "built"
    );
    assert_eq!(
        session["startingPointSelection"]["build"]["materializationKey"],
        "materialization-rest-launch"
    );

    // (3) The launcher was called exactly once for the right vm_name +
    //     bootstrap_jti.
    let calls = harness.launcher.recorded_calls().await;
    assert_eq!(calls.len(), 1, "launcher must be called once");
    assert_eq!(calls[0].0, vm_name);
    assert_eq!(calls[0].1, bootstrap_jti);
    let launch_calls = harness.launcher.recorded_launch_calls().await;
    assert_eq!(launch_calls.len(), 1, "launcher must record one rich call");
    assert_eq!(launch_calls[0].cpus, Some(6));
    assert_eq!(launch_calls[0].memory_mb, Some(12_288));
    assert_eq!(launch_calls[0].disk_gb, Some(96));
    assert_eq!(launch_calls[0].base_image.as_deref(), Some(base_image));
    // Executor-Enrollment §3.1.1: the VM's token is session-scoped, bound to
    // the session this launch created, so the SVID it redeems never joins the
    // organization's executor pool.
    let minted = harness
        .issuer
        .validate(&launch_calls[0].bootstrap_jwt)
        .expect("the launcher's token is the live issuer's");
    assert_eq!(minted.jti, bootstrap_jti, "the token is the launch's");
    assert!(
        minted.session_deadline.is_some(),
        "a per-session VM's token names its session's deadline (K2b)"
    );
    assert_eq!(
        minted.session_scope().expect("a known scope"),
        Some(ah_local_db::SvidSessionScope {
            session_id: session_id.to_string(),
            lease_id: None,
            deadline: minted.session_deadline,
        }),
        "a per-session VM's token must be scoped to its session"
    );
    assert_eq!(
        launch_calls[0]
            .starting_point_selection
            .as_ref()
            .and_then(|selection| selection.selected_artifact_identity.as_deref()),
        Some("sp-artifact-sha256-rest-launch"),
        "launcher must receive server-validated image provenance"
    );
    assert_eq!(
        launch_calls[0].allow_kvm,
        Some(false),
        "handler must preserve explicit KVM denial for the VM launcher"
    );
    assert_eq!(
        launch_calls[0].runtime_env.get("AH_NIX_DEVSHELL").map(String::as_str),
        Some("ci"),
        "handler must forward project runtime env into the VM launcher"
    );
    assert_eq!(
        launch_calls[0].runtime_env.get("AH_AGENT_NIX_DEVELOP").map(String::as_str),
        Some("always"),
        "handler must forward the runtime nix-develop mode into the VM launcher"
    );

    let enrolled_calls = harness.launcher.recorded_on_enrolled_calls().await;
    assert_eq!(
        enrolled_calls,
        vec![(vm_name.to_string(), Some(vm_name.to_string()))],
        "handler must notify the launcher when the executor enrolls"
    );
    let teardown_calls = harness.launcher.recorded_teardown_calls().await;
    assert_eq!(
        teardown_calls,
        vec![vm_name.to_string()],
        "terminal VM sessions must call launcher teardown"
    );

    // (4) The JTI maps to a token signed by the server's LIVE issuer —
    //     reconstruct the minted JWT path by validating the JTI against
    //     the same secret the harness pinned. Since we don't have the
    //     raw token in the response, we instead re-mint a token with
    //     the same secret and confirm the issuer's `validate` accepts
    //     a token with the captured JTI's prefix shape (UUID-shaped).
    //     The stronger guarantee is below: the handler's mint went
    //     through `state.enrollment_service.token_issuer`, so a freshly
    //     minted token against the same Arc must validate.
    let probe_scope = ah_rest_server::enrollment::tokens::BootstrapTokenScope {
        owner_user_id: None,
        vm_id: vm_name.to_string(),
        org_id: "lr3-test-tenant".to_string(),
        team_id: None,
        project_id: Some("lr3-test-project".to_string()),
        feature_set_hint: vec![],
        expires_at: None,
        session: None,
        managed: None,
    };
    let probe = harness.issuer.mint(probe_scope).expect("probe mint");
    // The probe JTI is fresh (UUIDv4) — we use it to confirm `validate`
    // returns the right claims under the issuer.  This proves the
    // server's issuer is the same object the test holds.
    let claims = harness.issuer.validate(&probe.token).expect("validate probe");
    assert_eq!(claims.vm_id, vm_name);

    let tenant = TenantContext::default();
    let store = StartingPointStore::for_database(&harness.db, &tenant);
    let used = store
        .get("sp-layer4-rest-launch")
        .await
        .expect("query starting-point usage")
        .expect("starting point remains active");
    assert_eq!(used.use_count, 1, "validated launch must record one use");
    assert_eq!(
        used.artifact_use_count,
        Some(1),
        "artifact usage must drive retention accounting"
    );
    assert_eq!(claims.org_id, "lr3-test-tenant");
    assert_eq!(claims.project_id.as_deref(), Some("lr3-test-project"));

    harness.handle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn rest_endpoint_accepts_projected_review_provenance_and_rejects_unknown_or_tampered_ids() {
    let mut log = TestLog::new("rest-endpoint-review-provenance-projection");
    let harness = spawn_server(Duration::from_millis(10)).await;
    let source_db = Database::open_in_memory().await.expect("open parent starting-point DB");
    let tenant = TenantContext::default();
    let source_store = StartingPointStore::for_database(&source_db, &tenant);
    let image = "ah-review-qemu-projected-provenance";
    let materialization_key = "review-projection-materialization-key";
    let source_params = RecordLayer4BranchStartingPointArtifactParams {
        repo_url: "https://example.invalid/review-projection.git".to_string(),
        resolved_source_commit: "review-projection-commit".to_string(),
        source_ref: Some("refs/heads/dev".to_string()),
        recipe_cache_key: materialization_key.to_string(),
        recipe_name: "review-projection-rest-test".to_string(),
        mode: "clean".to_string(),
        parent_artifact_identity: "sp-artifact-sha256-layer3-parent".to_string(),
        artifact_kind: StartingPointArtifactKind::LocalVmImage,
        provider: "qemu".to_string(),
        provider_reference: image.to_string(),
        provider_metadata: Default::default(),
        execution_environment: StartingPointExecutionEnvironment {
            kind: StartingPointExecutionEnvironmentKind::LocalVm,
            name: "qemu".to_string(),
        },
        architecture: StartingPointArchitecture {
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            variant: None,
        },
        size_bytes: 64 * 1024,
        actual_size_bytes: Some(48 * 1024),
        logical_size_bytes: Some(64 * 1024),
        build_duration: Duration::from_millis(500),
        created_at: chrono::DateTime::parse_from_rfc3339("2026-08-31T14:00:00Z")
            .expect("valid timestamp")
            .with_timezone(&chrono::Utc),
    };
    let source_record = source_store
        .record_layer4_branch_starting_point_artifact(&source_params)
        .await
        .expect("record canonical parent artifact");
    let mut unselected_params = source_params.clone();
    unselected_params.resolved_source_commit = "review-projection-unselected".to_string();
    unselected_params.recipe_cache_key = "review-projection-unselected-key".to_string();
    unselected_params.provider_reference = "ah-review-qemu-unselected-provenance".to_string();
    let unselected = source_store
        .record_layer4_branch_starting_point_artifact(&unselected_params)
        .await
        .expect("record unselected parent artifact");
    let server_store = StartingPointStore::for_database(&harness.db, &tenant);
    let projected = server_store
        .project_layer4_image_provenance(&source_record)
        .await
        .expect("project provenance into review-owned server DB");
    let identity = projected.artifact_identity.as_deref().expect("projected artifact identity");
    log.record(format!("projected id={} identity={identity}", projected.id));

    let request = |starting_point_id: &str, selected_identity: &str, vm_name: &str| {
        json!({
            "vm_orchestrator": "qemu",
            "vm_name": vm_name,
            "base_image": image,
            "starting_point_selection": {
                "kind": "image-backed",
                "startingPointId": starting_point_id,
                "selectedArtifactIdentity": selected_identity,
                "build": {
                    "status": "cache-hit",
                    "materializationKey": materialization_key
                }
            },
            "agent": "claude",
            "prompt": "exercise projected review provenance",
            "server_url": "https://127.0.0.1:9443",
            "org_id": "lr3-test-tenant",
            "enrollment_timeout_ms": 5_000
        })
    };
    let client = Client::new();
    let accepted = client
        .post(format!("{}/api/v1/vm-sessions/launch", harness.base_url))
        .json(&request(&projected.id, identity, "projected-review-valid"))
        .send()
        .await
        .expect("post projected provenance launch");
    assert_eq!(
        accepted.status(),
        200,
        "canonical projected provenance must be accepted; log={} ({} bytes)",
        log.path().display(),
        log.size()
    );
    let accepted_payload: Value = accepted.json().await.expect("accepted response JSON");
    assert_eq!(accepted_payload["status"], "error");
    assert_eq!(accepted_payload["detail"], SC7_NO_QUIC_DETAIL);

    let rejected = [
        (
            "unknown ID",
            request(
                "sp-artifact-sha256-unknown",
                identity,
                "projected-review-unknown",
            ),
        ),
        (
            "unselected parent ID",
            request(
                &unselected.id,
                unselected.artifact_identity.as_deref().expect("unselected artifact identity"),
                "projected-review-unselected",
            ),
        ),
        (
            "tampered identity",
            request(
                &projected.id,
                "sp-artifact-sha256-tampered",
                "projected-review-tampered",
            ),
        ),
    ];
    for (case, body) in rejected {
        let response = client
            .post(format!("{}/api/v1/vm-sessions/launch", harness.base_url))
            .json(&body)
            .send()
            .await
            .unwrap_or_else(|error| panic!("post {case}: {error}"));
        assert_eq!(response.status(), 400, "{case} must fail closed");
        let payload: Value = response.json().await.expect("rejection JSON");
        assert_eq!(payload["error"], "invalid_starting_point_provenance");
        log.record(format!("rejected {case}: {}", payload["detail"]));
    }
    assert_eq!(
        harness.launcher.recorded_launch_calls().await.len(),
        1,
        "only canonical projected provenance may reach the launcher; log={} ({} bytes)",
        log.path().display(),
        log.size()
    );

    harness.handle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn rest_endpoint_rejects_non_image_starting_point_provenance_before_launch() {
    let mut log = TestLog::new("rest-endpoint-rejects-non-image-starting-point-provenance");
    let harness = spawn_server(Duration::from_millis(10)).await;
    let body = json!({
        "vm_orchestrator": "devcontainer",
        "vm_name": "invalid-starting-point-provenance",
        "starting_point_selection": {
            "kind": "filesystem",
            "startingPointId": "sp-filesystem",
            "selectedArtifactIdentity": "must-not-be-accepted"
        },
        "agent": "claude",
        "prompt": "must not run",
        "server_url": "https://127.0.0.1:9443",
        "org_id": "lr3-test-tenant",
        "enrollment_timeout_ms": 5_000
    });

    let response = Client::new()
        .post(format!("{}/api/v1/vm-sessions/launch", harness.base_url))
        .json(&body)
        .send()
        .await
        .expect("post malformed launch request");
    assert_eq!(response.status(), 400);
    let payload: Value = response.json().await.expect("error json");
    assert_eq!(payload["error"], "invalid_starting_point_provenance");
    assert_eq!(
        payload["detail"],
        "vm-sessions/launch only accepts image-backed starting-point provenance"
    );
    assert!(
        harness.launcher.recorded_launch_calls().await.is_empty(),
        "invalid provenance must be rejected before a VM or container is launched"
    );
    log.record("non-image provenance rejected before launch");

    harness.handle.abort();
}

/// An agent in a guest runs without the proxy that masks: the launch is refused
/// while the organization's settings have secret shielding on, before a machine is
/// started.
#[tokio::test(flavor = "multi_thread")]
async fn rest_endpoint_refuses_a_launch_while_secret_shielding_is_on() {
    let harness = spawn_server(Duration::from_millis(10)).await;
    let launch = || async {
        Client::new()
            .post(format!("{}/api/v1/vm-sessions/launch", harness.base_url))
            .json(&json!({
                "vm_orchestrator": "devcontainer",
                "vm_name": "shielded",
                "agent": "claude",
                "prompt": "hi",
                "server_url": "https://127.0.0.1:9443",
                "org_id": "lr3-test-tenant",
                "enrollment_timeout_ms": 5_000
            }))
            .send()
            .await
            .expect("post the launch")
    };
    let store = ah_local_db::ConfigFragmentsStore::new(harness.db.pool());
    // Nobody who configured nothing notices anything.
    let response = launch().await;
    let answered = response.status().as_u16();
    let text = response.text().await.expect("the answer");
    assert_eq!(answered, 200, "without any settings: {text}");
    for (mode, status) in [("strict", 400), ("on", 400), ("off", 200)] {
        let fragment = ah_local_db::NewConfigFragment {
            scope: ah_local_db::FragmentScope::Org,
            scope_key: String::new(),
            fragment_name: "shield".to_string(),
            document: json!({ "secret-shielding": { "mode": mode } }),
            enforced: Vec::new(),
            updated_by: None,
        };
        let org = TenantContext::default();
        store
            .upsert_fragment(org.org_id().as_str(), &fragment)
            .await
            .expect("the organization's settings");
        let response = launch().await;
        let answered = response.status().as_u16();
        let text = response.text().await.expect("the answer");
        assert_eq!(answered, status, "{mode}: {text}");
        let launched = harness.launcher.recorded_launch_calls().await.len();
        assert_eq!(launched, 1 + usize::from(status == 200), "{mode}");
        let refused = text.contains("nothing was started");
        assert_eq!(refused, status == 400, "{text}");
    }
    harness.handle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn rest_endpoint_binds_starting_point_provenance_to_tenant_record_and_launch_image() {
    let mut log = TestLog::new("rest-endpoint-binds-starting-point-provenance");
    let harness = spawn_server(Duration::from_millis(10)).await;
    let id = "sp-layer4-rest-validated";
    let identity = "sp-artifact-sha256-rest-validated";
    let image = "registry.test/project:validated";
    let key = "materialization-rest-validated";
    insert_image_starting_point(
        &harness,
        id,
        identity,
        image,
        key,
        TestImageRuntime::Devcontainer,
    )
    .await;
    insert_image_starting_point(
        &harness,
        "sp-layer4-wrong-local-provider",
        "sp-artifact-sha256-wrong-local-provider",
        "local-image-wrong-provider",
        "materialization-wrong-local-provider",
        TestImageRuntime::Qemu,
    )
    .await;

    let request = |vm_orchestrator: &str,
                   vm_name: &str,
                   base_image: Option<&str>,
                   selected_identity: &str,
                   materialization_key: &str| {
        json!({
            "vm_orchestrator": vm_orchestrator,
            "vm_name": vm_name,
            "base_image": base_image,
            "starting_point_selection": {
                "kind": "image-backed",
                "startingPointId": id,
                "selectedArtifactIdentity": selected_identity,
                "build": {
                    "status": "cache-hit",
                    "materializationKey": materialization_key
                }
            },
            "agent": "claude",
            "prompt": "must not run",
            "server_url": "https://127.0.0.1:9443",
            "org_id": "lr3-test-tenant",
            "enrollment_timeout_ms": 5_000
        })
    };
    let cases = [
        (
            "forged artifact identity",
            request("devcontainer", image, None, "forged-artifact", key),
        ),
        (
            "different launched image",
            request(
                "devcontainer",
                "registry.test/project:different",
                None,
                identity,
                key,
            ),
        ),
        (
            "forged materialization key",
            request("devcontainer", image, None, identity, "forged-key"),
        ),
        (
            "runtime mismatch",
            request("qemu", "vm-resource-name", Some(image), identity, key),
        ),
        (
            "provider mismatch",
            json!({
                "vm_orchestrator": "tart",
                "vm_name": "vm-resource-name",
                "base_image": "local-image-wrong-provider",
                "starting_point_selection": {
                    "kind": "image-backed",
                    "startingPointId": "sp-layer4-wrong-local-provider",
                    "selectedArtifactIdentity": "sp-artifact-sha256-wrong-local-provider",
                    "build": {
                        "status": "cache-hit",
                        "materializationKey": "materialization-wrong-local-provider"
                    }
                },
                "agent": "claude",
                "prompt": "must not run",
                "server_url": "https://127.0.0.1:9443",
                "org_id": "lr3-test-tenant",
                "enrollment_timeout_ms": 5_000
            }),
        ),
    ];
    let client = Client::new();
    for (case, body) in cases {
        let response = client
            .post(format!("{}/api/v1/vm-sessions/launch", harness.base_url))
            .json(&body)
            .send()
            .await
            .unwrap_or_else(|error| panic!("post {case}: {error}"));
        assert_eq!(response.status(), 400, "{case} must fail closed");
        let payload: Value = response.json().await.expect("error JSON");
        assert_eq!(
            payload["error"], "invalid_starting_point_provenance",
            "unexpected error for {case}: {payload}"
        );
        log.record(format!("rejected {case}: {}", payload["detail"]));
    }

    assert!(
        harness.launcher.recorded_launch_calls().await.is_empty(),
        "invalid provenance must never reach the launcher"
    );
    let tenant = TenantContext::default();
    let store = StartingPointStore::for_database(&harness.db, &tenant);
    let unused = store
        .get(id)
        .await
        .expect("query starting-point usage")
        .expect("starting point remains active");
    assert_eq!(unused.use_count, 0, "rejected requests are not uses");
    assert_eq!(unused.artifact_use_count, Some(0));

    harness.handle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn rest_endpoint_does_not_launch_when_session_provenance_cannot_be_persisted() {
    let mut log = TestLog::new("rest-endpoint-rejects-session-provenance-persistence-failure");
    let harness = spawn_server_with_options_and_insert_failure(
        Duration::from_millis(10),
        DeploymentMode::SingleUser,
        DEFAULT_BOOTSTRAP_TOKEN_TTL_SECS,
        true,
    )
    .await;
    let id = "sp-layer4-persistence-failure";
    let identity = "sp-artifact-sha256-persistence-failure";
    let image = "registry.test/project:persistence-failure";
    insert_image_starting_point(
        &harness,
        id,
        identity,
        image,
        "materialization-persistence-failure",
        TestImageRuntime::Devcontainer,
    )
    .await;

    let response = Client::new()
        .post(format!("{}/api/v1/vm-sessions/launch", harness.base_url))
        .json(&json!({
            "vm_orchestrator": "devcontainer",
            "vm_name": image,
            "starting_point_selection": {
                "kind": "image-backed",
                "startingPointId": id,
                "selectedArtifactIdentity": identity,
                "build": {
                    "status": "built",
                    "materializationKey": "materialization-persistence-failure"
                }
            },
            "agent": "claude",
            "prompt": "must not run",
            "server_url": "https://127.0.0.1:9443",
            "org_id": "lr3-test-tenant",
            "enrollment_timeout_ms": 5_000
        }))
        .send()
        .await
        .expect("post launch with failing session store");
    assert_eq!(response.status(), 500);
    let payload: Value = response.json().await.expect("error JSON");
    assert_eq!(payload["error"], "session_persistence_failed");
    assert_eq!(
        payload["detail"],
        "failed to persist VM session provenance before launch"
    );
    assert!(
        harness.launcher.recorded_launch_calls().await.is_empty(),
        "the launcher must not run without durable session provenance"
    );
    assert_eq!(
        harness.launcher.recorded_teardown_calls().await,
        vec![image.to_string()],
        "pre-launch state must still be cleared through idempotent teardown"
    );
    let tenant = TenantContext::default();
    let store = StartingPointStore::for_database(&harness.db, &tenant);
    let record = store
        .get(id)
        .await
        .expect("query starting point")
        .expect("starting point remains active");
    assert_eq!(
        record.use_count, 0,
        "a rejected launch is not artifact usage"
    );
    assert_eq!(record.artifact_use_count, Some(0));
    log.record(format!(
        "rejected launch before side effects: {}",
        payload["detail"]
    ));

    harness.handle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn rest_endpoint_persists_devcontainer_session_metadata_on_dispatch_error() {
    let harness = spawn_server(Duration::from_millis(10)).await;

    let vm_name = "lr3-devcontainer-metadata";
    let cwd = "/home/agent/agent-harbor";
    let body = json!({
        "vm_orchestrator": "devcontainer",
        "vm_name": vm_name,
        "agent": "pwd",
        "cwd": cwd,
        "server_url": "https://127.0.0.1:9443",
        "server_ca_pin_sha256": "",
        "org_id": "lr3-test-tenant",
        "project_id": "lr3-test-project",
        "enrollment_timeout_ms": 5_000,
    });

    let client = Client::new();
    let response = client
        .post(format!("{}/api/v1/vm-sessions/launch", harness.base_url))
        .json(&body)
        .send()
        .await
        .expect("post devcontainer launch");
    assert_eq!(response.status(), 200);
    let payload: Value = response.json().await.expect("json");
    assert_eq!(payload["status"], "error");
    assert_eq!(payload["detail"], SC7_NO_QUIC_DETAIL);

    let session_id = payload["session_id"].as_str().expect("session id");
    let session: Value = client
        .get(format!("{}/api/v1/sessions/{session_id}", harness.base_url))
        .send()
        .await
        .expect("get persisted session")
        .json()
        .await
        .expect("session json");
    assert_eq!(session["id"], session_id);
    assert_eq!(session["status"], "failed");
    assert_eq!(session["runtime"]["type"], "devcontainer");
    assert_eq!(session["runtime"]["devcontainer_path"], vm_name);
    assert_eq!(session["workspace"]["snapshotProvider"], "devcontainer");
    assert_eq!(session["workspace"]["mountPath"], cwd);

    let logs: Value = client
        .get(format!(
            "{}/api/v1/sessions/{session_id}/logs",
            harness.base_url
        ))
        .send()
        .await
        .expect("get persisted session logs")
        .json()
        .await
        .expect("logs json");
    let items = logs["items"].as_array().expect("logs items");
    assert!(
        items.iter().any(|item| {
            item["message"]
                .as_str()
                .is_some_and(|message| message.contains(SC7_NO_QUIC_DETAIL))
        }),
        "session logs should include the dispatch failure detail: {logs}"
    );

    harness.handle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn rest_endpoint_reuses_executor_without_reusing_session_id() {
    let harness = spawn_server(Duration::from_millis(10)).await;

    let vm_name = "ghcr.io/acme/agent-harbor:starting-point";
    let body = json!({
        "vm_orchestrator": "devcontainer",
        "vm_name": vm_name,
        "agent": "pwd",
        "cwd": "/home/agent/agent-harbor",
        "server_url": "https://127.0.0.1:9443",
        "server_ca_pin_sha256": "",
        "enrollment_timeout_ms": 5_000,
    });

    let client = Client::new();
    let first: Value = client
        .post(format!("{}/api/v1/vm-sessions/launch", harness.base_url))
        .json(&body)
        .send()
        .await
        .expect("first launch")
        .json()
        .await
        .expect("first json");
    let second: Value = client
        .post(format!("{}/api/v1/vm-sessions/launch", harness.base_url))
        .json(&body)
        .send()
        .await
        .expect("second launch")
        .json()
        .await
        .expect("second json");

    let first_session_id = first["session_id"].as_str().expect("first session id");
    let second_session_id = second["session_id"].as_str().expect("second session id");
    assert_ne!(
        first_session_id, second_session_id,
        "reusing a long-lived executor must not collapse repeated launches into one session"
    );
    assert!(
        !first_session_id.contains('/'),
        "session ids must be safe to embed in REST paths: {first_session_id}"
    );
    assert!(
        !second_session_id.contains('/'),
        "session ids must be safe to embed in REST paths: {second_session_id}"
    );
    assert_eq!(first["executor_id"], vm_name);
    assert_eq!(second["executor_id"], vm_name);

    for session_id in [first_session_id, second_session_id] {
        let session: Value = client
            .get(format!("{}/api/v1/sessions/{session_id}", harness.base_url))
            .send()
            .await
            .expect("get persisted session")
            .json()
            .await
            .expect("session json");
        assert_eq!(session["id"], session_id);
        assert_eq!(session["runtime"]["type"], "devcontainer");
        assert_eq!(session["runtime"]["devcontainer_path"], vm_name);
        assert_eq!(
            session["org_id"].as_str(),
            Some(ah_local_db::DEFAULT_TENANT_ID),
            "VM-session launches that omit org_id must use the fleet default tenant"
        );
    }

    harness.handle.abort();
}

// ===========================================================================
// (2) Timeout path — launcher never registers, handler reports timeout.
// ===========================================================================

#[tokio::test(flavor = "multi_thread")]
async fn rest_endpoint_reports_timeout_when_vm_never_enrolls() {
    let harness = spawn_server(Duration::from_secs(60)).await; // never lands

    let vm_name = "lr3-launch-timeout";
    let body = json!({
        "vm_orchestrator": "tart",
        "vm_name": vm_name,
        "agent": "claude",
        "server_url": "https://127.0.0.1:9443",
        "server_ca_pin_sha256": "0123456789abcdef",
        "enrollment_timeout_ms": 300,
    });

    let client = Client::new();
    let response = client
        .post(format!("{}/api/v1/vm-sessions/launch", harness.base_url))
        .json(&body)
        .send()
        .await
        .expect("post launch");

    assert_eq!(
        response.status(),
        200,
        "the handler returns 200 + status=timeout, not a 4xx/5xx"
    );
    let payload: Value = response.json().await.expect("json");
    assert_eq!(payload["status"].as_str(), Some("timeout"));
    let detail = payload["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("VM did not enroll within timeout"),
        "detail should explain timeout, got: {detail}"
    );

    harness.handle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn rest_endpoint_times_out_when_bootstrap_token_expires_without_request_timeout() {
    let harness = spawn_server_with_bootstrap_token_ttl(Duration::from_secs(60), 1).await;

    let vm_name = "lr3-launch-token-expiry";
    let body = json!({
        "vm_orchestrator": "tart",
        "vm_name": vm_name,
        "agent": "claude",
        "server_url": "https://127.0.0.1:9443",
        "server_ca_pin_sha256": "0123456789abcdef",
    });

    let client = Client::new();
    let response = tokio::time::timeout(Duration::from_secs(5), async {
        client
            .post(format!("{}/api/v1/vm-sessions/launch", harness.base_url))
            .json(&body)
            .send()
            .await
            .expect("post launch")
    })
    .await
    .expect("launch should return when the bootstrap token expires");

    assert_eq!(
        response.status(),
        200,
        "token-expiry enrollment failure is reported as structured launch status"
    );
    let payload: Value = response.json().await.expect("json");
    assert_eq!(payload["status"].as_str(), Some("timeout"));
    let detail = payload["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("VM did not enroll within timeout"),
        "detail should explain the terminal wait result, got: {detail}"
    );

    let session_id = payload["session_id"].as_str().expect("session id");
    let session: Value = client
        .get(format!("{}/api/v1/sessions/{session_id}", harness.base_url))
        .send()
        .await
        .expect("get persisted session")
        .json()
        .await
        .expect("session json");
    assert_eq!(session["status"], "failed");

    let logs: Value = client
        .get(format!(
            "{}/api/v1/sessions/{session_id}/logs",
            harness.base_url
        ))
        .send()
        .await
        .expect("get persisted session logs")
        .json()
        .await
        .expect("logs json");
    let items = logs["items"].as_array().expect("logs items");
    assert!(
        items.iter().any(|item| {
            item["message"]
                .as_str()
                .is_some_and(|message| message.contains("VM did not enroll within timeout"))
        }),
        "session logs should include the terminal wait detail: {logs}"
    );

    harness.handle.abort();
}

// ===========================================================================
// (3) Boot-error path — launcher reports a boot failure, handler relays it.
// ===========================================================================

#[tokio::test(flavor = "multi_thread")]
async fn rest_endpoint_reports_error_on_boot_failure() {
    let harness = spawn_server(Duration::from_millis(0)).await;
    harness.launcher.set_fail_boot(true).await;

    let body = json!({
        "vm_orchestrator": "tart",
        "vm_name": "lr3-launch-boot-error",
        "agent": "claude",
        "server_url": "https://127.0.0.1:9443",
        "server_ca_pin_sha256": "0123456789abcdef",
        "enrollment_timeout_ms": 5_000,
    });

    let client = Client::new();
    let response = client
        .post(format!("{}/api/v1/vm-sessions/launch", harness.base_url))
        .json(&body)
        .send()
        .await
        .expect("post launch");

    assert_eq!(response.status(), 200, "boot errors are 200 + status=error");
    let payload: Value = response.json().await.expect("json");
    assert_eq!(payload["status"].as_str(), Some("error"));
    let detail = payload["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("forced failure"),
        "detail should echo the launcher's error, got: {detail}"
    );

    harness.handle.abort();
}

// ===========================================================================
// (4) Multi-tenant access control — caller cannot mint another tenant's token.
// ===========================================================================

#[tokio::test(flavor = "multi_thread")]
async fn multi_tenant_launch_rejects_request_body_tenant_spoofing() {
    let harness =
        spawn_server_with_deployment(Duration::from_millis(0), DeploymentMode::MultiTenant).await;

    let attacker_tenant = "123e4567-e89b-12d3-a456-426614174000";
    let victim_tenant = "123e4567-e89b-12d3-a456-426614174999";
    let body = json!({
        "vm_orchestrator": "devcontainer",
        "vm_name": "tenant-spoof-attempt",
        "agent": "codex",
        "server_url": "https://127.0.0.1:9443",
        "server_ca_pin_sha256": "0123456789abcdef",
        "org_id": victim_tenant,
        "project_id": "victim-project",
        "enrollment_timeout_ms": 100,
    });

    let client = Client::new();
    let response = client
        .post(format!("{}/api/v1/vm-sessions/launch", harness.base_url))
        .header("Authorization", bearer_for_tenant(attacker_tenant))
        .json(&body)
        .send()
        .await
        .expect("post launch");

    assert_eq!(
        response.status(),
        403,
        "authenticated tenant must not be able to mint a victim tenant bootstrap token"
    );
    let payload: Value = response.json().await.expect("json");
    assert_eq!(payload["error"].as_str(), Some("tenant_mismatch"));

    let calls = harness.launcher.recorded_calls().await;
    assert!(
        calls.is_empty(),
        "launcher must not receive a bootstrap token for a rejected tenant-spoof request"
    );

    harness.handle.abort();
}

// ===========================================================================
// (5) Durable-Execution-State-and-HA M8 (§4 degraded-mode matrix):
//     "New session launch → Shed/queued (hard admission), not half-created."
// ===========================================================================

const ADMISSION_TEST_TENANT: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";

/// Build a [`ConnectionBudget`]-backed [`AdmissionController`] whose NEW-work
/// share is fully exhausted, so `admit(NewWork)` returns `Shed` while
/// `admit(SafetyControl)` stays `Admit` (reserved capacity). The held permits
/// are returned so the saturation persists for the test's lifetime.
async fn saturated_gate() -> (Arc<AdmissionController>, Vec<ah_local_db::BudgetPermit>) {
    let db = Database::open_in_memory().await.unwrap();
    let budget = Arc::new(ConnectionBudget::with_defaults(20));
    let gate = Arc::new(
        AdmissionController::new(db.pool().clone())
            .with_budget(budget.clone())
            .with_shed_threshold(0.5),
    );
    // Drain every non-emergency share so occupancy crosses the shed threshold.
    let mut held = Vec::new();
    loop {
        let mut progressed = false;
        for w in Workload::all() {
            if let Some(p) = budget.try_acquire(w) {
                held.push(p);
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    assert_eq!(
        gate.admit(OperationClass::NewWork),
        AdmissionDecision::Shed,
        "fixture must saturate the gate so NEW work is shed"
    );
    assert_eq!(
        gate.admit(OperationClass::SafetyControl),
        AdmissionDecision::Admit,
        "safety/control keeps reserved capacity even when saturated"
    );
    (gate, held)
}

fn admission_tenant_ctx() -> TenantContext {
    TenantContext::new(TenantId::new(ADMISSION_TEST_TENANT).expect("valid tenant uuid"))
}

/// A saturated admission gate sheds a NEW VM-session launch with a 503 +
/// `admission_shed` envelope BEFORE any state is half-created (the launcher's
/// `launch()` is never invoked), while a stop/terminate driven through the
/// production handler with the SAME saturated gate still proceeds because
/// stop/terminate is the reserved SafetyControl class.
#[tokio::test(flavor = "multi_thread")]
async fn launch_is_shed_under_admission_saturation_but_stop_still_proceeds() {
    let (gate, _held) = saturated_gate().await;

    // --- (a) NEW launch is shed: build a fully-wired launch AppState (enrollment
    //     service + stub launcher present) so the ONLY thing that can stop the
    //     launch is the admission gate. ---
    let deps = MockServerDependencies::new(ServerConfig::default()).await.expect("mock deps");
    let mut state = deps.into_state();

    let token_issuer = Arc::new(BootstrapTokenIssuer::with_secret(
        TEST_ISSUER_SECRET.to_vec(),
    ));
    let service = EnrollmentService {
        token_issuer: token_issuer.clone(),
        svid_issuer: Arc::new(SvidIssuer::new_self_signed_ca("M8 Admission Test CA")),
        aws_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::AwsIidVerifier::new()),
        gcp_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        azure_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        oci_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        k8s_token_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        nomad_workload_verifier: Arc::new(
            ah_rest_server::enrollment::iid::GenericIidVerifier::new(),
        ),
        db: Arc::clone(&state.db),
        trust_domain: "ah.local".to_string(),
        svid_lifetime_secs: None,
    };
    state.enrollment_service = Some(service);

    let presence = Arc::new(ExecutorPresenceRegistry::new(
        PresenceConfig::tight_for_tests(),
    ));
    state.executor_presence = presence.clone();
    let launcher = StubVmSessionLauncher::new(presence.clone());
    state.vm_session_launcher = launcher.clone();
    state.admission = Some(gate.clone());

    let req = ah_rest_server::handlers::vm_sessions::VmSessionLaunchRequest {
        vm_orchestrator: "tart".to_string(),
        vm_name: "m8-admission-shed".to_string(),
        allow_kvm: None,
        base_image: None,
        starting_point_selection: None,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        agent: "claude".to_string(),
        prompt: Some("never runs — shed before launch".to_string()),
        task_label: None,
        task_id: None,
        parent_session_id: None,
        cwd: None,
        model: None,
        acp_agent_cmd: None,
        fs_snapshots: None,
        server_url: "https://127.0.0.1:9443".to_string(),
        owner_rest_base_url: None,
        fleet_url: None,
        server_ca_pin_sha256: String::new(),
        org_id: None,
        project_id: None,
        enrollment_timeout_ms: Some(1_000),
        credential_files: Vec::new(),
        credential_env: Vec::new(),
        runtime_env: std::collections::BTreeMap::new(),
        output_files: Vec::new(),
    };

    let response = launch(
        Extension(admission_tenant_ctx()),
        Extension(TeamContext::new(admission_tenant_ctx(), None)),
        State(state.clone()),
        Json(req),
    )
    .await;

    assert_eq!(
        response.status(),
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
        "a saturated gate sheds the launch with 503"
    );
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024).await.expect("read body");
    let err_body: VmSessionErrorBody = serde_json::from_slice(&bytes).expect("error envelope");
    assert_eq!(
        err_body.error, "admission_shed",
        "shed launches surface the admission_shed error code"
    );

    // "Not half-created": the launcher (the boot side-effect) was never invoked,
    // and no session row was recorded for the launch.
    assert!(
        launcher.recorded_calls().await.is_empty(),
        "a shed launch must not call the launcher (no half-create)"
    );

    // --- (b) Companion: with the SAME saturated gate installed, a stop/terminate
    //     through the production handler still proceeds — stop is the reserved
    //     SafetyControl class and the handler does not gate it on admission. ---
    let session_store = Arc::new(ah_rest_server::models::InMemorySessionStore::new());
    let ids = session_store.create_session(&stop_task_request()).await.expect("seed session");
    let session_id = ids[0].clone();
    let mut seeded = session_store.get_session(&session_id).await.unwrap().unwrap();
    seeded.session.status = ah_rest_api_contract::SessionStatus::Running;
    session_store.update_session(&session_id, &seeded).await.unwrap();

    let mut stop_state = deps_into_state_for_stop().await;
    stop_state.session_store = session_store.clone() as Arc<dyn SessionStore>;
    stop_state.task_controller = None;
    stop_state.admission = Some(gate.clone());

    stop_session(
        Extension(admission_tenant_ctx()),
        State(stop_state),
        Path(session_id.clone()),
    )
    .await
    .expect("stop/terminate stays available under the SAME saturated gate (reserved class)");

    let after = session_store.get_session(&session_id).await.unwrap().unwrap();
    assert_eq!(
        after.session.status,
        ah_rest_api_contract::SessionStatus::Stopped,
        "the reserved-class stop completed even while NEW work is shed"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_session_tears_down_active_vm_launch_once() {
    let session_store = Arc::new(ah_rest_server::models::InMemorySessionStore::new());
    let ids = session_store.create_session(&stop_task_request()).await.expect("seed session");
    let session_id = ids[0].clone();
    let mut seeded = session_store.get_session(&session_id).await.unwrap().unwrap();
    seeded.session.status = ah_rest_api_contract::SessionStatus::Running;
    session_store.update_session(&session_id, &seeded).await.unwrap();

    let mut state = deps_into_state_for_stop().await;
    state.session_store = session_store.clone() as Arc<dyn SessionStore>;
    state.task_controller = None;
    let presence = Arc::new(ExecutorPresenceRegistry::new(
        PresenceConfig::tight_for_tests(),
    ));
    let launcher = StubVmSessionLauncher::new(presence);
    state.vm_session_launcher = launcher.clone();
    state.active_vm_session_launches.lock().await.insert(
        session_id.clone(),
        vm_launch_spec_for_stop("vm-stop-teardown"),
    );

    stop_session(
        Extension(admission_tenant_ctx()),
        State(state.clone()),
        Path(session_id.clone()),
    )
    .await
    .expect("stop should tear down active VM launch");

    let teardown_calls = launcher.recorded_teardown_calls().await;
    assert_eq!(
        teardown_calls,
        vec!["vm-stop-teardown".to_string()],
        "stop_session must call VmSessionLauncher::teardown for active VM launches"
    );
    assert!(
        state.active_vm_session_launches.lock().await.is_empty(),
        "active launch registry must be drained after teardown"
    );

    stop_session(
        Extension(admission_tenant_ctx()),
        State(state),
        Path(session_id.clone()),
    )
    .await
    .expect("second stop should be idempotent");
    assert_eq!(
        launcher.recorded_teardown_calls().await,
        vec!["vm-stop-teardown".to_string()],
        "teardown must not run twice for the same session"
    );
}

/// Tearing a VM session down revokes the session-scoped SVIDs of its VM
/// (Executor-Enrollment §3.1.1: a per-session VM's identity lives no longer
/// than its session), and only those.
#[tokio::test(flavor = "multi_thread")]
async fn stop_session_revokes_the_vm_sessions_identity() {
    let session_store = Arc::new(ah_rest_server::models::InMemorySessionStore::new());
    let ids = session_store.create_session(&stop_task_request()).await.expect("seed session");
    let session_id = ids[0].clone();
    let mut seeded = session_store.get_session(&session_id).await.unwrap().unwrap();
    seeded.session.status = ah_rest_api_contract::SessionStatus::Running;
    session_store.update_session(&session_id, &seeded).await.unwrap();

    let mut state = deps_into_state_for_stop().await;
    state.session_store = session_store.clone() as Arc<dyn SessionStore>;
    state.task_controller = None;
    let presence = Arc::new(ExecutorPresenceRegistry::new(
        PresenceConfig::tight_for_tests(),
    ));
    state.vm_session_launcher = StubVmSessionLauncher::new(presence);
    state.active_vm_session_launches.lock().await.insert(
        session_id.clone(),
        vm_launch_spec_for_stop("vm-stop-revoke"),
    );
    let service = state.enrollment_service.clone().expect("the mock state runs enrollment");
    let now = chrono::Utc::now().timestamp();
    let row = |serial: &str, session: Option<&str>| ah_local_db::IssuedSvidRow {
        serial_hex: serial.to_string(),
        tenant: ADMISSION_TEST_TENANT.to_string(),
        team_id: None,
        owner_user_id: None,
        project: None,
        vm_id: "vm-stop-revoke".to_string(),
        spiffe_id: "spiffe://ah.local/ah/executor/vm-stop-revoke".to_string(),
        issued_at: now - 1,
        expires_at: now + 3_600,
        revoked_at: None,
        session: session.map(|session_id| ah_local_db::SvidSessionScope {
            session_id: session_id.to_string(),
            lease_id: None,
            deadline: None,
        }),
        managed: None,
    };
    let store = ah_local_db::IssuedSvidStore::new(service.db.pool());
    store
        .record_issued(&row("51ab", Some(&session_id)))
        .await
        .expect("the VM's SVID");
    store
        .record_issued(&row("51cd", Some("another-vm-session")))
        .await
        .expect("another session's SVID");

    stop_session(
        Extension(admission_tenant_ctx()),
        State(state.clone()),
        Path(session_id.clone()),
    )
    .await
    .expect("stop tears down the VM session");

    let own = store.get_by_serial("51ab").await.expect("read").expect("row");
    let other = store.get_by_serial("51cd").await.expect("read").expect("row");
    assert!(
        own.revoked_at.is_some(),
        "the torn-down session's identity must be revoked"
    );
    assert!(
        other.revoked_at.is_none(),
        "another session's identity must be left alone"
    );
}

/// A minimal `CreateTaskRequest` for seeding the stop companion's session.
fn stop_task_request() -> ah_rest_api_contract::CreateTaskRequest {
    ah_rest_api_contract::CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "m8 admission stop companion".into(),
        repo: ah_rest_api_contract::RepoConfig {
            mode: ah_rest_api_contract::RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: ah_rest_api_contract::RuntimeConfig {
            runtime_type: ah_rest_api_contract::RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: None,
        working_copy_mode: Some("in_place".into()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![ah_domain_types::AgentChoice {
            agent: ah_domain_types::AgentSoftwareBuild {
                software: ah_domain_types::AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: ah_rest_api_contract::OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: std::collections::HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

fn vm_launch_spec_for_stop(vm_name: &str) -> VmLaunchSpec {
    VmLaunchSpec {
        vm_orchestrator: "qemu".to_string(),
        vm_name: vm_name.to_string(),
        allow_kvm: None,
        base_image: Some("agent-harbor-starting-point".to_string()),
        starting_point_selection: None,
        cpus: Some(2),
        memory_mb: Some(4096),
        disk_gb: Some(32),
        bootstrap_jwt: "test-bootstrap-jwt".to_string(),
        bootstrap_jti: "test-bootstrap-jti".to_string(),
        server_url: "https://127.0.0.1:9443".to_string(),
        fleet_url: None,
        server_ca_pin_sha256: String::new(),
        org_id: ADMISSION_TEST_TENANT.to_string(),
        project_id: Some("ah-local-default".to_string()),
        runtime_env: std::collections::BTreeMap::new(),
        session_id: None,
        session_deadline_unix: None,
        fs_snapshots: None,
    }
}

/// A second production-shaped AppState for the stop companion (the launch state's
/// session store is replaced with a seeded one in the test).
async fn deps_into_state_for_stop() -> ah_rest_server::state::AppState {
    MockServerDependencies::new(ServerConfig::default())
        .await
        .expect("mock deps for stop")
        .into_state()
}

/// Lifecycle security regression: a launch request cancelled mid-`launch()`
/// (request future dropped while the launcher is still booting the VM) must
/// not leak the VM. The handler tracks the launch in
/// `AppState::active_vm_session_launches` BEFORE invoking
/// `VmSessionLauncher::launch`, so a subsequent stop/delete on the session id
/// can still find the spec and tear the VM down via the launcher.
///
/// Without the fix, the spec was inserted into the active map only after
/// `launch().await` returned successfully, so cancellation between `launch()`
/// returning Ok (or mid-flight, for async launchers) and the registration
/// silently leaked any VM the launcher had already created — the REST
/// `stop`/`delete` paths then found nothing to tear down.
#[tokio::test(flavor = "multi_thread")]
async fn launch_registers_active_spec_before_invoking_launcher_so_cancellation_does_not_leak_vm() {
    let deps = MockServerDependencies::new(ServerConfig::default()).await.expect("mock deps");
    let mut state = deps.into_state();

    let token_issuer = Arc::new(BootstrapTokenIssuer::with_secret(
        TEST_ISSUER_SECRET.to_vec(),
    ));
    let service = EnrollmentService {
        token_issuer: token_issuer.clone(),
        svid_issuer: Arc::new(SvidIssuer::new_self_signed_ca("Lifecycle Cancel Test CA")),
        aws_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::AwsIidVerifier::new()),
        gcp_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        azure_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        oci_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        k8s_token_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        nomad_workload_verifier: Arc::new(
            ah_rest_server::enrollment::iid::GenericIidVerifier::new(),
        ),
        db: Arc::clone(&state.db),
        trust_domain: "ah.local".to_string(),
        svid_lifetime_secs: None,
    };
    state.enrollment_service = Some(service);

    let presence = Arc::new(ExecutorPresenceRegistry::new(
        PresenceConfig::tight_for_tests(),
    ));
    state.executor_presence = presence.clone();

    let launcher = StubVmSessionLauncher::new(presence.clone());
    // Force `launch()` to block long enough that we can drop the request
    // future while the launcher is still "booting" the VM.
    launcher.set_launch_delay(Duration::from_secs(30)).await;
    state.vm_session_launcher = launcher.clone();

    let vm_name = "lifecycle-cancel-during-launch";
    let req = ah_rest_server::handlers::vm_sessions::VmSessionLaunchRequest {
        vm_orchestrator: "tart".to_string(),
        vm_name: vm_name.to_string(),
        allow_kvm: None,
        base_image: None,
        starting_point_selection: None,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        agent: "claude".to_string(),
        prompt: Some("cancelled mid-launch".to_string()),
        task_label: None,
        task_id: None,
        parent_session_id: None,
        cwd: None,
        model: None,
        acp_agent_cmd: None,
        fs_snapshots: None,
        server_url: "https://127.0.0.1:9443".to_string(),
        owner_rest_base_url: None,
        fleet_url: None,
        server_ca_pin_sha256: String::new(),
        org_id: Some(ADMISSION_TEST_TENANT.to_string()),
        project_id: Some("ah-local-default".to_string()),
        enrollment_timeout_ms: Some(1_000),
        credential_files: Vec::new(),
        credential_env: Vec::new(),
        runtime_env: std::collections::BTreeMap::new(),
        output_files: Vec::new(),
    };

    let state_for_handler = state.clone();
    let join = tokio::spawn(async move {
        let _ = ah_rest_server::handlers::vm_sessions::launch(
            Extension(admission_tenant_ctx()),
            Extension(TeamContext::new(admission_tenant_ctx(), None)),
            State(state_for_handler),
            Json(req),
        )
        .await;
    });

    // Give the handler time to mint the JWT, write the Provisioning row,
    // register the spec, and reach `launch().await`.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if !state.active_vm_session_launches.lock().await.is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "handler did not register the active VM session launch before the deadline; \
             cancellation race would still leak the VM resource"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Simulate the request future being dropped (network cancellation, client
    // disconnect, axum-side request cancellation) while the launcher is still
    // running.
    join.abort();
    let _ = join.await;

    // The spec must still be reachable so stop/delete can tear the VM down.
    let (session_id, captured_vm_name) = {
        let active = state.active_vm_session_launches.lock().await;
        assert_eq!(
            active.len(),
            1,
            "exactly one active VM launch should remain after cancellation, got {}",
            active.len()
        );
        let (key, value) = active.iter().next().expect("active launch entry");
        (key.clone(), value.vm_name.clone())
    };
    assert_eq!(
        captured_vm_name, vm_name,
        "the registered spec must reference the requested vm"
    );
    assert!(
        session_id.contains(vm_name),
        "session id must encode the vm_name; got '{session_id}'"
    );

    // A subsequent stop_session call routes teardown through the launcher.
    stop_session(
        Extension(admission_tenant_ctx()),
        State(state.clone()),
        Path(session_id.clone()),
    )
    .await
    .expect("stop_session must succeed after launch cancellation");

    let teardown_calls = launcher.recorded_teardown_calls().await;
    assert_eq!(
        teardown_calls,
        vec![vm_name.to_string()],
        "stop_session after a cancelled launch must drive launcher teardown exactly once"
    );
    assert!(
        state.active_vm_session_launches.lock().await.is_empty(),
        "stop_session must drain the active launch registry"
    );
}

// =============================================================================
// (6) Lifecycle: a concurrent `stop_session` issued while
//     `launch().await` is still in flight must NOT leak the VM that the
//     launcher creates after the mid-flight teardown returns.
//
//     Production launchers (Tart, devcontainer, cloud) populate their
//     own internal resource registry (`active_vms`, container name,
//     lease row) only AFTER the substrate side-effect succeeds. If a
//     concurrent `stop_session` runs while the launcher is still in
//     that side-effect, `launcher.teardown(&spec)` sees no resource and
//     returns silently — but `launch()` then proceeds to register the
//     resource. With the bare pre-registration fix, the REST-layer
//     spec is already gone, so the handler exits with `"ready"` and
//     the resource leaks until the parent process dies.
//
//     The lifecycle handler must detect that the spec was removed
//     while `launch()` was suspended and run `teardown(&spec)` AGAIN
//     after `launch()` returns, this time against the now-populated
//     launcher registry.
// =============================================================================

/// A test launcher that mirrors the production race: `launch()` only
/// "acquires" the resource after a user-controlled await point, and
/// `teardown()` is only effective when the acquisition happened.
struct StatefulRaceLauncher {
    /// Resources currently held. Modelled after `TartVmSessionLauncher::active_vms`
    /// / `DevcontainerSessionLauncher` container existence / cloud lease row.
    active: tokio::sync::Mutex<std::collections::HashSet<String>>,
    /// Fired when `launch()` reaches its pre-acquire await point. The
    /// test waits on this to dispatch the concurrent `stop_session`.
    launch_reached: tokio::sync::Notify,
    /// The test unblocks `launch()` by firing this notify after the
    /// concurrent teardown has driven `launcher.teardown` once.
    launch_unblock: tokio::sync::Notify,
    /// Recorded `teardown()` invocations alongside whether the launcher
    /// owned the resource at the time. A `true` entry proves a
    /// teardown actually reaped the resource; a `false` entry is a
    /// no-op.
    teardown_invocations: tokio::sync::Mutex<Vec<bool>>,
    /// Synthetic presence registry the test's handler polls.
    presence: Arc<ExecutorPresenceRegistry>,
}

impl StatefulRaceLauncher {
    fn new(presence: Arc<ExecutorPresenceRegistry>) -> Arc<Self> {
        Arc::new(Self {
            active: tokio::sync::Mutex::new(std::collections::HashSet::new()),
            launch_reached: tokio::sync::Notify::new(),
            launch_unblock: tokio::sync::Notify::new(),
            teardown_invocations: tokio::sync::Mutex::new(Vec::new()),
            presence,
        })
    }
}

#[async_trait::async_trait]
impl ah_rest_server::vm_session_launcher::VmSessionLauncher for StatefulRaceLauncher {
    async fn launch(
        &self,
        spec: &ah_rest_server::vm_session_launcher::VmLaunchSpec,
    ) -> Result<(), String> {
        // Signal that the handler has entered `launch().await`; the test
        // dispatches a concurrent `stop_session` after observing this.
        self.launch_reached.notify_one();
        self.launch_unblock.notified().await;

        // ACQUIRE the resource — mirrors `TartVmSessionLauncher::launch`
        // inserting into `active_vms` AFTER `create_vm` + `start_vm`.
        self.active.lock().await.insert(spec.vm_name.clone());

        // Register synthetic enrollment so the handler's await-loop
        // completes after we return.
        let presence = self.presence.clone();
        let vm_id = spec.vm_name.clone();
        tokio::spawn(async move {
            presence.register(&vm_id, &vm_id, std::time::Instant::now()).await;
        });
        Ok(())
    }

    async fn teardown(
        &self,
        spec: &ah_rest_server::vm_session_launcher::VmLaunchSpec,
    ) -> Result<(), String> {
        let was_active = self.active.lock().await.remove(&spec.vm_name);
        self.teardown_invocations.lock().await.push(was_active);
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_stop_session_during_launch_does_not_leak_resource_acquired_after_teardown() {
    let deps = MockServerDependencies::new(ServerConfig::default()).await.expect("mock deps");
    let mut state = deps.into_state();

    let token_issuer = Arc::new(BootstrapTokenIssuer::with_secret(
        TEST_ISSUER_SECRET.to_vec(),
    ));
    let service = EnrollmentService {
        token_issuer: token_issuer.clone(),
        svid_issuer: Arc::new(SvidIssuer::new_self_signed_ca(
            "Lifecycle Concurrent Stop CA",
        )),
        aws_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::AwsIidVerifier::new()),
        gcp_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        azure_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        oci_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        k8s_token_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        nomad_workload_verifier: Arc::new(
            ah_rest_server::enrollment::iid::GenericIidVerifier::new(),
        ),
        db: Arc::clone(&state.db),
        trust_domain: "ah.local".to_string(),
        svid_lifetime_secs: None,
    };
    state.enrollment_service = Some(service);

    let presence = Arc::new(ExecutorPresenceRegistry::new(
        PresenceConfig::tight_for_tests(),
    ));
    state.executor_presence = presence.clone();

    let launcher = StatefulRaceLauncher::new(presence.clone());
    state.vm_session_launcher = launcher.clone();

    // The session is also seeded in the session store so `stop_session`
    // can authorize against it.
    let vm_name = "lifecycle-mid-launch-stop";

    let req = ah_rest_server::handlers::vm_sessions::VmSessionLaunchRequest {
        vm_orchestrator: "tart".to_string(),
        vm_name: vm_name.to_string(),
        allow_kvm: None,
        base_image: None,
        starting_point_selection: None,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        agent: "claude".to_string(),
        prompt: Some("concurrent stop while launch is suspended".to_string()),
        task_label: None,
        task_id: None,
        parent_session_id: None,
        cwd: None,
        model: None,
        acp_agent_cmd: None,
        fs_snapshots: None,
        server_url: "https://127.0.0.1:9443".to_string(),
        owner_rest_base_url: None,
        fleet_url: None,
        server_ca_pin_sha256: String::new(),
        org_id: Some(ADMISSION_TEST_TENANT.to_string()),
        project_id: Some("ah-local-default".to_string()),
        enrollment_timeout_ms: Some(2_000),
        credential_files: Vec::new(),
        credential_env: Vec::new(),
        runtime_env: std::collections::BTreeMap::new(),
        output_files: Vec::new(),
    };

    let state_for_handler = state.clone();
    let launch_join = tokio::spawn(async move {
        ah_rest_server::handlers::vm_sessions::launch(
            Extension(admission_tenant_ctx()),
            Extension(TeamContext::new(admission_tenant_ctx(), None)),
            State(state_for_handler),
            Json(req),
        )
        .await
    });

    // Wait until the handler has reached `launch().await` so we know the
    // spec is registered and the launcher is suspended.
    tokio::time::timeout(Duration::from_secs(5), launcher.launch_reached.notified())
        .await
        .expect("launch() must reach its pre-acquire await point");

    // The spec must be in the active map (the prior fix guarantees this).
    let session_id = {
        let active = state.active_vm_session_launches.lock().await;
        let (key, _) = active.iter().next().expect("spec registered before launch");
        key.clone()
    };

    // ATTACK: a concurrent stop_session fires WHILE launch().await is
    // suspended. Without the post-launch re-check this routes through
    // `teardown_active_vm_session_launch`, which removes the spec from
    // the active map and calls `launcher.teardown(&spec)`. The
    // launcher's `active` map is still empty (`launch()` is suspended),
    // so the teardown is a NO-OP. Then `launch()` completes and inserts
    // the resource into `active` — the VM/container/lease is leaked.
    stop_session(
        Extension(admission_tenant_ctx()),
        State(state.clone()),
        Path(session_id.clone()),
    )
    .await
    .expect("concurrent stop_session must succeed");

    // The mid-flight teardown must have been called against an empty
    // launcher (resource not yet acquired) — proving the race exists in
    // the absence of a post-launch re-check.
    {
        let invocations = launcher.teardown_invocations.lock().await;
        assert_eq!(
            invocations.len(),
            1,
            "exactly one teardown should have run mid-launch, got {invocations:?}"
        );
        assert!(
            !invocations[0],
            "the mid-launch teardown must observe an empty launcher state — \
             that is the race condition that leaks the resource without the \
             post-launch re-check"
        );
    }

    // The VM enrolls after that mid-flight teardown revoked the session's
    // (then still empty) identity (Executor-Enrollment §3.1.1): its
    // session-scoped SVID must not outlive the post-launch teardown either.
    let svids = ah_local_db::IssuedSvidStore::new(state.db.pool());
    let now = chrono::Utc::now().timestamp();
    svids
        .record_issued(&ah_local_db::IssuedSvidRow {
            serial_hex: "5e1a7e".to_string(),
            tenant: ADMISSION_TEST_TENANT.to_string(),
            team_id: None,
            owner_user_id: None,
            project: None,
            vm_id: vm_name.to_string(),
            spiffe_id: format!("spiffe://ah.local/ah/executor/{vm_name}"),
            issued_at: now,
            expires_at: now + 3_600,
            revoked_at: None,
            session: Some(ah_local_db::SvidSessionScope {
                session_id: session_id.clone(),
                lease_id: None,
                deadline: None,
            }),
            managed: None,
        })
        .await
        .expect("the late-enrolled VM's SVID");

    // Unblock launch(): the launcher now acquires the resource. This is
    // the moment the leak would occur without the fix.
    launcher.launch_unblock.notify_one();

    // The handler must complete with a "cancelled" status and the
    // launcher must teardown the resource a second time — this time
    // observing an actually-active state.
    let response = tokio::time::timeout(Duration::from_secs(10), launch_join)
        .await
        .expect("launch handler must terminate after mid-launch cancellation")
        .expect("launch handler future must not panic");

    // The handler returns a JSON envelope; deserialize and check status.
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("read response body");
    let value: serde_json::Value = serde_json::from_slice(&body).expect("response is JSON");
    assert_eq!(
        value.get("status").and_then(|v| v.as_str()),
        Some("cancelled"),
        "handler must report cancelled status when stop_session arrives \
         mid-launch; got {value}"
    );

    // Critical: the resource the launcher acquired AFTER the mid-flight
    // teardown must have been reaped post-launch. Without the
    // post-launch re-check, `active` would still hold `vm_name` here —
    // the leak this regression is closing.
    assert!(
        launcher.active.lock().await.is_empty(),
        "launcher state must be empty after mid-launch cancellation; \
         a non-empty state proves the resource was leaked"
    );

    // The launcher must have been torn down twice: once during the
    // mid-flight stop_session (no-op), once after `launch()` completed
    // (this is the post-launch re-check that reaps the leak).
    {
        let invocations = launcher.teardown_invocations.lock().await;
        assert_eq!(
            invocations.len(),
            2,
            "post-launch re-check must drive a second teardown; invocations={invocations:?}"
        );
        assert!(
            invocations[1],
            "the second teardown must observe an active resource and reap it"
        );
    }

    // The REST-layer active-launch registry must also be empty.
    assert!(
        state.active_vm_session_launches.lock().await.is_empty(),
        "REST active-launch registry must be drained after mid-launch cancellation"
    );
    assert!(
        svids
            .get_by_serial("5e1a7e")
            .await
            .expect("read")
            .expect("row")
            .revoked_at
            .is_some(),
        "the post-launch teardown must revoke the identity the VM enrolled after the          mid-flight teardown"
    );
}

// =============================================================================
// (7) Lifecycle: a concurrent `delete_session` issued while
//     `launch().await` is still in flight must not be undone by the launch
//     handler resurrecting the deleted session row in its terminal-recording
//     path.
//
// The launch handler seeds the row once with `SessionStatus::Provisioning`,
// then records terminal status later. The seed may insert; later recordings
// must only update. If a tenant/admin DELETE removes the row while launch is
// suspended, terminal recording must preserve that deletion.
// =============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_delete_session_during_launch_does_not_resurrect_deleted_session_row() {
    let deps = MockServerDependencies::new(ServerConfig::default()).await.expect("mock deps");
    let mut state = deps.into_state();

    let token_issuer = Arc::new(BootstrapTokenIssuer::with_secret(
        TEST_ISSUER_SECRET.to_vec(),
    ));
    let service = EnrollmentService {
        token_issuer: token_issuer.clone(),
        svid_issuer: Arc::new(SvidIssuer::new_self_signed_ca(
            "Lifecycle Concurrent Delete CA",
        )),
        aws_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::AwsIidVerifier::new()),
        gcp_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        azure_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        oci_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        k8s_token_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        nomad_workload_verifier: Arc::new(
            ah_rest_server::enrollment::iid::GenericIidVerifier::new(),
        ),
        db: Arc::clone(&state.db),
        trust_domain: "ah.local".to_string(),
        svid_lifetime_secs: None,
    };
    state.enrollment_service = Some(service);

    let presence = Arc::new(ExecutorPresenceRegistry::new(
        PresenceConfig::tight_for_tests(),
    ));
    state.executor_presence = presence.clone();

    let launcher = StatefulRaceLauncher::new(presence.clone());
    state.vm_session_launcher = launcher.clone();

    let vm_name = "lifecycle-mid-launch-delete";
    let secret_prompt = "secret prompt the admin chose to redact via DELETE";

    let req = ah_rest_server::handlers::vm_sessions::VmSessionLaunchRequest {
        vm_orchestrator: "tart".to_string(),
        vm_name: vm_name.to_string(),
        allow_kvm: None,
        base_image: None,
        starting_point_selection: None,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        agent: "claude".to_string(),
        prompt: Some(secret_prompt.to_string()),
        task_label: None,
        task_id: None,
        parent_session_id: None,
        cwd: None,
        model: None,
        acp_agent_cmd: None,
        fs_snapshots: None,
        server_url: "https://127.0.0.1:9443".to_string(),
        owner_rest_base_url: None,
        fleet_url: None,
        server_ca_pin_sha256: String::new(),
        org_id: Some(ADMISSION_TEST_TENANT.to_string()),
        project_id: Some("ah-local-default".to_string()),
        enrollment_timeout_ms: Some(2_000),
        credential_files: Vec::new(),
        credential_env: Vec::new(),
        runtime_env: std::collections::BTreeMap::new(),
        output_files: Vec::new(),
    };

    let state_for_handler = state.clone();
    let launch_join = tokio::spawn(async move {
        ah_rest_server::handlers::vm_sessions::launch(
            Extension(admission_tenant_ctx()),
            Extension(TeamContext::new(admission_tenant_ctx(), None)),
            State(state_for_handler),
            Json(req),
        )
        .await
    });

    tokio::time::timeout(Duration::from_secs(5), launcher.launch_reached.notified())
        .await
        .expect("launch() must reach its pre-acquire await point");

    let session_id = {
        let active = state.active_vm_session_launches.lock().await;
        let (key, _) = active.iter().next().expect("spec registered before launch");
        key.clone()
    };

    let provisioning = state
        .session_store
        .get_session(&session_id)
        .await
        .expect("get session store read must succeed");
    assert!(
        provisioning.is_some(),
        "Provisioning row must be inserted before the launch handler enters launch().await"
    );
    assert_eq!(
        provisioning
            .as_ref()
            .and_then(|p| p.session.task.prompt.split_whitespace().next())
            .map(str::to_string)
            .unwrap_or_default(),
        secret_prompt.split_whitespace().next().unwrap(),
        "Provisioning row must reflect the requested prompt"
    );

    delete_session(
        Extension(admission_tenant_ctx()),
        Extension(ah_local_db::TeamContext::new(admission_tenant_ctx(), None)),
        State(state.clone()),
        Path(session_id.clone()),
        axum::body::Bytes::new(),
    )
    .await
    .expect("delete_session must succeed against the in-flight Provisioning row");

    assert!(
        state
            .session_store
            .get_session(&session_id)
            .await
            .expect("get session")
            .is_none(),
        "session row must be deleted by delete_session before the launch handler resumes"
    );
    assert!(
        !state.active_vm_session_launches.lock().await.contains_key(&session_id),
        "active-launch spec must be removed by delete_session"
    );

    launcher.launch_unblock.notify_one();

    let response = tokio::time::timeout(Duration::from_secs(10), launch_join)
        .await
        .expect("launch handler must terminate after mid-launch delete")
        .expect("launch handler future must not panic");

    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("read response body");
    let value: serde_json::Value = serde_json::from_slice(&body).expect("response is JSON");
    assert_eq!(
        value.get("status").and_then(|v| v.as_str()),
        Some("cancelled"),
        "handler must report cancelled status when delete arrives mid-launch; got {value}"
    );

    assert!(
        launcher.active.lock().await.is_empty(),
        "launcher state must be empty after mid-launch deletion"
    );

    assert!(
        state
            .session_store
            .get_session(&session_id)
            .await
            .expect("get session")
            .is_none(),
        "deleted session row must NOT be resurrected by the launch handler's terminal-record path"
    );
}

// =============================================================================
// (8) Lifecycle: a concurrent `delete_session` issued between the initial
//     Provisioning row insert and active-launch spec registration must tear
//     down the launch instead of letting the handler boot a stale VM.
// =============================================================================

struct InsertHookSessionStore {
    inner: Arc<dyn SessionStore>,
    insert_done: Arc<tokio::sync::Notify>,
    insert_unblock: Arc<tokio::sync::Notify>,
    hook_armed: Arc<AtomicBool>,
}

struct InsertHookHandle {
    insert_done: Arc<tokio::sync::Notify>,
    insert_unblock: Arc<tokio::sync::Notify>,
}

impl InsertHookSessionStore {
    fn new(inner: Arc<dyn SessionStore>) -> (Arc<Self>, InsertHookHandle) {
        let insert_done = Arc::new(tokio::sync::Notify::new());
        let insert_unblock = Arc::new(tokio::sync::Notify::new());
        let hook_armed = Arc::new(AtomicBool::new(true));
        let store = Arc::new(Self {
            inner,
            insert_done: insert_done.clone(),
            insert_unblock: insert_unblock.clone(),
            hook_armed: hook_armed.clone(),
        });
        let handle = InsertHookHandle {
            insert_done,
            insert_unblock,
        };
        (store, handle)
    }
}

#[async_trait::async_trait]
impl ah_local_db::session_git_state::Store for InsertHookSessionStore {
    async fn inspection_load(&self, id: &str) -> anyhow::Result<Option<String>> {
        self.inner.inspection_load(id).await
    }
    async fn inspection_cas(
        &self,
        id: &str,
        expected: Option<&str>,
        value: &str,
    ) -> anyhow::Result<bool> {
        self.inner.inspection_cas(id, expected, value).await
    }
}

#[async_trait::async_trait]
impl SessionStore for InsertHookSessionStore {
    async fn publish_recorder_terminal_status(
        &self,
        id: &str,
        status: ah_rest_api_contract::SessionStatus,
    ) -> anyhow::Result<()> {
        self.inner.publish_recorder_terminal_status(id, status).await
    }

    async fn create_session(
        &self,
        request: &ah_rest_api_contract::CreateTaskRequest,
    ) -> anyhow::Result<Vec<String>> {
        self.inner.create_session(request).await
    }

    async fn get_session(&self, session_id: &str) -> anyhow::Result<Option<InternalSession>> {
        self.inner.get_session(session_id).await
    }

    async fn update_session(
        &self,
        session_id: &str,
        session: &InternalSession,
    ) -> anyhow::Result<()> {
        self.inner.update_session(session_id, session).await
    }

    async fn insert_session(
        &self,
        session: InternalSession,
        task_id: Option<String>,
        launch_params: Option<TaskLaunchParamsRecord>,
    ) -> anyhow::Result<()> {
        self.inner.insert_session(session, task_id, launch_params).await?;
        if self.hook_armed.swap(false, AtomicOrdering::SeqCst) {
            self.insert_done.notify_one();
            self.insert_unblock.notified().await;
        }
        Ok(())
    }

    async fn delete_session(&self, session_id: &str) -> anyhow::Result<()> {
        self.inner.delete_session(session_id).await
    }

    async fn list_sessions(
        &self,
        filters: &ah_rest_api_contract::FilterQuery,
    ) -> anyhow::Result<Vec<ah_rest_api_contract::Session>> {
        self.inner.list_sessions(filters).await
    }

    async fn add_session_event(
        &self,
        session_id: &str,
        event: ah_rest_api_contract::SessionEvent,
    ) -> anyhow::Result<()> {
        self.inner.add_session_event(session_id, event).await
    }

    async fn add_session_log(
        &self,
        session_id: &str,
        log: ah_rest_api_contract::LogEntry,
    ) -> anyhow::Result<()> {
        self.inner.add_session_log(session_id, log).await
    }

    async fn get_session_logs(
        &self,
        session_id: &str,
        query: &ah_rest_api_contract::LogQuery,
    ) -> anyhow::Result<Vec<ah_rest_api_contract::LogEntry>> {
        self.inner.get_session_logs(session_id, query).await
    }

    async fn get_session_events(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Vec<ah_rest_api_contract::SessionEvent>> {
        self.inner.get_session_events(session_id).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_delete_session_between_row_insert_and_spec_register_does_not_leak_vm_launch() {
    let mut log = TestLog::new("row-spec-delete-race");
    log.record("delete in row/spec window must cancel launch");

    let deps = MockServerDependencies::new(ServerConfig::default()).await.expect("mock deps");
    let mut state = deps.into_state();

    let token_issuer = Arc::new(BootstrapTokenIssuer::with_secret(
        TEST_ISSUER_SECRET.to_vec(),
    ));
    let service = EnrollmentService {
        token_issuer,
        svid_issuer: Arc::new(SvidIssuer::new_self_signed_ca("Lifecycle Insert Window CA")),
        aws_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::AwsIidVerifier::new()),
        gcp_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        azure_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        oci_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        k8s_token_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        nomad_workload_verifier: Arc::new(
            ah_rest_server::enrollment::iid::GenericIidVerifier::new(),
        ),
        db: Arc::clone(&state.db),
        trust_domain: "ah.local".to_string(),
        svid_lifetime_secs: None,
    };
    state.enrollment_service = Some(service);

    let presence = Arc::new(ExecutorPresenceRegistry::new(
        PresenceConfig::tight_for_tests(),
    ));
    state.executor_presence = presence.clone();

    let launcher = StubVmSessionLauncher::new(presence);
    state.vm_session_launcher = launcher.clone();

    let inner_store: Arc<dyn SessionStore> = state.session_store.clone();
    let (hook_store, hook_handle) = InsertHookSessionStore::new(inner_store);
    state.session_store = hook_store.clone() as Arc<dyn SessionStore>;

    let vm_name = "lifecycle-row-spec-delete-race";
    let req = ah_rest_server::handlers::vm_sessions::VmSessionLaunchRequest {
        vm_orchestrator: "tart".to_string(),
        vm_name: vm_name.to_string(),
        allow_kvm: None,
        base_image: None,
        starting_point_selection: None,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        agent: "claude".to_string(),
        prompt: Some("agent must not run under revoked authority".to_string()),
        task_label: None,
        task_id: None,
        parent_session_id: None,
        cwd: None,
        model: None,
        acp_agent_cmd: None,
        fs_snapshots: None,
        server_url: "https://127.0.0.1:9443".to_string(),
        owner_rest_base_url: None,
        fleet_url: None,
        server_ca_pin_sha256: String::new(),
        org_id: Some(ADMISSION_TEST_TENANT.to_string()),
        project_id: Some("ah-local-default".to_string()),
        enrollment_timeout_ms: Some(2_000),
        credential_files: Vec::new(),
        credential_env: Vec::new(),
        runtime_env: std::collections::BTreeMap::new(),
        output_files: Vec::new(),
    };

    let state_for_handler = state.clone();
    let launch_join = tokio::spawn(async move {
        ah_rest_server::handlers::vm_sessions::launch(
            Extension(admission_tenant_ctx()),
            Extension(TeamContext::new(admission_tenant_ctx(), None)),
            State(state_for_handler),
            Json(req),
        )
        .await
    });

    tokio::time::timeout(Duration::from_secs(5), hook_handle.insert_done.notified())
        .await
        .expect("launch handler must reach the Provisioning insert");

    let session_id = {
        let active = state.active_vm_session_launches.lock().await;
        assert_eq!(
            active.len(),
            1,
            "the launch spec must be registered before the Provisioning row insert returns"
        );
        let (session_id, spec) = active.iter().next().expect("active launch spec");
        assert_eq!(
            spec.vm_name, vm_name,
            "registered launch spec must target the requested VM"
        );
        session_id.clone()
    };
    log.record(format!("session id: {session_id}"));

    let row = hook_store
        .get_session(&session_id)
        .await
        .expect("get session")
        .expect("Provisioning row must exist before delete");
    assert_eq!(row.session.status, ContractSessionStatus::Provisioning);

    delete_session(
        Extension(admission_tenant_ctx()),
        Extension(ah_local_db::TeamContext::new(admission_tenant_ctx(), None)),
        State(state.clone()),
        Path(session_id.clone()),
        axum::body::Bytes::new(),
    )
    .await
    .expect("delete_session must succeed during the insert window");

    assert!(
        hook_store
            .get_session(&session_id)
            .await
            .expect("get session after delete")
            .is_none(),
        "delete_session must remove the Provisioning row"
    );

    hook_handle.insert_unblock.notify_one();

    let response = tokio::time::timeout(Duration::from_secs(15), launch_join)
        .await
        .expect("launch handler must terminate after mid-insert delete")
        .expect("launch handler future must not panic");

    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("read response body");
    let value: serde_json::Value = serde_json::from_slice(&body).expect("response is JSON");
    let status = value.get("status").and_then(|v| v.as_str()).unwrap_or_default();
    log.record(format!("final status: {status}"));

    assert_eq!(
        status,
        "cancelled",
        "delete during row/spec interleaving must cancel launch; got status={status:?}. \
         log={} ({} bytes)",
        log.path().display(),
        log.size()
    );

    let teardown_calls = launcher.recorded_teardown_calls().await;
    assert!(
        !teardown_calls.is_empty(),
        "launcher.teardown must run after mid-insert cancellation; got {teardown_calls:?}"
    );
    assert!(
        teardown_calls.iter().all(|name| name == vm_name),
        "teardown must target the requested VM; got {teardown_calls:?}"
    );
    assert!(
        state.active_vm_session_launches.lock().await.is_empty(),
        "REST active-launch registry must be drained after mid-insert cancellation"
    );
}

// ===========================================================================
// (8) Cross-tenant parent_session_id route alias hijack — regression test
// ===========================================================================
//
// Without server-side ownership verification on `parent_session_id`, an
// authenticated tenant A could launch a VM session that names another tenant
// B's session id as `parent_session_id`. The launch handler would install an
// executor route alias under B's session id pointing to A's QUIC connection
// (see `register_executor_session_routes`). Subsequent
// `/api/v1/sessions/{B_session}/diff` reads against the victim tenant could be
// dispatched over the attacker's QUIC channel, and follow-up stop/delete of A's
// VM session would drop the legitimate parent route through parent fan-out.

const PARENT_OWNERSHIP_ATTACKER_TENANT: &str = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";
const PARENT_OWNERSHIP_VICTIM_TENANT: &str = "cccccccc-cccc-cccc-cccc-cccccccccccc";

fn parent_ownership_attacker_ctx() -> TenantContext {
    TenantContext::new(
        TenantId::new(PARENT_OWNERSHIP_ATTACKER_TENANT).expect("valid attacker tenant uuid"),
    )
}

struct ParentLookupNotifyingSessionStore {
    inner: ah_rest_server::models::InMemorySessionStore,
    parent_session_id: String,
    first_parent_lookup_seen: AtomicBool,
    parent_lookup_reached: tokio::sync::Notify,
}

impl ParentLookupNotifyingSessionStore {
    fn new(parent_session_id: String) -> Self {
        Self {
            inner: ah_rest_server::models::InMemorySessionStore::new(),
            parent_session_id,
            first_parent_lookup_seen: AtomicBool::new(false),
            parent_lookup_reached: tokio::sync::Notify::new(),
        }
    }

    async fn wait_for_parent_lookup(&self) {
        if self.first_parent_lookup_seen.load(AtomicOrdering::Acquire) {
            return;
        }
        self.parent_lookup_reached.notified().await;
    }

    fn notify_parent_lookup(&self, session_id: &str) {
        if session_id == self.parent_session_id
            && !self.first_parent_lookup_seen.swap(true, AtomicOrdering::AcqRel)
        {
            self.parent_lookup_reached.notify_one();
        }
    }
}

#[async_trait::async_trait]
impl ah_local_db::session_git_state::Store for ParentLookupNotifyingSessionStore {
    async fn inspection_load(&self, id: &str) -> anyhow::Result<Option<String>> {
        self.inner.inspection_load(id).await
    }
    async fn inspection_cas(
        &self,
        id: &str,
        expected: Option<&str>,
        value: &str,
    ) -> anyhow::Result<bool> {
        self.inner.inspection_cas(id, expected, value).await
    }
}

#[async_trait::async_trait]
impl SessionStore for ParentLookupNotifyingSessionStore {
    async fn publish_recorder_terminal_status(
        &self,
        id: &str,
        status: ah_rest_api_contract::SessionStatus,
    ) -> anyhow::Result<()> {
        self.inner.publish_recorder_terminal_status(id, status).await
    }

    async fn create_session(
        &self,
        request: &ah_rest_api_contract::CreateTaskRequest,
    ) -> anyhow::Result<Vec<String>> {
        self.inner.create_session(request).await
    }

    async fn get_session(&self, session_id: &str) -> anyhow::Result<Option<InternalSession>> {
        self.inner.get_session(session_id).await
    }

    async fn get_session_for_tenant(
        &self,
        session_id: &str,
        org_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<Option<InternalSession>> {
        self.notify_parent_lookup(session_id);
        self.inner.get_session_for_tenant(session_id, org_id, allow_unscoped).await
    }

    async fn update_session(
        &self,
        session_id: &str,
        session: &InternalSession,
    ) -> anyhow::Result<()> {
        self.inner.update_session(session_id, session).await
    }

    async fn insert_session(
        &self,
        session: InternalSession,
        task_id: Option<String>,
        launch_params: Option<TaskLaunchParamsRecord>,
    ) -> anyhow::Result<()> {
        self.inner.insert_session(session, task_id, launch_params).await
    }

    async fn cache_persisted_session(
        &self,
        session: InternalSession,
        task_id: Option<String>,
    ) -> anyhow::Result<()> {
        self.inner.cache_persisted_session(session, task_id).await
    }

    async fn delete_session(&self, session_id: &str) -> anyhow::Result<()> {
        self.inner.delete_session(session_id).await
    }

    async fn list_sessions(
        &self,
        filters: &ah_rest_api_contract::FilterQuery,
    ) -> anyhow::Result<Vec<ah_rest_api_contract::Session>> {
        self.inner.list_sessions(filters).await
    }

    async fn add_session_event(
        &self,
        session_id: &str,
        event: ah_rest_api_contract::SessionEvent,
    ) -> anyhow::Result<()> {
        self.inner.add_session_event(session_id, event).await
    }

    async fn add_session_log(
        &self,
        session_id: &str,
        log: ah_rest_api_contract::LogEntry,
    ) -> anyhow::Result<()> {
        self.inner.add_session_log(session_id, log).await
    }

    async fn get_session_logs(
        &self,
        session_id: &str,
        query: &ah_rest_api_contract::LogQuery,
    ) -> anyhow::Result<Vec<ah_rest_api_contract::LogEntry>> {
        self.inner.get_session_logs(session_id, query).await
    }

    async fn get_session_events(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Vec<ah_rest_api_contract::SessionEvent>> {
        self.inner.get_session_events(session_id).await
    }

    async fn publish_session_event(
        &self,
        session_id: &str,
        event: ah_rest_api_contract::SessionEvent,
    ) -> anyhow::Result<()> {
        self.inner.publish_session_event(session_id, event).await
    }

    async fn subscribe_session_events(
        &self,
        session_id: &str,
    ) -> Option<tokio::sync::broadcast::Receiver<ah_rest_api_contract::SessionEvent>> {
        self.inner.subscribe_session_events(session_id).await
    }

    async fn get_observed_timeline(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Option<ah_core::observed_events::ObservedEventTimeline>> {
        self.inner.get_observed_timeline(session_id).await
    }

    async fn set_observed_timeline(
        &self,
        session_id: &str,
        timeline: ah_core::observed_events::ObservedEventTimeline,
    ) -> anyhow::Result<()> {
        self.inner.set_observed_timeline(session_id, timeline).await
    }

    async fn register_parent_session(
        &self,
        child_session_id: &str,
        parent_session_id: &str,
    ) -> anyhow::Result<()> {
        self.inner.register_parent_session(child_session_id, parent_session_id).await
    }
}

fn victim_create_task_request() -> ah_rest_api_contract::CreateTaskRequest {
    let mut request = stop_task_request();
    request.org_id = Some(PARENT_OWNERSHIP_VICTIM_TENANT.to_string());
    request.project_id = Some("victim-project".to_string());
    request.prompt = "victim recording session".to_string();
    request
}

#[tokio::test(flavor = "multi_thread")]
async fn launch_rejects_parent_session_owned_by_another_tenant() {
    let mut log = TestLog::new("parent-session-cross-tenant");
    log.record("cross-tenant parent_session_id must be rejected before any side effect");

    let session_store = Arc::new(ah_rest_server::models::InMemorySessionStore::new());
    let victim_ids = session_store
        .create_session(&victim_create_task_request())
        .await
        .expect("seed victim session");
    let victim_session_id = victim_ids
        .into_iter()
        .next()
        .expect("victim create_session must return a session id");
    log.record(format!("victim session id: {victim_session_id}"));

    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config).await.expect("mock deps");
    let mut state = deps.into_state();
    state.session_store = session_store.clone() as Arc<dyn SessionStore>;

    let token_issuer = Arc::new(BootstrapTokenIssuer::with_secret(
        TEST_ISSUER_SECRET.to_vec(),
    ));
    let service = EnrollmentService {
        token_issuer,
        svid_issuer: Arc::new(SvidIssuer::new_self_signed_ca(
            "Parent Ownership Regression CA",
        )),
        aws_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::AwsIidVerifier::new()),
        gcp_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        azure_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        oci_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        k8s_token_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        nomad_workload_verifier: Arc::new(
            ah_rest_server::enrollment::iid::GenericIidVerifier::new(),
        ),
        db: Arc::clone(&state.db),
        trust_domain: "ah.local".to_string(),
        svid_lifetime_secs: None,
    };
    state.enrollment_service = Some(service);

    let presence = Arc::new(ExecutorPresenceRegistry::new(
        PresenceConfig::tight_for_tests(),
    ));
    state.executor_presence = presence.clone();
    let launcher = StubVmSessionLauncher::new(presence);
    state.vm_session_launcher = launcher.clone();

    let router = Arc::new(ah_rest_server::executor_routing::StaticExecutorRouter::new());
    state.executor_session_router =
        Some(router.clone() as Arc<dyn ah_rest_server::executor_routing::ExecutorSessionRouter>);

    let req = ah_rest_server::handlers::vm_sessions::VmSessionLaunchRequest {
        vm_orchestrator: "qemu".to_string(),
        vm_name: "parent-ownership-hijack-vm".to_string(),
        allow_kvm: None,
        base_image: None,
        starting_point_selection: None,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        agent: "claude".to_string(),
        prompt: Some("attacker tries to install route alias on victim".to_string()),
        task_label: None,
        task_id: None,
        parent_session_id: Some(victim_session_id.clone()),
        cwd: None,
        model: None,
        acp_agent_cmd: None,
        fs_snapshots: None,
        server_url: "https://127.0.0.1:9443".to_string(),
        owner_rest_base_url: None,
        fleet_url: None,
        server_ca_pin_sha256: String::new(),
        org_id: None,
        project_id: Some("attacker-project".to_string()),
        enrollment_timeout_ms: Some(1_000),
        credential_files: Vec::new(),
        credential_env: Vec::new(),
        runtime_env: std::collections::BTreeMap::new(),
        output_files: Vec::new(),
    };

    let response = launch(
        Extension(parent_ownership_attacker_ctx()),
        Extension(TeamContext::new(parent_ownership_attacker_ctx(), None)),
        State(state.clone()),
        Json(req),
    )
    .await;

    assert_eq!(
        response.status(),
        axum::http::StatusCode::FORBIDDEN,
        "cross-tenant parent_session_id must be rejected with 403. log={} ({} bytes)",
        log.path().display(),
        log.size()
    );
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("read forbidden body");
    let payload: VmSessionErrorBody =
        serde_json::from_slice(&body).expect("forbidden body parses as VmSessionErrorBody");
    log.record(format!("rejection envelope: {payload:?}"));
    assert_eq!(
        payload.error, "parent_session_forbidden",
        "rejection must surface the parent_session_forbidden error code"
    );

    assert!(
        launcher.recorded_calls().await.is_empty(),
        "launcher must not be invoked for a rejected cross-tenant launch"
    );
    assert!(
        launcher.recorded_teardown_calls().await.is_empty(),
        "teardown must not run when the launch is rejected before any boot"
    );
    assert!(
        state.active_vm_session_launches.lock().await.is_empty(),
        "active-launch map must remain empty after a 403 rejection"
    );
    assert!(
        router.route_session(&victim_session_id).await.is_none(),
        "no executor route alias may be installed under the victim's session id"
    );

    let victim_after = session_store
        .get_session(&victim_session_id)
        .await
        .expect("get victim session")
        .expect("victim session must still exist");
    assert_eq!(
        victim_after.session.org_id.as_deref(),
        Some(PARENT_OWNERSHIP_VICTIM_TENANT),
        "victim session ownership must remain bound to tenant B"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn launch_allows_parent_session_owned_by_authenticated_tenant() {
    let mut log = TestLog::new("parent-session-same-tenant");
    log.record("same-tenant parent_session_id must be accepted and reach launch");

    let session_store = Arc::new(ah_rest_server::models::InMemorySessionStore::new());
    let mut parent_request = stop_task_request();
    parent_request.org_id = Some(PARENT_OWNERSHIP_ATTACKER_TENANT.to_string());
    parent_request.project_id = Some("attacker-project".to_string());
    parent_request.prompt = "same tenant parent recording session".to_string();
    let parent_ids = session_store
        .create_session(&parent_request)
        .await
        .expect("seed same-tenant parent session");
    let parent_session_id = parent_ids
        .into_iter()
        .next()
        .expect("parent create_session must return a session id");
    log.record(format!("parent session id: {parent_session_id}"));

    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config).await.expect("mock deps");
    let mut state = deps.into_state();
    state.session_store = session_store.clone() as Arc<dyn SessionStore>;

    let token_issuer = Arc::new(BootstrapTokenIssuer::with_secret(
        TEST_ISSUER_SECRET.to_vec(),
    ));
    let service = EnrollmentService {
        token_issuer,
        svid_issuer: Arc::new(SvidIssuer::new_self_signed_ca(
            "Parent Ownership Allow Regression CA",
        )),
        aws_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::AwsIidVerifier::new()),
        gcp_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        azure_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        oci_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        k8s_token_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        nomad_workload_verifier: Arc::new(
            ah_rest_server::enrollment::iid::GenericIidVerifier::new(),
        ),
        db: Arc::clone(&state.db),
        trust_domain: "ah.local".to_string(),
        svid_lifetime_secs: None,
    };
    state.enrollment_service = Some(service);

    let presence = Arc::new(ExecutorPresenceRegistry::new(
        PresenceConfig::tight_for_tests(),
    ));
    state.executor_presence = presence.clone();
    let launcher = StubVmSessionLauncher::new(presence);
    state.vm_session_launcher = launcher.clone();

    let req = ah_rest_server::handlers::vm_sessions::VmSessionLaunchRequest {
        vm_orchestrator: "qemu".to_string(),
        vm_name: "parent-ownership-allowed-vm".to_string(),
        allow_kvm: None,
        base_image: None,
        starting_point_selection: None,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        agent: "claude".to_string(),
        prompt: Some("same-tenant child session".to_string()),
        task_label: None,
        task_id: None,
        parent_session_id: Some(parent_session_id.clone()),
        cwd: None,
        model: None,
        acp_agent_cmd: None,
        fs_snapshots: None,
        server_url: "https://127.0.0.1:9443".to_string(),
        owner_rest_base_url: None,
        fleet_url: None,
        server_ca_pin_sha256: String::new(),
        org_id: None,
        project_id: Some("attacker-project".to_string()),
        enrollment_timeout_ms: Some(1_000),
        credential_files: Vec::new(),
        credential_env: Vec::new(),
        runtime_env: std::collections::BTreeMap::new(),
        output_files: Vec::new(),
    };

    let response = launch(
        Extension(parent_ownership_attacker_ctx()),
        Extension(TeamContext::new(parent_ownership_attacker_ctx(), None)),
        State(state.clone()),
        Json(req),
    )
    .await;

    assert_eq!(
        response.status(),
        axum::http::StatusCode::OK,
        "same-tenant parent_session_id must be allowed through the launch path. log={} ({} bytes)",
        log.path().display(),
        log.size()
    );
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("read launch response body");
    let payload: Value = serde_json::from_slice(&body).expect("launch body is JSON");
    log.record(format!("launch response: {payload:?}"));
    assert_eq!(
        payload["status"].as_str(),
        Some("error"),
        "stub launcher should enroll, then fail only at the expected missing-QUIC dispatch leg"
    );
    assert_eq!(
        payload["detail"].as_str(),
        Some(SC7_NO_QUIC_DETAIL),
        "same-tenant parent launch must pass ownership verification and reach dispatch"
    );

    let calls = launcher.recorded_calls().await;
    assert_eq!(
        calls.len(),
        1,
        "same-tenant parent launch must reach the VM launcher; got {calls:?}"
    );
    assert_eq!(
        calls[0].0, "parent-ownership-allowed-vm",
        "launcher must be called for the requested VM"
    );

    let parent_after = session_store
        .get_session(&parent_session_id)
        .await
        .expect("get parent session")
        .expect("parent session must still exist");
    assert_eq!(
        parent_after.session.org_id.as_deref(),
        Some(PARENT_OWNERSHIP_ATTACKER_TENANT),
        "parent session ownership must remain bound to the authenticated tenant"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn launch_allows_single_user_parent_backed_by_empty_recordings_index() {
    let mut log = TestLog::new("parent-session-empty-recordings-index");
    log.record(
        "single-user parent_session_id may be a registered daemon recording before first event",
    );

    let recordings = tempfile::tempdir().expect("recordings tempdir");
    let parent_session_id = format!("recording-parent-empty-{}", Uuid::new_v4());
    let config = ServerConfig {
        deployment_mode: DeploymentMode::SingleUser,
        recordings_dir: Some(recordings.path().to_path_buf()),
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config).await.expect("mock deps");
    let mut state = deps.into_state();
    state.session_store =
        Arc::new(ah_rest_server::models::InMemorySessionStore::new()) as Arc<dyn SessionStore>;

    let events_path =
        ah_rest_server::ahr_events::events_ahr_path(recordings.path(), &parent_session_id);
    let recording_index = RecordingsIndexStore::new(state.db.pool())
        .ensure_row(&parent_session_id, &events_path.to_string_lossy())
        .await
        .expect("seed empty recordings_index row");
    log.record(format!("recordings_index row: {recording_index:?}"));
    assert_eq!(
        recording_index.acknowledged_seq, 0,
        "regression must model a recorder registered before any events"
    );
    assert!(
        !events_path.exists(),
        "regression must not be backed by an events.ahr file with events"
    );

    let token_issuer = Arc::new(BootstrapTokenIssuer::with_secret(
        TEST_ISSUER_SECRET.to_vec(),
    ));
    let service = EnrollmentService {
        token_issuer,
        svid_issuer: Arc::new(SvidIssuer::new_self_signed_ca(
            "Parent Empty Recording Index Regression CA",
        )),
        aws_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::AwsIidVerifier::new()),
        gcp_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        azure_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        oci_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        k8s_token_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        nomad_workload_verifier: Arc::new(
            ah_rest_server::enrollment::iid::GenericIidVerifier::new(),
        ),
        db: Arc::clone(&state.db),
        trust_domain: "ah.local".to_string(),
        svid_lifetime_secs: None,
    };
    state.enrollment_service = Some(service);

    let presence = Arc::new(ExecutorPresenceRegistry::new(
        PresenceConfig::tight_for_tests(),
    ));
    state.executor_presence = presence.clone();
    let launcher = StubVmSessionLauncher::new(presence);
    state.vm_session_launcher = launcher.clone();

    let req = ah_rest_server::handlers::vm_sessions::VmSessionLaunchRequest {
        vm_orchestrator: "qemu".to_string(),
        vm_name: "parent-empty-recordings-index-vm".to_string(),
        allow_kvm: None,
        base_image: None,
        starting_point_selection: None,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        agent: "claude".to_string(),
        prompt: Some("single-user child session before parent event".to_string()),
        task_label: None,
        task_id: None,
        parent_session_id: Some(parent_session_id.clone()),
        cwd: None,
        model: None,
        acp_agent_cmd: None,
        fs_snapshots: None,
        server_url: "https://127.0.0.1:9443".to_string(),
        owner_rest_base_url: None,
        fleet_url: None,
        server_ca_pin_sha256: String::new(),
        org_id: None,
        project_id: None,
        enrollment_timeout_ms: Some(1_000),
        credential_files: Vec::new(),
        credential_env: Vec::new(),
        runtime_env: std::collections::BTreeMap::new(),
        output_files: Vec::new(),
    };

    let response = launch(
        Extension(TenantContext::default()),
        Extension(TeamContext::new(TenantContext::default(), None)),
        State(state.clone()),
        Json(req),
    )
    .await;

    assert_eq!(
        response.status(),
        axum::http::StatusCode::OK,
        "single-user VM launch must accept parent_session_id registered in recordings_index before events. log={} ({} bytes)",
        log.path().display(),
        log.size()
    );
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("read launch response body");
    let payload: Value = serde_json::from_slice(&body).expect("launch body is JSON");
    log.record(format!("launch response: {payload:?}"));
    assert_eq!(
        payload["status"].as_str(),
        Some("error"),
        "stub launcher should reach dispatch and then fail only at the expected missing-QUIC leg"
    );
    assert_eq!(
        payload["detail"].as_str(),
        Some(SC7_NO_QUIC_DETAIL),
        "empty recordings_index parent launch must pass ownership verification and reach dispatch"
    );

    let calls = launcher.recorded_calls().await;
    assert_eq!(
        calls.len(),
        1,
        "empty recordings_index parent launch must reach the VM launcher"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn launch_allows_single_user_recording_parent_when_bootstrap_tenant_is_legacy_string() {
    let mut log = TestLog::new("parent-session-legacy-bootstrap-tenant");
    log.record(
        "single-user parent ownership must use the authenticated tenant, not the VM bootstrap tenant",
    );

    let recordings = tempfile::tempdir().expect("recordings tempdir");
    let parent_session_id = format!("recording-parent-legacy-tenant-{}", Uuid::new_v4());
    let config = ServerConfig {
        deployment_mode: DeploymentMode::SingleUser,
        recordings_dir: Some(recordings.path().to_path_buf()),
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config).await.expect("mock deps");
    let mut state = deps.into_state();
    state.session_store =
        Arc::new(ah_rest_server::models::InMemorySessionStore::new()) as Arc<dyn SessionStore>;

    let events_path =
        ah_rest_server::ahr_events::events_ahr_path(recordings.path(), &parent_session_id);
    let recording_index = RecordingsIndexStore::new(state.db.pool())
        .ensure_row(&parent_session_id, &events_path.to_string_lossy())
        .await
        .expect("seed empty recordings_index row");
    log.record(format!("recordings_index row: {recording_index:?}"));
    assert_eq!(
        recording_index.acknowledged_seq, 0,
        "regression must model the review recorder before its first materialized event"
    );
    assert!(
        !events_path.exists(),
        "regression must rely on recordings_index material, not decoded AHR events"
    );

    let token_issuer = Arc::new(BootstrapTokenIssuer::with_secret(
        TEST_ISSUER_SECRET.to_vec(),
    ));
    let service = EnrollmentService {
        token_issuer,
        svid_issuer: Arc::new(SvidIssuer::new_self_signed_ca(
            "Legacy Bootstrap Tenant Parent Regression CA",
        )),
        aws_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::AwsIidVerifier::new()),
        gcp_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        azure_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        oci_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        k8s_token_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        nomad_workload_verifier: Arc::new(
            ah_rest_server::enrollment::iid::GenericIidVerifier::new(),
        ),
        db: Arc::clone(&state.db),
        trust_domain: "ah.local".to_string(),
        svid_lifetime_secs: None,
    };
    state.enrollment_service = Some(service);

    let presence = Arc::new(ExecutorPresenceRegistry::new(
        PresenceConfig::tight_for_tests(),
    ));
    state.executor_presence = presence.clone();
    let launcher = StubVmSessionLauncher::new(presence);
    state.vm_session_launcher = launcher.clone();

    let req = ah_rest_server::handlers::vm_sessions::VmSessionLaunchRequest {
        vm_orchestrator: "qemu".to_string(),
        vm_name: "parent-legacy-bootstrap-tenant-vm".to_string(),
        allow_kvm: None,
        base_image: None,
        starting_point_selection: None,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        agent: "claude".to_string(),
        prompt: Some("single-user child session with legacy bootstrap tenant".to_string()),
        task_label: None,
        task_id: None,
        parent_session_id: Some(parent_session_id.clone()),
        cwd: None,
        model: None,
        acp_agent_cmd: None,
        fs_snapshots: None,
        server_url: "https://127.0.0.1:9443".to_string(),
        owner_rest_base_url: None,
        fleet_url: None,
        server_ca_pin_sha256: String::new(),
        org_id: Some("ah-local".to_string()),
        project_id: None,
        enrollment_timeout_ms: Some(1_000),
        credential_files: Vec::new(),
        credential_env: Vec::new(),
        runtime_env: std::collections::BTreeMap::new(),
        output_files: Vec::new(),
    };

    let response = launch(
        Extension(TenantContext::default()),
        Extension(TeamContext::new(TenantContext::default(), None)),
        State(state.clone()),
        Json(req),
    )
    .await;

    assert_eq!(
        response.status(),
        axum::http::StatusCode::OK,
        "single-user VM launch must accept recording-backed parent_session_id even when the bootstrap tenant is a legacy string. log={} ({} bytes)",
        log.path().display(),
        log.size()
    );
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("read launch response body");
    let payload: Value = serde_json::from_slice(&body).expect("launch body is JSON");
    log.record(format!("launch response: {payload:?}"));
    assert_eq!(
        payload["status"].as_str(),
        Some("error"),
        "stub launcher should reach dispatch and then fail only at the expected missing-QUIC leg"
    );
    assert_eq!(
        payload["detail"].as_str(),
        Some(SC7_NO_QUIC_DETAIL),
        "legacy bootstrap tenant must not make parent ownership fall through to 403"
    );

    let calls = launcher.recorded_calls().await;
    assert_eq!(
        calls.len(),
        1,
        "legacy bootstrap tenant parent launch must reach the VM launcher"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn launch_waits_for_single_user_parent_recordings_index_inserted_after_ownership_lookup() {
    let mut log = TestLog::new("parent-session-delayed-recordings-index");
    log.record("single-user launch should wait briefly for the recorder index row");

    let recordings = tempfile::tempdir().expect("recordings tempdir");
    let parent_session_id = format!("recording-parent-delayed-{}", Uuid::new_v4());
    let config = ServerConfig {
        deployment_mode: DeploymentMode::SingleUser,
        recordings_dir: Some(recordings.path().to_path_buf()),
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config).await.expect("mock deps");
    let mut state = deps.into_state();
    let session_store = Arc::new(ParentLookupNotifyingSessionStore::new(
        parent_session_id.clone(),
    ));
    state.session_store = session_store.clone() as Arc<dyn SessionStore>;

    let token_issuer = Arc::new(BootstrapTokenIssuer::with_secret(
        TEST_ISSUER_SECRET.to_vec(),
    ));
    let service = EnrollmentService {
        token_issuer,
        svid_issuer: Arc::new(SvidIssuer::new_self_signed_ca(
            "Delayed Parent Recording Index Regression CA",
        )),
        aws_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::AwsIidVerifier::new()),
        gcp_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        azure_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        oci_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        k8s_token_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        nomad_workload_verifier: Arc::new(
            ah_rest_server::enrollment::iid::GenericIidVerifier::new(),
        ),
        db: Arc::clone(&state.db),
        trust_domain: "ah.local".to_string(),
        svid_lifetime_secs: None,
    };
    state.enrollment_service = Some(service);

    let presence = Arc::new(ExecutorPresenceRegistry::new(
        PresenceConfig::tight_for_tests(),
    ));
    state.executor_presence = presence.clone();
    let launcher = StubVmSessionLauncher::new(presence);
    state.vm_session_launcher = launcher.clone();

    let events_path =
        ah_rest_server::ahr_events::events_ahr_path(recordings.path(), &parent_session_id);
    let index_store = RecordingsIndexStore::new(state.db.pool());
    assert!(
        index_store
            .get(&parent_session_id)
            .await
            .expect("look up initial recordings_index row")
            .is_none(),
        "regression must start before the parent recording has registered its index row"
    );

    let req = ah_rest_server::handlers::vm_sessions::VmSessionLaunchRequest {
        vm_orchestrator: "qemu".to_string(),
        vm_name: "parent-delayed-recordings-index-vm".to_string(),
        allow_kvm: None,
        base_image: None,
        starting_point_selection: None,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        agent: "claude".to_string(),
        prompt: Some("single-user child session after delayed parent registration".to_string()),
        task_label: None,
        task_id: None,
        parent_session_id: Some(parent_session_id.clone()),
        cwd: None,
        model: None,
        acp_agent_cmd: None,
        fs_snapshots: None,
        server_url: "https://127.0.0.1:9443".to_string(),
        owner_rest_base_url: None,
        fleet_url: None,
        server_ca_pin_sha256: String::new(),
        org_id: None,
        project_id: None,
        enrollment_timeout_ms: Some(1_000),
        credential_files: Vec::new(),
        credential_env: Vec::new(),
        runtime_env: std::collections::BTreeMap::new(),
        output_files: Vec::new(),
    };

    let state_for_launch = state.clone();
    let launch_join = tokio::spawn(async move {
        launch(
            Extension(TenantContext::default()),
            Extension(TeamContext::new(TenantContext::default(), None)),
            State(state_for_launch),
            Json(req),
        )
        .await
    });

    tokio::time::timeout(
        Duration::from_secs(5),
        session_store.wait_for_parent_lookup(),
    )
    .await
    .expect("launch must begin parent ownership verification");

    let recording_index = index_store
        .ensure_row(&parent_session_id, &events_path.to_string_lossy())
        .await
        .expect("insert delayed recordings_index row");
    log.record(format!("delayed recordings_index row: {recording_index:?}"));
    assert_eq!(
        recording_index.acknowledged_seq, 0,
        "delayed registration should model a parent recorder before its first event"
    );

    let response = tokio::time::timeout(Duration::from_secs(5), launch_join)
        .await
        .expect("launch must complete after delayed recordings_index registration")
        .expect("launch future must not panic");

    assert_eq!(
        response.status(),
        axum::http::StatusCode::OK,
        "single-user VM launch must accept delayed recordings_index parent registration. log={} ({} bytes)",
        log.path().display(),
        log.size()
    );
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("read launch response body");
    let payload: Value = serde_json::from_slice(&body).expect("launch body is JSON");
    log.record(format!("launch response: {payload:?}"));
    assert_eq!(
        payload["status"].as_str(),
        Some("error"),
        "stub launcher should reach dispatch and then fail only at the expected missing-QUIC leg"
    );
    assert_eq!(
        payload["detail"].as_str(),
        Some(SC7_NO_QUIC_DETAIL),
        "delayed recordings_index parent launch must pass ownership verification and reach dispatch"
    );

    let calls = launcher.recorded_calls().await;
    assert_eq!(
        calls.len(),
        1,
        "delayed recordings_index parent launch must reach the VM launcher"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn launch_rejects_single_user_parent_backed_by_out_of_root_recordings_index() {
    let mut log = TestLog::new("parent-session-recordings-index-out-of-root");
    log.record("single-user recordings_index parent must stay under configured recordings root");

    let recordings = tempfile::tempdir().expect("recordings tempdir");
    let outside_recordings = tempfile::tempdir().expect("outside recordings tempdir");
    let parent_session_id = format!("recording-parent-outside-{}", Uuid::new_v4());
    let config = ServerConfig {
        deployment_mode: DeploymentMode::SingleUser,
        recordings_dir: Some(recordings.path().to_path_buf()),
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config).await.expect("mock deps");
    let mut state = deps.into_state();
    state.session_store =
        Arc::new(ah_rest_server::models::InMemorySessionStore::new()) as Arc<dyn SessionStore>;

    let expected_events_path =
        ah_rest_server::ahr_events::events_ahr_path(recordings.path(), &parent_session_id);
    let outside_events_path =
        ah_rest_server::ahr_events::events_ahr_path(outside_recordings.path(), &parent_session_id);
    let recording_index = RecordingsIndexStore::new(state.db.pool())
        .ensure_row(&parent_session_id, &outside_events_path.to_string_lossy())
        .await
        .expect("seed out-of-root recordings_index row");
    log.record(format!("recordings_index row: {recording_index:?}"));
    assert_eq!(
        recording_index.events_ahr_path,
        outside_events_path.to_string_lossy(),
        "regression must model an indexed path outside the configured recordings root"
    );
    assert!(
        !expected_events_path.exists(),
        "configured-root events.ahr must be absent so only the out-of-root index row could authorize the parent"
    );

    let token_issuer = Arc::new(BootstrapTokenIssuer::with_secret(
        TEST_ISSUER_SECRET.to_vec(),
    ));
    let service = EnrollmentService {
        token_issuer,
        svid_issuer: Arc::new(SvidIssuer::new_self_signed_ca(
            "Parent Recording Index Path Boundary CA",
        )),
        aws_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::AwsIidVerifier::new()),
        gcp_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        azure_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        oci_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        k8s_token_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        nomad_workload_verifier: Arc::new(
            ah_rest_server::enrollment::iid::GenericIidVerifier::new(),
        ),
        db: Arc::clone(&state.db),
        trust_domain: "ah.local".to_string(),
        svid_lifetime_secs: None,
    };
    state.enrollment_service = Some(service);

    let presence = Arc::new(ExecutorPresenceRegistry::new(
        PresenceConfig::tight_for_tests(),
    ));
    state.executor_presence = presence.clone();
    let launcher = StubVmSessionLauncher::new(presence);
    state.vm_session_launcher = launcher.clone();

    let req = ah_rest_server::handlers::vm_sessions::VmSessionLaunchRequest {
        vm_orchestrator: "qemu".to_string(),
        vm_name: "parent-recordings-index-out-of-root-vm".to_string(),
        allow_kvm: None,
        base_image: None,
        starting_point_selection: None,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        agent: "claude".to_string(),
        prompt: Some("single-user launch must reject out-of-root recording index".to_string()),
        task_label: None,
        task_id: None,
        parent_session_id: Some(parent_session_id.clone()),
        cwd: None,
        model: None,
        acp_agent_cmd: None,
        fs_snapshots: None,
        server_url: "https://127.0.0.1:9443".to_string(),
        owner_rest_base_url: None,
        fleet_url: None,
        server_ca_pin_sha256: String::new(),
        org_id: None,
        project_id: None,
        enrollment_timeout_ms: Some(1_000),
        credential_files: Vec::new(),
        credential_env: Vec::new(),
        runtime_env: std::collections::BTreeMap::new(),
        output_files: Vec::new(),
    };

    let response = launch(
        Extension(TenantContext::default()),
        Extension(TeamContext::new(TenantContext::default(), None)),
        State(state.clone()),
        Json(req),
    )
    .await;

    assert_eq!(
        response.status(),
        axum::http::StatusCode::FORBIDDEN,
        "single-user VM launch must reject out-of-root recordings_index parents. log={} ({} bytes)",
        log.path().display(),
        log.size()
    );
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("read forbidden body");
    let payload: VmSessionErrorBody =
        serde_json::from_slice(&body).expect("forbidden body parses as VmSessionErrorBody");
    log.record(format!("rejection envelope: {payload:?}"));
    assert_eq!(
        payload.error, "parent_session_forbidden",
        "rejection must surface the parent_session_forbidden error code"
    );
    assert!(
        launcher.recorded_calls().await.is_empty(),
        "launcher must not be invoked for an out-of-root recordings_index parent"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn launch_rejects_recordings_index_parent_in_multi_tenant() {
    let mut log = TestLog::new("parent-session-recordings-index-multitenant");
    log.record("recordings_index must not authorize parent_session_id in multi-tenant mode");

    let recordings = tempfile::tempdir().expect("recordings tempdir");
    let parent_session_id = format!("recording-parent-mt-{}", Uuid::new_v4());
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        recordings_dir: Some(recordings.path().to_path_buf()),
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config).await.expect("mock deps");
    let mut state = deps.into_state();
    state.session_store =
        Arc::new(ah_rest_server::models::InMemorySessionStore::new()) as Arc<dyn SessionStore>;

    let events_path =
        ah_rest_server::ahr_events::events_ahr_path(recordings.path(), &parent_session_id);
    let recording_index = RecordingsIndexStore::new(state.db.pool())
        .ensure_row(&parent_session_id, &events_path.to_string_lossy())
        .await
        .expect("seed empty recordings_index row");
    log.record(format!("recordings_index row: {recording_index:?}"));

    let token_issuer = Arc::new(BootstrapTokenIssuer::with_secret(
        TEST_ISSUER_SECRET.to_vec(),
    ));
    let service = EnrollmentService {
        token_issuer,
        svid_issuer: Arc::new(SvidIssuer::new_self_signed_ca(
            "Parent Recording Index Tenant Isolation CA",
        )),
        aws_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::AwsIidVerifier::new()),
        gcp_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        azure_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        oci_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        k8s_token_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        nomad_workload_verifier: Arc::new(
            ah_rest_server::enrollment::iid::GenericIidVerifier::new(),
        ),
        db: Arc::clone(&state.db),
        trust_domain: "ah.local".to_string(),
        svid_lifetime_secs: None,
    };
    state.enrollment_service = Some(service);

    let presence = Arc::new(ExecutorPresenceRegistry::new(
        PresenceConfig::tight_for_tests(),
    ));
    state.executor_presence = presence.clone();
    let launcher = StubVmSessionLauncher::new(presence);
    state.vm_session_launcher = launcher.clone();

    let req = ah_rest_server::handlers::vm_sessions::VmSessionLaunchRequest {
        vm_orchestrator: "qemu".to_string(),
        vm_name: "parent-recordings-index-multitenant-vm".to_string(),
        allow_kvm: None,
        base_image: None,
        starting_point_selection: None,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        agent: "claude".to_string(),
        prompt: Some("multi-tenant launch must reject unscoped recording index".to_string()),
        task_label: None,
        task_id: None,
        parent_session_id: Some(parent_session_id.clone()),
        cwd: None,
        model: None,
        acp_agent_cmd: None,
        fs_snapshots: None,
        server_url: "https://127.0.0.1:9443".to_string(),
        owner_rest_base_url: None,
        fleet_url: None,
        server_ca_pin_sha256: String::new(),
        org_id: None,
        project_id: Some("attacker-project".to_string()),
        enrollment_timeout_ms: Some(1_000),
        credential_files: Vec::new(),
        credential_env: Vec::new(),
        runtime_env: std::collections::BTreeMap::new(),
        output_files: Vec::new(),
    };

    let response = launch(
        Extension(parent_ownership_attacker_ctx()),
        Extension(TeamContext::new(parent_ownership_attacker_ctx(), None)),
        State(state.clone()),
        Json(req),
    )
    .await;

    assert_eq!(
        response.status(),
        axum::http::StatusCode::FORBIDDEN,
        "multi-tenant launch must not accept an unscoped recordings_index parent. log={} ({} bytes)",
        log.path().display(),
        log.size()
    );
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("read forbidden body");
    let payload: VmSessionErrorBody =
        serde_json::from_slice(&body).expect("forbidden body parses as VmSessionErrorBody");
    log.record(format!("rejection envelope: {payload:?}"));
    assert_eq!(
        payload.error, "parent_session_forbidden",
        "rejection must surface the parent_session_forbidden error code"
    );
    assert!(
        launcher.recorded_calls().await.is_empty(),
        "launcher must not be invoked for a rejected multi-tenant recordings_index parent"
    );
    assert!(
        state.active_vm_session_launches.lock().await.is_empty(),
        "active-launch map must remain empty after a 403 rejection"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn launch_allows_single_user_parent_backed_only_by_recording_events() {
    let mut log = TestLog::new("parent-session-legacy-recording");
    log.record("single-user parent_session_id may be a daemon recording session without DB row");

    let recordings = tempfile::tempdir().expect("recordings tempdir");
    let parent_session_id = format!("recording-parent-{}", Uuid::new_v4());
    let registry =
        AhrEventWriterRegistry::new(recordings.path().to_path_buf(), EventStoragePolicy::AhrOnly);
    registry
        .write_event(
            &parent_session_id,
            &ah_rest_api_contract::SessionEvent::status(
                ContractSessionStatus::Running,
                1_782_572_538_000,
            ),
            0,
        )
        .expect("write parent recording event");
    registry.finalize_session(&parent_session_id);

    let config = ServerConfig {
        deployment_mode: DeploymentMode::SingleUser,
        recordings_dir: Some(recordings.path().to_path_buf()),
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config).await.expect("mock deps");
    let mut state = deps.into_state();
    state.session_store =
        Arc::new(ah_rest_server::models::InMemorySessionStore::new()) as Arc<dyn SessionStore>;

    let token_issuer = Arc::new(BootstrapTokenIssuer::with_secret(
        TEST_ISSUER_SECRET.to_vec(),
    ));
    let service = EnrollmentService {
        token_issuer,
        svid_issuer: Arc::new(SvidIssuer::new_self_signed_ca(
            "Parent Legacy Recording Regression CA",
        )),
        aws_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::AwsIidVerifier::new()),
        gcp_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        azure_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        oci_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        k8s_token_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        nomad_workload_verifier: Arc::new(
            ah_rest_server::enrollment::iid::GenericIidVerifier::new(),
        ),
        db: Arc::clone(&state.db),
        trust_domain: "ah.local".to_string(),
        svid_lifetime_secs: None,
    };
    state.enrollment_service = Some(service);

    let presence = Arc::new(ExecutorPresenceRegistry::new(
        PresenceConfig::tight_for_tests(),
    ));
    state.executor_presence = presence.clone();
    let launcher = StubVmSessionLauncher::new(presence);
    state.vm_session_launcher = launcher.clone();

    let req = ah_rest_server::handlers::vm_sessions::VmSessionLaunchRequest {
        vm_orchestrator: "qemu".to_string(),
        vm_name: "parent-legacy-recording-vm".to_string(),
        allow_kvm: None,
        base_image: None,
        starting_point_selection: None,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        agent: "claude".to_string(),
        prompt: Some("single-user child session".to_string()),
        task_label: None,
        task_id: None,
        parent_session_id: Some(parent_session_id.clone()),
        cwd: None,
        model: None,
        acp_agent_cmd: None,
        fs_snapshots: None,
        server_url: "https://127.0.0.1:9443".to_string(),
        owner_rest_base_url: None,
        fleet_url: None,
        server_ca_pin_sha256: String::new(),
        org_id: None,
        project_id: None,
        enrollment_timeout_ms: Some(1_000),
        credential_files: Vec::new(),
        credential_env: Vec::new(),
        runtime_env: std::collections::BTreeMap::new(),
        output_files: Vec::new(),
    };

    let response = launch(
        Extension(TenantContext::default()),
        Extension(TeamContext::new(TenantContext::default(), None)),
        State(state.clone()),
        Json(req),
    )
    .await;

    assert_eq!(
        response.status(),
        axum::http::StatusCode::OK,
        "single-user VM launch must accept parent_session_id backed by AHR recording material. log={} ({} bytes)",
        log.path().display(),
        log.size()
    );
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("read launch response body");
    let payload: Value = serde_json::from_slice(&body).expect("launch body is JSON");
    log.record(format!("launch response: {payload:?}"));
    assert_eq!(
        payload["status"].as_str(),
        Some("error"),
        "stub launcher should reach dispatch and then fail only at the expected missing-QUIC leg"
    );
    assert_eq!(
        payload["detail"].as_str(),
        Some(SC7_NO_QUIC_DETAIL),
        "legacy recording parent launch must pass ownership verification and reach dispatch"
    );

    let calls = launcher.recorded_calls().await;
    assert_eq!(
        calls.len(),
        1,
        "legacy recording parent launch must reach the VM launcher"
    );
}

// ===========================================================================
// K2a: the session's instance lease is recorded before its token is minted
// ===========================================================================

/// Durable-Execution-State-and-HA §2 I1 and Executor-Enrollment §3.1.1: a
/// launcher that keeps a `session_instance` lease records its intent
/// **before** the bootstrap token is minted, and the token, then the SVID the
/// VM redeems with it (`issued_svids.lease_id`), name that lease.
#[tokio::test(flavor = "multi_thread")]
async fn rest_endpoint_names_the_reserved_instance_lease_in_the_token_and_the_svid() {
    let mut log = TestLog::new("k2a-reserved-instance-lease");
    let harness = spawn_server(Duration::from_millis(50)).await;
    harness.launcher.set_instance_lease(Some(Ok(()))).await;

    let vm_name = format!("k2a-lease-vm-{}", Uuid::new_v4().simple());
    let body = json!({
        "vm_orchestrator": "tart",
        "vm_name": vm_name,
        "agent": "claude",
        "server_url": "https://127.0.0.1:9443",
        "server_ca_pin_sha256": "0123456789abcdef",
        "enrollment_timeout_ms": 5_000,
    });
    let client = Client::new();
    let response = client
        .post(format!("{}/api/v1/vm-sessions/launch", harness.base_url))
        .json(&body)
        .send()
        .await
        .expect("post launch");
    assert_eq!(response.status(), 200, "the launch is answered");
    let payload: Value = response.json().await.expect("json");
    log.record(format!("launch response: {payload}"));
    let session_id = payload["session_id"].as_str().expect("session_id").to_string();
    let jti = payload["bootstrap_jti"].as_str().expect("bootstrap_jti").to_string();
    let lease_id = format!("lease-{jti}");

    // The lease was reserved once, for this launch, while the launch still
    // had no token: the intent precedes the mint.
    let reservations = harness.launcher.recorded_reservation_calls().await;
    log.record(format!("reservations: {reservations:?}"));
    assert_eq!(
        reservations,
        vec![(jti.clone(), String::new())],
        "the lease must be reserved exactly once, before the token exists. log={}",
        log.path().display()
    );

    // The token the launcher booted the VM with names the lease.
    let launches = harness.launcher.recorded_launch_calls().await;
    assert_eq!(launches.len(), 1, "the launcher booted the VM once");
    let token = launches[0].bootstrap_jwt.clone();
    let claims = harness.issuer.validate(&token).expect("the live issuer's token");
    // K2b (Executor-Enrollment §3.1.1, D5): the session's hard deadline is
    // its launch plus the maximum session lifetime (24 hours by default). The
    // launcher is handed the session and the same deadline, which it records
    // on the lease, and the token carries it.
    let deadline = claims.session_deadline.expect("the token names the session's deadline");
    let expected = chrono::Utc::now().timestamp()
        + i64::try_from(ah_local_db::DEFAULT_MAX_SESSION_LIFETIME_SECS).expect("fits");
    assert!(
        (expected - 120..=expected).contains(&deadline),
        "deadline {deadline} is not the launch plus 24 h ({expected}). log={}",
        log.path().display()
    );
    assert_eq!(launches[0].session_id.as_deref(), Some(session_id.as_str()));
    assert_eq!(launches[0].session_deadline_unix, Some(deadline));
    assert_eq!(
        claims.session_scope().expect("a known scope"),
        Some(ah_local_db::SvidSessionScope {
            session_id: session_id.clone(),
            lease_id: Some(lease_id.clone()),
            deadline: Some(deadline),
        }),
        "the per-session VM's token must name its session and its instance lease"
    );

    // The VM redeems it: the issuance records the lease.
    let enrolled = client
        .post(format!("{}/api/v1/executors/enroll", harness.base_url))
        .json(&json!({
            "method": "jwt_token",
            "proof": { "token": token },
            "vm_id": vm_name,
        }))
        .send()
        .await
        .expect("post enroll");
    let status = enrolled.status();
    let enrolled_body = enrolled.text().await.unwrap_or_default();
    log.record(format!("enroll {status}: {enrolled_body}"));
    assert_eq!(status, 200, "the VM redeems its token: {enrolled_body}");
    let issued = ah_local_db::IssuedSvidStore::new(harness.db.pool())
        .latest_active_for_vm(&vm_name)
        .await
        .expect("read the issuance")
        .expect("the VM's SVID is recorded");
    assert!(
        issued.expires_at <= deadline,
        "the SVID ends no later than its session"
    );
    assert_eq!(
        issued.session,
        Some(ah_local_db::SvidSessionScope {
            session_id,
            lease_id: Some(lease_id),
            deadline: Some(deadline),
        }),
        "issued_svids must bind the per-session VM's SVID to its instance lease"
    );

    harness.handle.abort();
}

/// A launch whose instance lease cannot be recorded mints no token and boots
/// nothing (Durable-Execution-State-and-HA §2 I1).
#[tokio::test(flavor = "multi_thread")]
async fn rest_endpoint_boots_nothing_when_the_instance_lease_cannot_be_recorded() {
    let harness = spawn_server(Duration::from_millis(0)).await;
    harness
        .launcher
        .set_instance_lease(Some(Err("injected lease store outage".to_string())))
        .await;

    let response = Client::new()
        .post(format!("{}/api/v1/vm-sessions/launch", harness.base_url))
        .json(&json!({
            "vm_orchestrator": "tart",
            "vm_name": "k2a-lease-refused",
            "agent": "claude",
            "server_url": "https://127.0.0.1:9443",
            "server_ca_pin_sha256": "0123456789abcdef",
            "enrollment_timeout_ms": 1_000,
        }))
        .send()
        .await
        .expect("post launch");
    assert_eq!(response.status(), 503, "no lease intent, no launch");
    let payload: Value = response.json().await.expect("json");
    assert_eq!(
        payload["error"].as_str(),
        Some("lease_intent_failed"),
        "{payload}"
    );
    assert!(
        harness.launcher.recorded_launch_calls().await.is_empty(),
        "nothing may boot without its lease"
    );

    harness.handle.abort();
}
