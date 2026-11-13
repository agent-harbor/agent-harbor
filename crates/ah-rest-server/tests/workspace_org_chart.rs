// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/workspaces/{id}/org-chart` (Workspace Templates M5) over a real
//! server and database.
//!
//! No mocks of the unit under test: a real REST server (the `MockServerDependencies`
//! fixture only supplies the in-process database and local-mode wiring, as in
//! every sibling REST test), a real workspace catalog row, a real workspace-layer
//! configuration fragment built from the REAL embedded `zero-human-company`
//! manifest, and real scheduled-task rows. The projection under test is
//! `ah_org_context::org_chart`; the contract is `ah_rest_api_contract::org`.

use std::collections::BTreeMap;
use std::time::Duration;

use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, RunState, ScheduleSpec, ScheduleTrigger,
    ScheduledTask, ScheduledTaskRun, ScheduledTaskSpec, ScheduledTaskStatus,
};
use ah_extensions::builtin::BuiltinCatalog;
use ah_local_db::{
    ConfigFragmentsStore, FragmentScope, NewConfigFragment, ScheduledTasksStore, TenantContext,
};
use ah_rest_api_contract::org::{
    CircuitBreakerStateNode, EscalationChainSource, HeartbeatKind, HeartbeatRunStatus,
    OrgAutonomyMode, WorkspaceOrgChartResponse,
};
use ah_rest_api_contract::{CreateWorkspaceRequest, Workspace};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::state::AppState;
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

async fn spawn_server() -> (String, tokio::task::JoinHandle<()>, AppState) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let state = deps.into_state();
    let state_for_test = state.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("serve");
    });
    let client = Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while client.get(format!("{base}/api/v1/healthz")).send().await.is_err() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    (base, handle, state_for_test)
}

async fn create_workspace(base: &str, name: &str) -> Workspace {
    Client::new()
        .post(format!("{base}/api/v1/workspaces"))
        .json(&CreateWorkspaceRequest {
            name: name.to_string(),
        })
        .send()
        .await
        .expect("create workspace")
        .json()
        .await
        .expect("workspace json")
}

/// The configuration `ah workspace init --template zero-human-company` writes
/// (`org`, `workspace_template`, `question_automation`, `extensions`,
/// `schedules`), derived from the real embedded manifest.
fn zero_human_company_config() -> Value {
    let catalog = BuiltinCatalog::discover(&ah_lib_loader::AhLib::embedded());
    let manifest = &catalog.get("zero-human-company").expect("built-in").manifest;
    let spec = manifest.resolve_workspace_template(&BTreeMap::new()).expect("resolves");
    let options = manifest.resolve_options(&BTreeMap::new()).expect("options");
    let roles: Vec<Value> = spec
        .roles
        .iter()
        .map(|r| json!({ "id": r.id, "description": r.title, "grants": r.grants }))
        .collect();
    let mut spend = serde_json::Map::new();
    for role in &spec.roles {
        use ah_extensions::schema::OptionValue;
        match &role.monthly_spend_usd {
            Some(OptionValue::Int(n)) => spend.insert(role.id.clone(), json!({ "monthly-usd": n })),
            Some(OptionValue::Str(s)) => spend.insert(role.id.clone(), json!({ "monthly-usd": s })),
            _ => None,
        };
    }
    let schedules: serde_json::Map<String, Value> = spec
        .schedules
        .iter()
        .map(|s| {
            (
                s.id.clone(),
                json!({
                    "enabled": true, "title": s.title, "department": s.department,
                    "cron": s.cron, "target": s.target, "owner-role": s.owner_role,
                    "prompt": s.prompt,
                }),
            )
        })
        .collect();
    json!({
        "org": { "name": "Acme", "roles": roles, "escalation": spec.escalation, "spend": spend,
                 "people": [
                     { "id": "trustee", "name": "Tess Trustee", "roles": ["human_trustee"],
                       "chat": { "slack": "U0TRUSTEE" } },
                     { "id": "governor-bot", "roles": ["autonomous_governor"] }
                 ] },
        "workspace_template": {
            "name": "zero-human-company",
            "autonomy_mode": "zero-human",
            "enabled_practices": spec.enabled_practices,
        },
        "question_automation": { "mode": options["question_automation_mode"] },
        "extensions": { "zero-human-company": { "enabled": true, "options": {
            "min_review_vendors": 3, "daily_spend_cap_usd": 100, "monthly_spend_cap_usd": 2500
        } } },
        "schedules": schedules,
    })
}

async fn put_workspace_layer(state: &AppState, workspace: &Workspace, document: Value) {
    let org_id = TenantContext::default().org_id().as_str().to_string();
    ConfigFragmentsStore::new(state.db.pool())
        .upsert_fragment(
            &org_id,
            &NewConfigFragment {
                scope: FragmentScope::Workspace,
                scope_key: workspace.id.clone(),
                fragment_name: "workspace-file".to_string(),
                document,
                enforced: Vec::new(),
                updated_by: None,
            },
        )
        .await
        .expect("seed the workspace layer");
}

async fn get_chart(base: &str, workspace_id: &str) -> reqwest::Response {
    Client::new()
        .get(format!("{base}/api/v1/workspaces/{workspace_id}/org-chart"))
        .send()
        .await
        .expect("org-chart request")
}

fn scheduled_task(name: &str, status: ScheduledTaskStatus, payload: Value) -> ScheduledTask {
    let now = chrono::Utc::now();
    ScheduledTask {
        id: uuid::Uuid::now_v7().to_string(),
        org_id: TenantContext::default().org_id().as_str().to_string(),
        name: name.to_string(),
        description: None,
        status,
        paused_until: None,
        schedule: ScheduleSpec {
            trigger: ScheduleTrigger::Cron {
                expression: "0 * * * *".to_string(),
            },
            timezone: "UTC".to_string(),
            jitter_secs: 0,
            natural_language_hint: None,
        },
        target: ScheduledTaskSpec::Task {
            task_payload_json: payload,
        },
        concurrency_policy: ConcurrencyPolicy::Allow,
        misfire_policy: MisfirePolicy::RunOnce,
        history_retention: HistoryRetention::default(),
        next_fire_at: Some(now + chrono::Duration::hours(1)),
        last_fire_at: Some(now),
        last_run_state: None,
        consecutive_failure_count: 0,
        timeout_secs: None,
        notify_on_failure: false,
        created_at: now,
        updated_at: now,
        workspace_uid: None,
        repository_id: None,
        owner: None,
        retired_at: None,
    }
}

/// The endpoint projects the workspace's roles, category escalation chains,
/// circuit-breaker utilization, persistent agents and scheduled-task
/// heartbeats; live scheduler state attaches only to the schedule it belongs
/// to; and an unconfigured or unreadable-live-state workspace still renders.
#[tokio::test(flavor = "multi_thread")]
async fn test_get_workspace_org_chart_endpoint_projects_roles_escalation_and_heartbeats() {
    let (base, _handle, state) = spawn_server().await;
    let workspace = create_workspace(&base, "org-chart").await;
    let config = zero_human_company_config();
    put_workspace_layer(&state, &workspace, config.clone()).await;

    // Live scheduler state: one heartbeat has a task with a succeeded run; a
    // task of the same name aimed at ANOTHER workspace must not be matched;
    // an unrelated task name matches nothing.
    let store = ScheduledTasksStore::for_database(state.db.as_ref(), &TenantContext::default());
    let matched = scheduled_task(
        "hourly-spend-and-policy-watchdog",
        ScheduledTaskStatus::Enabled,
        json!({ "workspaceId": workspace.id }),
    );
    store.create_task(&matched).await.expect("task");
    let run = ScheduledTaskRun {
        id: uuid::Uuid::now_v7().to_string(),
        scheduled_task_id: matched.id.clone(),
        org_id: matched.org_id.clone(),
        fire_at: chrono::Utc::now(),
        started_at: Some(chrono::Utc::now()),
        ended_at: Some(chrono::Utc::now()),
        state: RunState::Succeeded,
        target_session_id: None,
        target_task_id: Some("task-from-the-run".to_string()),
        error: None,
        skipped_reason: None,
        failure_reason: None,
        metadata_json: None,
        created_at: chrono::Utc::now(),
    };
    store.create_run(&run).await.expect("run");
    let foreign = scheduled_task(
        "autonomous-goal-dispatch",
        ScheduledTaskStatus::Enabled,
        json!({ "workspace_id": "ws_01OTHEROTHEROTHEROTHEROTH" }),
    );
    store.create_task(&foreign).await.expect("foreign task");
    store
        .create_task(&scheduled_task(
            "something-else",
            ScheduledTaskStatus::Enabled,
            json!({}),
        ))
        .await
        .expect("unrelated task");

    let response = get_chart(&base, &workspace.id).await;
    assert_eq!(response.status(), StatusCode::OK);
    let wire: Value = response.json().await.expect("json");
    // The document is camelCase; the typed view is the contract.
    assert!(wire.get("escalationChains").is_some() && wire.get("circuitBreaker").is_some());
    let chart: WorkspaceOrgChartResponse = serde_json::from_value(wire).expect("contract shape");

    assert_eq!(chart.workspace_id.as_deref(), Some(workspace.id.as_str()));
    assert_eq!(chart.org_name.as_deref(), Some("Acme"));
    assert_eq!(chart.template_name.as_deref(), Some("zero-human-company"));
    assert!(
        chart.template_title.is_some(),
        "the title is read from the manifest"
    );
    assert_eq!(chart.autonomy_mode, OrgAutonomyMode::ZeroHuman);

    // Role topology, from the configured roles; people with channel names only.
    let configured: Vec<&str> = config["org"]["roles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        chart.roles.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        configured
    );
    assert!(chart.roles.iter().all(|r| r.department.is_some() || r.id.starts_with("human_")));
    let trustee = chart.people.iter().find(|p| p.id == "trustee").expect("trustee");
    assert_eq!(trustee.channels, ["slack"]);
    assert!(trustee.spend_envelope.as_ref().is_some_and(|e| e.unlimited));

    // Escalation: spend.approve pages the autonomous governor, then the human.
    let spend = chart
        .escalation_chains
        .iter()
        .find(|c| c.category == "spend.approve")
        .expect("spend.approve chain");
    assert_eq!(spend.roles, ["autonomous_governor", "human_trustee"]);
    assert_eq!(spend.people, ["governor-bot", "trustee"]);
    assert_eq!(spend.source, EscalationChainSource::Category);

    // Persistent agents: consensus voters under oracle-consensus.
    let names: Vec<&str> = chart.oracles.iter().map(|o| o.name.as_str()).collect();
    assert_eq!(&names[..2], ["@coordinator", "@spec-index"]);
    assert!(chart.oracles.iter().take(2).all(|o| o.consensus_voter));
    assert!(chart.oracles.iter().all(|o| o.live.is_none()));

    // Heartbeats: every configured schedule; live state only on the matched one.
    let schedules = config["schedules"].as_object().unwrap();
    assert_eq!(
        chart.heartbeats.iter().filter(|h| h.kind == HeartbeatKind::Schedule).count(),
        schedules.len()
    );
    for heartbeat in &chart.heartbeats {
        assert_eq!(
            heartbeat.cron.as_deref(),
            schedules[&heartbeat.id]["cron"].as_str(),
            "{}",
            heartbeat.id
        );
        match heartbeat.id.as_str() {
            "hourly-spend-and-policy-watchdog" => {
                let live = heartbeat.live.as_ref().expect("matched task is live");
                assert_eq!(live.last_run_status, Some(HeartbeatRunStatus::Succeeded));
                assert_eq!(live.latest_task_id.as_deref(), Some("task-from-the-run"));
                assert!(live.next_run_at.is_some() && !live.paused);
            }
            other => assert!(heartbeat.live.is_none(), "{other} must not be matched"),
        }
    }

    // Circuit-breaker: ceilings from the options; no ledger, so unobserved.
    let breaker = &chart.circuit_breaker;
    assert_eq!(breaker.state, CircuitBreakerStateNode::Unobserved);
    assert!(!breaker.spent_known && breaker.daily.spent_usd.is_none());
    assert_eq!(breaker.daily.ceiling_usd, Some(100.0));
    assert_eq!(breaker.monthly.ceiling_usd, Some(2500.0));
    assert_eq!(
        breaker.escalation_target_role.as_deref(),
        Some("human_trustee")
    );
    // The people holding the roles of the `spend.approve` chain (OrgContext::circuit_breaker_escalation_people).
    assert_eq!(breaker.escalation_people, ["governor-bot", "trustee"]);
    assert!(chart.live_sources.scheduled_tasks);
    assert!(!chart.live_sources.oracle_sessions && !chart.live_sources.spend_ledger);

    // The typed REST client reads the same document.
    let client = RestClient::from_url(&base, AuthConfig::default()).expect("client");
    let via_client = client.get_workspace_org_chart(&workspace.id).await.expect("client read");
    assert_eq!(via_client, chart);

    // A paused task is live and flagged paused.
    store
        .update_task(&ScheduledTask {
            status: ScheduledTaskStatus::Paused,
            ..matched.clone()
        })
        .await
        .expect("pause");
    let paused: WorkspaceOrgChartResponse =
        get_chart(&base, &workspace.id).await.json().await.expect("json");
    let live = paused
        .heartbeats
        .iter()
        .find(|h| h.id == "hourly-spend-and-policy-watchdog")
        .and_then(|h| h.live.as_ref())
        .expect("live");
    assert!(live.paused);
}

/// Offline determinism and refusals: a workspace with no configuration renders
/// an empty department-owner chart; an unknown workspace is `404`, a malformed
/// identity `400`; a configuration the organization resolver refuses is `422`.
#[tokio::test(flavor = "multi_thread")]
async fn test_get_workspace_org_chart_empty_missing_and_invalid_workspaces() {
    let (base, _handle, state) = spawn_server().await;

    let empty = create_workspace(&base, "empty").await;
    let response = get_chart(&base, &empty.id).await;
    assert_eq!(response.status(), StatusCode::OK);
    let chart: WorkspaceOrgChartResponse = response.json().await.expect("json");
    assert_eq!(chart.autonomy_mode, OrgAutonomyMode::DepartmentOwner);
    assert!(chart.roles.is_empty() && chart.people.is_empty());
    assert!(chart.escalation_chains.is_empty() && chart.heartbeats.is_empty());
    assert!(chart.oracles.is_empty());
    assert_eq!(
        chart.circuit_breaker.state,
        CircuitBreakerStateNode::Unlimited
    );
    assert_eq!(chart.workspace_id.as_deref(), Some(empty.id.as_str()));

    let missing = get_chart(&base, "ws_01ZZZZZZZZZZZZZZZZZZZZZZZZ").await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let malformed = get_chart(&base, "not-a-workspace").await;
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);

    let invalid = create_workspace(&base, "invalid").await;
    put_workspace_layer(
        &state,
        &invalid,
        json!({
            "org": { "roles": [{ "id": "a", "grants": ["task.create"] }],
                     "escalation": { "default": ["ghost"] } }
        }),
    )
    .await;
    let response = get_chart(&base, &invalid.id).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body = response.text().await.expect("body");
    assert!(
        body.contains("ghost"),
        "the refusal names the dangling role: {body}"
    );

    let bad_schedule = create_workspace(&base, "bad-schedule").await;
    put_workspace_layer(
        &state,
        &bad_schedule,
        json!({ "schedules": { "broken": { "enabled": true } } }),
    )
    .await;
    assert_eq!(
        get_chart(&base, &bad_schedule.id).await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
}
