// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Phase S.4 follow-on REST surface:
//!
//!   * `POST /api/v1/delegated-agents/{agent_id}/inbound`
//!
//! Each test boots a real `ah-rest-server` against a per-test sqlite
//! tempfile (NOT `:memory:`), injects an in-tree `SessionManager`
//! backed by the `StubSandboxProvisioner`, and exercises the inbound
//! REST surface over HTTP.  Mirrors the `delegated_agent_sessions_rest`
//! boot harness so the same wiring covers the new route.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ah_delegated_agent_session::{SessionManager, StubSandboxProvisioner};
use ah_delegated_agent_workspace::{
    Materializer,
    stubs::{StubGitRunner, StubHttpFetcher, StubKbResolver, StubSecretResolver},
};
use ah_domain_types::delegated_agent::{
    AuditLogLevel, ContentFormat, DelegatedAgentStatus, EngagementFilter, OutboundPolicy,
    SelfReflectionScope, SessionScope, WorkspaceTemplateComponent,
};
use ah_local_db::{
    DEFAULT_TENANT_ID, DelegatedAgentsStore, NewDelegatedAgent, NewWorkspaceTemplate,
};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use serde_json::{Value, json};

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_delegated_agent_inbound_{pid}_{n}.sqlite"));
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

async fn boot_server() -> BootHarness {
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

impl Drop for BootHarness {
    fn drop(&mut self) {
        self.serve.abort();
    }
}

fn make_new_agent(
    tenant_id: &str,
    workspace_template_id: &str,
    engagement_filter: EngagementFilter,
    rate_inbound_per_hour: u32,
) -> NewDelegatedAgent {
    NewDelegatedAgent {
        tenant_id: tenant_id.into(),
        workspace_id: "ws-1".into(),
        name: "test-agent".into(),
        purpose: "p".into(),
        created_by_ah_user_id: "user-1".into(),
        status: DelegatedAgentStatus::Active,
        sandbox_profile_id: "sp-1".into(),
        workspace_template_id: workspace_template_id.into(),
        session_scope: SessionScope::Thread,
        session_ttl_secs: 3600,
        session_max_messages: 30,
        session_max_concurrent: 5,
        ampa_adapter_installs: vec![],
        custom_tools_per_adapter: Default::default(),
        network_agnostic_tools: vec![],
        external_mcp_tools: vec![],
        self_reflection_tool_enabled: false,
        self_reflection_scope: SelfReflectionScope::OwnThreadsOnly,
        self_reflection_max_lookback_days: 30,
        feeds: vec![],
        mention_triggers: vec![],
        follow_list: vec![],
        rate_inbound_per_hour,
        engagement_filter,
        outbound_policy: OutboundPolicy::Autonomous,
        output_filters: vec![],
        rate_outbound_per_hour: 10,
        rate_outbound_per_day: 50,
        rate_outbound_per_target_per_day: 3,
        cost_budget_per_month_usd: 10.0,
        display_name: "d".into(),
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

async fn seed_agent_with_filter(
    pool: &sqlx::AnyPool,
    tenant_id: &str,
    engagement_filter: EngagementFilter,
    rate_inbound_per_hour: u32,
) -> String {
    let store = DelegatedAgentsStore::new(pool);
    let template = store.create_template(&make_new_template(tenant_id)).await.expect("tpl");
    let agent = store
        .create_agent(&make_new_agent(
            tenant_id,
            &template.id,
            engagement_filter,
            rate_inbound_per_hour,
        ))
        .await
        .expect("agent");
    agent.id
}

async fn seed_agent(pool: &sqlx::AnyPool, tenant_id: &str) -> String {
    seed_agent_with_filter(pool, tenant_id, EngagementFilter::default(), 100).await
}

// =====================================================================
// 1. synthesize_inbound_creates_session
// =====================================================================
#[tokio::test(flavor = "multi_thread")]
async fn synthesize_inbound_creates_session() {
    let h = boot_server().await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/inbound",
        h.addr, agent_id
    );
    let body = json!({
        "scope_key": "thread:scheduler:install-1:slot-1",
        "inbound_payload": { "body": "wake-up", "author_id": "@scheduler" },
        "origin": "scheduled_task",
    });
    let resp = http.post(&url).json(&body).send().await.expect("inbound");
    let status = resp.status();
    let bytes = resp.bytes().await.expect("bytes");
    assert_eq!(
        status,
        reqwest::StatusCode::CREATED,
        "first inbound on a fresh scope_key should create a new session (201); body={}",
        String::from_utf8_lossy(&bytes),
    );
    let body: Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(body["outcome"], "accepted");
    assert_eq!(body["created"], true);
    let session_id = body["session_id"].as_str().expect("session_id present").to_string();
    assert!(
        !session_id.is_empty(),
        "session_id must be a non-empty string"
    );

    // The session row exists in the DB.
    let store = DelegatedAgentsStore::new(&h.pool);
    let row = store.get_session(&session_id).await.expect("get").expect("row");
    assert_eq!(row.delegated_agent_id, agent_id);
    assert_eq!(row.scope_key, "thread:scheduler:install-1:slot-1");
}

// =====================================================================
// 2. synthesize_inbound_wakes_existing_session
// =====================================================================
#[tokio::test(flavor = "multi_thread")]
async fn synthesize_inbound_wakes_existing_session() {
    let h = boot_server().await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/inbound",
        h.addr, agent_id
    );
    let body = json!({
        "scope_key": "thread:scheduler:install-1:reuse",
        "inbound_payload": { "body": "wake-1", "author_id": "@scheduler" },
    });

    // First inbound: creates the session.
    let resp1 = http.post(&url).json(&body).send().await.expect("first");
    assert_eq!(resp1.status(), reqwest::StatusCode::CREATED);
    let body1: Value = resp1.json().await.expect("json");
    let session1 = body1["session_id"].as_str().unwrap().to_string();

    // Second inbound on the same scope_key: reuses the session.
    let resp2 = http.post(&url).json(&body).send().await.expect("second");
    assert_eq!(
        resp2.status(),
        reqwest::StatusCode::OK,
        "reuse must return 200, not 201 (no fresh row created)",
    );
    let body2: Value = resp2.json().await.expect("json");
    assert_eq!(body2["outcome"], "accepted");
    assert_eq!(body2["created"], false);
    let session2 = body2["session_id"].as_str().unwrap().to_string();
    assert_eq!(session1, session2, "reuse must return the same session id");

    // Sanity: only one session row exists on this scope_key.
    let store = DelegatedAgentsStore::new(&h.pool);
    let count = store
        .count_sessions_for_scope(&agent_id, "thread:scheduler:install-1:reuse")
        .await
        .unwrap();
    assert_eq!(count, 1, "exactly one session row on the reused scope_key");
}

// =====================================================================
// 3. synthesize_inbound_respects_engagement_filter
// =====================================================================
#[tokio::test(flavor = "multi_thread")]
async fn synthesize_inbound_respects_engagement_filter() {
    // Configure an engagement filter that rejects bodies containing
    // "blocked".  The REST handler must surface the engagement
    // rejection as `outcome = "rejected"` with the right reason tag.
    let filter = EngagementFilter {
        block_keywords: vec!["blocked".into()],
        ..EngagementFilter::default()
    };
    let h = boot_server().await;
    let agent_id = seed_agent_with_filter(&h.pool, DEFAULT_TENANT_ID, filter, 100).await;

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/inbound",
        h.addr, agent_id
    );
    let body = json!({
        "scope_key": "thread:scheduler:install-1:filter",
        "inbound_payload": { "body": "this is blocked content", "author_id": "@scheduler" },
    });
    let resp = http.post(&url).json(&body).send().await.expect("inbound");
    let status = resp.status();
    let bytes = resp.bytes().await.expect("bytes");
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "filter-rejected inbound is still a 200 (the HTTP call succeeded); body={}",
        String::from_utf8_lossy(&bytes),
    );
    let resp: Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(resp["outcome"], "rejected");
    assert_eq!(resp["reason"], "blocked_keyword");

    // No session row created.
    let store = DelegatedAgentsStore::new(&h.pool);
    let count = store
        .count_sessions_for_scope(&agent_id, "thread:scheduler:install-1:filter")
        .await
        .unwrap();
    assert_eq!(count, 0, "rejected inbound must NOT create a session row");
}

// =====================================================================
// 4. synthesize_inbound_404_on_unknown_agent
// =====================================================================
#[tokio::test(flavor = "multi_thread")]
async fn synthesize_inbound_404_on_unknown_agent() {
    let h = boot_server().await;

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/no-such-agent/inbound",
        h.addr
    );
    let body = json!({
        "scope_key": "thread:scheduler:install-1:slot-1",
        "inbound_payload": {},
    });
    let resp = http.post(&url).json(&body).send().await.expect("404 path");
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);
}

// =====================================================================
// 5b. synthesize_inbound_respects_inbound_rate_quota
// =====================================================================
#[tokio::test(flavor = "multi_thread")]
async fn synthesize_inbound_respects_inbound_rate_quota() {
    // Configure rate_inbound_per_hour=1: the second inbound on the
    // same hour bucket should be rejected by the F.13 quota gate
    // (the engagement-gateway plumbing in the inbound handler must
    // construct a QuotaGate so the inbound-hour cap fires).
    let h = boot_server().await;
    let agent_id =
        seed_agent_with_filter(&h.pool, DEFAULT_TENANT_ID, EngagementFilter::default(), 1).await;

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/inbound",
        h.addr, agent_id
    );
    let body = json!({
        "scope_key": "thread:scheduler:install-1:rate",
        "inbound_payload": { "body": "wake-1", "author_id": "@scheduler" },
    });

    // First inbound: accepted, increments the inbound-hour counter
    // to 1 (= cap).
    let resp1 = http.post(&url).json(&body).send().await.expect("first");
    let s1 = resp1.status();
    let b1 = resp1.bytes().await.expect("bytes1");
    assert_eq!(
        s1,
        reqwest::StatusCode::CREATED,
        "first inbound must accept; body={}",
        String::from_utf8_lossy(&b1),
    );

    // Second inbound: same hour bucket, cap reached → quota reject.
    let resp2 = http.post(&url).json(&body).send().await.expect("second");
    let s2 = resp2.status();
    let b2 = resp2.bytes().await.expect("bytes2");
    assert_eq!(
        s2,
        reqwest::StatusCode::OK,
        "rate-quota rejection still returns 200 (the HTTP call succeeded); body={}",
        String::from_utf8_lossy(&b2),
    );
    let resp: Value = serde_json::from_slice(&b2).expect("json");
    assert_eq!(resp["outcome"], "rejected");
    assert_eq!(resp["reason"], "quota_exceeded");
}

// =====================================================================
// 5. synthesize_inbound_404_on_cross_tenant_agent
// =====================================================================
#[tokio::test(flavor = "multi_thread")]
async fn synthesize_inbound_404_on_cross_tenant_agent() {
    // Seed an agent under a non-default tenant.  The REST middleware in
    // the test deployment pins requests to DEFAULT_TENANT_ID, so the
    // require_agent_in_tenant gate must surface 404 for the
    // cross-tenant id.
    let h = boot_server().await;
    let tenant_a = "00000000-0000-0000-0000-00000000000a";
    let agent_id = seed_agent(&h.pool, tenant_a).await;

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/inbound",
        h.addr, agent_id
    );
    let body = json!({
        "scope_key": "thread:scheduler:install-1:slot-1",
        "inbound_payload": {},
    });
    let resp = http.post(&url).json(&body).send().await.expect("cross-tenant");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::NOT_FOUND,
        "cross-tenant POST must surface 404, not 200 (or the tenant_a agent would leak)",
    );

    // Sanity: tenant_a's store sees the agent.
    let store = DelegatedAgentsStore::new(&h.pool);
    let row = store
        .get_agent(&agent_id, tenant_a)
        .await
        .unwrap()
        .expect("present in tenant_a");
    assert_eq!(row.tenant_id, tenant_a);
}
