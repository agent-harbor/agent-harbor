// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-Agent and Human Messaging (Session-Sharing **M3**) — server-integration
//! e2e tests for the `POST /api/v1/sessions/{id}/messages` cross-agent handler.
//!
//! These exercise the real handler stack against a file-backed
//! `DefaultServerDependencies` (real `DatabaseSessionStore` + the real
//! notification-routing store/sinks/resolver/awaiters), binding the pure M3
//! directory/policy layer to live data. Crucially, **authorization is sourced
//! from the authenticated JWT principal** via the production
//! `DefaultGranteeResolver` + the session workspace's `.agents/config.toml` — NOT a
//! request header (mirrors `session_sharing_moderated_m9.rs`'s principal path).
//!
//! - `test_cross_agent_message_delivers_to_task_peer` — a `CrossAgentRequest`
//!   to a peer session in the same task DAG resolves via the task-DAG source and
//!   delivers into that session, tagged `[agent message from … via Agent Harbor, not typed by
//!   the operator]` (ANC-AREQ7).
//! - `test_cross_agent_capability_resolves_executor` — a `by_capability` request
//!   resolves an advertising executor to its **running session** (bug-fix 3).
//! - `test_cross_agent_message_to_human_parks_and_resumes` — a message to a
//!   person routes through the real `BasicNotificationRouter.publish_and_await`;
//!   the requester parks and resumes on the person's reply.
//! - `test_cross_agent_under_granted_category_is_held` — an under-granted
//!   category is `HoldForApproval` (routed to the Manager), never silently sent.
//! - `test_post_session_message_branches_on_shape` — the mounted handler routes
//!   the M9 and M3 body shapes to their respective handlers on the shared path.
//! - `test_granted_categories_sourced_from_resolver_not_header` — a client that
//!   sets `x-ah-granted-categories` it does not really hold is still held; the
//!   grant decision comes from the resolver, not the header.
//! - `test_peer_agent_await_is_explicit_not_silently_dropped` — `--await` to a
//!   peer agent is surfaced (delivered + noted async), never silently dropped
//!   (bug-fix 2).
//!
//! @tag session-sharing
//! @tag cross-agent-messaging
//! @tag e2e
//! @spec specs/Cross-Agent-Messaging.md
//! @spec specs/Notification-Routing.md

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{DEFAULT_TENANT_ID, ExecutorFeaturesStore, TenantContext};
use ah_notification_routing::{
    ListNotificationsFilters, NotificationRecipient, NotificationState, ResponsePayload,
    record_response,
};
use ah_rest_api_contract::cross_agent_messaging::{CrossAgentRequest, RecipientDescriptor};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionEvent, SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::auth::Claims;
use ah_rest_server::cross_agent_human::handle_cross_agent_request;
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::middleware::tenant::RequestPrincipal;
use ah_rest_server::state::AppState;
use async_trait::async_trait;
use axum::http::{HeaderMap, HeaderValue, StatusCode};

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_xam_m3_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

/// A recording live-delivery backend: captures every structured prompt per
/// session id so a test can prove exactly what reaches the agent-delivery path.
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
        prompt: "cross-agent messaging".into(),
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

/// Boot a file-backed state (so the persistent notification store is wired) with
/// a recording controller and the **production** `DefaultGranteeResolver` (the
/// resolver is NOT swapped, so authority comes from the principal + org.toml).
async fn build_state() -> (AppState, Arc<RecordingController>) {
    let config = ServerConfig {
        database_path: fresh_db_path(),
        ..Default::default()
    };
    let mut state = DefaultServerDependencies::new_read_only(config)
        .await
        .expect("deps")
        .into_state();
    assert!(
        state.notification_routes.is_some(),
        "file-backed deps must wire the notification store"
    );
    let controller = Arc::new(RecordingController::default());
    state.task_controller = Some(controller.clone());
    (state, controller)
}

/// Write a `.agents/config.toml` under `root`.
fn write_org(root: &std::path::Path, toml: &str) {
    // CFG4: the production resolver reads the merged **configuration** (org/team
    // fragment + in-tree `[org]` sections), not a standalone org file.
    // Materialize the legacy `ah.org-context.v1` fixture text
    // as in-tree `[org]` config at `<root>/.agents/config.toml` via the CFG4
    // migration tool, so the resolver derives authority from configuration.
    let config = ah_org_context::migrate_org_toml_to_config(toml)
        .expect("migrate legacy org fixture to [org] config sections");
    let dir = root.join(".agents");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.toml"), config).unwrap();
}

/// A running session with a default (non-org) workspace.
async fn create_running_session(state: &AppState) -> String {
    create_session_inner(state, None).await
}

/// A running session whose workspace mount path is `root`, so the resolver +
/// org-member snapshot load `root/.agents/config.toml`.
async fn create_session_with_workspace(state: &AppState, root: &std::path::Path) -> String {
    create_session_inner(state, Some(root)).await
}

async fn create_session_inner(state: &AppState, root: Option<&std::path::Path>) -> String {
    let store = state.session_store.clone();
    let ids = store.create_session(&make_task_request()).await.expect("create");
    let session_id = ids.first().cloned().expect("id");
    // Emit a Running status event so `require_tenant_session` reconciliation keeps
    // the session Live for the attributed-delivery path.
    let ts = chrono::Utc::now().timestamp_millis() as u64 + 1_000;
    store
        .add_session_event(
            &session_id,
            SessionEvent::status(SessionStatus::Running, ts),
        )
        .await
        .unwrap();
    let mut internal = store.get_session(&session_id).await.unwrap().expect("session exists");
    internal.session.status = SessionStatus::Running;
    if let Some(root) = root {
        internal.session.workspace.mount_path = root.to_string_lossy().to_string();
    }
    store.update_session(&session_id, &internal).await.unwrap();
    session_id
}

/// Poll the recording controller until `needle` is injected into `session_id`,
/// or the timeout elapses.
async fn wait_injected(controller: &RecordingController, session_id: &str, needle: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if controller.injected_for(session_id).iter().any(|m| m.contains(needle)) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

/// Attach a session to a task in the DB (the task-DAG peer relationship the
/// handler snapshots via `list_by_task`). Creates the parent task row first so
/// the `sessions.task_id → tasks.id` foreign key is satisfied.
async fn attach_to_task(state: &AppState, session_id: &str, task_id: &str) {
    use ah_local_db::models::TaskStore as DbTaskStore;
    let tenant = TenantContext::default();
    let task_store = DbTaskStore::new(state.db.pool(), &tenant);
    let _ = task_store
        .create(&ah_local_db::CreateTaskParams {
            id: Some(ah_local_db::TaskId(task_id.to_string())),
            prompt: "cross-agent task".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await;
    sqlx::query("UPDATE sessions SET task_id = ? WHERE id = ?")
        .bind(task_id)
        .bind(session_id)
        .execute(state.db.pool())
        .await
        .expect("attach session to task");
}

/// An authenticated principal whose `sub` may match an org `ah_user_ids` entry.
/// Authority is resolved server-side from this principal — never a header.
fn principal(sub: &str) -> Claims {
    Claims {
        sub: sub.to_string(),
        exp: 9_999_999_999,
        iss: None,
        aud: None,
        org_id: None,
        project_id: None,
        roles: vec![],
        active_team_id: None,
    }
}

/// The cosmetic display header (attribution only; carries no authority).
fn display_headers(display: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("x-ah-from-display", HeaderValue::from_str(display).unwrap());
    headers
}

fn feature(name: &str) -> FeatureDescriptor {
    FeatureDescriptor {
        name: FeatureName::new(name).unwrap(),
        version: "1.0.0".to_string(),
        attributes: Default::default(),
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    }
}

const ORG_TOML: &str = r#"
schema = "ah.org-context.v1"
[org]
name = "Metacraft Labs"
[[roles]]
id = "sre"
grants = ["task.steer", "product.decision"]
[[people]]
id = "u-dana"
name = "Dana"
roles = ["sre"]
ah_user_ids = ["acct-dana"]
chat = { slack = "U0DANA" }
"#;

// ── 1. Deliver to a task-DAG peer ────────────────────────────────────────────

#[tokio::test]
async fn test_cross_agent_message_delivers_to_task_peer() {
    let (state, controller) = build_state().await;
    let requester = create_running_session(&state).await;
    let peer = create_running_session(&state).await;
    attach_to_task(&state, &requester, "task-xam-1").await;
    attach_to_task(&state, &peer, "task-xam-1").await;

    let request = CrossAgentRequest::new(
        requester.clone(),
        RecipientDescriptor::ById { id: peer.clone() },
        "the windows build passed — please rebase",
    );

    let caller = principal("impl-agent");
    let (status, resp) = handle_cross_agent_request(
        &state,
        &TenantContext::default(),
        Some(&caller),
        &requester,
        &display_headers("Implementation Agent"),
        request,
        None,
    )
    .await
    .expect("cross-agent deliver to peer");

    assert_eq!(status, StatusCode::OK);
    assert_eq!(resp.0.decision, "deliver");
    assert!(resp.0.resolved.iter().any(|r| r == &peer));

    assert!(
        wait_injected(&controller, &peer, "please rebase").await,
        "peer received the cross-agent message; got {:?}",
        controller.injected_for(&peer)
    );
    let injected = controller.injected_for(&peer);
    assert!(
        injected.iter().any(|m| m.starts_with(
            "[agent message from Implementation Agent (host not reported) via Agent Harbor, not \
             typed by the operator]"
        ) && m.contains("please rebase")),
        "the delivered message is attributed as a peer agent; got {injected:?}"
    );
    assert!(
        controller.injected_for(&requester).is_empty(),
        "the requester must not receive its own outbound message"
    );
}

// ── 2. Resolve an executor via the capability source (to a running session) ──

#[tokio::test]
async fn test_cross_agent_capability_resolves_executor() {
    let (state, _controller) = build_state().await;
    // A running session that also advertises the `os.windows` capability under
    // its own id (the executor id == its session id in the self-hosted case).
    let win_agent = create_running_session(&state).await;
    ExecutorFeaturesStore::new(state.db.pool())
        .replace_features(&win_agent, &[feature("os.windows"), feature("vm.kvm")])
        .await
        .expect("advertise features");

    let requester = create_running_session(&state).await;
    let caller = principal("impl-agent");
    let request = CrossAgentRequest::new(
        requester.clone(),
        RecipientDescriptor::ByCapability {
            query: ah_rest_api_contract::cross_agent_messaging::CapabilityQuery {
                key: "os".to_string(),
                value: "windows".to_string(),
            },
        },
        "run the Windows test suite",
    );

    let (status, resp) = handle_cross_agent_request(
        &state,
        &TenantContext::default(),
        Some(&caller),
        &requester,
        &display_headers("Implementation Agent"),
        request,
        None,
    )
    .await
    .expect("cross-agent capability resolve");

    // The `os=windows` query resolved to the advertising executor's RUNNING
    // SESSION via `find_executors_by_feature` + the running-session resolution
    // (bug-fix 3), classified low-stakes → deliver.
    assert_eq!(status, StatusCode::OK);
    assert_eq!(resp.0.decision, "deliver");
    assert!(
        resp.0.resolved.iter().any(|r| r == &win_agent),
        "the capability query resolved the advertising executor's session; got {:?}",
        resp.0.resolved
    );

    // A non-matching capability query resolves nothing.
    let miss = CrossAgentRequest::new(
        requester.clone(),
        RecipientDescriptor::ByCapability {
            query: ah_rest_api_contract::cross_agent_messaging::CapabilityQuery {
                key: "os".to_string(),
                value: "plan9".to_string(),
            },
        },
        "anyone on plan9?",
    );
    let (_s, miss_resp) = handle_cross_agent_request(
        &state,
        &TenantContext::default(),
        Some(&caller),
        &requester,
        &display_headers("Implementation Agent"),
        miss,
        None,
    )
    .await
    .expect("capability miss");
    assert_eq!(miss_resp.0.decision, "no_recipient");
    assert!(miss_resp.0.resolved.is_empty());
}

// ── 2b. Bug-fix 3: a capability match with NO running session is dropped ──────

#[tokio::test]
async fn test_capability_without_running_session_is_not_misdelivered() {
    let (state, _controller) = build_state().await;
    // Advertise a feature under a bare executor id that is NOT a session.
    ExecutorFeaturesStore::new(state.db.pool())
        .replace_features("executor-no-session", &[feature("os.windows")])
        .await
        .expect("advertise features");

    let requester = create_running_session(&state).await;
    let caller = principal("impl-agent");
    let request = CrossAgentRequest::new(
        requester.clone(),
        RecipientDescriptor::ByCapability {
            query: ah_rest_api_contract::cross_agent_messaging::CapabilityQuery {
                key: "os".to_string(),
                value: "windows".to_string(),
            },
        },
        "run the Windows test suite",
    );
    let (_status, resp) = handle_cross_agent_request(
        &state,
        &TenantContext::default(),
        Some(&caller),
        &requester,
        &display_headers("Implementation Agent"),
        request,
        None,
    )
    .await
    .expect("capability with no session");
    // The bare executor id must NOT be delivered to (never mis-delivered).
    assert_eq!(resp.0.decision, "no_recipient");
    assert!(resp.0.resolved.is_empty());
}

// ── 3. Human recipient: park on publish_and_await, resume on reply ───────────

#[tokio::test(flavor = "multi_thread")]
async fn test_cross_agent_message_to_human_parks_and_resumes() {
    let dir = tempfile::tempdir().unwrap();
    write_org(dir.path(), ORG_TOML);
    let (state, controller) = build_state().await;
    let requester = create_session_with_workspace(&state, dir.path()).await;

    // Spawn the human responder: poll the inbox for the awaiting-response
    // notification routed to the `sre` role, then record Dana's reply.
    let store = state.notification_routes.clone().expect("store");
    let sinks = state.notification_sinks.clone();
    let awaiters = state.notification_awaiters.clone();
    let responder = tokio::spawn(async move {
        let recipient = NotificationRecipient::Role {
            org_id: DEFAULT_TENANT_ID.to_string(),
            role: "sre".to_string(),
        };
        let filters = ListNotificationsFilters {
            state: Some(NotificationState::AwaitingResponse),
            ..Default::default()
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            let rows = store
                .list_notifications(DEFAULT_TENANT_ID, &recipient, &filters)
                .await
                .expect("list notifications");
            if let Some(notif) = rows.first() {
                let resolved = record_response(
                    &store,
                    &sinks,
                    DEFAULT_TENANT_ID,
                    notif.id,
                    ResponsePayload::Text {
                        value: "yes, roll back to v1.4".to_string(),
                    },
                    None,
                )
                .await
                .expect("record response")
                .expect("resolved notification");
                assert!(awaiters.resolve(notif.id, resolved), "awaiter resolved");
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("never observed the awaiting-response notification");
    });

    let mut request = CrossAgentRequest::new(
        requester.clone(),
        RecipientDescriptor::ByRole {
            org_role: "sre".to_string(),
            project: None,
        },
        "the staging deploy is failing — should I roll back?",
    );
    request.await_reply = true;

    let caller = principal("impl-agent");
    let (status, resp) = handle_cross_agent_request(
        &state,
        &TenantContext::default(),
        Some(&caller),
        &requester,
        &display_headers("Implementation Agent"),
        request,
        None,
    )
    .await
    .expect("cross-agent human await");

    responder.await.expect("responder");

    assert_eq!(status, StatusCode::OK);
    assert_eq!(resp.0.reply.as_deref(), Some("yes, roll back to v1.4"));
    assert!(resp.0.resolved.iter().any(|r| r == "Dana"));

    assert!(
        wait_injected(&controller, &requester, "roll back to v1.4").await,
        "the requester resumed with the human reply; got {:?}",
        controller.injected_for(&requester)
    );
    let injected = controller.injected_for(&requester);
    assert!(
        injected.iter().any(|m| m.contains("[from: Dana (channel)]")),
        "the reply is attributed to Dana as a channel participant; got {injected:?}"
    );
}

// ── 4. Under-granted category is held (routed to the Manager) ────────────────

#[tokio::test]
async fn test_cross_agent_under_granted_category_is_held() {
    let dir = tempfile::tempdir().unwrap();
    write_org(dir.path(), ORG_TOML);
    let (state, controller) = build_state().await;
    let requester = create_session_with_workspace(&state, dir.path()).await;

    let mut request = CrossAgentRequest::new(
        requester.clone(),
        RecipientDescriptor::ByRole {
            org_role: "sre".to_string(),
            project: None,
        },
        "approve the production publish",
    );
    // A category the requesting identity (mallory, unbound in the org) is NOT
    // granted.
    request.category = Some("publication.approve".to_string());

    // `acct-mallory` is not in any `ah_user_ids` ⇒ holds no grants.
    let caller = principal("acct-mallory");
    let (status, resp) = handle_cross_agent_request(
        &state,
        &TenantContext::default(),
        Some(&caller),
        &requester,
        &display_headers("Mallory"),
        request,
        None,
    )
    .await
    .expect("under-granted send is held, not rejected");

    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(resp.0.decision, "hold");
    assert!(
        resp.0.note.contains("under-granted"),
        "the hold note names the under-granted category: {}",
        resp.0.note
    );
    assert!(controller.injected_for(&requester).is_empty());
}

// ── 5. The mounted handler branches on request-body shape ────────────────────

#[tokio::test]
async fn test_post_session_message_branches_on_shape() {
    use ah_rest_server::handlers::suggestions::post_session_message;
    use axum::extract::{Path, State};
    use axum::{Extension, Json};

    let (state, controller) = build_state().await;
    let session_id = create_running_session(&state).await;

    // (a) M9 shape (InboundAgentMessageRequest, camelCase `from`+`message`).
    let m9_body = serde_json::json!({
        "from": "builder-agent",
        "displayName": "Builder",
        "message": "the build passed on windows",
        "advisory": false,
    });
    let resp = post_session_message(
        Extension(TenantContext::default()),
        Extension(RequestPrincipal(None)),
        None,
        State(state.clone()),
        Path(session_id.clone()),
        HeaderMap::new(),
        Json(m9_body),
    )
    .await
    .expect("m9-shaped message routes to post_agent_message");
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        wait_injected(&controller, &session_id, "build passed on windows").await,
        "the M9 branch delivered the direct peer message"
    );

    // (b) M3 shape (CrossAgentRequest): routes to the cross-agent handler. With
    // no resolvable recipient the handler returns a 200 no_recipient result.
    let request = CrossAgentRequest::new(
        session_id.clone(),
        RecipientDescriptor::ById {
            id: "no-such-session".to_string(),
        },
        "hello",
    );
    let resp = post_session_message(
        Extension(TenantContext::default()),
        Extension(RequestPrincipal(None)),
        None,
        State(state.clone()),
        Path(session_id.clone()),
        HeaderMap::new(),
        Json(serde_json::to_value(&request).unwrap()),
    )
    .await
    .expect("m3-shaped message routes to the cross-agent handler");
    assert_eq!(resp.status(), StatusCode::OK);
}

// Note: the per-session budget and per-hop fan-out resource quotas (and their
// reject→403 surfacing) are exercised at the pure-policy layer
// (`cross_agent_messaging::tests::policy_budget_and_fanout_quotas_reject_before_anything_else`).
// There is deliberately no mechanical hop-depth / loop guard: cross-agent messages
// are re-reasoned by the recipient (never retransmitted verbatim), so loop
// avoidance relies on agent judgment, not a hop count.

// ── 7. Grants come from the resolver, not a client header ────────────────────

#[tokio::test]
async fn test_granted_categories_sourced_from_resolver_not_header() {
    const MSG_ORG: &str = r#"
schema = "ah.org-context.v1"
[[roles]]
id = "messenger"
grants = ["product.decision"]
[[people]]
id = "dana"
name = "Dana"
roles = ["messenger"]
ah_user_ids = ["acct-dana"]
"#;
    let dir = tempfile::tempdir().unwrap();
    write_org(dir.path(), MSG_ORG);
    let (state, controller) = build_state().await;
    let requester = create_session_with_workspace(&state, dir.path()).await;
    let peer = create_running_session(&state).await;
    attach_to_task(&state, &requester, "task-grant").await;
    attach_to_task(&state, &peer, "task-grant").await;

    // (a) A client that FORGES `x-ah-granted-categories: product.decision` but is
    // an unbound principal holding no grants. The header is ignored; the resolver
    // says under-granted ⇒ HELD, never delivered.
    let mut forged_headers = display_headers("Mallory");
    forged_headers.insert(
        "x-ah-granted-categories",
        HeaderValue::from_static("product.decision"),
    );
    let mut req_a = CrossAgentRequest::new(
        requester.clone(),
        RecipientDescriptor::ById { id: peer.clone() },
        "ship the redesign now",
    );
    req_a.category = Some("product.decision".to_string());
    let mallory = principal("acct-mallory");
    let (status_a, resp_a) = handle_cross_agent_request(
        &state,
        &TenantContext::default(),
        Some(&mallory),
        &requester,
        &forged_headers,
        req_a,
        None,
    )
    .await
    .expect("forged header does not escalate");
    assert_eq!(
        status_a,
        StatusCode::ACCEPTED,
        "the forged header did not grant authority — the send is held, not delivered"
    );
    assert_eq!(resp_a.0.decision, "hold");
    assert!(resp_a.0.note.contains("under-granted"));
    assert!(
        controller.injected_for(&peer).is_empty(),
        "a forged header must not deliver an under-granted message"
    );

    // (b) The SAME category from a principal the RESOLVER actually grants
    // (`acct-dana` ⇒ messenger ⇒ product.decision), with NO header at all ⇒
    // delivered. The grant decision is the resolver's, not the header's.
    let mut req_b = CrossAgentRequest::new(
        requester.clone(),
        RecipientDescriptor::ById { id: peer.clone() },
        "ship the redesign now",
    );
    req_b.category = Some("product.decision".to_string());
    let dana = principal("acct-dana");
    let (status_b, resp_b) = handle_cross_agent_request(
        &state,
        &TenantContext::default(),
        Some(&dana),
        &requester,
        &HeaderMap::new(),
        req_b,
        None,
    )
    .await
    .expect("resolver-granted send delivers");
    assert_eq!(status_b, StatusCode::OK);
    assert_eq!(resp_b.0.decision, "deliver");
    assert!(
        wait_injected(&controller, &peer, "ship the redesign now").await,
        "the resolver-granted message reaches the peer; got {:?}",
        controller.injected_for(&peer)
    );
}

// ── 8. Bug-fix 2: --await to a peer agent is explicit, not silently dropped ───

#[tokio::test]
async fn test_peer_agent_await_is_explicit_not_silently_dropped() {
    let (state, controller) = build_state().await;
    let requester = create_running_session(&state).await;
    let peer = create_running_session(&state).await;
    attach_to_task(&state, &requester, "task-await").await;
    attach_to_task(&state, &peer, "task-await").await;

    let mut request = CrossAgentRequest::new(
        requester.clone(),
        RecipientDescriptor::ById { id: peer.clone() },
        "did the windows build pass?",
    );
    request.await_reply = true;

    let caller = principal("impl-agent");
    let (status, resp) = handle_cross_agent_request(
        &state,
        &TenantContext::default(),
        Some(&caller),
        &requester,
        &display_headers("Implementation Agent"),
        request,
        None,
    )
    .await
    .expect("peer await");

    // The message is delivered (not dropped) and the response makes the
    // unsupported-await behavior explicit rather than silently ignoring the flag.
    assert_eq!(status, StatusCode::OK);
    assert_eq!(resp.0.decision, "deliver");
    assert!(resp.0.reply.is_none());
    assert!(
        resp.0.note.contains("await is not supported") && resp.0.note.contains("asynchronously"),
        "the --await flag is surfaced explicitly for peer agents; got {:?}",
        resp.0.note
    );
    assert!(
        wait_injected(&controller, &peer, "did the windows build pass?").await,
        "the peer still received the message"
    );
}
