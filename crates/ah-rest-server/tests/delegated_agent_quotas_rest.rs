// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Delegated Agent Layer F.13 REST surface:
//!
//!   * `PUT  /api/v1/delegated-agents/{id}/rate-quotas`
//!   * `PUT  /api/v1/delegated-agents/{id}/cost-budget`
//!   * `GET  /api/v1/delegated-agents/{id}/quota-status`
//!   * `GET  /api/v1/delegated-agents/{id}/cost-status`
//!   * `GET  /api/v1/delegated-agents/{id}/health`

use std::sync::atomic::{AtomicU64, Ordering};

use ah_domain_types::delegated_agent::{
    AuditLogLevel, ContentFormat, DelegatedAgentStatus, EngagementFilter, OutboundPolicy,
    SelfReflectionScope, SessionScope,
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
    let p = std::env::temp_dir().join(format!("ah_delegated_agent_quotas_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

struct BootHarness {
    addr: String,
    serve: tokio::task::JoinHandle<()>,
    pool: sqlx::AnyPool,
    _config: ServerConfig,
}

impl Drop for BootHarness {
    fn drop(&mut self) {
        self.serve.abort();
    }
}

async fn boot_server() -> BootHarness {
    let _ = tracing_subscriber::fmt::try_init();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let pool = state.db.pool().clone();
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
        _config: config,
    }
}

fn make_new_agent(tenant_id: &str, template_id: &str) -> NewDelegatedAgent {
    NewDelegatedAgent {
        tenant_id: tenant_id.into(),
        workspace_id: "ws-1".into(),
        name: "agent-q".into(),
        purpose: "F.13 REST".into(),
        created_by_ah_user_id: "user-1".into(),
        status: DelegatedAgentStatus::Active,
        sandbox_profile_id: "sp-1".into(),
        workspace_template_id: template_id.into(),
        session_scope: SessionScope::Thread,
        session_ttl_secs: 3600,
        session_max_messages: 30,
        session_max_concurrent: 5,
        ampa_adapter_installs: vec!["install-1".into()],
        custom_tools_per_adapter: Default::default(),
        network_agnostic_tools: vec![],
        external_mcp_tools: vec![],
        self_reflection_tool_enabled: false,
        self_reflection_scope: SelfReflectionScope::OwnActivity,
        self_reflection_max_lookback_days: 30,
        feeds: vec![],
        mention_triggers: vec![],
        follow_list: vec![],
        rate_inbound_per_hour: 60,
        engagement_filter: EngagementFilter::default(),
        outbound_policy: OutboundPolicy::Autonomous,
        output_filters: vec![],
        rate_outbound_per_hour: 10,
        rate_outbound_per_day: 100,
        rate_outbound_per_target_per_day: 3,
        cost_budget_per_month_usd: 50.0,
        display_name: "Q".into(),
        avatar_url: None,
        bio: None,
        cannot_impersonate: vec![],
        audit_log_level: AuditLogLevel::Detailed,
        audit_retention_days: 30,
        allow_lower_tier_sandbox: false,
        allow_wildcard_egress: false,
    }
}

async fn seed_agent(pool: &sqlx::AnyPool, tenant_id: &str) -> String {
    let store = DelegatedAgentsStore::new(pool);
    let template = store
        .create_template(&NewWorkspaceTemplate {
            tenant_id: tenant_id.into(),
            name: "tpl".into(),
            description: None,
            components: vec![
                ah_domain_types::delegated_agent::WorkspaceTemplateComponent::LiteralFile {
                    path: "AGENTS.md".into(),
                    content: "# agent\n".into(),
                    format: ContentFormat::Markdown,
                    mode: 0o644,
                },
            ],
            ephemeral_dirs: vec![],
            created_by_ah_user_id: "user-1".into(),
        })
        .await
        .unwrap();
    let agent = store.create_agent(&make_new_agent(tenant_id, &template.id)).await.unwrap();
    agent.id
}

// ---------------------------------------------------------------------------
// 1. quota_status_endpoint_returns_counters
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn quota_status_endpoint_returns_counters() {
    let h = boot_server().await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;
    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/quota-status",
        h.addr, agent_id
    );
    let resp = http.get(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["agent_id"].as_str(), Some(agent_id.as_str()));
    let outbound_hour = &body["outbound_hour"];
    assert_eq!(outbound_hour["limit"].as_u64(), Some(10));
    assert_eq!(outbound_hour["current"].as_u64(), Some(0));
    assert_eq!(outbound_hour["headroom"].as_u64(), Some(10));

    // Unknown id -> 404.
    let resp = http
        .get(format!(
            "http://{}/api/v1/delegated-agents/nope/quota-status",
            h.addr
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------
// 2. cost_status_endpoint_returns_current_month
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn cost_status_endpoint_returns_current_month() {
    let h = boot_server().await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;
    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/cost-status",
        h.addr, agent_id
    );
    let resp = http.get(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["budget_cents"].as_i64(), Some(5000));
    assert_eq!(body["current_cents"].as_i64(), Some(0));
    assert_eq!(body["paused_due_to_cost_budget"].as_bool(), Some(false));
    let period = body["period_month"].as_str().unwrap();
    assert!(period.len() == 7 && period.contains('-'), "period={period}");
}

// ---------------------------------------------------------------------------
// 3. health_endpoint_returns_consolidated_status (Spec verification 43)
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn health_endpoint_returns_consolidated_status() {
    let h = boot_server().await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;
    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/health",
        h.addr, agent_id
    );
    let resp = http.get(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    // Consolidated quota + cost + recent failure breakdown all
    // present.
    assert!(
        body.get("quota").is_some(),
        "body must include quota: {body:?}"
    );
    assert!(
        body.get("cost").is_some(),
        "body must include cost: {body:?}"
    );
    let rf = &body["recent_failures"];
    assert!(rf.get("policy_violation_last_hour").is_some());
    assert!(rf.get("quota_exceeded_last_hour").is_some());
    assert!(rf.get("engagement_reject_last_hour").is_some());
    // Status reflects DB row.
    assert_eq!(body["status"].as_str(), Some("active"));
}

// ---------------------------------------------------------------------------
// 4. update_rate_quotas_persists_changes
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn update_rate_quotas_persists_changes() {
    let h = boot_server().await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;
    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/rate-quotas",
        h.addr, agent_id
    );
    let resp = http
        .put(&url)
        .json(&json!({
            "rate_outbound_per_hour": 5,
            "rate_outbound_per_day": 50,
            "rate_outbound_per_target_per_day": 2,
            "rate_inbound_per_hour": 30,
        }))
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(status, reqwest::StatusCode::OK, "body={body:?}");
    assert_eq!(body["rate_outbound_per_hour"].as_u64(), Some(5));
    assert_eq!(body["rate_outbound_per_day"].as_u64(), Some(50));
    assert_eq!(body["rate_outbound_per_target_per_day"].as_u64(), Some(2));
    assert_eq!(body["rate_inbound_per_hour"].as_u64(), Some(30));
}

// ---------------------------------------------------------------------------
// 5. update_cost_budget_persists_changes
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn update_cost_budget_persists_changes() {
    let h = boot_server().await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;
    // Manually flip paused_due_to_cost_budget so we can verify the
    // clear flag.
    let store = DelegatedAgentsStore::new(&h.pool);
    store
        .set_paused_due_to_cost_budget(&agent_id, DEFAULT_TENANT_ID, true)
        .await
        .unwrap();

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/delegated-agents/{}/cost-budget",
        h.addr, agent_id
    );
    let resp = http
        .put(&url)
        .json(&json!({
            "cost_budget_per_month_usd": 200.0,
            "clear_paused_due_to_cost_budget": true,
        }))
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(status, reqwest::StatusCode::OK, "body={body:?}");
    assert!((body["cost_budget_per_month_usd"].as_f64().unwrap() - 200.0).abs() < 0.001);
    assert_eq!(body["paused_due_to_cost_budget"].as_bool(), Some(false));
}
