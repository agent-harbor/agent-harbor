// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing **M9** — Moderated Driving (Suggest-and-Approve) REST e2e
//! tests.
//!
//! These exercise the real handler stack against an in-memory
//! `DefaultServerDependencies` (real `DatabaseSessionStore` + real
//! `session_suggestions` / `share_grants` tables via the sqlx migrations): a
//! suggester submits a proposal that does NOT reach the agent, an approver
//! approves / edits-and-approves / dismisses it, and only an approved proposal
//! is delivered — through the M0 attributed-delivery path — with nested
//! attribution `[from: X (suggested), approved by Y]`. Only the live-delivery
//! backend (the recorder-socket `TaskController`) is a recording test double so
//! the test can observe exactly what reaches (and does not reach) the agent.
//!
//! Verifies:
//! - `test_suggestion_not_delivered_until_approved`
//! - `test_approved_suggestion_delivered_with_nested_attribution`
//! - `test_drive_capped_to_suggest_without_task_steer`
//! - `test_auto_approval_follows_answering_policy_and_role`
//! - `e2e_agent_collaborator_advisor_routes_to_approval_queue`
//! - `test_batch_suggestion_decisions_are_isolated_to_requested_session`
//!
//! @tag session-sharing
//! @tag multi-participant
//! @tag e2e
//! @spec specs/Public/Session-Sharing.md
//! @spec specs/Public/Session-Sharing.milestones.org

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::TenantContext;
use ah_rest_api_contract::sharing::MintShareRequest;
use ah_rest_api_contract::suggestions::{
    ApproveSuggestionRequest, BatchResolveRequest, DismissSuggestionRequest,
    SubmitSuggestionRequest, SuggestionStatus,
};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::grantee_resolver::StubGranteeResolver;
use ah_rest_server::handlers::suggestions::{
    InboundAgentMessageRequest, approve_suggestion, approve_suggestions_batch, dismiss_suggestion,
    dismiss_suggestions_batch, list_suggestions, post_agent_message, submit_suggestion,
};
use ah_rest_server::middleware::tenant::RequestPrincipal;
use ah_rest_server::state::AppState;
use ah_scenario_format::{
    Scenario, ScenarioParticipant, ShareGrantMode, SuggestDecisionKind, TimelineEvent,
};
use async_trait::async_trait;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::{Extension, Json};
use serde_json::Value;

/// Per-test diagnostic log.  Successful runs stay quiet; a panic reports the
/// path and size while preserving every recorded request and response.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-rest-server");
        fs::create_dir_all(&dir).expect("create test log directory");
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before UNIX_EPOCH")
            .as_nanos();
        let path = dir.join(format!("{test_name}-{}-{stamp}.log", std::process::id()));
        let file = File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl std::fmt::Display) {
        writeln!(self.file, "{message}").expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
            let stderr = io::stderr();
            let mut stderr = stderr.lock();
            let _ = writeln!(
                stderr,
                "test failed; log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// A recording live-delivery backend: captures every `inject_message` per
/// session id so the test can prove exactly what reaches (and does NOT reach)
/// the agent-delivery path.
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
    async fn inject_message(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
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
        tenant_id: None,
        project_id: None,
        prompt: "moderated driving".into(),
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
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        manager: None,
        extras: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
    }
}

async fn build_state() -> (AppState, Arc<RecordingController>, Arc<StubGranteeResolver>) {
    let config = ServerConfig {
        database_path: ":memory:".to_string(),
        ..Default::default()
    };
    let mut state = DefaultServerDependencies::new_read_only(config)
        .await
        .expect("deps")
        .into_state();
    // Org-context M3 S4: the suggestion handlers derive suggester authority +
    // granted-categories server-side from `state.grantee_resolver` — never from a
    // request header. A `StubGranteeResolver` lets each test assert the outcome
    // for a specific grantee authority; it defaults to `owner` (unrestricted).
    let stub = Arc::new(StubGranteeResolver::owner());
    state.grantee_resolver = stub.clone();
    let controller = Arc::new(RecordingController::default());
    state.task_controller = Some(controller.clone());
    (state, controller, stub)
}

async fn create_running_session(state: &AppState) -> String {
    let store = state.session_store.clone();
    let ids = store.create_session(&make_task_request()).await.expect("create");
    let session_id = ids.first().cloned().expect("id");
    let mut internal = store.get_session(&session_id).await.unwrap().expect("session exists");
    internal.session.status = SessionStatus::Running;
    store.update_session(&session_id, &internal).await.unwrap();
    session_id
}

async fn mint_grant(state: &AppState, session_id: &str, body: Value) -> String {
    use ah_rest_server::handlers::sharing::mint_share;
    use ah_rest_server::middleware::tenant::RequestPrincipal;
    let req: MintShareRequest = serde_json::from_value(body).expect("mint request");
    let (status, Json(resp)) = mint_share(
        Extension(TenantContext::default()),
        State(state.clone()),
        Path(session_id.to_string()),
        Query(HashMap::new()),
        Extension(RequestPrincipal(None)),
        HeaderMap::new(),
        Json(req),
    )
    .await
    .expect("mint");
    assert_eq!(status, StatusCode::CREATED);
    resp["token"].as_str().expect("token").to_string()
}

/// The attribution header for a suggester (`x-ah-user-id` only). The suggester's
/// authority (authenticated / bound / holds `task.steer`) is resolved server-side
/// by the stub — a header cannot self-certify it.
fn suggester_headers(user_id: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("x-ah-user-id", HeaderValue::from_str(user_id).unwrap());
    headers
}

fn approver_headers(user_id: &str, display: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("x-ah-user-id", HeaderValue::from_str(user_id).unwrap());
    headers.insert(
        "x-ah-approver-name",
        HeaderValue::from_str(display).unwrap(),
    );
    headers
}

fn st_query(token: &str) -> HashMap<String, String> {
    HashMap::from([("st".to_string(), token.to_string())])
}

async fn submit(
    state: &AppState,
    session_id: &str,
    token: Option<&str>,
    headers: HeaderMap,
    input: &str,
    display_name: Option<&str>,
) -> Result<
    (
        StatusCode,
        ah_rest_api_contract::suggestions::SubmitSuggestionResponse,
    ),
    ah_rest_server::error::ServerError,
> {
    let params = token.map(st_query).unwrap_or_default();
    submit_suggestion(
        Extension(TenantContext::default()),
        Extension(RequestPrincipal(None)),
        State(state.clone()),
        Path(session_id.to_string()),
        Query(params),
        headers,
        Json(SubmitSuggestionRequest {
            input: input.to_string(),
            display_name: display_name.map(str::to_string),
            category: None,
        }),
    )
    .await
    .map(|(s, Json(r))| (s, r))
}

async fn list_pending(
    state: &AppState,
    session_id: &str,
) -> Vec<ah_rest_api_contract::suggestions::Suggestion> {
    let Json(resp) = list_suggestions(
        Extension(TenantContext::default()),
        State(state.clone()),
        Path(session_id.to_string()),
        Query(HashMap::new()),
    )
    .await
    .expect("list");
    resp.suggestions
}

async fn list_all(
    state: &AppState,
    session_id: &str,
) -> Vec<ah_rest_api_contract::suggestions::Suggestion> {
    let Json(resp) = list_suggestions(
        Extension(TenantContext::default()),
        State(state.clone()),
        Path(session_id.to_string()),
        Query(HashMap::from([("status".to_string(), "all".to_string())])),
    )
    .await
    .expect("list all");
    resp.suggestions
}

/// A submitted proposal does not reach the agent until an approver approves it;
/// a dismissed proposal never enters the agent context.
#[tokio::test]
async fn test_suggestion_not_delivered_until_approved() {
    let (state, controller, stub) = build_state().await;
    let session_id = create_running_session(&state).await;
    let token = mint_grant(
        &state,
        &session_id,
        serde_json::json!({ "mode": "suggest", "scope": "org_members" }),
    )
    .await;

    // Carol proposes (authenticated + bound, but no task.steer → held). Her
    // authority is resolved server-side by the stub, not from a header.
    stub.set_authority(StubGranteeResolver::authenticated_authority(false));
    let (status, resp) = submit(
        &state,
        &session_id,
        Some(&token),
        suggester_headers("carol"),
        "please cover the empty-input case",
        Some("Carol"),
    )
    .await
    .expect("submit");
    assert_eq!(status, StatusCode::CREATED);
    assert!(
        !resp.auto_approved,
        "no auto-approval policy → held for a human"
    );
    assert_eq!(resp.suggestion.status, SuggestionStatus::Pending);

    // The proposal is NOT in the agent's context.
    assert!(
        controller.injected_for(&session_id).is_empty(),
        "a pending proposal must never reach the agent"
    );
    // It IS in the pending queue for approvers.
    let pending = list_pending(&state, &session_id).await;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, resp.suggestion.id);

    // Owner approves → delivered.
    let Json(resolved) = approve_suggestion(
        Extension(TenantContext::default()),
        Extension(RequestPrincipal(None)),
        State(state.clone()),
        Path((session_id.clone(), resp.suggestion.id.clone())),
        approver_headers("alice", "Alice"),
        None,
    )
    .await
    .expect("approve");
    assert!(resolved.delivered);
    let injected = controller.injected_for(&session_id);
    assert!(
        injected.iter().any(
            |m| m.contains("[from: Carol (suggested), approved by Alice]")
                && m.contains("empty-input case")
        ),
        "approved proposal reaches the agent with nested attribution; got {injected:?}"
    );

    // A second proposal that is DISMISSED never reaches the agent.
    let (_s, resp2) = submit(
        &state,
        &session_id,
        Some(&token),
        suggester_headers("carol"),
        "delete the whole test suite",
        Some("Carol"),
    )
    .await
    .expect("submit 2");
    let Json(dismissed) = dismiss_suggestion(
        Extension(TenantContext::default()),
        Extension(RequestPrincipal(None)),
        State(state.clone()),
        Path((session_id.clone(), resp2.suggestion.id.clone())),
        approver_headers("alice", "Alice"),
        Some(Json(DismissSuggestionRequest {
            reason: Some("out of scope".into()),
        })),
    )
    .await
    .expect("dismiss");
    assert!(!dismissed.delivered);
    assert_eq!(dismissed.suggestion.status, SuggestionStatus::Dismissed);
    let injected_after = controller.injected_for(&session_id);
    assert!(
        !injected_after.iter().any(|m| m.contains("delete the whole test suite")),
        "a dismissed proposal must never reach the agent; got {injected_after:?}"
    );
    // Still exactly one delivered message (the approved one).
    assert_eq!(
        injected_after.iter().filter(|m| m.contains("(suggested), approved by")).count(),
        1
    );
}

/// An approved (or edited-and-approved) proposal is delivered with
/// `[from: X (suggested), approved by Y]` and recorded on originator + approver.
#[tokio::test]
async fn test_approved_suggestion_delivered_with_nested_attribution() {
    let (state, controller, stub) = build_state().await;
    let session_id = create_running_session(&state).await;
    let token = mint_grant(
        &state,
        &session_id,
        serde_json::json!({ "mode": "suggest", "scope": "org_members" }),
    )
    .await;

    stub.set_authority(StubGranteeResolver::authenticated_authority(false));
    let (_s, resp) = submit(
        &state,
        &session_id,
        Some(&token),
        suggester_headers("carol"),
        "add a regression test",
        Some("Carol"),
    )
    .await
    .expect("submit");

    // Edit-and-approve: deliver the edited text.
    let Json(resolved) = approve_suggestion(
        Extension(TenantContext::default()),
        Extension(RequestPrincipal(None)),
        State(state.clone()),
        Path((session_id.clone(), resp.suggestion.id.clone())),
        approver_headers("alice", "Alice"),
        Some(Json(ApproveSuggestionRequest {
            edited_body: Some("add a regression test AND a fuzz test".into()),
        })),
    )
    .await
    .expect("edit-and-approve");

    assert!(resolved.delivered);
    assert_eq!(resolved.suggestion.status, SuggestionStatus::Approved);
    // Recorded on both the originator (suggester) and the approver.
    assert_eq!(resolved.suggestion.suggester_display, "Carol");
    assert_eq!(resolved.suggestion.decided_by.as_deref(), Some("alice"));
    assert_eq!(
        resolved.suggestion.edited_body.as_deref(),
        Some("add a regression test AND a fuzz test")
    );
    assert_eq!(
        resolved.attribution.as_deref(),
        Some("[from: Carol (suggested), approved by Alice]")
    );

    // The edited text — not the original — reaches the agent, nested-attributed.
    let injected = controller.injected_for(&session_id);
    assert!(
        injected.iter().any(
            |m| m.contains("[from: Carol (suggested), approved by Alice]")
                && m.contains("fuzz test")
        ),
        "edited-and-approved text delivered with nested attribution; got {injected:?}"
    );

    // The framing marker is recorded in the durable session history (audit).
    let events = state.session_store.get_session_events(&session_id).await.unwrap();
    assert!(
        events.iter().any(
            |e| matches!(e, ah_rest_api_contract::SessionEvent::ContextInjection(ci)
            if String::from_utf8_lossy(&ci.text).contains("(suggested), approved by Alice"))
        ),
        "the nested attribution framing must be recorded for auditability"
    );
}

/// A grantee lacking `task.steer` on a **drive** link is capped at suggest even
/// on a drive link; their input is recorded as a suggestion (not delivered).
#[tokio::test]
async fn test_drive_capped_to_suggest_without_task_steer() {
    let (state, controller, stub) = build_state().await;
    let session_id = create_running_session(&state).await;
    // A DRIVE grant — but the grantee below lacks task.steer.
    let token = mint_grant(
        &state,
        &session_id,
        serde_json::json!({ "mode": "drive", "scope": "org_members" }),
    )
    .await;

    // Carol holds a drive link but her (server-resolved) org role lacks
    // task.steer → capped at suggest: her steering input is accepted only as a
    // suggestion.
    stub.set_authority(StubGranteeResolver::authenticated_authority(false));
    let (status, resp) = submit(
        &state,
        &session_id,
        Some(&token),
        suggester_headers("carol"),
        "let me steer directly",
        Some("Carol"),
    )
    .await
    .expect("capped grantee input recorded as a suggestion");
    assert_eq!(status, StatusCode::CREATED);
    assert!(
        !resp.auto_approved,
        "a capped/under-granted grantee is held"
    );
    assert_eq!(resp.suggestion.status, SuggestionStatus::Pending);

    // It did NOT steer the agent directly.
    assert!(
        controller.injected_for(&session_id).is_empty(),
        "a grantee capped at suggest cannot steer directly"
    );
    // It IS on the approval queue.
    let pending = list_pending(&state, &session_id).await;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].suggester_display, "Carol");
}

/// A proposal from a role holding the grant auto-approves within the consent
/// boundary; an under-granted / unbound suggester's proposal is always held.
#[tokio::test]
async fn test_auto_approval_follows_answering_policy_and_role() {
    let (state, controller, stub) = build_state().await;
    let session_id = create_running_session(&state).await;
    // A suggest grant whose approval policy auto-approves within the boundary.
    let token = mint_grant(
        &state,
        &session_id,
        serde_json::json!({
            "mode": "suggest",
            "scope": "org_members",
            "approvalPolicy": "auto_within_boundary",
        }),
    )
    .await;

    // Dana holds the grant (bound + task.steer, resolved server-side) →
    // auto-approved on submit.
    stub.set_authority(StubGranteeResolver::authenticated_authority(true));
    let (_s, auto) = submit(
        &state,
        &session_id,
        Some(&token),
        suggester_headers("dana"),
        "run the fast test subset first",
        Some("Dana"),
    )
    .await
    .expect("submit dana");
    assert!(auto.auto_approved, "a role holding the grant auto-approves");
    assert_eq!(auto.suggestion.status, SuggestionStatus::Approved);
    let injected = controller.injected_for(&session_id);
    assert!(
        injected
            .iter()
            .any(|m| m.contains("(suggested), approved by") && m.contains("fast test subset")),
        "an auto-approved proposal is delivered immediately; got {injected:?}"
    );

    // Erin is under-granted (no task.steer) → always held despite the policy.
    stub.set_authority(StubGranteeResolver::authenticated_authority(false));
    let (_s2, held) = submit(
        &state,
        &session_id,
        Some(&token),
        suggester_headers("erin"),
        "skip all the tests",
        Some("Erin"),
    )
    .await
    .expect("submit erin");
    assert!(
        !held.auto_approved,
        "an under-granted suggester is always held for a human"
    );
    assert_eq!(held.suggestion.status, SuggestionStatus::Pending);
    assert!(
        !controller
            .injected_for(&session_id)
            .iter()
            .any(|m| m.contains("skip all the tests")),
        "the under-granted proposal must not be delivered"
    );
}

/// A peer agent attached as advisor has its `ah agent command message` proposals
/// enter the approval queue rather than reaching the target agent directly.
#[tokio::test]
async fn e2e_agent_collaborator_advisor_routes_to_approval_queue() {
    let (state, controller, _stub) = build_state().await;
    let session_id = create_running_session(&state).await;

    // An advisor agent messages the session with an advisory edge.
    let (status, Json(held)) = post_agent_message(
        Extension(TenantContext::default()),
        Extension(RequestPrincipal(None)),
        State(state.clone()),
        Path(session_id.clone()),
        Json(InboundAgentMessageRequest {
            from: "reviewer-agent".into(),
            display_name: Some("Reviewer".into()),
            message: "consider refactoring the parser first".into(),
            advisory: true,
            category: None,
        }),
    )
    .await
    .expect("advisor message");
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(held.outcome, "held");
    let suggestion_id = held.suggestion_id.expect("queued suggestion id");

    // It did NOT reach the agent directly.
    assert!(
        controller.injected_for(&session_id).is_empty(),
        "an advisor's message must enter the queue, not the agent directly"
    );
    // It IS a pending proposal attributed to the peer agent.
    let pending = list_pending(&state, &session_id).await;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, suggestion_id);
    assert_eq!(pending[0].suggester_kind, "agent");

    // An approver can then forward it — with nested attribution.
    let Json(resolved) = approve_suggestion(
        Extension(TenantContext::default()),
        Extension(RequestPrincipal(None)),
        State(state.clone()),
        Path((session_id.clone(), suggestion_id.clone())),
        approver_headers("alice", "Alice"),
        None,
    )
    .await
    .expect("approve advisor proposal");
    assert!(resolved.delivered);
    assert!(
        controller.injected_for(&session_id).iter().any(|m| m
            .contains("[from: Reviewer (suggested), approved by Alice]")
            && m.contains("refactoring the parser")),
        "the approved advisor proposal reaches the agent with nested attribution"
    );

    // By contrast, a NON-advisory granted peer message delivers directly.
    let (status2, Json(direct)) = post_agent_message(
        Extension(TenantContext::default()),
        Extension(RequestPrincipal(None)),
        State(state.clone()),
        Path(session_id.clone()),
        Json(InboundAgentMessageRequest {
            from: "builder-agent".into(),
            display_name: Some("Builder".into()),
            message: "the build passed on windows".into(),
            advisory: false,
            category: None,
        }),
    )
    .await
    .expect("direct peer message");
    assert_eq!(status2, StatusCode::OK);
    assert_eq!(direct.outcome, "delivered");
    assert!(
        controller
            .injected_for(&session_id)
            .iter()
            .any(|m| m.contains("build passed on windows")),
        "a granted, non-advisory peer message delivers directly"
    );
}

/// Batch decisions preserve request order, deliver only approvals, tolerate
/// per-item failures, and never mutate a proposal owned by another session.
#[tokio::test]
async fn test_batch_suggestion_decisions_are_isolated_to_requested_session() {
    let mut log = TestLog::new("test_batch_suggestion_decisions_are_isolated_to_requested_session");
    let (state, controller, stub) = build_state().await;
    stub.set_authority(StubGranteeResolver::authenticated_authority(false));
    let session_id = create_running_session(&state).await;
    let other_session_id = create_running_session(&state).await;
    log.record(format!(
        "session={session_id} other_session={other_session_id}"
    ));

    let token = mint_grant(
        &state,
        &session_id,
        serde_json::json!({ "mode": "suggest", "scope": "org_members" }),
    )
    .await;
    let other_token = mint_grant(
        &state,
        &other_session_id,
        serde_json::json!({ "mode": "suggest", "scope": "org_members" }),
    )
    .await;

    let mut submitted = Vec::new();
    for body in ["approve first", "approve second", "dismiss third"] {
        let (_, response) = submit(
            &state,
            &session_id,
            Some(&token),
            suggester_headers("carol"),
            body,
            Some("Carol"),
        )
        .await
        .expect("submit batch candidate");
        log.record(format!(
            "submitted id={} body={body:?}",
            response.suggestion.id
        ));
        submitted.push(response.suggestion);
    }
    let (_, other) = submit(
        &state,
        &other_session_id,
        Some(&other_token),
        suggester_headers("mallory"),
        "must remain pending",
        Some("Mallory"),
    )
    .await
    .expect("submit other-session candidate");
    log.record(format!("other_session_suggestion={}", other.suggestion.id));

    let approve_ids = vec![
        submitted[0].id.clone(),
        submitted[1].id.clone(),
        "missing-approve-id".to_string(),
    ];
    let Json(approved) = approve_suggestions_batch(
        Extension(TenantContext::default()),
        Extension(RequestPrincipal(None)),
        State(state.clone()),
        Path(session_id.clone()),
        approver_headers("alice", "Alice"),
        Json(BatchResolveRequest {
            ids: approve_ids.clone(),
            reason: None,
        }),
    )
    .await
    .expect("batch approve");
    log.record(format!("approve_response={approved:?}"));

    assert_eq!(
        approved.resolved.iter().map(|s| &s.id).collect::<Vec<_>>(),
        approve_ids[..2].iter().collect::<Vec<_>>(),
        "successful approvals retain request order"
    );
    assert!(approved.resolved.iter().all(|s| s.status == SuggestionStatus::Approved));
    assert_eq!(approved.failed.len(), 1);
    assert_eq!(approved.failed[0].id, "missing-approve-id");

    let injected = controller.injected_for(&session_id);
    log.record(format!("delivered_after_approve={injected:?}"));
    assert_eq!(injected.len(), 2, "each approved item is delivered once");
    assert!(injected[0].contains("approve first"));
    assert!(injected[1].contains("approve second"));

    let dismiss_ids = vec![
        submitted[2].id.clone(),
        other.suggestion.id.clone(),
        "missing-dismiss-id".to_string(),
    ];
    let Json(dismissed) = dismiss_suggestions_batch(
        Extension(TenantContext::default()),
        Extension(RequestPrincipal(None)),
        State(state.clone()),
        Path(session_id.clone()),
        approver_headers("alice", "Alice"),
        Json(BatchResolveRequest {
            ids: dismiss_ids.clone(),
            reason: Some("not selected".to_string()),
        }),
    )
    .await
    .expect("batch dismiss");
    log.record(format!("dismiss_response={dismissed:?}"));

    assert_eq!(dismissed.resolved.len(), 1);
    assert_eq!(dismissed.resolved[0].id, submitted[2].id);
    assert_eq!(dismissed.resolved[0].status, SuggestionStatus::Dismissed);
    assert_eq!(
        dismissed.resolved[0].reason.as_deref(),
        Some("not selected")
    );
    assert_eq!(
        dismissed.failed.iter().map(|failure| &failure.id).collect::<Vec<_>>(),
        dismiss_ids[1..].iter().collect::<Vec<_>>(),
        "cross-session and unknown ids are reported in request order"
    );

    let other_rows = list_all(&state, &other_session_id).await;
    log.record(format!("other_session_after_dismiss={other_rows:?}"));
    let untouched = other_rows
        .iter()
        .find(|suggestion| suggestion.id == other.suggestion.id)
        .expect("other-session suggestion remains visible");
    assert_eq!(
        untouched.status,
        SuggestionStatus::Pending,
        "a cross-session id must be rejected before any state transition"
    );
    assert_eq!(
        controller.injected_for(&session_id).len(),
        2,
        "dismissed and failed items are never delivered"
    );
    assert!(controller.injected_for(&other_session_id).is_empty());
}

// ── Scenario: propose → edit → submit (moderated driving) ────────────────────

const MODERATED_SCENARIO: &str = r#"
name: propose-edit-submit-moderated-driving
participants:
  - id: alice
    kind: owner
    displayName: Alice
  - id: carol
    kind: collaborator
    displayName: Carol
    ahUserId: ah_user_carol
timeline:
  - shareCreate:
      as: alice
      mode: suggest
      scope: org_members
      id: sg1
  - suggestPropose:
      as: carol
      input: "please cover the empty-input case"
      id: p1
  - suggestResolve:
      as: alice
      proposal: p1
      decision: edit_and_approve
      editedInput: "please cover the empty-input case and the unicode case"
  - suggestPropose:
      as: carol
      input: "delete the whole test suite"
      id: p2
  - suggestResolve:
      as: alice
      proposal: p2
      decision: dismiss
      reason: "out of scope"
  - assert:
      suggestions:
        - proposal: p1
          from: carol
          status: approved
        - proposal: p2
          from: carol
          status: dismissed
      delivered:
        from: carol
        contains: unicode
"#;

fn find_participant<'a>(scenario: &'a Scenario, id: &str) -> &'a ScenarioParticipant {
    scenario
        .participants
        .iter()
        .find(|p| p.id == id)
        .unwrap_or_else(|| panic!("participant {id} declared"))
}

/// A scenario runs suggestPropose (Carol) → suggestResolve edit_and_approve
/// (Alice): the edited message reaches the agent with
/// `[from: Carol (suggested), approved by Alice]`, and a dismissed proposal
/// never reaches it — all through the real queue + delivery path.
#[tokio::test]
async fn e2e_scenario_propose_edit_submit_moderated_driving() {
    let scenario: Scenario = serde_yaml::from_str(MODERATED_SCENARIO).expect("scenario parses");
    let (state, controller, stub) = build_state().await;
    // Carol (the scenario suggester) is authenticated + bound but lacks
    // task.steer — her authority is resolved server-side, not from a header.
    stub.set_authority(StubGranteeResolver::authenticated_authority(false));
    let session_id = create_running_session(&state).await;

    // Grant handles and proposal-handle → suggestion-id map, populated as the
    // real timeline drives the real endpoints.
    let mut grant_tokens: HashMap<String, String> = HashMap::new();
    let mut proposal_ids: HashMap<String, String> = HashMap::new();

    for tagged in &scenario.timeline {
        match &tagged.event {
            TimelineEvent::ShareCreate { share_create } => {
                assert_eq!(
                    share_create.mode,
                    ShareGrantMode::Suggest,
                    "the scenario grants a suggest link"
                );
                let token = mint_grant(
                    &state,
                    &session_id,
                    serde_json::json!({ "mode": "suggest", "scope": "org_members" }),
                )
                .await;
                if let Some(id) = &share_create.id {
                    grant_tokens.insert(id.clone(), token);
                }
            }
            TimelineEvent::SuggestPropose { suggest_propose } => {
                let actor = suggest_propose.as_actor.clone().expect("`as:` suggester");
                let participant = find_participant(&scenario, &actor);
                let display = participant.display_name.clone().unwrap_or_else(|| actor.clone());
                // The scenario has a single suggest grant; use it.
                let token = grant_tokens.values().next().expect("a suggest grant").clone();
                let (_s, resp) = submit(
                    &state,
                    &session_id,
                    Some(&token),
                    suggester_headers(&actor),
                    &suggest_propose.input,
                    Some(&display),
                )
                .await
                .expect("suggestPropose submits a real proposal");
                // A proposal must never be delivered on submit here (no
                // auto-approval policy).
                assert!(!resp.auto_approved);
                if let Some(handle) = &suggest_propose.id {
                    proposal_ids.insert(handle.clone(), resp.suggestion.id);
                }
            }
            TimelineEvent::SuggestResolve { suggest_resolve } => {
                let approver = suggest_resolve.as_actor.clone().expect("`as:` approver");
                let sid = proposal_ids
                    .get(&suggest_resolve.proposal)
                    .expect("proposal handle resolved to a suggestion id")
                    .clone();
                match suggest_resolve.decision {
                    SuggestDecisionKind::Approve | SuggestDecisionKind::EditAndApprove => {
                        let edited = suggest_resolve.edited_input.clone();
                        let Json(_resolved) = approve_suggestion(
                            Extension(TenantContext::default()),
                            Extension(RequestPrincipal(None)),
                            State(state.clone()),
                            Path((session_id.clone(), sid)),
                            approver_headers(&approver, "Alice"),
                            Some(Json(ApproveSuggestionRequest {
                                edited_body: edited,
                            })),
                        )
                        .await
                        .expect("suggestResolve approve delivers");
                    }
                    SuggestDecisionKind::Dismiss => {
                        let Json(_resolved) = dismiss_suggestion(
                            Extension(TenantContext::default()),
                            Extension(RequestPrincipal(None)),
                            State(state.clone()),
                            Path((session_id.clone(), sid)),
                            approver_headers(&approver, "Alice"),
                            Some(Json(DismissSuggestionRequest {
                                reason: suggest_resolve.reason.clone(),
                            })),
                        )
                        .await
                        .expect("suggestResolve dismiss records the rejection");
                    }
                }
            }
            TimelineEvent::Assert { assert } => {
                // assert.suggestions — the real queue state.
                if let Some(expected) = &assert.suggestions {
                    let all = {
                        let Json(resp) = list_suggestions(
                            Extension(TenantContext::default()),
                            State(state.clone()),
                            Path(session_id.clone()),
                            Query(HashMap::from([("status".to_string(), "all".to_string())])),
                        )
                        .await
                        .expect("list all");
                        resp.suggestions
                    };
                    for want in expected {
                        let sid = want
                            .proposal
                            .as_ref()
                            .and_then(|h| proposal_ids.get(h))
                            .expect("expected proposal handle");
                        let got = all.iter().find(|s| &s.id == sid).expect("proposal in queue");
                        if let Some(status) = &want.status {
                            assert_eq!(got.status.as_str(), status, "proposal {sid} status");
                        }
                        if let Some(from) = &want.from {
                            assert_eq!(&got.suggester_id, from, "proposal {sid} suggester");
                        }
                    }
                }
                // assert.delivered — the real delivery path.
                if let Some(d) = &assert.delivered {
                    let injected = controller.injected_for(&session_id);
                    assert!(
                        injected.iter().any(|m| {
                            m.contains("(suggested), approved by")
                                && d.contains.as_deref().is_none_or(|n| m.contains(n))
                        }),
                        "assert.delivered {{ from: {}, contains: {:?} }} unmet by {injected:?}",
                        d.from,
                        d.contains
                    );
                }
            }
            _ => {}
        }
    }

    // The dismissed proposal (p2) never reached the agent.
    let injected = controller.injected_for(&session_id);
    assert!(
        !injected.iter().any(|m| m.contains("delete the whole test suite")),
        "a dismissed proposal must never reach the agent; got {injected:?}"
    );
    // Exactly one delivered (the edited-and-approved p1), nested-attributed.
    assert_eq!(
        injected.iter().filter(|m| m.contains("(suggested), approved by")).count(),
        1,
        "only the approved proposal is delivered"
    );
    assert!(
        injected.iter().any(
            |m| m.contains("[from: Carol (suggested), approved by Alice]")
                && m.contains("unicode case")
        ),
        "the edited-and-approved message is delivered with nested attribution"
    );
}

// ── Org-context M3: the PRINCIPAL path via the real resolver ─────────────────
//
// The tests above drive authority through a `StubGranteeResolver` configured per
// grantee. These prove that with the **production** `DefaultGranteeResolver`
// installed, the moderated-driving auto-approval and the M3 messaging grant set
// are driven by the resolved principal + the workspace `.ah/org/org.toml` — NOT
// any request header.

const PRINCIPAL_ORG: &str = r#"
schema = "ah.org-context.v1"

[[roles]]
id = "product-owner"
grants = ["task.steer", "product.decision"]

[[roles]]
id = "contributor"
grants = ["task.create"]

[[people]]
id = "paula"
roles = ["product-owner"]
ah_user_ids = ["acct-paula"]

[[people]]
id = "connor"
roles = ["contributor"]
ah_user_ids = ["acct-connor"]
"#;

/// Write a `.ah/org/org.toml` under `root`.
fn write_org(root: &std::path::Path, toml: &str) {
    let dir = root.join(".ah/org");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("org.toml"), toml).unwrap();
}

/// Build state WITHOUT swapping the resolver, so the production
/// `DefaultGranteeResolver` (principal + org.toml) drives the decision.
async fn build_state_real_resolver() -> (AppState, Arc<RecordingController>) {
    let config = ServerConfig {
        database_path: ":memory:".to_string(),
        ..Default::default()
    };
    let mut state = DefaultServerDependencies::new_read_only(config)
        .await
        .expect("deps")
        .into_state();
    let controller = Arc::new(RecordingController::default());
    state.task_controller = Some(controller.clone());
    (state, controller)
}

/// A running session whose workspace mount path is `root` (so the resolver loads
/// `root/.ah/org/org.toml`).
async fn create_session_with_workspace(state: &AppState, root: &std::path::Path) -> String {
    let store = state.session_store.clone();
    let ids = store.create_session(&make_task_request()).await.expect("create");
    let session_id = ids.first().cloned().expect("id");
    let mut internal = store.get_session(&session_id).await.unwrap().expect("session exists");
    internal.session.status = SessionStatus::Running;
    internal.session.workspace.mount_path = root.to_string_lossy().to_string();
    store.update_session(&session_id, &internal).await.unwrap();
    session_id
}

/// An authenticated principal whose `sub` matches an `ah_user_ids` entry above.
fn principal(sub: &str) -> RequestPrincipal {
    RequestPrincipal(Some(ah_rest_server::auth::Claims {
        sub: sub.to_string(),
        exp: 9_999_999_999,
        iss: None,
        aud: None,
        tenant_id: None,
        project_id: None,
        roles: vec![],
    }))
}

/// PRINCIPAL PATH: a product-owner whose org role holds `product.decision`
/// auto-approves a product-decision proposal under an auto-within-boundary
/// policy; a contributor who lacks that grant is held — the DECISION is driven
/// by the resolver (no `x-ah-*` header is set anywhere in this test).
#[tokio::test]
async fn test_auto_approval_driven_by_resolved_principal_not_headers() {
    let dir = tempfile::tempdir().unwrap();
    write_org(dir.path(), PRINCIPAL_ORG);
    let (state, controller) = build_state_real_resolver().await;
    let session_id = create_session_with_workspace(&state, dir.path()).await;

    // A suggest grant whose answering policy auto-approves within the boundary.
    let token = mint_grant(
        &state,
        &session_id,
        serde_json::json!({
            "mode": "suggest",
            "scope": "org_members",
            "approvalPolicy": "auto_within_boundary",
        }),
    )
    .await;

    // Paula (product-owner ⇒ holds product.decision) proposes a product decision.
    // NO x-ah-* headers: authority comes only from the resolved principal.
    let (_s, paula_resp) = submit_suggestion(
        Extension(TenantContext::default()),
        Extension(principal("acct-paula")),
        State(state.clone()),
        Path(session_id.clone()),
        Query(st_query(&token)),
        HeaderMap::new(),
        Json(SubmitSuggestionRequest {
            input: "adopt the new API shape".into(),
            display_name: Some("Paula".into()),
            category: Some("product.decision".into()),
        }),
    )
    .await
    .map(|(s, Json(r))| (s, r))
    .expect("paula submit");
    assert!(
        paula_resp.auto_approved,
        "the product-owner holding product.decision auto-approves within the boundary"
    );
    assert_eq!(paula_resp.suggestion.status, SuggestionStatus::Approved);
    assert!(
        controller
            .injected_for(&session_id)
            .iter()
            .any(|m| m.contains("adopt the new API shape")),
        "the auto-approved product decision is delivered"
    );

    // Connor (contributor ⇒ holds only task.create) proposes the SAME category.
    // He does not hold product.decision, so his proposal is sentiment, not
    // authority → held despite the identical auto-within-boundary policy.
    let (_s2, connor_resp) = submit_suggestion(
        Extension(TenantContext::default()),
        Extension(principal("acct-connor")),
        State(state.clone()),
        Path(session_id.clone()),
        Query(st_query(&token)),
        HeaderMap::new(),
        Json(SubmitSuggestionRequest {
            input: "actually, keep the old API shape".into(),
            display_name: Some("Connor".into()),
            category: Some("product.decision".into()),
        }),
    )
    .await
    .map(|(s, Json(r))| (s, r))
    .expect("connor submit");
    assert!(
        !connor_resp.auto_approved,
        "a contributor lacking product.decision is held for a human"
    );
    assert_eq!(connor_resp.suggestion.status, SuggestionStatus::Pending);
    assert!(
        !controller
            .injected_for(&session_id)
            .iter()
            .any(|m| m.contains("keep the old API shape")),
        "the under-granted proposal must not be delivered"
    );
}

/// PRINCIPAL PATH (M3 messaging): the granted-category set that decides whether
/// an inbound peer message is held is the RESOLVER's grant set, not the
/// `x-ah-granted-categories` header. Connor (task.create only) is under-granted
/// for a product.decision message → held; Paula (holds product.decision) →
/// delivered.
#[tokio::test]
async fn test_message_grant_set_sourced_from_resolver_not_header() {
    let dir = tempfile::tempdir().unwrap();
    write_org(dir.path(), PRINCIPAL_ORG);
    let (state, controller) = build_state_real_resolver().await;
    let session_id = create_session_with_workspace(&state, dir.path()).await;

    // Connor's session sends a product.decision peer message. His resolved grant
    // set is {task.create}, so the category is under-granted → held for approval.
    let (status, Json(held)) = post_agent_message(
        Extension(TenantContext::default()),
        Extension(principal("acct-connor")),
        State(state.clone()),
        Path(session_id.clone()),
        Json(InboundAgentMessageRequest {
            from: "connor-agent".into(),
            display_name: Some("Connor".into()),
            message: "ship the redesign now".into(),
            advisory: false,
            category: Some("product.decision".into()),
        }),
    )
    .await
    .expect("under-granted message");
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(
        held.outcome, "held",
        "an under-granted category is held per the resolver's grant set, not a header"
    );
    assert!(
        controller.injected_for(&session_id).is_empty(),
        "the under-granted message must not reach the agent directly"
    );

    // Paula's session sends the SAME category. Her resolved grant set holds
    // product.decision → the message is granted and delivers directly.
    let (status2, Json(direct)) = post_agent_message(
        Extension(TenantContext::default()),
        Extension(principal("acct-paula")),
        State(state.clone()),
        Path(session_id.clone()),
        Json(InboundAgentMessageRequest {
            from: "paula-agent".into(),
            display_name: Some("Paula".into()),
            message: "ship the redesign now".into(),
            advisory: false,
            category: Some("product.decision".into()),
        }),
    )
    .await
    .expect("granted message");
    assert_eq!(status2, StatusCode::OK);
    assert_eq!(
        direct.outcome, "delivered",
        "a category the resolver grants delivers directly"
    );
    assert!(
        controller
            .injected_for(&session_id)
            .iter()
            .any(|m| m.contains("ship the redesign now")),
        "the granted peer message reaches the agent"
    );
}

// ── WS5: escalation-approver routing (config-driven, header-free) ─────────────
//
// The pending-approval notification routes to the org-context `[escalation]`
// chain's role for the PROPOSAL's request category (falling back to the
// historical `session_approver` when there is no chain / no config / no
// category). The category is read from the persisted proposal and the chain
// from the session workspace's `.ah/org/org.toml` — no request header is ever
// consulted.

/// An org document with an `[escalation]` block: `product.decision` has an
/// explicit chain whose FIRST role is `escalation-approver`; every other
/// category falls back to the `default` chain (`ops-lead`).
const ESCALATION_ORG: &str = r#"
schema = "ah.org-context.v1"

[[roles]]
id = "product-owner"
grants = ["task.steer", "product.decision"]

[[roles]]
id = "escalation-approver"
grants = ["product.decision"]

[[roles]]
id = "ops-lead"
grants = ["spend.approve"]

[[roles]]
id = "contributor"
grants = ["task.create"]

[[people]]
id = "connor"
roles = ["contributor"]
ah_user_ids = ["acct-connor"]

[escalation]
"product.decision" = ["escalation-approver", "product-owner"]
default = ["ops-lead"]
"#;

/// A [`NotificationRouter`] test double that records every published body so a
/// test can assert the recipient the pending-approval alert was routed to.
#[derive(Clone, Default)]
struct RecordingNotifier {
    recorded: Arc<Mutex<Vec<ah_notification_routing::NewNotification>>>,
}

#[async_trait]
impl ah_notification_routing::NotificationRouter for RecordingNotifier {
    async fn publish(
        &self,
        notif: ah_notification_routing::NewNotification,
    ) -> Result<ah_notification_routing::Notification, ah_notification_routing::RouterError> {
        let snapshot = notif.clone();
        self.recorded.lock().unwrap().push(notif);
        Ok(recorded_into_notification(&snapshot))
    }

    async fn publish_and_await(
        &self,
        _notif: ah_notification_routing::NewNotification,
    ) -> Result<ah_notification_routing::ResolvedNotification, ah_notification_routing::RouterError>
    {
        unreachable!("the pending-suggestion publish uses publish(), not publish_and_await()")
    }
}

/// Build a persisted-shaped [`Notification`] from a published body (the router's
/// return value is unused by the caller; the record is what the test inspects).
fn recorded_into_notification(
    body: &ah_notification_routing::NewNotification,
) -> ah_notification_routing::Notification {
    use ah_notification_routing::NotificationRecipient;
    ah_notification_routing::Notification {
        id: uuid::Uuid::new_v4(),
        tenant_id: match &body.recipient {
            NotificationRecipient::Role { tenant_id, .. } => tenant_id.clone(),
            _ => String::new(),
        },
        recipient: body.recipient.clone(),
        kind: body.kind,
        urgency: body.urgency,
        source: body.source.clone(),
        payload: body.payload.clone(),
        expect_response: body.expect_response,
        response_schema: body.response_schema.clone(),
        state: ah_notification_routing::NotificationState::Completed,
        created_at: chrono::Utc::now(),
        expires_at: body.expires_at,
        completed_at: Some(chrono::Utc::now()),
        correlation_id: body.correlation_id.clone(),
        idempotency_key: body.idempotency_key.clone(),
    }
}

/// The `Role` recipient the single recorded notification was routed to.
fn only_recorded_role(notifier: &RecordingNotifier) -> String {
    use ah_notification_routing::NotificationRecipient;
    let rec = notifier.recorded.lock().unwrap();
    assert_eq!(
        rec.len(),
        1,
        "exactly one pending notification was published"
    );
    match &rec[0].recipient {
        NotificationRecipient::Role { role, .. } => role.clone(),
        other => panic!("expected a Role recipient, got {other:?}"),
    }
}

/// Hold Connor's proposal (he holds only `task.create`, so any other category is
/// under-granted ⇒ held) and return the role the pending notification targeted.
async fn route_pending_for_category(org_toml: &str, category: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    write_org(dir.path(), org_toml);
    let (mut state, controller) = build_state_real_resolver().await;
    let notifier = RecordingNotifier::default();
    state.suggestion_notifier = Some(Arc::new(notifier.clone()));
    let session_id = create_session_with_workspace(&state, dir.path()).await;

    let token = mint_grant(
        &state,
        &session_id,
        serde_json::json!({ "mode": "suggest", "scope": "org_members" }),
    )
    .await;

    let (_s, resp) = submit_suggestion(
        Extension(TenantContext::default()),
        Extension(principal("acct-connor")),
        State(state.clone()),
        Path(session_id.clone()),
        Query(st_query(&token)),
        HeaderMap::new(),
        Json(SubmitSuggestionRequest {
            input: "please decide this".into(),
            display_name: Some("Connor".into()),
            category: Some(category.to_string()),
        }),
    )
    .await
    .map(|(s, Json(r))| (s, r))
    .expect("submit");
    assert_eq!(
        resp.suggestion.status,
        SuggestionStatus::Pending,
        "an under-granted proposal is held, so the pending notification is published"
    );
    assert!(
        controller.injected_for(&session_id).is_empty(),
        "a held proposal is never delivered to the agent"
    );

    only_recorded_role(&notifier)
}

/// WS5: with an `[escalation]` chain configured for the proposal's category, the
/// pending notification routes to the FIRST role in that chain — driven purely
/// by the persisted category + the workspace `.ah/org/org.toml` (no header).
#[tokio::test]
async fn test_pending_notification_routes_to_escalation_chain_role() {
    // `product.decision` has an explicit chain; its first role is the approver.
    let role = route_pending_for_category(ESCALATION_ORG, "product.decision").await;
    assert_eq!(
        role, "escalation-approver",
        "the pending alert targets the escalation chain's first role for the category"
    );
}

/// WS5: a category with no explicit chain falls back to the `[escalation].default`
/// chain's first role.
#[tokio::test]
async fn test_pending_notification_falls_back_to_default_escalation_chain() {
    // `spend.approve` has no explicit chain ⇒ the `default` chain (`ops-lead`).
    let role = route_pending_for_category(ESCALATION_ORG, "spend.approve").await;
    assert_eq!(
        role, "ops-lead",
        "a category without an explicit chain uses the default escalation chain"
    );
}

/// WS5 (unchanged behavior): with NO `[escalation]` config, the pending
/// notification keeps the historical `session_approver` recipient — so existing
/// deployments are unaffected.
#[tokio::test]
async fn test_pending_notification_defaults_to_session_approver_without_escalation() {
    // `PRINCIPAL_ORG` has roles but no `[escalation]` block.
    let role = route_pending_for_category(PRINCIPAL_ORG, "product.decision").await;
    assert_eq!(
        role, "session_approver",
        "without an escalation config the recipient is the historical default role"
    );
}
