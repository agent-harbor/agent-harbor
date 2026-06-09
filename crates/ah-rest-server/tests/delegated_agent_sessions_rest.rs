// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Delegated Agent Layer F.4 REST surface:
//!
//!   * `GET    /api/v1/delegated-agents/{id}/sessions` (read-only)
//!   * `GET    /api/v1/delegated-agents/{id}/sessions/{sid}` (read-only)
//!   * `POST   /api/v1/delegated-agents/{id}/sessions/{sid}/terminate`
//!   * `GET    /api/v1/delegated-agents/{id}/sessions/{sid}/audit-log`
//!   * `GET    /api/v1/delegated-agents/{id}/audit-log`
//!
//! Each test boots a real `ah-rest-server` against a per-test sqlite
//! tempfile (NOT `:memory:`, per the workspace test convention),
//! injects an in-tree `SessionManager` backed by the
//! `StubSandboxProvisioner` for the terminate path, seeds the
//! delegated_agents + workspace_templates + sessions + audit_log
//! rows directly via the F.1 / F.4 store, and exercises the REST
//! surface over HTTP.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ah_delegated_agent_session::{SessionManager, StubSandboxProvisioner};
use ah_delegated_agent_workspace::{
    Materializer,
    stubs::{StubGitRunner, StubHttpFetcher, StubKbResolver, StubSecretResolver},
};
use ah_domain_types::delegated_agent::{
    AuditLogLevel, ContentFormat, DelegatedAgentStatus, EngagementFilter, OutboundPolicy,
    SelfReflectionScope, SessionScope, SessionState, WorkspaceTemplateComponent,
};
use ah_local_db::{
    DEFAULT_TENANT_ID, DelegatedAgentsStore, NewAuditLogEntry, NewDelegatedAgent,
    NewDelegatedAgentSession, NewWorkspaceTemplate,
};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use chrono::{Duration, TimeZone, Utc};
use serde_json::{Value, json};

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_delegated_agent_sessions_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

struct BootHarness {
    addr: String,
    serve: tokio::task::JoinHandle<()>,
    stub: Arc<StubSandboxProvisioner>,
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

    // Wire a SessionManager backed by the in-tree StubSandboxProvisioner
    // so the terminate REST endpoint can drive teardown.  The manager
    // is also useful for the read-side tests: they seed sessions via
    // the F.1 store directly (no need to provision a real sandbox)
    // but the AppState carries the runtime so terminate can run.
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
        stub,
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

fn make_new_agent(tenant_id: &str, workspace_template_id: &str) -> NewDelegatedAgent {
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
        rate_inbound_per_hour: 100,
        engagement_filter: EngagementFilter::default(),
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

/// Seed an agent + a template under the given tenant.  Returns the
/// agent id (the template id is reachable via the agent).
async fn seed_agent(pool: &sqlx::AnyPool, tenant_id: &str) -> String {
    let store = DelegatedAgentsStore::new(pool);
    let template = store.create_template(&make_new_template(tenant_id)).await.expect("tpl");
    let agent = store
        .create_agent(&make_new_agent(tenant_id, &template.id))
        .await
        .expect("agent");
    agent.id
}

/// Seed one session row for the given agent.  Uses encoded sandbox
/// bytes that can be decoded by the runtime's `decode_handle` (a
/// `SandboxHandle` JSON blob).  Returns the session id.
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
    let session = store.create_session(&new_session).await.expect("create session");
    session.id
}

// ---------------------------------------------------------------------------
// 1. rest_sessions_list_returns_active_sessions
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn rest_sessions_list_returns_active_sessions() {
    let h = boot_server().await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;
    let sid1 = seed_session(&h.pool, &agent_id, "th-1").await;
    let sid2 = seed_session(&h.pool, &agent_id, "th-2").await;

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/sessions",
        h.addr, agent_id
    );
    let resp = http.get(&url).send().await.expect("list sessions");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.expect("json");
    let items = body.get("items").and_then(|v| v.as_array()).expect("items array");
    let ids: Vec<&str> =
        items.iter().filter_map(|v| v.get("id").and_then(|x| x.as_str())).collect();
    assert!(ids.contains(&sid1.as_str()), "expected {sid1} in {ids:?}");
    assert!(ids.contains(&sid2.as_str()), "expected {sid2} in {ids:?}");
    assert_eq!(ids.len(), 2);

    // ?state=active variant returns the same set.
    let resp = http.get(format!("{url}?state=active")).send().await.expect("filter active");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.expect("json");
    let items = body.get("items").and_then(|v| v.as_array()).expect("items array");
    assert_eq!(items.len(), 2);

    // Unknown agent → 404.
    let resp = http
        .get(format!(
            "http://{}/api/v1/delegated-agents/nope/sessions",
            h.addr
        ))
        .send()
        .await
        .expect("404 path");
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------
// 2. rest_sessions_detail_returns_full_session
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn rest_sessions_detail_returns_full_session() {
    let h = boot_server().await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;
    let sid = seed_session(&h.pool, &agent_id, "th-detail").await;

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/sessions/{}",
        h.addr, agent_id, sid
    );
    let resp = http.get(&url).send().await.expect("get session");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.expect("json");

    // Payload includes workspace_path, sandbox_handle, state.
    assert_eq!(body.get("id").and_then(|v| v.as_str()), Some(sid.as_str()));
    assert_eq!(
        body.get("delegated_agent_id").and_then(|v| v.as_str()),
        Some(agent_id.as_str())
    );
    assert!(
        body.get("workspace_path").and_then(|v| v.as_str()).is_some(),
        "workspace_path must be present in payload: {body:?}"
    );
    assert!(
        body.get("sandbox_handle").is_some(),
        "sandbox_handle must be present in payload: {body:?}"
    );
    let state = body.get("state").expect("state present");
    assert_eq!(
        state.get("kind").and_then(|v| v.as_str()),
        Some("active"),
        "state must be active: {state:?}"
    );

    // Unknown session id → 404.
    let resp = http
        .get(format!(
            "http://{}/api/v1/delegated-agents/{}/sessions/nope",
            h.addr, agent_id
        ))
        .send()
        .await
        .expect("404 session");
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    // Session id under a non-existent agent → 404.
    let resp = http
        .get(format!(
            "http://{}/api/v1/delegated-agents/nope/sessions/{}",
            h.addr, sid
        ))
        .send()
        .await
        .expect("404 agent");
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------
// 3. rest_sessions_terminate_transitions_state
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn rest_sessions_terminate_transitions_state() {
    let h = boot_server().await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;
    let sid = seed_session(&h.pool, &agent_id, "th-terminate").await;

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/sessions/{}/terminate",
        h.addr, agent_id, sid
    );
    let resp = http
        .post(&url)
        .json(&json!({"reason": "operator pressed stop"}))
        .send()
        .await
        .expect("terminate");
    let status = resp.status();
    let bytes = resp.bytes().await.expect("bytes");
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "terminate should return 200; body={}",
        String::from_utf8_lossy(&bytes),
    );
    let body: Value = serde_json::from_slice(&bytes).expect("json");
    let state = body.get("state").expect("state");
    assert_eq!(
        state.get("kind").and_then(|v| v.as_str()),
        Some("terminated"),
        "non-TTL terminate lands in Terminated; got {state:?}",
    );

    // Sandbox teardown was invoked via the stub.
    let teardowns = h.stub.teardowns();
    assert_eq!(
        teardowns.len(),
        1,
        "stub provisioner should record exactly one teardown call; got {teardowns:?}"
    );

    // The DB row is also in the terminal state (the response was not
    // a synthetic projection).
    let store = DelegatedAgentsStore::new(&h.pool);
    let row = store.get_session(&sid).await.expect("store get").expect("row");
    assert_eq!(row.state, SessionState::Terminated);

    // A second terminate call is idempotent.
    let resp = http.post(&url).json(&json!({})).send().await.expect("idempotent");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    // Unknown session → 404.
    let resp = http
        .post(format!(
            "http://{}/api/v1/delegated-agents/{}/sessions/nope/terminate",
            h.addr, agent_id
        ))
        .json(&json!({}))
        .send()
        .await
        .expect("404 session");
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    // Unknown agent → 404.
    let resp = http
        .post(format!(
            "http://{}/api/v1/delegated-agents/nope/sessions/{}/terminate",
            h.addr, sid
        ))
        .json(&json!({}))
        .send()
        .await
        .expect("404 agent");
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------
// 4. rest_sessions_audit_log_pages
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn rest_sessions_audit_log_pages() {
    let h = boot_server().await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;
    let sid = seed_session(&h.pool, &agent_id, "th-audit").await;

    // Populate 100 audit-log entries with monotonically increasing
    // timestamps so paging order is deterministic.
    let store = DelegatedAgentsStore::new(&h.pool);
    let base = Utc.with_ymd_and_hms(2026, 6, 9, 12, 0, 0).unwrap();
    for i in 0..100 {
        let entry = NewAuditLogEntry {
            delegated_agent_id: agent_id.clone(),
            session_id: Some(sid.clone()),
            ts: base + Duration::milliseconds(i),
            kind: if i % 5 == 0 {
                "outbound".into()
            } else {
                "inbound".into()
            },
            payload: json!({"seq": i}),
            redactions_applied: None,
        };
        store.record_audit_log(&entry).await.expect("record audit");
    }

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/sessions/{}/audit-log",
        h.addr, agent_id, sid
    );

    // First page (limit=20).
    let resp = http.get(format!("{url}?limit=20")).send().await.expect("page1");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.expect("json");
    let items = body.get("items").and_then(|v| v.as_array()).expect("items").clone();
    assert_eq!(items.len(), 20, "page 1 should have 20 items: {body:?}");
    let cursor1 = body
        .get("next_page_cursor")
        .and_then(|v| v.as_str())
        .expect("next_page_cursor on page 1")
        .to_string();

    // Page 2 via the returned cursor.
    let resp = http.get(format!("{url}?limit=20&page={cursor1}")).send().await.expect("page2");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body2: Value = resp.json().await.expect("json");
    let items2 = body2.get("items").and_then(|v| v.as_array()).expect("items").clone();
    assert_eq!(items2.len(), 20, "page 2 should have 20 items: {body2:?}");
    let cursor2 = body2
        .get("next_page_cursor")
        .and_then(|v| v.as_str())
        .expect("next_page_cursor on page 2")
        .to_string();

    // The pages must not overlap.
    let ids1: Vec<i64> =
        items.iter().filter_map(|v| v.get("id").and_then(|x| x.as_i64())).collect();
    let ids2: Vec<i64> =
        items2.iter().filter_map(|v| v.get("id").and_then(|x| x.as_i64())).collect();
    assert!(
        ids1.iter().all(|i| !ids2.contains(i)),
        "page 1 and page 2 must not overlap: page1={ids1:?}, page2={ids2:?}"
    );
    assert_eq!(ids2[0], ids1[ids1.len() - 1] + 1);

    // Exhaust all pages.
    let mut total = items.len() + items2.len();
    let mut cursor = Some(cursor2);
    let mut page_count = 2;
    while let Some(c) = cursor.take() {
        let resp = http.get(format!("{url}?limit=20&page={c}")).send().await.expect("paging");
        let body: Value = resp.json().await.expect("json");
        let items = body.get("items").and_then(|v| v.as_array()).expect("items");
        total += items.len();
        page_count += 1;
        if let Some(c2) = body.get("next_page_cursor").and_then(|v| v.as_str()) {
            cursor = Some(c2.to_string());
        }
    }
    assert_eq!(
        total, 100,
        "all 100 entries should be returned across pages"
    );
    assert_eq!(
        page_count, 5,
        "100/20 = 5 pages; got page_count={page_count}"
    );

    // Filter by kind: 20 of the 100 entries have kind=outbound.
    let resp = http
        .get(format!("{url}?limit=500&kind=outbound"))
        .send()
        .await
        .expect("kind filter");
    let body: Value = resp.json().await.expect("json");
    let items = body.get("items").and_then(|v| v.as_array()).expect("items");
    assert_eq!(items.len(), 20, "kind=outbound should match 20 entries");
    assert!(
        body.get("next_page_cursor").and_then(|v| v.as_str()).is_none(),
        "last page must omit next_page_cursor: {body:?}"
    );

    // Per-agent endpoint returns the same set (single session).
    let agent_url = format!(
        "http://{}/api/v1/delegated-agents/{}/audit-log?limit=500",
        h.addr, agent_id
    );
    let resp = http.get(&agent_url).send().await.expect("per-agent");
    let body: Value = resp.json().await.expect("json");
    let items = body.get("items").and_then(|v| v.as_array()).expect("items");
    assert_eq!(
        items.len(),
        100,
        "per-agent log should match the 100 entries"
    );

    // since/until window narrows the result.
    let lo = (base + Duration::milliseconds(10)).to_rfc3339();
    let hi = (base + Duration::milliseconds(30)).to_rfc3339();
    let resp = http
        .get(format!(
            "{url}?since={}&until={}&limit=500",
            urlencoding::encode(&lo),
            urlencoding::encode(&hi),
        ))
        .send()
        .await
        .expect("time window");
    let body: Value = resp.json().await.expect("json");
    let items = body.get("items").and_then(|v| v.as_array()).expect("items");
    // [10, 30) — i.e. 20 entries.
    assert_eq!(
        items.len(),
        20,
        "time window [10ms, 30ms) should match 20 entries; got {}",
        items.len()
    );
}

// ---------------------------------------------------------------------------
// 5. rest_sessions_endpoints_tenant_isolated
//
// Mirrors `delegated_agents_crud.rs`'s tenant_isolation_on_rest: the
// rest-server runs in single-user mode under DEFAULT_TENANT_ID, so we
// can't impersonate a second tenant via HTTP.  Instead we seed agents
// + sessions + audit entries under tenant A AND under DEFAULT_TENANT_ID,
// and exercise the REST surface as the default tenant.  Tenant A's
// sessions and audit-log entries must not surface.
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn rest_sessions_endpoints_tenant_isolated() {
    let h = boot_server().await;
    const TENANT_A: &str = "00000000-0000-0000-0000-00000000000a";
    let agent_a = seed_agent(&h.pool, TENANT_A).await;
    let sid_a = seed_session(&h.pool, &agent_a, "th-a").await;

    let agent_default = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;
    let sid_default = seed_session(&h.pool, &agent_default, "th-default").await;

    // Audit entries for both agents.
    let store = DelegatedAgentsStore::new(&h.pool);
    let now = Utc::now();
    store
        .record_audit_log(&NewAuditLogEntry {
            delegated_agent_id: agent_a.clone(),
            session_id: Some(sid_a.clone()),
            ts: now,
            kind: "inbound".into(),
            payload: json!({"tenant": "a"}),
            redactions_applied: None,
        })
        .await
        .expect("audit a");
    store
        .record_audit_log(&NewAuditLogEntry {
            delegated_agent_id: agent_default.clone(),
            session_id: Some(sid_default.clone()),
            ts: now,
            kind: "inbound".into(),
            payload: json!({"tenant": "default"}),
            redactions_applied: None,
        })
        .await
        .expect("audit default");

    let http = reqwest::Client::new();

    // GET tenant A's agent's sessions via REST under the default
    // tenant: must surface 404.
    let resp = http
        .get(format!(
            "http://{}/api/v1/delegated-agents/{}/sessions",
            h.addr, agent_a
        ))
        .send()
        .await
        .expect("xtenant sessions");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::NOT_FOUND,
        "tenant A's agent must not be reachable from the default tenant"
    );

    // GET tenant A's session via REST: 404.
    let resp = http
        .get(format!(
            "http://{}/api/v1/delegated-agents/{}/sessions/{}",
            h.addr, agent_a, sid_a
        ))
        .send()
        .await
        .expect("xtenant session detail");
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    // GET tenant A's audit log: 404.
    let resp = http
        .get(format!(
            "http://{}/api/v1/delegated-agents/{}/audit-log",
            h.addr, agent_a
        ))
        .send()
        .await
        .expect("xtenant audit");
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    // POST terminate against tenant A's session: 404.
    let resp = http
        .post(format!(
            "http://{}/api/v1/delegated-agents/{}/sessions/{}/terminate",
            h.addr, agent_a, sid_a
        ))
        .json(&json!({"reason": "should be 404"}))
        .send()
        .await
        .expect("xtenant terminate");
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    // Confirm the default tenant's agent still works (positive
    // control: the rest of the surface is not broken).
    let resp = http
        .get(format!(
            "http://{}/api/v1/delegated-agents/{}/sessions",
            h.addr, agent_default
        ))
        .send()
        .await
        .expect("default tenant sessions");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.expect("json");
    let items = body.get("items").and_then(|v| v.as_array()).expect("items");
    assert_eq!(
        items.len(),
        1,
        "only the default tenant's session is visible"
    );
    assert_eq!(
        items[0].get("id").and_then(|v| v.as_str()),
        Some(sid_default.as_str())
    );
    assert_eq!(
        items[0].get("delegated_agent_id").and_then(|v| v.as_str()),
        Some(agent_default.as_str())
    );

    // Default tenant's audit log surfaces the seeded entry.
    let resp = http
        .get(format!(
            "http://{}/api/v1/delegated-agents/{}/audit-log",
            h.addr, agent_default
        ))
        .send()
        .await
        .expect("default audit");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.expect("json");
    let items = body.get("items").and_then(|v| v.as_array()).expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].get("payload").and_then(|v| v.get("tenant")).and_then(|v| v.as_str()),
        Some("default")
    );
}
