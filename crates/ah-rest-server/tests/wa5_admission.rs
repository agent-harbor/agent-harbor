// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA5: callers that admit through the one admission path without launching
//! an agent (`specs/Execution-Profiles.md` § "Admission", "Caller adapters";
//! campaign `milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org`).
//!
//! - [`e2e_wa5_delegated_agent_admission_parity`]: a delegated agent's new
//!   session admits a contract, persisted before anything is provisioned,
//!   identical to the one a manual `POST /api/v1/tasks` with the same settings
//!   admits; the agent's monthly budget and session concurrency stay with the
//!   agent.
//! - [`test_child_scope_widening_rejected`]: an SDK sub-session asking for
//!   more than what remains of its task's contract is refused with
//!   field-level diagnostics, and a narrower one is admitted under a narrowed
//!   contract.
//!
//! # Mocks
//!
//! - **No executor runs the tasks.** The servers are built with
//!   `DefaultServerDependencies::new_read_only` (or, for the delegated agent,
//!   with a runtime the test installs): what is under test is admission —
//!   resolution, authorization and the persisted contract, all in the
//!   production handlers over the real (file-backed SQLite) database — not an
//!   agent's run, which would add nondeterminism and nothing these tests read.
//! - **The delegated agent's sandbox is `StubSandboxProvisioner`** and its
//!   workspace materializer runs with stub fetchers, as in the existing
//!   delegated-agent REST tests: a real sandbox and real fetches are outside
//!   admission, and the contract is persisted before either is reached.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ah_delegated_agent_session::{
    EXECUTION_CONTRACT_ADMITTED_AUDIT_KIND, SessionManager, StubSandboxProvisioner,
};
use ah_delegated_agent_workspace::{
    Materializer,
    stubs::{StubGitRunner, StubHttpFetcher, StubKbResolver, StubSecretResolver},
};
use ah_domain_types::delegated_agent::{
    AuditLogLevel, ContentFormat, DelegatedAgentStatus, EngagementFilter, OutboundPolicy,
    SelfReflectionScope, SessionScope, WorkspaceTemplateComponent,
};
use ah_local_db::{
    AuditLogFilter, DEFAULT_TENANT_ID, DelegatedAgentsStore, ExecutionContracts, NewDelegatedAgent,
    NewWorkspaceTemplate,
};
use ah_rest_api_contract::{DiagnosticCode, ExecutionContractRecord, LaunchCallerKind};
use ah_rest_server::admission::{AdmittedContract, DelegatedAgentAdmission};
use ah_rest_server::state::AppState;
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

/// The per-test log, reported on failure.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ah-wa5-{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

struct Harness {
    url: String,
    state: AppState,
    serve: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.serve.abort();
    }
}

impl Harness {
    fn api(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.url)
    }
}

/// A read-only server (no executor) over a file-backed database; with
/// `delegated`, a delegated-agent session runtime that admits every new
/// session through the server's admission.
async fn boot(delegated: bool) -> Harness {
    let dir = tempfile::tempdir().expect("temp dir");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        database_path: dir.path().join("server.sqlite").display().to_string(),
        recordings_dir: Some(dir.path().join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
    let (mut state, _abort) = deps.into_state_with_abort_handles();
    if delegated {
        let materializer = Arc::new(Materializer::new(
            Arc::new(StubSecretResolver::new(Vec::<(&str, &[u8])>::new())),
            Arc::new(StubKbResolver::default()),
            Arc::new(StubGitRunner::default()),
            Arc::new(StubHttpFetcher::new(Vec::<(&str, &[u8])>::new())),
        ));
        let manager = SessionManager::new(
            Arc::new(state.db.pool().clone()),
            materializer,
            Arc::new(StubSandboxProvisioner::new()),
            dir.path().join("delegated"),
            "executor-wa5".into(),
        )
        .with_admission(Arc::new(DelegatedAgentAdmission::new(state.clone())));
        state.delegated_agent_session_runtime = Some(Arc::new(manager));
    }
    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let url = format!("http://{}", bound.local_addr());
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while Client::new()
        .get(format!("{url}/api/v1/healthz"))
        .send()
        .await
        .map(|r| !r.status().is_success())
        .unwrap_or(true)
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "server never became healthy"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Harness {
        url,
        state,
        serve,
        _dir: dir,
    }
}

async fn post(url: &str, body: &Value, token: Option<&str>) -> (StatusCode, Value) {
    let mut request = Client::new().post(url).json(body);
    if let Some(token) = token {
        request = request.header("Authorization", format!("AhSdkToken {token}"));
    }
    let response = request.send().await.expect("request");
    let status = response.status();
    let text = response.text().await.expect("body");
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

async fn get_json<T: serde::de::DeserializeOwned>(url: &str) -> T {
    let response = Client::new().get(url).send().await.expect("request");
    assert!(
        response.status().is_success(),
        "GET {url}: {}",
        response.status()
    );
    response.json().await.expect("json")
}

/// A contract read straight from the database, verified against its digest.
async fn stored_contract(state: &AppState, contract_id: &str) -> AdmittedContract {
    let mut tx = state.db.begin_tenant_tx(DEFAULT_TENANT_ID).await.expect("tx");
    let stored = ExecutionContracts::get(tx.as_mut(), DEFAULT_TENANT_ID, contract_id)
        .await
        .expect("read")
        .expect("the contract is stored");
    tx.commit().await.expect("commit");
    AdmittedContract::from_stored(stored).expect("the stored contract verifies")
}

async fn contracts_of_kind(state: &AppState, kind: &str) -> i64 {
    let row: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM execution_contracts WHERE caller_kind = ?")
            .bind(kind)
            .fetch_one(state.db.pool())
            .await
            .expect("count");
    row.0
}

fn new_agent(workspace_id: &str, template_id: &str) -> NewDelegatedAgent {
    NewDelegatedAgent {
        org_id: DEFAULT_TENANT_ID.into(),
        workspace_id: workspace_id.into(),
        name: "triage-bot".into(),
        purpose: "triage".into(),
        created_by_ah_user_id: "user-1".into(),
        status: DelegatedAgentStatus::Active,
        sandbox_profile_id: "local".into(),
        workspace_template_id: template_id.into(),
        session_scope: SessionScope::Thread,
        session_ttl_secs: 3600,
        session_max_messages: 30,
        // Caller-owned: one session at a time.
        session_max_concurrent: 1,
        ampa_adapter_installs: vec!["install-a".into()],
        custom_tools_per_adapter: [("install-a".to_string(), vec!["post_message".to_string()])]
            .into_iter()
            .collect(),
        network_agnostic_tools: vec!["web_search".into()],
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
        // Caller-owned: the monthly budget never enters the contract.
        cost_budget_per_month_usd: 25.0,
        display_name: "Triage".into(),
        avatar_url: None,
        bio: None,
        cannot_impersonate: vec![],
        audit_log_level: AuditLogLevel::Summary,
        audit_retention_days: 30,
        allow_lower_tier_sandbox: false,
        allow_wildcard_egress: false,
    }
}

/// A delegated-agent session resolves the same contract as the equivalent
/// manual launch; its monthly budget and session concurrency remain
/// caller-owned.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_wa5_delegated_agent_admission_parity() {
    let mut log = TestLog::new("delegated-parity");
    let h = boot(true).await;

    // The agent's workspace is one of the catalog's.
    let (status, workspace) = post(&h.api("/workspaces"), &json!({ "name": "agents" }), None).await;
    assert_eq!(status, StatusCode::CREATED, "{workspace}");
    let workspace_id = workspace["id"].as_str().expect("workspace id").to_string();

    let store = DelegatedAgentsStore::new(h.state.db.pool());
    let template = store
        .create_template(&NewWorkspaceTemplate {
            org_id: DEFAULT_TENANT_ID.into(),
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
        })
        .await
        .expect("template");
    let agent = store
        .create_agent(&new_agent(&workspace_id, &template.id))
        .await
        .expect("agent");

    // --- The delegated agent's session. ---
    let inbound = h.api(&format!("/delegated-agents/{}/inbound", agent.id));
    let (status, accepted) = post(
        &inbound,
        &json!({
            "scope_key": "thread:install-a:chan:1",
            "inbound_payload": { "body": "please triage", "author_id": "@user" },
            "origin": "scheduled_task",
        }),
        None,
    )
    .await;
    log.line(format!("inbound: {status} {accepted}"));
    assert_eq!(status, StatusCode::CREATED, "{accepted}");
    let session_id = accepted["session_id"].as_str().expect("session").to_string();

    // The session row links to the contract admitted for it (by label,
    // before the row existed).
    let audit = store
        .list_audit_log(&AuditLogFilter {
            delegated_agent_id: agent.id.clone(),
            session_id: Some(session_id.clone()),
            since: None,
            until: None,
            kind: Some(EXECUTION_CONTRACT_ADMITTED_AUDIT_KIND.to_string()),
            limit: 10,
            page_cursor: None,
        })
        .await
        .expect("audit log");
    assert_eq!(audit.entries.len(), 1, "{:?}", audit.entries);
    let contract_id = audit.entries[0].payload["contract_id"].as_str().expect("contract id");
    let delegated = stored_contract(&h.state, contract_id).await;
    let delegated_record = delegated.record();
    log.line(format!(
        "delegated contract: {}",
        serde_json::to_string_pretty(&delegated_record).unwrap()
    ));
    assert_eq!(
        delegated_record.caller.kind,
        LaunchCallerKind::DelegatedAgent
    );
    assert_eq!(
        delegated_record.caller.reference.as_deref(),
        Some(format!("{}/thread:install-a:chan:1", agent.id).as_str())
    );
    let fields = serde_json::to_value(&delegated.contract.fields).expect("fields");
    // Vacuity: the agent's execution settings are in the contract.
    assert_eq!(fields["workspace"], json!(workspace_id));
    assert_eq!(fields["sandbox-profile"], json!("local"));
    assert_eq!(fields["workspace-template"], json!(template.id));
    assert_eq!(fields["tools"]["adapter-installs"], json!(["install-a"]));
    assert_eq!(
        delegated.contract.sandbox.as_ref().map(|pin| pin.name.as_str()),
        Some("local"),
        "the sandbox profile is pinned to its catalog revision"
    );
    // Caller-owned: no budget, no concurrency.
    let document = serde_json::to_string(&delegated.contract).expect("document");
    assert!(fields.get("budget").is_none(), "{fields}");
    assert!(
        !document.contains("concurrent")
            && !document.contains("budget")
            && !document.contains("cost"),
        "the monthly budget and session concurrency are not part of the contract: {document}"
    );

    // --- The equivalent manual launch. ---
    let mut settings = serde_json::to_value(
        ah_execution_profiles::normalize::normalize_delegated_agent(&agent).body,
    )
    .expect("settings");
    // The sandbox profile goes inline, as a REST caller names it; the rest
    // as explicit overrides (they have no inline REST field).
    settings.as_object_mut().expect("object").remove("sandbox-profile");
    let manual = json!({
        "prompt": "please triage",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "text", "flavor": "native" },
        "agents": [],
        "sandbox": { "profile": "local" },
        "executionProfile": { "overrides": settings },
    });
    let (status, created) = post(&h.api("/tasks"), &manual, None).await;
    log.line(format!("manual: {status} {created}"));
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let task_id = created["task_id"].as_str().expect("task id");
    let manual_record: ExecutionContractRecord =
        get_json(&h.api(&format!("/tasks/{task_id}/execution-contract"))).await;
    log.line(format!(
        "manual contract: {}",
        serde_json::to_string_pretty(&manual_record).unwrap()
    ));
    assert_eq!(manual_record.caller.kind, LaunchCallerKind::Manual);
    assert_eq!(
        manual_record.digest, delegated_record.digest,
        "the delegated agent's session and the manual launch admit the same contract"
    );
    assert_eq!(manual_record.contract, delegated_record.contract);

    // Negative control: different settings admit a different contract.
    let mut other = manual.clone();
    other["sandbox"] = json!({ "profile": "local", "allow-network": true });
    let (status, created) = post(&h.api("/tasks"), &other, None).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let other_record: ExecutionContractRecord = get_json(&h.api(&format!(
        "/tasks/{}/execution-contract",
        created["task_id"].as_str().expect("task id")
    )))
    .await;
    assert_ne!(other_record.digest, delegated_record.digest);

    // Session concurrency stays the agent's: the cap refuses a second
    // concurrent session before admission, so no second contract exists.
    let before = contracts_of_kind(&h.state, "delegated-agent").await;
    let (status, refused) = post(
        &inbound,
        &json!({
            "scope_key": "thread:install-a:chan:2",
            "inbound_payload": { "body": "another thread", "author_id": "@user" },
            "origin": "scheduled_task",
        }),
        None,
    )
    .await;
    log.line(format!("second inbound: {status} {refused}"));
    assert!(
        refused.to_string().contains("session_max_concurrent"),
        "the agent's concurrency cap refuses the second session: {status} {refused}"
    );
    assert_eq!(contracts_of_kind(&h.state, "delegated-agent").await, before);
}

/// Child sessions requesting wider repositories, capabilities or budget than
/// the parent's remaining envelope are refused with field-level diagnostics.
/// Negative control: a narrower request is admitted under a narrowed
/// contract.
#[tokio::test(flavor = "multi_thread")]
async fn test_child_scope_widening_rejected() {
    let mut log = TestLog::new("child-widening");
    let h = boot(false).await;
    let task = json!({
        "prompt": "a program that spawns sessions",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "text", "flavor": "native" },
        "agents": [{
            "agent": { "software": "claude", "version": "latest" },
            "model": "sonnet",
        }],
        "budget": { "unit": "tokens", "total": 1_000_000.0 },
        "executionProfile": { "overrides": {
            "repositories": ["app", "lib"],
            "capabilities": ["issues.read", "issues.comment"],
            "credential-refs": ["tracker-bot"],
        } },
    });
    let (status, created) = post(&h.api("/tasks"), &task, None).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let task_id = created["task_id"].as_str().expect("task id").to_string();
    let parent: ExecutionContractRecord =
        get_json(&h.api(&format!("/tasks/{task_id}/execution-contract"))).await;
    assert_eq!(
        parent.contract.grants.repositories.as_deref(),
        Some(&["app".to_string(), "lib".to_string()][..])
    );
    let token = h.state.sdk_tokens.mint_manager_token(&task_id).expect("token");
    let spawn = h.api(&format!("/tasks/{task_id}/sub-sessions"));
    let sessions_before = h
        .state
        .session_store
        .list_sessions_for_tenant(
            &ah_rest_api_contract::FilterQuery {
                task_id: Some(task_id.clone()),
                ..Default::default()
            },
            DEFAULT_TENANT_ID,
            false,
        )
        .await
        .expect("sessions")
        .len();

    // Wider than the parent: a repository, a capability and a budget it does
    // not hold, and a change to an envelope field.
    let (status, refused) = post(
        &spawn,
        &json!({
            "role": "implementation",
            "prompt": "do more than allowed",
            "execution": {
                "repositories": ["app", "tool"],
                "capabilities": ["issues.read", "pulls.merge"],
                "budget": { "unit": "tokens", "total": 2_000_000.0 },
                "sandbox-profile": "disabled",
            },
        }),
        Some(&token),
    )
    .await;
    log.line(format!("widening spawn: {status} {refused}"));
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    let diagnostics: Vec<ah_rest_api_contract::FieldDiagnostic> =
        serde_json::from_value(refused["diagnostics"].clone()).expect("field-level diagnostics");
    let by_field = |field: &str| {
        diagnostics
            .iter()
            .find(|d| d.field == field)
            .unwrap_or_else(|| panic!("no diagnostic for {field}: {diagnostics:?}"))
    };
    let repositories = by_field("repositories");
    assert_eq!(repositories.code, DiagnosticCode::WidensParent);
    assert!(repositories.message.contains("tool") && !repositories.message.contains("app"));
    let capabilities = by_field("capabilities");
    assert_eq!(capabilities.code, DiagnosticCode::WidensParent);
    assert!(capabilities.message.contains("pulls.merge"));
    assert_eq!(by_field("budget").code, DiagnosticCode::ExceedsParentBudget);
    assert_eq!(
        by_field("sandbox-profile").code,
        DiagnosticCode::WidensParent
    );
    assert!(diagnostics.iter().all(|d| d.is_error()));

    // Nothing was created for the refused spawn.
    assert_eq!(contracts_of_kind(&h.state, "sub-session").await, 0);
    let sessions_after = h
        .state
        .session_store
        .list_sessions_for_tenant(
            &ah_rest_api_contract::FilterQuery {
                task_id: Some(task_id.clone()),
                ..Default::default()
            },
            DEFAULT_TENANT_ID,
            false,
        )
        .await
        .expect("sessions")
        .len();
    assert_eq!(
        sessions_after, sessions_before,
        "no session for a refused spawn"
    );

    // Negative control: within the envelope, the child is admitted under a
    // narrowed contract carved from the parent's.
    let (status, admitted) = post(
        &spawn,
        &json!({
            "role": "implementation",
            "prompt": "do less",
            "execution": {
                "repositories": ["app"],
                "capabilities": ["issues.read"],
                "budget": { "unit": "tokens", "total": 1_000.0 },
            },
        }),
        Some(&token),
    )
    .await;
    log.line(format!("narrow spawn: {status} {admitted}"));
    assert_eq!(status, StatusCode::CREATED, "{admitted}");
    let child_session = admitted["id"].as_str().expect("session id");
    let child: ExecutionContractRecord =
        get_json(&h.api(&format!("/sessions/{child_session}/execution-contract"))).await;
    log.line(format!(
        "child: {}",
        serde_json::to_string_pretty(&child).unwrap()
    ));
    assert_eq!(child.caller.kind, LaunchCallerKind::SubSession);
    assert_eq!(
        child.parent_contract_id.as_deref(),
        Some(parent.id.as_str())
    );
    assert_eq!(child.session_id.as_deref(), Some(child_session));
    assert_eq!(
        child.contract.grants.repositories,
        Some(vec!["app".to_string()])
    );
    assert_eq!(
        child.contract.grants.capabilities,
        Some(vec!["issues.read".to_string()])
    );
    assert_eq!(
        child.contract.grants.credential_refs, parent.contract.grants.credential_refs,
        "an unset child grant is the parent's"
    );
    let budget = child.contract.fields.budget.expect("a carved budget");
    assert_eq!(budget.total, 1_000.0);
}

/// An idempotency key belongs to the principal that used it, in its team
/// (`specs/Execution-Profiles.md` § "Admission", Retries). The key is unique
/// per organization, so another team's member — or another member of the
/// same team — sending the same key with the same request must not be
/// answered with that launch: it is a conflict that names neither the launch
/// nor its contract.
///
/// Vacuity guard: the first launch's contract is persisted under the key.
/// Negative control: the same principal in the same team retrying with the
/// key is answered from that contract (a retry).
///
/// Falsifying mutation: dropping the team/principal comparison from
/// `admission::check_same_request` answers the other team's launch as a retry
/// of the first, which turns this test red.
#[tokio::test(flavor = "multi_thread")]
async fn an_idempotency_key_is_scoped_to_its_principal_and_team() {
    use ah_rest_server::admission::{
        AdmissionScope, TaskAdmission, TaskLaunchOrigin, admit_task_request,
    };
    let h = boot(false).await;
    let request: ah_rest_api_contract::CreateTaskRequest = serde_json::from_value(json!({
        "prompt": "an idempotent launch",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "text", "flavor": "native" },
        "agents": [],
    }))
    .expect("request");
    let scope = |team: Option<&str>, principal: &str| AdmissionScope {
        org_id: DEFAULT_TENANT_ID.to_string(),
        team_id: team.map(str::to_string),
        principal: Some(principal.to_string()),
    };
    let origin = TaskLaunchOrigin::manual(Some("wa5-shared-key".to_string()));
    let owner = scope(Some("team-a"), "user-a");

    let first = match admit_task_request(&h.state, &owner, &request, &origin)
        .await
        .expect("the first launch is admitted")
    {
        TaskAdmission::Fresh { prepared, .. } => prepared,
        TaskAdmission::Retry { .. } => panic!("a fresh key is not a retry"),
    };
    let (stored, here) = first
        .persist(&h.state.db, Some("task-wa5-idempotent"), None)
        .await
        .expect("persist");
    assert!(here, "vacuity: the first launch stored its contract");
    assert_eq!(
        stored.stored.idempotency_key.as_deref(),
        Some("wa5-shared-key")
    );

    // Negative control: the owner's retry is answered from the contract.
    match admit_task_request(&h.state, &owner, &request, &origin).await.expect("retry") {
        TaskAdmission::Retry { contract, .. } => assert_eq!(contract.id, stored.id),
        TaskAdmission::Fresh { .. } => panic!("the owner's retry must recover its contract"),
    }

    for (label, other) in [
        ("another team", scope(Some("team-b"), "user-a")),
        ("another principal", scope(Some("team-a"), "user-b")),
        ("the organization level", scope(None, "user-a")),
    ] {
        let refused = admit_task_request(&h.state, &other, &request, &origin).await;
        match refused {
            Err(ah_rest_server::error::ServerError::Conflict(message)) => {
                assert!(
                    !message.contains(&stored.id) && !message.contains("task-wa5-idempotent"),
                    "{label}: the conflict must not name the other launch: {message}"
                );
            }
            Err(other) => panic!("{label}: expected a conflict, got {other}"),
            Ok(TaskAdmission::Retry { contract, .. }) => {
                panic!(
                    "{label}: answered with another principal's contract {}",
                    contract.id
                )
            }
            Ok(TaskAdmission::Fresh { .. }) => {
                panic!("{label}: a key in use must not admit a second launch")
            }
        }
    }
}
