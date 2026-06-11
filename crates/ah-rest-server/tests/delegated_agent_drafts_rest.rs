// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Delegated Agent Layer F.9 REST surface:
//!
//!   * `GET    /api/v1/delegated-agents/{id}/drafts?status=...`
//!   * `GET    /api/v1/delegated-agents/{id}/drafts/{did}`
//!   * `POST   /api/v1/delegated-agents/{id}/drafts/{did}/approve`
//!   * `POST   /api/v1/delegated-agents/{id}/drafts/{did}/reject`
//!   * `POST   /api/v1/delegated-agents/{id}/drafts/{did}/edit-then-send`
//!
//! Each test boots a real `ah-rest-server` against a per-test sqlite
//! tempfile (NOT `:memory:`, per the workspace test convention),
//! seeds the delegated_agents + workspace_templates + sessions +
//! pending_drafts rows directly via the F.1/F.4/F.9 store, and
//! exercises the REST surface over HTTP.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ah_delegated_agent_session::{SessionManager, StubSandboxProvisioner};
use ah_delegated_agent_workspace::{
    Materializer,
    stubs::{StubGitRunner, StubHttpFetcher, StubKbResolver, StubSecretResolver},
};
use ah_domain_types::delegated_agent::{
    AuditLogLevel, ContentFormat, DelegatedAgentStatus, EngagementFilter, OutboundKind,
    OutboundPolicy, SelfReflectionScope, SessionScope, SessionState, WorkspaceTemplateComponent,
};
use ah_local_db::{
    DEFAULT_TENANT_ID, DelegatedAgentsStore, NewDelegatedAgent, NewDelegatedAgentSession,
    NewPendingDraft, NewWorkspaceTemplate,
};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use chrono::{Duration, Utc};
use serde_json::{Value, json};

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_delegated_agent_drafts_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

struct BootHarness {
    addr: String,
    serve: tokio::task::JoinHandle<()>,
    pool: sqlx::AnyPool,
    _workspace_dir: tempfile::TempDir,
    _config: ServerConfig,
}

impl Drop for BootHarness {
    fn drop(&mut self) {
        self.serve.abort();
    }
}

async fn boot_server() -> BootHarness {
    boot_server_with_transport(None, None).await
}

/// F.10: boot a server with the supplied outbound transport + audit
/// writer wired into AppState. Tests pass `Some(TestOutboundTransport)`
/// to exercise send-on-approve.
async fn boot_server_with_transport(
    transport: Option<std::sync::Arc<dyn ah_delegated_agent_session::OutboundTransport>>,
    audit_writer: Option<std::sync::Arc<dyn ah_delegated_agent_session::OutboundAuditWriter>>,
) -> BootHarness {
    let _ = tracing_subscriber::fmt::try_init();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    let workspace_dir = tempfile::tempdir().expect("ws tempdir");
    let materializer = Arc::new(Materializer::new(
        Arc::new(StubSecretResolver::new(Vec::<(&str, &[u8])>::new())),
        Arc::new(StubKbResolver::default()),
        Arc::new(StubGitRunner::default()),
        Arc::new(StubHttpFetcher::new(Vec::<(&str, &[u8])>::new())),
    ));
    let stub = Arc::new(StubSandboxProvisioner::new());
    let manager = SessionManager::new(
        Arc::new(state.db.pool().clone()),
        materializer,
        stub.clone(),
        workspace_dir.path().to_path_buf(),
        "executor-test".into(),
    );

    let pool = state.db.pool().clone();

    let mut state = state;
    state.delegated_agent_session_runtime = Some(Arc::new(manager));
    state.delegated_agent_outbound_transport = transport;
    state.delegated_agent_outbound_audit_writer = audit_writer;

    let server = Server::with_state(config.clone(), state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr().to_string();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    BootHarness {
        addr,
        serve,
        pool,
        _workspace_dir: workspace_dir,
        _config: config,
    }
}

fn make_new_agent(tenant_id: &str, workspace_template_id: &str) -> NewDelegatedAgent {
    NewDelegatedAgent {
        tenant_id: tenant_id.into(),
        workspace_id: "ws-1".into(),
        name: "agent".into(),
        purpose: "p".into(),
        created_by_ah_user_id: "user-1".into(),
        status: DelegatedAgentStatus::Active,
        sandbox_profile_id: "sp-1".into(),
        workspace_template_id: workspace_template_id.into(),
        session_scope: SessionScope::Thread,
        session_ttl_secs: 3600,
        session_max_messages: 30,
        session_max_concurrent: 5,
        ampa_adapter_installs: vec!["install-1".into()],
        custom_tools_per_adapter: Default::default(),
        network_agnostic_tools: vec![],
        external_mcp_tools: vec![],
        self_reflection_tool_enabled: false,
        self_reflection_scope: SelfReflectionScope::OwnThreadsOnly,
        self_reflection_max_lookback_days: 30,
        feeds: vec![],
        mention_triggers: vec![],
        follow_list: vec![],
        rate_inbound_per_hour: 100,
        engagement_filter: EngagementFilter::default(),
        outbound_policy: OutboundPolicy::DraftForApproval {
            approver_user_ids: vec!["user-1".into()],
            approval_timeout_secs: 3600,
        },
        output_filters: vec![],
        rate_outbound_per_hour: 10,
        rate_outbound_per_day: 50,
        rate_outbound_per_target_per_day: 3,
        cost_budget_per_month_usd: 10.0,
        display_name: "Display".into(),
        avatar_url: None,
        bio: None,
        cannot_impersonate: vec![],
        audit_log_level: AuditLogLevel::Summary,
        audit_retention_days: 30,
        allow_lower_tier_sandbox: false,
        allow_wildcard_egress: false,
    }
}

fn make_new_template(tenant_id: &str) -> NewWorkspaceTemplate {
    NewWorkspaceTemplate {
        tenant_id: tenant_id.into(),
        name: "tpl".into(),
        description: None,
        components: vec![WorkspaceTemplateComponent::LiteralFile {
            path: "AGENTS.md".into(),
            content: "# agent\n".into(),
            format: ContentFormat::Markdown,
            mode: 0o644,
        }],
        ephemeral_dirs: vec![],
        created_by_ah_user_id: "user-1".into(),
    }
}

async fn seed_agent(pool: &sqlx::AnyPool, tenant_id: &str) -> String {
    let store = DelegatedAgentsStore::new(pool);
    let template = store.create_template(&make_new_template(tenant_id)).await.expect("tpl");
    let agent = store
        .create_agent(&make_new_agent(tenant_id, &template.id))
        .await
        .expect("agent");
    agent.id
}

async fn seed_session(pool: &sqlx::AnyPool, delegated_agent_id: &str, scope_key: &str) -> String {
    let store = DelegatedAgentsStore::new(pool);
    let now = Utc::now();
    let handle = ah_delegated_agent_session::SandboxHandle {
        id: uuid::Uuid::now_v7().to_string(),
        workspace_path: std::env::temp_dir(),
        kind: "stub".into(),
    };
    let sandbox_handle = serde_json::to_vec(&handle).expect("encode handle");
    let new_session = NewDelegatedAgentSession {
        delegated_agent_id: delegated_agent_id.into(),
        scope_key: scope_key.into(),
        sandbox_handle,
        workspace_path: handle.workspace_path.to_string_lossy().into_owned(),
        executor_id: "executor-test".into(),
        started_at: now,
        last_activity_at: now,
        expires_at: now + Duration::seconds(3600),
        message_count: 0,
        state: SessionState::Active,
    };
    store.create_session(&new_session).await.expect("create session").id
}

async fn seed_draft(
    pool: &sqlx::AnyPool,
    agent_id: &str,
    session_id: &str,
    body: &str,
    expires_at: chrono::DateTime<Utc>,
) -> String {
    let store = DelegatedAgentsStore::new(pool);
    let draft = NewPendingDraft {
        delegated_agent_id: agent_id.into(),
        session_id: session_id.into(),
        scope_key: "th-1".into(),
        target_install_id: "install-1".into(),
        target_reference: json!({"thread_id": "th-1"}),
        kind: OutboundKind::Post,
        body: body.into(),
        body_format: ContentFormat::Markdown,
        rendering_hints: json!({}),
        attachments: vec![],
        created_at: Utc::now(),
        expires_at,
        correlated_notification_id: format!("notif-{}", uuid::Uuid::now_v7()),
    };
    store.create_draft(&draft).await.expect("create draft").id
}

// =====================================================================
// 1. draft_approve_via_rest_records_decision
// =====================================================================
#[tokio::test(flavor = "multi_thread")]
async fn draft_approve_via_rest_records_decision() {
    let h = boot_server().await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;
    let session_id = seed_session(&h.pool, &agent_id, "th-1").await;
    let draft_id = seed_draft(
        &h.pool,
        &agent_id,
        &session_id,
        "hello world",
        Utc::now() + Duration::seconds(3600),
    )
    .await;

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/drafts/{}/approve",
        h.addr, agent_id, draft_id
    );
    let resp = http.post(&url).json(&json!({})).send().await.expect("approve");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::OK,
        "approve must succeed"
    );
    let body: Value = resp.json().await.expect("json");
    assert_eq!(
        body.get("id").and_then(|v| v.as_str()),
        Some(draft_id.as_str())
    );
    assert_eq!(
        body.get("status").and_then(|v| v.as_str()),
        Some("decided"),
        "status should flip to decided: {body:?}"
    );
    assert_eq!(
        body.get("decision").and_then(|v| v.as_str()),
        Some("approve")
    );
    assert!(
        body.get("decision_by").and_then(|v| v.as_str()).is_some(),
        "decision_by must be populated: {body:?}"
    );
    assert!(body.get("decision_at").and_then(|v| v.as_str()).is_some());

    // Second approve must conflict.
    let resp2 = http.post(&url).json(&json!({})).send().await.expect("second approve");
    assert_eq!(resp2.status(), reqwest::StatusCode::CONFLICT);
}

// =====================================================================
// 2. draft_reject_via_rest_records_decision
// =====================================================================
#[tokio::test(flavor = "multi_thread")]
async fn draft_reject_via_rest_records_decision() {
    let h = boot_server().await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;
    let session_id = seed_session(&h.pool, &agent_id, "th-2").await;
    let draft_id = seed_draft(
        &h.pool,
        &agent_id,
        &session_id,
        "draft to reject",
        Utc::now() + Duration::seconds(3600),
    )
    .await;

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/drafts/{}/reject",
        h.addr, agent_id, draft_id
    );
    let resp = http
        .post(&url)
        .json(&json!({"reason": "off-topic for this thread"}))
        .send()
        .await
        .expect("reject");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.expect("json");
    assert_eq!(
        body.get("decision").and_then(|v| v.as_str()),
        Some("reject")
    );
    assert_eq!(
        body.get("reject_reason").and_then(|v| v.as_str()),
        Some("off-topic for this thread")
    );
    assert_eq!(body.get("status").and_then(|v| v.as_str()), Some("decided"));
}

// =====================================================================
// 3. draft_edit_then_send_via_rest_records_edit
// =====================================================================
#[tokio::test(flavor = "multi_thread")]
async fn draft_edit_then_send_via_rest_records_edit() {
    let h = boot_server().await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;
    let session_id = seed_session(&h.pool, &agent_id, "th-3").await;
    let draft_id = seed_draft(
        &h.pool,
        &agent_id,
        &session_id,
        "agent original",
        Utc::now() + Duration::seconds(3600),
    )
    .await;

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/drafts/{}/edit-then-send",
        h.addr, agent_id, draft_id
    );
    let resp = http
        .post(&url)
        .json(&json!({
            "edited_body": "approver rewrite",
        }))
        .send()
        .await
        .expect("edit-then-send");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.expect("json");
    assert_eq!(
        body.get("decision").and_then(|v| v.as_str()),
        Some("edit_and_approve")
    );
    assert_eq!(
        body.get("edited_body").and_then(|v| v.as_str()),
        Some("approver rewrite")
    );
    assert_eq!(
        body.get("body").and_then(|v| v.as_str()),
        Some("agent original"),
        "original body is preserved alongside edited_body"
    );

    // Empty edited_body -> 400.
    let session2 = seed_session(&h.pool, &agent_id, "th-empty").await;
    let did2 = seed_draft(
        &h.pool,
        &agent_id,
        &session2,
        "x",
        Utc::now() + Duration::seconds(3600),
    )
    .await;
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/drafts/{}/edit-then-send",
        h.addr, agent_id, did2
    );
    let resp = http
        .post(&url)
        .json(&json!({"edited_body": "   "}))
        .send()
        .await
        .expect("empty edit");
    assert_eq!(resp.status(), reqwest::StatusCode::BAD_REQUEST);
}

// =====================================================================
// 4. draft_get_returns_404_for_unknown_id
// =====================================================================
#[tokio::test(flavor = "multi_thread")]
async fn draft_get_returns_404_for_unknown_id() {
    let h = boot_server().await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/drafts/does-not-exist",
        h.addr, agent_id
    );
    let resp = http.get(&url).send().await.expect("404");
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    // Unknown agent → 404.
    let resp = http
        .get(format!(
            "http://{}/api/v1/delegated-agents/nope/drafts/whatever",
            h.addr
        ))
        .send()
        .await
        .expect("404 agent");
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);
}

// =====================================================================
// 5. draft_list_filtered_by_status
// =====================================================================
#[tokio::test(flavor = "multi_thread")]
async fn draft_list_filtered_by_status() {
    let h = boot_server().await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;
    let sess_id = seed_session(&h.pool, &agent_id, "th-l").await;
    // Three drafts: one pending, one to decide, one to expire.
    let pending = seed_draft(
        &h.pool,
        &agent_id,
        &sess_id,
        "pending",
        Utc::now() + Duration::seconds(3600),
    )
    .await;
    let to_decide = seed_draft(
        &h.pool,
        &agent_id,
        &sess_id,
        "to_decide",
        Utc::now() + Duration::seconds(3600),
    )
    .await;
    let to_expire = seed_draft(
        &h.pool,
        &agent_id,
        &sess_id,
        "to_expire",
        Utc::now() - Duration::seconds(1),
    )
    .await;
    // Move one through approve.
    let store = DelegatedAgentsStore::new(&h.pool);
    store
        .record_decision(
            &to_decide,
            DEFAULT_TENANT_ID,
            ah_local_db::DraftDecision::Approve,
            "tester",
            None,
            None,
        )
        .await
        .unwrap();
    let n_expired = store.expire_drafts_past_deadline(Utc::now()).await.unwrap();
    assert_eq!(n_expired, 1);

    let http = reqwest::Client::new();
    let base = format!(
        "http://{}/api/v1/delegated-agents/{}/drafts",
        h.addr, agent_id
    );

    // pending
    let resp = http.get(format!("{base}?status=pending")).send().await.expect("p");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.expect("json");
    let items = body.get("items").and_then(|v| v.as_array()).expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].get("id").and_then(|v| v.as_str()),
        Some(pending.as_str())
    );

    // decided
    let resp = http.get(format!("{base}?status=decided")).send().await.expect("d");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.expect("json");
    let items = body.get("items").and_then(|v| v.as_array()).expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].get("id").and_then(|v| v.as_str()),
        Some(to_decide.as_str())
    );

    // expired
    let resp = http.get(format!("{base}?status=expired")).send().await.expect("e");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.expect("json");
    let items = body.get("items").and_then(|v| v.as_array()).expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].get("id").and_then(|v| v.as_str()),
        Some(to_expire.as_str())
    );

    // No filter -> all three.
    let resp = http.get(&base).send().await.expect("all");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.expect("json");
    let items = body.get("items").and_then(|v| v.as_array()).expect("items");
    assert_eq!(items.len(), 3);

    // Bogus filter -> 400.
    let resp = http.get(format!("{base}?status=bogus")).send().await.expect("bad");
    assert_eq!(resp.status(), reqwest::StatusCode::BAD_REQUEST);
}

// =====================================================================
// 6. draft_decision_via_rest_tenant_isolated
// =====================================================================
#[tokio::test(flavor = "multi_thread")]
async fn draft_decision_via_rest_tenant_isolated() {
    // Tenant isolation: a draft owned by tenant A must NOT be
    // visible / decidable through endpoints called with tenant B.
    // The default deployment uses a single DEFAULT_TENANT_ID, so we
    // exercise the store-level isolation by seeding two tenants and
    // verifying the cross-tenant GET via REST surfaces 404.
    let h = boot_server().await;
    let tenant_a = "00000000-0000-0000-0000-00000000000a";
    let tenant_b = "00000000-0000-0000-0000-00000000000b";
    // Boot wires a tenant middleware that injects DEFAULT_TENANT_ID;
    // we seed tenant_a's agent + draft, then assert a request for
    // an agent whose tenant_id is OTHER than the request's tenant
    // surfaces 404.
    //
    // Because the REST middleware in this test deployment pins the
    // tenant to DEFAULT_TENANT_ID, we instead validate the
    // store-level isolation via the DELETE endpoint contract: the
    // tenant context middleware will not match a tenant_a agent
    // when the request is in DEFAULT_TENANT_ID scope, so the agent
    // (and any draft beneath it) surfaces 404 from the require_agent
    // gate.
    let agent_a = seed_agent(&h.pool, tenant_a).await;
    let session = seed_session(&h.pool, &agent_a, "th-iso").await;
    let draft = seed_draft(
        &h.pool,
        &agent_a,
        &session,
        "tenant-a draft",
        Utc::now() + Duration::seconds(3600),
    )
    .await;

    let http = reqwest::Client::new();
    // Default tenant context cannot see tenant_a's draft.
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/drafts/{}",
        h.addr, agent_a, draft
    );
    let resp = http.get(&url).send().await.expect("cross-tenant get");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::NOT_FOUND,
        "cross-tenant GET must return 404, not 200; this would leak the draft"
    );

    // Likewise, approve/reject/edit must 404 across tenants.
    let approve = format!(
        "http://{}/api/v1/delegated-agents/{}/drafts/{}/approve",
        h.addr, agent_a, draft
    );
    let resp = http.post(&approve).json(&json!({})).send().await.expect("cross-tenant approve");
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    // Sanity: the draft is reachable from a request that DOES carry
    // tenant_a -- we exercise this by querying the store directly
    // (the REST surface in this deployment doesn't expose a tenant
    // selector, so the direct-store check stands in for the
    // happy-path side of the isolation).
    let store = DelegatedAgentsStore::new(&h.pool);
    let row = store.get_draft(&draft, tenant_a).await.unwrap().expect("present in tenant_a");
    assert_eq!(row.tenant_id, tenant_a);
    // And tenant_b can't see it.
    assert!(store.get_draft(&draft, tenant_b).await.unwrap().is_none());
}

// =====================================================================
// F.10 — send-on-approve via the AppState-wired OutboundTransport
// =====================================================================

fn sample_receipt(platform_id: &str) -> ah_delegated_agent_session::OutboundReceipt {
    ah_delegated_agent_session::OutboundReceipt {
        platform_message_id: platform_id.into(),
        sent_at: Utc::now(),
        adapter_extras: json!({"network": "telegram"}),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn draft_approve_with_transport_sends_and_records_receipt() {
    let receipt = sample_receipt("msg-approve-1");
    let transport = std::sync::Arc::new(
        ah_delegated_agent_session::TestOutboundTransport::with_receipt(receipt.clone()),
    );
    let audit_writer =
        std::sync::Arc::new(ah_delegated_agent_session::TestOutboundAuditWriter::new());
    let h = boot_server_with_transport(Some(transport.clone()), Some(audit_writer.clone())).await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;
    let session_id = seed_session(&h.pool, &agent_id, "th-approve").await;
    let draft_id = seed_draft(
        &h.pool,
        &agent_id,
        &session_id,
        "hello world",
        Utc::now() + Duration::seconds(3600),
    )
    .await;

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/drafts/{}/approve",
        h.addr, agent_id, draft_id
    );
    let resp = http.post(&url).json(&json!({})).send().await.expect("approve");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::OK,
        "approve must succeed: {:?}",
        resp
    );
    let body: Value = resp.json().await.expect("json");

    // Draft row reflects the receipt.
    assert_eq!(
        body.get("decision").and_then(|v| v.as_str()),
        Some("approve")
    );
    assert_eq!(
        body.get("platform_message_id").and_then(|v| v.as_str()),
        Some("msg-approve-1"),
        "send-on-approve must populate platform_message_id on the draft row: {body:?}"
    );
    assert!(
        body.get("sent_at").and_then(|v| v.as_str()).is_some(),
        "sent_at must be populated: {body:?}"
    );

    // Transport was invoked once with the original body.
    let calls = transport.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].outbound.body, "hello world");
    assert_eq!(calls[0].install_id, "install-1");

    // Audit log records `outbound` row.
    let sent = audit_writer.sent_entries();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].install_id, "install-1");
    assert_eq!(sent[0].receipt.platform_message_id, "msg-approve-1");
    assert!(audit_writer.rejected_entries().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn draft_approve_with_edited_body_sends_edited_text() {
    let receipt = sample_receipt("msg-edited-1");
    let transport = std::sync::Arc::new(
        ah_delegated_agent_session::TestOutboundTransport::with_receipt(receipt.clone()),
    );
    let audit_writer =
        std::sync::Arc::new(ah_delegated_agent_session::TestOutboundAuditWriter::new());
    let h = boot_server_with_transport(Some(transport.clone()), Some(audit_writer.clone())).await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;
    let session_id = seed_session(&h.pool, &agent_id, "th-edited").await;
    let draft_id = seed_draft(
        &h.pool,
        &agent_id,
        &session_id,
        "agent original",
        Utc::now() + Duration::seconds(3600),
    )
    .await;

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/drafts/{}/edit-then-send",
        h.addr, agent_id, draft_id
    );
    let resp = http
        .post(&url)
        .json(&json!({"edited_body": "approver rewrite"}))
        .send()
        .await
        .expect("edit-then-send");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.expect("json");
    assert_eq!(
        body.get("decision").and_then(|v| v.as_str()),
        Some("edit_and_approve")
    );
    assert_eq!(
        body.get("edited_body").and_then(|v| v.as_str()),
        Some("approver rewrite")
    );

    // Transport saw the EDITED body, not the original.
    let calls = transport.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].outbound.body, "approver rewrite",
        "edit-then-send must send the edited body, not the original: {calls:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn draft_reject_via_rest_does_not_send() {
    let receipt = sample_receipt("never-used");
    let transport = std::sync::Arc::new(
        ah_delegated_agent_session::TestOutboundTransport::with_receipt(receipt),
    );
    let audit_writer =
        std::sync::Arc::new(ah_delegated_agent_session::TestOutboundAuditWriter::new());
    let h = boot_server_with_transport(Some(transport.clone()), Some(audit_writer.clone())).await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;
    let session_id = seed_session(&h.pool, &agent_id, "th-reject").await;
    let draft_id = seed_draft(
        &h.pool,
        &agent_id,
        &session_id,
        "to reject",
        Utc::now() + Duration::seconds(3600),
    )
    .await;

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/drafts/{}/reject",
        h.addr, agent_id, draft_id
    );
    let resp = http
        .post(&url)
        .json(&json!({"reason": "off-topic"}))
        .send()
        .await
        .expect("reject");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    // Transport was NOT invoked on reject.
    assert!(
        transport.calls().is_empty(),
        "reject must not invoke the transport: {:?}",
        transport.calls()
    );
    assert!(audit_writer.sent_entries().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn draft_approve_with_stub_transport_marks_decided_but_send_deferred() {
    // Build a ProductionOutboundTransport over an InstallEndpoint
    // whose api-native sender is the stub-production sender that
    // returns the documented "deferred follow-on" TransportError.
    // The REST handler must return 202 Accepted with a structured
    // note while the draft row stays decided.
    let sender =
        std::sync::Arc::new(ah_delegated_agent_session::StubProductionApiNativeSender::new());
    let endpoint = ah_delegated_agent_session::InstallEndpoint::ApiNative {
        channel_type: "telegram".into(),
        sender,
    };
    let resolver = std::sync::Arc::new(
        ah_delegated_agent_session::TestInstallResolver::with_endpoint(endpoint),
    );
    let transport = std::sync::Arc::new(
        ah_delegated_agent_session::ProductionOutboundTransport::new(resolver, DEFAULT_TENANT_ID),
    );
    let audit_writer =
        std::sync::Arc::new(ah_delegated_agent_session::TestOutboundAuditWriter::new());
    let h = boot_server_with_transport(Some(transport), Some(audit_writer.clone())).await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;
    let session_id = seed_session(&h.pool, &agent_id, "th-deferred").await;
    let draft_id = seed_draft(
        &h.pool,
        &agent_id,
        &session_id,
        "send via deferred stub",
        Utc::now() + Duration::seconds(3600),
    )
    .await;

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/drafts/{}/approve",
        h.addr, agent_id, draft_id
    );
    let resp = http.post(&url).json(&json!({})).send().await.expect("approve");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::ACCEPTED,
        "deferred-stub send must return 202 Accepted"
    );
    let body: Value = resp.json().await.expect("json");
    assert_eq!(
        body.get("send_status").and_then(|v| v.as_str()),
        Some("deferred"),
        "body must carry send_status=deferred: {body:?}"
    );
    let detail = body.get("detail").and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        detail.contains("per-channel-type"),
        "detail must explain the stub: {detail:?}"
    );

    // Draft row stays decided: the embedded draft within the body
    // must report decision=approve.
    let inner = body.get("draft").expect("draft field");
    assert_eq!(
        inner.get("decision").and_then(|v| v.as_str()),
        Some("approve")
    );
    // platform_message_id stays unset because the stub did not send.
    assert!(
        inner.get("platform_message_id").map(|v| v.is_null()).unwrap_or(true)
            || inner.get("platform_message_id").is_none(),
        "platform_message_id must NOT be set when stub defers: {inner:?}"
    );

    // Audit log records the failure via the transport-error path.
    let rejected = audit_writer.rejected_entries();
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0].reason.reason_tag(), "transport_error");
}

#[tokio::test(flavor = "multi_thread")]
async fn draft_e2e_approve_sends_via_transport() {
    // Wider E2E flow: spin up the server, seed agent+session+draft,
    // approve via HTTP, verify the wire-level effects: transport
    // called once, audit row written, draft updated with receipt.
    let receipt = sample_receipt("e2e-msg-1");
    let transport = std::sync::Arc::new(
        ah_delegated_agent_session::TestOutboundTransport::with_receipt(receipt.clone()),
    );
    let audit_writer =
        std::sync::Arc::new(ah_delegated_agent_session::TestOutboundAuditWriter::new());
    let h = boot_server_with_transport(Some(transport.clone()), Some(audit_writer.clone())).await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;
    let session_id = seed_session(&h.pool, &agent_id, "th-e2e").await;
    let draft_id = seed_draft(
        &h.pool,
        &agent_id,
        &session_id,
        "e2e body",
        Utc::now() + Duration::seconds(3600),
    )
    .await;

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/drafts/{}/approve",
        h.addr, agent_id, draft_id
    );
    let resp = http.post(&url).json(&json!({})).send().await.expect("approve");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    // (1) transport called exactly once.
    assert_eq!(transport.calls().len(), 1);

    // (2) audit row written.
    assert_eq!(audit_writer.sent_entries().len(), 1);

    // (3) draft row updated -- fetch via GET to re-verify the
    // post-mark-sent state.
    let get_url = format!(
        "http://{}/api/v1/delegated-agents/{}/drafts/{}",
        h.addr, agent_id, draft_id
    );
    let resp = http.get(&get_url).send().await.expect("get");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.expect("json");
    assert_eq!(
        body.get("platform_message_id").and_then(|v| v.as_str()),
        Some("e2e-msg-1")
    );
    assert!(body.get("sent_at").and_then(|v| v.as_str()).is_some());
}
