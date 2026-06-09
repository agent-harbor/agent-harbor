// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Delegated Agent Layer REST CRUD surface
//! (Phase F.2). Boots a real `ah-rest-server` against a per-test
//! sqlite tempfile and exercises:
//!
//!   * `delegated_agent_crud_round_trip` — POST → GET → PATCH →
//!     DELETE; soft-delete leaves the row visible to GET with
//!     `status = revoked`.
//!   * `workspace_template_crud_round_trip` — same shape, plus the
//!     workspace template carries one of every component variant.
//!   * `crud_with_complex_components_round_trip` — workspace template
//!     with all five component variants survives a full round trip
//!     unchanged.
//!   * `tenant_isolation_on_rest` — confirmed at the store layer
//!     because single-user-mode REST cannot impersonate a second
//!     tenant. Mirrors the pattern from `notification_routes_crud.rs`.
//!   * `validation_errors_returned_as_400` — invalid payloads (missing
//!     fields, unknown enum value) surface as 4xx.
//!
//! Per-test sqlite tempfile (NOT `:memory:`) per the workspace test
//! convention.

use ah_local_db::{DEFAULT_TENANT_ID, DelegatedAgentsStore};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_delegated_agents_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

async fn boot_server() -> (String, tokio::task::JoinHandle<()>) {
    let _ = tracing_subscriber::fmt::try_init();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr().to_string();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    (addr, serve)
}

/// Build a sample `CreateDelegatedAgentBody` with every required field
/// populated. The test mutates `name`, `purpose`, etc. as needed; this
/// helper centralizes the "minimum viable POST body" shape.
fn sample_agent_body(workspace_template_id: &str) -> Value {
    json!({
        "workspace_id": "ws-1",
        "name": "acme-mastodon-growth",
        "purpose": "Promote Acme product on Mastodon",
        "created_by_ah_user_id": "user-1",
        "sandbox_profile_id": "vm-class-isolated",
        "workspace_template_id": workspace_template_id,
        "session_scope": "thread",
        "session_ttl_secs": 3600,
        "session_max_messages": 30,
        "session_max_concurrent": 5,
        "ampa_adapter_installs": ["install-1"],
        "custom_tools_per_adapter": {
            "install-1": ["mastodon_post_toot", "mastodon_reply"]
        },
        "network_agnostic_tools": ["chat_search_messages"],
        "external_mcp_tools": [],
        "self_reflection_tool_enabled": true,
        "self_reflection_scope": "own_activity",
        "self_reflection_max_lookback_days": 30,
        "feeds": [{
            "install_id": "install-1",
            "kind": "hashtag",
            "identifier": "#devops"
        }],
        "mention_triggers": [{
            "install_id": null,
            "pattern": {"kind": "keyword", "value": {"word": "deployment", "fuzzy": false}},
            "case_sensitive": false
        }],
        "follow_list": [],
        "rate_inbound_per_hour": 100,
        "engagement_filter": {
            "min_author_age_days": 30,
            "min_followers": 5,
            "block_keywords": ["spam"],
            "spam_classifier_threshold": 0.75
        },
        "outbound_policy": {
            "kind": "hybrid",
            "value": {
                "autonomous_kinds": ["boost", "like"],
                "approver_user_ids": ["user-1"],
                "approval_timeout_secs": 7200
            }
        },
        "output_filters": [
            {"kind": "pii_pattern", "value": {"redact_or_block": "block"}},
            {"kind": "internal_url_blocklist", "value": {"domains": ["internal.acme.com"]}},
            {"kind": "api_key_shape"}
        ],
        "rate_outbound_per_hour": 10,
        "rate_outbound_per_day": 50,
        "rate_outbound_per_target_per_day": 3,
        "cost_budget_per_month_usd": 50.0,
        "display_name": "Acme Growth",
        "avatar_url": "https://acme.com/a.png",
        "bio": null,
        "cannot_impersonate": ["@ceo"],
        "audit_log_level": "detailed",
        "audit_retention_days": 365
    })
}

/// Workspace template body that exercises every component variant.
fn sample_template_body_with_all_components() -> Value {
    json!({
        "name": "acme-mastodon-marketing",
        "description": "Marketing template",
        "components": [
            {"kind": "literal_file", "value": {
                "path": "AGENTS.md",
                "content": "# Acme Growth\n",
                "format": "markdown",
                "mode": 420
            }},
            {"kind": "repo_clone", "value": {
                "url": "https://github.com/acme/docs",
                "ref": "main",
                "sparse_paths": ["docs/public/**"],
                "target_subdir": "docs",
                "depth": 1,
                "submodules": false
            }},
            {"kind": "kb_export", "value": {
                "index_id": "kb-1",
                "filter": {"tags": ["public"], "max_documents": 100},
                "target_subdir": "kb",
                "format": "markdown"
            }},
            {"kind": "synthetic_doc", "value": {
                "source_url": "manager://launch-plan",
                "target_path": "docs/launch.md"
            }},
            {"kind": "secret_ref", "value": {
                "secret_id": "secret-mastodon-token",
                "target_path": "/run/secrets/mastodon",
                "mode": 256,
                "mount_kind": {"kind": "tmpfs_mount"}
            }},
            {"kind": "secret_ref", "value": {
                "secret_id": "secret-llm-key",
                "target_path": "ENV",
                "mode": 256,
                "mount_kind": {"kind": "env_var", "value": {"var_name": "LLM_API_KEY"}}
            }}
        ],
        "ephemeral_dirs": ["notes/"],
        "created_by_ah_user_id": "user-1"
    })
}

// ---------------------------------------------------------------------------
// 1. delegated_agent_crud_round_trip
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn delegated_agent_crud_round_trip() {
    let (addr, _serve) = boot_server().await;
    let http = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1/delegated-agents");

    // POST
    let body = sample_agent_body("tpl-id");
    let resp = http.post(&base).json(&body).send().await.expect("post");
    let status = resp.status();
    let bytes = resp.bytes().await.expect("bytes");
    assert_eq!(
        status,
        reqwest::StatusCode::CREATED,
        "POST should return 201; body={}",
        String::from_utf8_lossy(&bytes),
    );
    let created: Value = serde_json::from_slice(&bytes).expect("POST response body should be JSON");
    let id = created.get("id").and_then(|v| v.as_str()).expect("id present").to_string();
    assert_eq!(
        created.get("tenant_id").and_then(|v| v.as_str()),
        Some(DEFAULT_TENANT_ID),
        "tenant_id should be the default in single-user mode",
    );
    assert_eq!(
        created.get("status").and_then(|v| v.as_str()),
        Some("active"),
    );

    // GET by id — round-trips exactly.
    let resp = http.get(format!("{base}/{id}")).send().await.expect("get");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let fetched: Value = resp.json().await.expect("json");
    assert_eq!(fetched, created, "GET should round-trip the POST shape");

    // LIST — finds exactly the one row.
    let resp = http.get(&base).send().await.expect("list");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let list: Value = resp.json().await.expect("json");
    let items = list.get("items").and_then(|v| v.as_array()).expect("items array");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].get("id"), Some(&Value::String(id.clone())));

    // PATCH — partial update.
    let patch = json!({
        "name": "renamed",
        "rate_outbound_per_hour": 99,
        "status": "paused",
        "outbound_policy": {"kind": "autonomous"}
    });
    let resp = http.patch(format!("{base}/{id}")).json(&patch).send().await.expect("patch");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let patched: Value = resp.json().await.expect("json");
    assert_eq!(
        patched.get("name").and_then(|v| v.as_str()),
        Some("renamed"),
    );
    assert_eq!(
        patched.get("rate_outbound_per_hour").and_then(|v| v.as_u64()),
        Some(99),
    );
    assert_eq!(
        patched.get("status").and_then(|v| v.as_str()),
        Some("paused"),
    );
    assert_eq!(
        patched.get("outbound_policy"),
        Some(&json!({"kind": "autonomous"})),
    );
    // Untouched fields preserved.
    assert_eq!(patched.get("purpose"), created.get("purpose"));
    assert_eq!(
        patched.get("engagement_filter"),
        created.get("engagement_filter")
    );

    // DELETE (soft delete) — returns 204.
    let resp = http.delete(format!("{base}/{id}")).send().await.expect("delete");
    assert_eq!(resp.status(), reqwest::StatusCode::NO_CONTENT);

    // Subsequent GET still finds the row, but status is now `revoked`
    // (this is the load-bearing soft-delete property).
    let resp = http.get(format!("{base}/{id}")).send().await.expect("get-after-delete");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let revoked: Value = resp.json().await.expect("json");
    assert_eq!(
        revoked.get("status").and_then(|v| v.as_str()),
        Some("revoked"),
        "soft-delete must leave the row with status = revoked",
    );

    // Default LIST hides the revoked row.
    let resp = http.get(&base).send().await.expect("list-after-delete");
    let list: Value = resp.json().await.expect("json");
    let items = list.get("items").and_then(|v| v.as_array()).expect("items array");
    assert!(
        items.is_empty(),
        "default list must hide revoked rows; got {items:?}",
    );

    // include_revoked=true surfaces it again.
    let resp = http
        .get(format!("{base}?include_revoked=true"))
        .send()
        .await
        .expect("list-include-revoked");
    let list: Value = resp.json().await.expect("json");
    let items = list.get("items").and_then(|v| v.as_array()).expect("items array");
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].get("status").and_then(|v| v.as_str()),
        Some("revoked"),
    );
}

// ---------------------------------------------------------------------------
// 2. workspace_template_crud_round_trip
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn workspace_template_crud_round_trip() {
    let (addr, _serve) = boot_server().await;
    let http = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1/delegated-agents/workspace-templates");

    // POST
    let body = sample_template_body_with_all_components();
    let resp = http.post(&base).json(&body).send().await.expect("post");
    let status = resp.status();
    let bytes = resp.bytes().await.expect("bytes");
    assert_eq!(
        status,
        reqwest::StatusCode::CREATED,
        "POST should return 201; body={}",
        String::from_utf8_lossy(&bytes),
    );
    let created: Value = serde_json::from_slice(&bytes).expect("JSON");
    let id = created.get("id").and_then(|v| v.as_str()).expect("id").to_string();

    // GET
    let resp = http.get(format!("{base}/{id}")).send().await.expect("get");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let fetched: Value = resp.json().await.expect("json");
    assert_eq!(fetched, created);

    // LIST
    let resp = http.get(&base).send().await.expect("list");
    let list: Value = resp.json().await.expect("json");
    let items = list.get("items").and_then(|v| v.as_array()).expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].get("id"), Some(&Value::String(id.clone())));

    // PATCH — replace the description.
    let patch = json!({ "description": "renamed template" });
    let resp = http.patch(format!("{base}/{id}")).json(&patch).send().await.expect("patch");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let patched: Value = resp.json().await.expect("json");
    assert_eq!(
        patched.get("description").and_then(|v| v.as_str()),
        Some("renamed template"),
    );
    // Components preserved.
    assert_eq!(patched.get("components"), created.get("components"));

    // DELETE — hard delete.
    let resp = http.delete(format!("{base}/{id}")).send().await.expect("delete");
    assert_eq!(resp.status(), reqwest::StatusCode::NO_CONTENT);

    // Subsequent GET → 404.
    let resp = http.get(format!("{base}/{id}")).send().await.expect("get-after-delete");
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------
// 3. crud_with_complex_components_round_trip — exercises every variant
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn crud_with_complex_components_round_trip() {
    let (addr, _serve) = boot_server().await;
    let http = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1/delegated-agents/workspace-templates");

    let body = sample_template_body_with_all_components();
    let resp = http.post(&base).json(&body).send().await.expect("post");
    let status = resp.status();
    let bytes = resp.bytes().await.expect("bytes");
    assert_eq!(
        status,
        reqwest::StatusCode::CREATED,
        "POST should accept every component variant; body={}",
        String::from_utf8_lossy(&bytes),
    );
    let created: Value = serde_json::from_slice(&bytes).expect("JSON");
    let id = created.get("id").and_then(|v| v.as_str()).expect("id").to_string();

    let resp = http.get(format!("{base}/{id}")).send().await.expect("get");
    let fetched: Value = resp.json().await.expect("json");
    let components =
        fetched.get("components").and_then(|v| v.as_array()).expect("components array");
    assert_eq!(components.len(), 6, "every component variant round-trips");

    let kinds: Vec<&str> = components
        .iter()
        .filter_map(|c| c.get("kind").and_then(|v| v.as_str()))
        .collect();
    assert!(kinds.contains(&"literal_file"));
    assert!(kinds.contains(&"repo_clone"));
    assert!(kinds.contains(&"kb_export"));
    assert!(kinds.contains(&"synthetic_doc"));
    assert!(kinds.contains(&"secret_ref"));
    // The mount_kind variants are nested two-deep; spot-check both.
    let mount_kinds: Vec<&str> = components
        .iter()
        .filter_map(|c| c.get("value").and_then(|v| v.get("mount_kind")))
        .filter_map(|m| m.get("kind").and_then(|v| v.as_str()))
        .collect();
    assert!(mount_kinds.contains(&"tmpfs_mount"));
    assert!(mount_kinds.contains(&"env_var"));
}

// ---------------------------------------------------------------------------
// 4. tenant_isolation_on_rest
//
// Mirrors notification_routes_crud's approach: the rest-server runs in
// single-user mode under the default tenant, so we can't impersonate a
// second tenant via HTTP. Instead we exercise the gate at the store
// layer (the same code path the REST handler runs after tenant
// extraction).
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn tenant_isolation_on_rest() {
    let _ = tracing_subscriber::fmt::try_init();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let store = DelegatedAgentsStore::new(state.db.pool());

    // Set up a workspace template in tenant A and a fresh agent in
    // tenant B with no overlap.
    use ah_domain_types::delegated_agent::{
        AuditLogLevel, ContentFormat, DelegatedAgentStatus, EngagementFilter, OutboundPolicy,
        SelfReflectionScope, SessionScope, WorkspaceTemplateComponent,
    };
    use ah_local_db::{NewDelegatedAgent, NewWorkspaceTemplate};

    const TENANT_A: &str = "00000000-0000-0000-0000-00000000000a";
    const TENANT_B: &str = "00000000-0000-0000-0000-00000000000b";

    let tpl_a = store
        .create_template(&NewWorkspaceTemplate {
            tenant_id: TENANT_A.into(),
            name: "tpl-a".into(),
            description: None,
            components: vec![WorkspaceTemplateComponent::LiteralFile {
                path: "AGENTS.md".into(),
                content: "x".into(),
                format: ContentFormat::Markdown,
                mode: 0o644,
            }],
            ephemeral_dirs: vec![],
            created_by_ah_user_id: "user-a".into(),
        })
        .await
        .expect("create template A");

    let make_agent = |tenant: &str, ws: &str, tpl_id: &str| NewDelegatedAgent {
        tenant_id: tenant.into(),
        workspace_id: ws.into(),
        name: "agent".into(),
        purpose: "p".into(),
        created_by_ah_user_id: "u".into(),
        status: DelegatedAgentStatus::Active,
        sandbox_profile_id: "sp".into(),
        workspace_template_id: tpl_id.into(),
        session_scope: SessionScope::Thread,
        session_ttl_secs: 60,
        session_max_messages: 1,
        session_max_concurrent: 1,
        ampa_adapter_installs: vec![],
        custom_tools_per_adapter: Default::default(),
        network_agnostic_tools: vec![],
        external_mcp_tools: vec![],
        self_reflection_tool_enabled: false,
        self_reflection_scope: SelfReflectionScope::OwnThreadsOnly,
        self_reflection_max_lookback_days: 0,
        feeds: vec![],
        mention_triggers: vec![],
        follow_list: vec![],
        rate_inbound_per_hour: 0,
        engagement_filter: EngagementFilter::default(),
        outbound_policy: OutboundPolicy::Autonomous,
        output_filters: vec![],
        rate_outbound_per_hour: 0,
        rate_outbound_per_day: 0,
        rate_outbound_per_target_per_day: 0,
        cost_budget_per_month_usd: 0.0,
        display_name: "d".into(),
        avatar_url: None,
        bio: None,
        cannot_impersonate: vec![],
        audit_log_level: AuditLogLevel::Summary,
        audit_retention_days: 30,
        allow_lower_tier_sandbox: false,
        allow_wildcard_egress: false,
    };

    let a = store.create_agent(&make_agent(TENANT_A, "ws-a", &tpl_a.id)).await.expect("a");
    let _b = store.create_agent(&make_agent(TENANT_B, "ws-b", &tpl_a.id)).await.expect("b");

    // List from tenant A: only A's row.
    use ah_local_db::ListAgentsFilter;
    let listed_a = store
        .list_agents(&ListAgentsFilter {
            tenant_id: TENANT_A.into(),
            ..Default::default()
        })
        .await
        .expect("listA");
    assert_eq!(listed_a.len(), 1);
    assert_eq!(listed_a[0].id, a.id);

    // Cross-tenant get → None (the existence is hidden from the wrong
    // tenant; this is the property the REST handler relies on to
    // translate into 404).
    assert!(
        store.get_agent(&a.id, TENANT_B).await.expect("get").is_none(),
        "tenant B must not see tenant A's agent"
    );
    // Same for templates.
    assert!(
        store.get_template(&tpl_a.id, TENANT_B).await.expect("get").is_none(),
        "tenant B must not see tenant A's template"
    );

    // Also confirm via HTTP that the default-tenant rows are the only
    // ones visible: create a default-tenant row, boot the server, list
    // via HTTP, expect exactly that one row (NOT the tenant-A / B rows
    // we created at the store layer).
    let _default_agent = store
        .create_agent(&make_agent(DEFAULT_TENANT_ID, "ws-default", &tpl_a.id))
        .await
        .expect("default-tenant row");
    // The default-tenant row references tpl-a which is in tenant A; the
    // store does not enforce that constraint, so the row gets created.
    // The REST list under the default tenant must surface only this row,
    // not the tenant-A / B rows above.

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr().to_string();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let resp = reqwest::get(format!("http://{addr}/api/v1/delegated-agents"))
        .await
        .expect("list");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.expect("json");
    let items = body.get("items").and_then(|v| v.as_array()).expect("items");
    assert_eq!(
        items.len(),
        1,
        "HTTP list under default tenant must NOT surface tenant-A / -B rows; got {items:?}",
    );
    assert_eq!(
        items[0].get("tenant_id").and_then(|v| v.as_str()),
        Some(DEFAULT_TENANT_ID),
    );
    serve.abort();
}

// ---------------------------------------------------------------------------
// 5. validation_errors_returned_as_400
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn validation_errors_returned_as_400() {
    let (addr, _serve) = boot_server().await;
    let http = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1/delegated-agents");
    let tpl_base = format!("http://{addr}/api/v1/delegated-agents/workspace-templates");

    // Empty body → 4xx (axum's Json extractor surfaces missing required
    // fields as 422 Unprocessable Entity; the exact code is not load-
    // bearing as long as it's a client error and not 500).
    let resp = http.post(&base).json(&json!({})).send().await.expect("empty");
    assert!(
        resp.status().is_client_error(),
        "empty body must surface 4xx; got {}",
        resp.status(),
    );

    // Missing a required field (created_by_ah_user_id).
    let mut body = sample_agent_body("tpl-id");
    body.as_object_mut().unwrap().remove("created_by_ah_user_id");
    let resp = http.post(&base).json(&body).send().await.expect("missing-field");
    assert!(
        resp.status().is_client_error(),
        "missing required field must surface 4xx; got {}",
        resp.status(),
    );

    // Unknown enum variant for session_scope.
    let mut body = sample_agent_body("tpl-id");
    body["session_scope"] = json!("definitely_not_a_real_scope");
    let resp = http.post(&base).json(&body).send().await.expect("bad-enum");
    assert!(
        resp.status().is_client_error(),
        "unknown session_scope must surface 4xx; got {}",
        resp.status(),
    );

    // Unknown enum variant for outbound_policy kind.
    let mut body = sample_agent_body("tpl-id");
    body["outbound_policy"] = json!({"kind": "definitely_not_real"});
    let resp = http.post(&base).json(&body).send().await.expect("bad-policy");
    assert!(
        resp.status().is_client_error(),
        "unknown outbound_policy kind must surface 4xx; got {}",
        resp.status(),
    );

    // GET unknown id → 404.
    let resp = http.get(format!("{base}/nope")).send().await.expect("get-unknown");
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    // PATCH unknown id → 404.
    let resp = http
        .patch(format!("{base}/nope"))
        .json(&json!({"name": "x"}))
        .send()
        .await
        .expect("patch-unknown");
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    // DELETE unknown id → 404.
    let resp = http.delete(format!("{base}/nope")).send().await.expect("delete-unknown");
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    // Workspace template: similar validation.
    let resp = http.post(&tpl_base).json(&json!({})).send().await.expect("empty-tpl");
    assert!(
        resp.status().is_client_error(),
        "empty template body must surface 4xx; got {}",
        resp.status(),
    );

    // Unknown component kind.
    let bad = json!({
        "name": "t",
        "components": [{"kind": "totally_made_up_component"}],
        "ephemeral_dirs": [],
        "created_by_ah_user_id": "u"
    });
    let resp = http.post(&tpl_base).json(&bad).send().await.expect("bad-component");
    assert!(
        resp.status().is_client_error(),
        "unknown component kind must surface 4xx; got {}",
        resp.status(),
    );

    // GET unknown template id → 404.
    let resp = http.get(format!("{tpl_base}/nope")).send().await.expect("get-unknown");
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);
}
