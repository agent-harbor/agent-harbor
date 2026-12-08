// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Multi-Participant-Sessions **WS3** — real privileged attribution on the
//! `POST /api/v1/sessions/{id}/input` delivery surface, re-sourced onto dev's
//! **cryptographic principal** identity plane (the validated Bearer-JWT
//! [`RequestPrincipal`] + the header-free
//! [`ah_rest_server::grantee_resolver::GranteeResolver`]).
//!
//! The privilege gate and the caller's attribution identity derive **only** from
//! the JWT principal — never from any `x-ah-*` header. The handler signature no
//! longer even accepts a `HeaderMap`, so a client cannot self-certify authority:
//!
//! * a caller whose resolved org-context authority is **authenticated and holds
//!   `task.steer`** for the session's project is the privileged Manager /
//!   channel-bridge surface — it may assert `kind: channel/manager/agent` on
//!   behalf of *another* identity;
//! * an authenticated caller **without** `task.steer` stays non-privileged and
//!   may only speak as itself — asserting someone else's identity, or a
//!   non-owner kind, is rejected (403), fail-closed;
//! * a request carrying **no** cryptographic principal on a real tenant is
//!   non-privileged even if the installed resolver *would* return a privileged
//!   authority — proving the gate is JWT-sourced, not resolver-alone.
//!
//! @tag session-sharing multi-participant org-context rbac ws3

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{TenantContext, TenantId};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, PromptFrom, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionDeliveryReconciliationOutcome, SessionDeliveryReconciliationRequest, SessionEvent,
    SessionLogLevel, SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::auth::Claims;
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::error::ServerError;
use ah_rest_server::grantee_resolver::StubGranteeResolver;
use ah_rest_server::handlers::running_agent::{RunningAgentInputRequest, post_input};
use ah_rest_server::handlers::sessions::reconcile_session_delivery;
use ah_rest_server::middleware::tenant::RequestPrincipal;
use ah_rest_server::models::SessionStore;
use ah_rest_server::state::AppState;
use ah_running_agent::AgentInput;
use async_trait::async_trait;
use axum::extract::{Path, State};
use axum::{Extension, Json};

struct FailureLog(std::path::PathBuf);

impl FailureLog {
    fn new(name: &str) -> Self {
        use std::io::Write as _;

        let directory =
            std::path::PathBuf::from("target/test-logs/ah-rest-server/session-reconciliation");
        std::fs::create_dir_all(&directory).expect("create reconciliation test log directory");
        let path = directory.join(format!(
            "{name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let mut file = std::fs::File::create(&path).expect("create reconciliation test log");
        writeln!(file, "test={name}").expect("initialize reconciliation test log");
        Self(path)
    }

    fn record(&self, message: impl std::fmt::Display) {
        use std::io::Write as _;

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.0)
            .expect("open reconciliation test log");
        writeln!(file, "{message}").expect("append reconciliation test log");
    }
}

impl Drop for FailureLog {
    fn drop(&mut self) {
        use std::io::Write as _;

        if std::thread::panicking() {
            let size = std::fs::metadata(&self.0).map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.0.display()
            );
        }
    }
}

#[derive(Default)]
struct RecordingController {
    injected: Mutex<HashMap<String, Vec<String>>>,
}

impl RecordingController {
    fn injected_for(&self, session_id: &str) -> Vec<String> {
        self.injected.lock().unwrap().get(session_id).cloned().unwrap_or_default()
    }
}

#[async_trait]
impl TaskController for RecordingController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }
    async fn resume_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }
    async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
        true
    }
    async fn send_prompt(
        &self,
        session_id: &str,
        message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        self.injected
            .lock()
            .unwrap()
            .entry(session_id.to_string())
            .or_default()
            .push(message.to_string());
        Ok(())
    }
}

fn make_task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "initial".into(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("sonnet".into()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        manager: None,
        extensions: None,
        labels: HashMap::new(),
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

/// An in-memory `AppState` with a recording live-delivery controller and a
/// caller-configurable [`StubGranteeResolver`] standing in for the header-free
/// server-side resolver.
async fn build_state(stub: Arc<StubGranteeResolver>) -> (AppState, Arc<RecordingController>) {
    let config = ServerConfig {
        database_path: ":memory:".to_string(),
        ..Default::default()
    };
    let mut state = DefaultServerDependencies::new_read_only(config)
        .await
        .expect("deps")
        .into_state();
    state.grantee_resolver = stub;
    let controller = Arc::new(RecordingController::default());
    state.task_controller = Some(controller.clone());
    (state, controller)
}

/// Create a `Running` (Live) session and return its id.
async fn create_running_session(state: &AppState) -> String {
    let store: Arc<dyn SessionStore> = state.session_store.clone();
    let ids = store.create_session(&make_task_request()).await.expect("create");
    let session_id = ids.first().cloned().expect("id");
    let mut internal = store.get_session(&session_id).await.unwrap().expect("session");
    internal.session.status = SessionStatus::Running;
    store.update_session(&session_id, &internal).await.unwrap();
    session_id
}

/// A validated-JWT principal with the given subject. This is the ONLY identity
/// source the handler consults — there is no `x-ah-*` header seam.
fn principal(sub: &str) -> RequestPrincipal {
    RequestPrincipal(Some(Claims {
        sub: sub.to_string(),
        exp: 9_999_999_999,
        iss: None,
        aud: None,
        org_id: None,
        project_id: None,
        roles: vec![],
        active_team_id: None,
    }))
}

fn real_tenant() -> TenantContext {
    TenantContext::new(TenantId::new("11111111-1111-1111-1111-111111111111".to_string()).unwrap())
}

fn input_with_from(text: &str, from: Option<PromptFrom>) -> RunningAgentInputRequest {
    RunningAgentInputRequest {
        input: AgentInput::Prompt(text.to_string()),
        from,
    }
}

fn is_forbidden(err: &ServerError) -> bool {
    matches!(err, ServerError::Forbidden(_))
}

/// (a) An authenticated principal whose resolved authority is authenticated and
/// holds `task.steer` for the project is privileged: it may assert a
/// `kind: channel` delivery on behalf of *another* identity, and the framed
/// message reaches the agent path. The privilege bit + identity are JWT-sourced.
#[tokio::test]
async fn principal_holding_task_steer_may_attribute_to_another_kind() {
    let stub = Arc::new(StubGranteeResolver::with(
        ah_rest_api_contract::sharing::WorkspaceRole::Operator,
        StubGranteeResolver::authenticated_authority(true),
    ));
    let (state, controller) = build_state(stub).await;
    let session_id = create_running_session(&state).await;

    let from = PromptFrom {
        kind: Some("channel".to_string()),
        on_behalf_of: Some("@stranger".to_string()),
        display_name: Some("Stranger".to_string()),
    };
    let resp = post_input(
        Extension(real_tenant()),
        Extension(principal("acct-zahary")),
        State(state.clone()),
        Path(session_id.clone()),
        Json(input_with_from("relay from the channel", Some(from))),
    )
    .await
    .expect("a task.steer holder may make a privileged channel-bridge attribution");
    assert!(resp.0.accepted);

    // The privileged, attributed delivery reaches the agent path — and because a
    // `channel` participant is untrusted, the message the agent receives is the
    // host-generated `<participant_message trust="untrusted">` envelope carrying
    // the relayed body. Its presence proves both that the delivery reached the
    // agent (not a status-only accept) and that the impersonated channel
    // attribution actually took effect (framing the caller could never forge).
    let injected = controller.injected_for(&session_id);
    assert_eq!(injected.len(), 1, "exactly one message reaches the agent");
    let framed = &injected[0];
    assert!(
        framed.contains("relay from the channel"),
        "the relayed body reaches the agent path: {framed:?}"
    );
    assert!(
        framed.contains("<participant_message")
            && framed.contains("kind=\"channel\"")
            && framed.contains("trust=\"untrusted\"")
            && framed.contains("from=\"Stranger\""),
        "the delivery carries the privileged channel attribution framing: {framed:?}"
    );
}

/// (b) An authenticated principal WITHOUT `task.steer` is non-privileged: it may
/// not assert a non-owner kind nor speak on behalf of another identity (403),
/// but an omitted `from` (speak-as-self) is delivered unchanged.
#[tokio::test]
async fn principal_without_task_steer_cannot_impersonate_and_is_self_attributed() {
    let stub = Arc::new(StubGranteeResolver::with(
        ah_rest_api_contract::sharing::WorkspaceRole::Viewer,
        StubGranteeResolver::authenticated_authority(false),
    ));
    let (state, controller) = build_state(stub).await;
    let session_id = create_running_session(&state).await;

    // Asserting a non-owner `channel` kind on behalf of another → Forbidden.
    let channel = PromptFrom {
        kind: Some("channel".to_string()),
        on_behalf_of: Some("@stranger".to_string()),
        display_name: None,
    };
    let err = post_input(
        Extension(real_tenant()),
        Extension(principal("acct-rita")),
        State(state.clone()),
        Path(session_id.clone()),
        Json(input_with_from("relay", Some(channel))),
    )
    .await
    .expect_err("a principal without task.steer may not assert a channel sender");
    assert!(is_forbidden(&err), "expected 403, got {err:?}");

    // Impersonating another AH identity (owner kind, different subject) → Forbidden.
    let impersonate = PromptFrom {
        kind: None,
        on_behalf_of: Some("someone-else".to_string()),
        display_name: None,
    };
    let err = post_input(
        Extension(real_tenant()),
        Extension(principal("acct-rita")),
        State(state.clone()),
        Path(session_id.clone()),
        Json(input_with_from("as someone else", Some(impersonate))),
    )
    .await
    .expect_err("a non-privileged principal may not impersonate another identity");
    assert!(is_forbidden(&err), "expected 403, got {err:?}");

    // Nothing forbidden reached the agent.
    assert!(
        controller.injected_for(&session_id).is_empty(),
        "no forbidden delivery may reach the agent"
    );

    // An omitted `from` (speak-as-self) is accepted and delivered unchanged.
    let resp = post_input(
        Extension(real_tenant()),
        Extension(principal("acct-rita")),
        State(state.clone()),
        Path(session_id.clone()),
        Json(input_with_from("speaking as myself", None)),
    )
    .await
    .expect("omitting from (self-attribution) is always allowed");
    assert!(resp.0.accepted);
    assert_eq!(
        controller.injected_for(&session_id),
        vec!["speaking as myself".to_string()],
        "the self-attributed message is delivered verbatim"
    );
}

/// (c) A request with **no** cryptographic principal on a real tenant is
/// non-privileged even though the installed resolver *would* return a privileged
/// authority — proving the privilege gate is sourced from the JWT principal, not
/// from the resolver alone (fail-closed).
#[tokio::test]
async fn no_principal_on_real_tenant_is_non_privileged() {
    // The stub is armed with a fully privileged authority. It must NOT matter,
    // because the request carries no principal.
    let stub = Arc::new(StubGranteeResolver::with(
        ah_rest_api_contract::sharing::WorkspaceRole::Operator,
        StubGranteeResolver::authenticated_authority(true),
    ));
    let (state, controller) = build_state(stub).await;
    let session_id = create_running_session(&state).await;

    let channel = PromptFrom {
        kind: Some("channel".to_string()),
        on_behalf_of: Some("@stranger".to_string()),
        display_name: None,
    };
    let err = post_input(
        Extension(real_tenant()),
        Extension(RequestPrincipal(None)),
        State(state.clone()),
        Path(session_id.clone()),
        Json(input_with_from("relay", Some(channel))),
    )
    .await
    .expect_err("no principal → non-privileged, a channel sender is refused");
    assert!(is_forbidden(&err), "expected 403, got {err:?}");
    assert!(
        controller.injected_for(&session_id).is_empty(),
        "the refused delivery must not reach the agent"
    );
}

#[tokio::test]
async fn durable_reconciliation_requires_task_steer_and_preserves_uncertain_on_denial() {
    let log = FailureLog::new("reconciliation-task-steer");
    let unprivileged = Arc::new(StubGranteeResolver::with(
        ah_rest_api_contract::sharing::WorkspaceRole::Viewer,
        StubGranteeResolver::authenticated_authority(false),
    ));
    let (mut state, _controller) = build_state(unprivileged).await;
    let session_id = create_running_session(&state).await;
    state.config.deployment_mode = ah_rest_server::DeploymentMode::MultiTenant;
    let pool = state.session_store.session_delivery_pool().expect("durable delivery pool");
    let operation_id = format!("reconcile-auth-{}", uuid::Uuid::new_v4());
    let event = SessionEvent::log(
        SessionLogLevel::Info,
        "user: evidence-backed delivery".to_string(),
        None,
        42,
    );
    let payload = serde_json::to_string(&event).expect("serialize reconciliation event");
    let kind = serde_json::from_str::<serde_json::Value>(&payload)
        .expect("decode reconciliation event")
        .get("type")
        .and_then(serde_json::Value::as_str)
        .expect("reconciliation event type")
        .to_string();
    let delivery_store = ah_local_db::SessionDeliveryStore::new(&pool);
    delivery_store
        .enqueue(&ah_local_db::NewSessionDelivery {
            operation_id: operation_id.clone(),
            session_id: session_id.clone(),
            org_id: TenantContext::default().org_id().as_str().to_string(),
            message: "evidence-backed delivery".to_string(),
            idempotency_key: "direct:evidence-backed delivery".to_string(),
            events: vec![ah_local_db::SessionDeliveryEvent { kind, payload }],
            completion: ah_local_db::SessionDeliveryCompletion::Direct,
        })
        .await
        .expect("enqueue reconciliation authorization fixture");
    let claim = delivery_store.claim(&operation_id, "reconciliation-auth-worker", 30).await;
    log.record(format!("claim={claim:?}"));
    assert!(matches!(
        claim,
        Ok(ah_local_db::SessionDeliveryClaim::Send(_))
    ));
    delivery_store
        .mark_in_flight(&operation_id, "reconciliation-auth-worker")
        .await
        .expect("mark reconciliation authorization fixture in flight");
    delivery_store
        .mark_uncertain(
            &operation_id,
            "reconciliation-auth-worker",
            "injected post-send ambiguity",
        )
        .await
        .expect("quarantine reconciliation authorization fixture");

    let request = SessionDeliveryReconciliationRequest {
        outcome: SessionDeliveryReconciliationOutcome::Delivered,
        evidence: "consumer log contains this stable operation id".to_string(),
    };
    let invalid_operation = reconcile_session_delivery(
        Extension(TenantContext::default()),
        Extension(principal("acct-operator")),
        State(state.clone()),
        Path((session_id.clone(), format!("{operation_id}!"))),
        Json(request.clone()),
    )
    .await;
    let oversized_evidence = reconcile_session_delivery(
        Extension(TenantContext::default()),
        Extension(principal("acct-operator")),
        State(state.clone()),
        Path((session_id.clone(), operation_id.clone())),
        Json(SessionDeliveryReconciliationRequest {
            outcome: SessionDeliveryReconciliationOutcome::Delivered,
            evidence: "x".repeat(4_097),
        }),
    )
    .await;
    let cross_tenant = reconcile_session_delivery(
        Extension(real_tenant()),
        Extension(principal("acct-operator")),
        State(state.clone()),
        Path((session_id.clone(), operation_id.clone())),
        Json(request.clone()),
    )
    .await;
    let denied = reconcile_session_delivery(
        Extension(TenantContext::default()),
        Extension(principal("acct-viewer")),
        State(state.clone()),
        Path((session_id.clone(), operation_id.clone())),
        Json(request.clone()),
    )
    .await;
    let after_denial = delivery_store
        .get(&operation_id)
        .await
        .expect("read denied reconciliation state")
        .expect("denied reconciliation operation exists")
        .state;

    let mut unbound_task_steer = StubGranteeResolver::authenticated_authority(true);
    unbound_task_steer.bound_identity = false;
    state.grantee_resolver = Arc::new(StubGranteeResolver::with(
        ah_rest_api_contract::sharing::WorkspaceRole::Operator,
        unbound_task_steer,
    ));
    let unbound_denied = reconcile_session_delivery(
        Extension(TenantContext::default()),
        Extension(principal("acct-unbound-operator")),
        State(state.clone()),
        Path((session_id.clone(), operation_id.clone())),
        Json(request.clone()),
    )
    .await;
    let after_unbound_denial = delivery_store
        .get(&operation_id)
        .await
        .expect("read unbound denial state")
        .expect("unbound denial operation exists")
        .state;
    let audit_count_before_allow: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_events WHERE session_id = ? AND path = ?")
            .bind(&session_id)
            .bind(format!("session-delivery:{operation_id}"))
            .fetch_one(&pool)
            .await
            .expect("count audit records before authorized reconciliation");

    state.grantee_resolver = Arc::new(StubGranteeResolver::with(
        ah_rest_api_contract::sharing::WorkspaceRole::Operator,
        StubGranteeResolver::authenticated_authority(true),
    ));
    let allowed = reconcile_session_delivery(
        Extension(TenantContext::default()),
        Extension(principal("acct-operator")),
        State(state),
        Path((session_id.clone(), operation_id.clone())),
        Json(request),
    )
    .await;
    let after_allowed = delivery_store
        .get(&operation_id)
        .await
        .expect("read allowed reconciliation state")
        .expect("allowed reconciliation operation exists")
        .state;
    let audit_count_after_allow: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_events WHERE session_id = ? AND path = ?")
            .bind(&session_id)
            .bind(format!("session-delivery:{operation_id}"))
            .fetch_one(&pool)
            .await
            .expect("count audit records after authorized reconciliation");
    log.record(format!(
        "invalid_operation={invalid_operation:?} oversized_evidence={oversized_evidence:?} \
         cross_tenant={cross_tenant:?} denied={denied:?} after_denial={after_denial:?} \
         unbound_denied={unbound_denied:?} after_unbound_denial={after_unbound_denial:?} \
         audit_count_before_allow={audit_count_before_allow} allowed={allowed:?} \
         after_allowed={after_allowed:?} audit_count_after_allow={audit_count_after_allow}"
    ));

    assert!(matches!(invalid_operation, Err(ServerError::BadRequest(_))));
    assert!(matches!(
        oversized_evidence,
        Err(ServerError::BadRequest(_))
    ));
    assert!(matches!(cross_tenant, Err(ServerError::SessionNotFound(_))));
    assert!(matches!(denied, Err(ServerError::Forbidden(_))));
    assert_eq!(after_denial, ah_local_db::SessionDeliveryState::Uncertain);
    assert!(matches!(unbound_denied, Err(ServerError::Forbidden(_))));
    assert_eq!(
        after_unbound_denial,
        ah_local_db::SessionDeliveryState::Uncertain
    );
    assert_eq!(
        audit_count_before_allow, 0,
        "invalid, cross-tenant, and unauthorized decisions must not be audited as accepted"
    );
    let response = allowed.expect("task.steer holder may reconcile").0;
    assert!(response.finalized);
    assert_eq!(response.state, "delivered");
    assert_eq!(after_allowed, ah_local_db::SessionDeliveryState::Delivered);
    assert_eq!(audit_count_after_allow, 1);
}
