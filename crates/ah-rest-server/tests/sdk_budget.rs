// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The spend budget — `Task-Orchestration-SDK.md` §"Spend budget", M17.
//!
//! `AskAccounting` already caps asks per task. Sub-session token spend had no
//! equivalent, which left a long campaign exactly two behaviours: stop far too
//! early, or take a `429` in the middle of a review round and lose the round.
//!
//! The load-bearing assertion is
//! [`an_admitted_session_runs_to_completion_and_the_next_one_is_refused`]:
//! admission is checked BEFORE work starts, so the failure mode is "the next
//! thing did not start" rather than "the thing that was running got killed
//! halfway". A half-finished implementation session is worse than none, because
//! someone has to work out which half — so the test asserts on what was NOT
//! touched as hard as on what was refused.
//!
//! Assertions read `GET /tasks/{tid}/budget` and the `429` body, per
//! `E2E-Orchestration-SDK-Testing-Design.md` §"The assertion surface" — never
//! transcript prose.
//!
//! No provider is reached and no agent is mocked: sessions are driven by pushing
//! the status and `turn_complete` EVENTS a real executor pushes, which is the
//! same seam M16's graph tests use (campaign test policy, M14).
//!
//! One stand-in, justified: the task-ceiling turn-gate tests
//! ([`test_admitted_session_parks_when_the_task_ceiling_is_spent`]) send a
//! session's model requests through a real `llm_api_proxy::LlmApiProxy` to a
//! local provider-shaped SSE server ([`ScriptedUpstream`]) that answers each
//! request with fixed token usage and counts the requests it receives. The
//! assertion is about what the proxy sends upstream and what the ledger
//! records, so the upstream must be one the test can count and script; a real
//! provider would make the usage, and so the turn on which the ceiling is
//! reached, unknowable. The proxy, its turn gate, the ledger, the server and
//! its budget-pause coordinator are all real.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering as AtomicOrdering},
    },
    time::Duration,
};

use ah_core::observed_events::ObservedEventTimeline;
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::TaskLaunchParamsRecord;
use ah_rest_api_contract::{
    BudgetUnit, CreateTaskRequest, CreateTaskResponse, OutputConfig, RepoConfig, RepoMode,
    RuntimeConfig, RuntimeType, SessionEvent, SessionLlmRequestCapture, SessionLlmRequestEvent,
    SessionStatus, TaskBudget, TokenUsage, TokenUsageSource,
};
use ah_rest_api_contract::{FilterQuery, LogEntry, LogQuery, Session};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, budget,
    dependencies::DefaultServerDependencies,
    models::{InternalSession, SessionListSnapshot, SessionStore},
    sdk_auth::SdkTokenIssuer,
};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct RunningServer {
    base_url: String,
    sdk_issuer: Arc<SdkTokenIssuer>,
    session_store: Arc<dyn SessionStore>,
    reads: Arc<EventReadCounts>,
    /// The server's own cache-warmth tracker, to wait for its estimates.
    cache_warmth: ah_rest_server::cache_warmth::CacheWarmthTracker,
    /// The server's state, for the measurements a test makes at a chosen
    /// time (`ah_rest_server::test_harness::measure_workspace_breaker_at`).
    /// Behind an `Arc`: `AppState` is large, and every test's future holds a
    /// `RunningServer` on the debug build's 2 MiB test-thread stack.
    state: Arc<ah_rest_server::state::AppState>,
    handle: JoinHandle<()>,
}

/// How many event-log reads the server issued, and of which shape.
///
/// The distinction is the whole assertion: `per_session` is the N+1 M17 left
/// behind and `batched` is the single high-fan-in call that replaces it.
/// Counting them separately is what makes the test fail LOUDLY on a regression
/// rather than merely getting slower.
#[derive(Default)]
struct EventReadCounts {
    per_session: AtomicUsize,
    batched: AtomicUsize,
}

impl EventReadCounts {
    fn reset(&self) {
        self.per_session.store(0, AtomicOrdering::SeqCst);
        self.batched.store(0, AtomicOrdering::SeqCst);
    }

    fn per_session(&self) -> usize {
        self.per_session.load(AtomicOrdering::SeqCst)
    }

    fn batched(&self) -> usize {
        self.batched.load(AtomicOrdering::SeqCst)
    }
}

/// A `SessionStore` that counts event-log reads and delegates everything else.
///
/// Full delegation rather than a partial impl on purpose: a decorator that let
/// the trait's DEFAULT bodies stand in for the inner store's overrides would be
/// measuring a different server than the one that ships.
struct CountingSessionStore {
    inner: Arc<dyn SessionStore>,
    counts: Arc<EventReadCounts>,
}

#[async_trait::async_trait]
impl ah_local_db::session_git_state::Store for CountingSessionStore {
    async fn inspection_load(&self, id: &str) -> anyhow::Result<Option<String>> {
        self.inner.inspection_load(id).await
    }
    async fn inspection_cas(
        &self,
        id: &str,
        expected: Option<&str>,
        value: &str,
    ) -> anyhow::Result<bool> {
        self.inner.inspection_cas(id, expected, value).await
    }
}

#[async_trait::async_trait]
impl SessionStore for CountingSessionStore {
    // The durable delivery journal: without it a delivery to a session (the
    // continuation an approval hands a resumed session) is "not implemented"
    // through this decorator although the inner store has it (round G1).
    fn session_delivery_pool(&self) -> Option<sqlx::AnyPool> {
        self.inner.session_delivery_pool()
    }

    fn session_delivery_store(
        &self,
        org_id: &str,
    ) -> Option<ah_local_db::SessionDeliveryStore<'_>> {
        self.inner.session_delivery_store(org_id)
    }

    fn session_delivery_worker_store(&self) -> Option<ah_local_db::SessionDeliveryStore<'_>> {
        self.inner.session_delivery_worker_store()
    }

    async fn publish_recorder_terminal_status(
        &self,
        id: &str,
        status: ah_rest_api_contract::SessionStatus,
    ) -> anyhow::Result<()> {
        self.inner.publish_recorder_terminal_status(id, status).await
    }

    async fn get_session_events(&self, session_id: &str) -> anyhow::Result<Vec<SessionEvent>> {
        self.counts.per_session.fetch_add(1, AtomicOrdering::SeqCst);
        self.inner.get_session_events(session_id).await
    }

    async fn get_session_events_batch(
        &self,
        session_ids: &[String],
    ) -> anyhow::Result<HashMap<String, Vec<SessionEvent>>> {
        self.counts.batched.fetch_add(1, AtomicOrdering::SeqCst);
        // Delegated to the inner store's OWN batch implementation, not to the
        // trait default — the default is a per-session loop, and counting that
        // as one batched read would make the assertion vacuous.
        self.inner.get_session_events_batch(session_ids).await
    }

    async fn create_session(&self, request: &CreateTaskRequest) -> anyhow::Result<Vec<String>> {
        self.inner.create_session(request).await
    }

    async fn create_session_for_team(
        &self,
        request: &CreateTaskRequest,
        team: Option<&ah_local_db::TeamId>,
    ) -> anyhow::Result<Vec<String>> {
        self.inner.create_session_for_team(request, team).await
    }

    async fn get_session(&self, session_id: &str) -> anyhow::Result<Option<InternalSession>> {
        self.inner.get_session(session_id).await
    }

    async fn get_session_for_tenant(
        &self,
        session_id: &str,
        org_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<Option<InternalSession>> {
        self.inner.get_session_for_tenant(session_id, org_id, allow_unscoped).await
    }

    async fn update_session(
        &self,
        session_id: &str,
        session: &InternalSession,
    ) -> anyhow::Result<()> {
        self.inner.update_session(session_id, session).await
    }

    async fn transition_session_status(
        &self,
        session_id: &str,
        from: &[SessionStatus],
        to: SessionStatus,
    ) -> anyhow::Result<bool> {
        self.inner.transition_session_status(session_id, from, to).await
    }

    async fn insert_session(
        &self,
        session: InternalSession,
        task_id: Option<String>,
        launch_params: Option<TaskLaunchParamsRecord>,
    ) -> anyhow::Result<()> {
        self.inner.insert_session(session, task_id, launch_params).await
    }

    async fn insert_session_for_team(
        &self,
        session: InternalSession,
        task_id: Option<String>,
        launch_params: Option<TaskLaunchParamsRecord>,
        team: Option<&ah_local_db::TeamId>,
    ) -> anyhow::Result<()> {
        self.inner.insert_session_for_team(session, task_id, launch_params, team).await
    }

    async fn cache_persisted_session(
        &self,
        session: InternalSession,
        task_id: Option<String>,
    ) -> anyhow::Result<()> {
        self.inner.cache_persisted_session(session, task_id).await
    }

    async fn cache_persisted_session_for_team(
        &self,
        session: InternalSession,
        task_id: Option<String>,
        team: Option<&ah_local_db::TeamId>,
    ) -> anyhow::Result<()> {
        self.inner.cache_persisted_session_for_team(session, task_id, team).await
    }

    async fn associate_session_with_task(
        &self,
        session_id: &str,
        task_id: &str,
    ) -> anyhow::Result<()> {
        self.inner.associate_session_with_task(session_id, task_id).await
    }

    async fn delete_session(&self, session_id: &str) -> anyhow::Result<()> {
        self.inner.delete_session(session_id).await
    }

    async fn list_sessions(&self, filters: &FilterQuery) -> anyhow::Result<Vec<Session>> {
        self.inner.list_sessions(filters).await
    }

    async fn list_sessions_for_tenant(
        &self,
        filters: &FilterQuery,
        org_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<Vec<Session>> {
        self.inner.list_sessions_for_tenant(filters, org_id, allow_unscoped).await
    }

    async fn list_sessions_for_team(
        &self,
        filters: &FilterQuery,
        org_id: &str,
        team: Option<&str>,
        allow_unscoped: bool,
    ) -> anyhow::Result<Vec<Session>> {
        self.inner.list_sessions_for_team(filters, org_id, team, allow_unscoped).await
    }

    async fn list_session_prefix_for_team(
        &self,
        filters: &FilterQuery,
        org_id: &str,
        team: Option<&str>,
        allow_unscoped: bool,
        prefix_limit: Option<usize>,
    ) -> anyhow::Result<SessionListSnapshot> {
        self.inner
            .list_session_prefix_for_team(filters, org_id, team, allow_unscoped, prefix_limit)
            .await
    }

    async fn existing_session_ids_for_team(
        &self,
        session_ids: &[String],
        org_id: &str,
        team: Option<&str>,
        allow_unscoped: bool,
    ) -> anyhow::Result<HashSet<String>> {
        self.inner
            .existing_session_ids_for_team(session_ids, org_id, team, allow_unscoped)
            .await
    }

    async fn session_ids_by_task_for_team(
        &self,
        task_ids: &[String],
        org_id: &str,
        team: Option<&str>,
        allow_unscoped: bool,
    ) -> anyhow::Result<HashMap<String, HashSet<String>>> {
        self.inner
            .session_ids_by_task_for_team(task_ids, org_id, team, allow_unscoped)
            .await
    }

    async fn session_team_scope_for_tenant(
        &self,
        session_id: &str,
        org_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<Option<Option<String>>> {
        self.inner
            .session_team_scope_for_tenant(session_id, org_id, allow_unscoped)
            .await
    }

    async fn add_session_event(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()> {
        self.inner.add_session_event(session_id, event).await
    }

    async fn add_session_log(&self, session_id: &str, log: LogEntry) -> anyhow::Result<()> {
        self.inner.add_session_log(session_id, log).await
    }

    async fn get_session_logs(
        &self,
        session_id: &str,
        query: &LogQuery,
    ) -> anyhow::Result<Vec<LogEntry>> {
        self.inner.get_session_logs(session_id, query).await
    }

    async fn publish_session_event(
        &self,
        session_id: &str,
        event: SessionEvent,
    ) -> anyhow::Result<()> {
        self.inner.publish_session_event(session_id, event).await
    }

    async fn subscribe_session_events(
        &self,
        session_id: &str,
    ) -> Option<tokio::sync::broadcast::Receiver<SessionEvent>> {
        self.inner.subscribe_session_events(session_id).await
    }

    async fn get_observed_timeline(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Option<ObservedEventTimeline>> {
        self.inner.get_observed_timeline(session_id).await
    }

    async fn set_observed_timeline(
        &self,
        session_id: &str,
        timeline: ObservedEventTimeline,
    ) -> anyhow::Result<()> {
        self.inner.set_observed_timeline(session_id, timeline).await
    }

    async fn register_parent_session(
        &self,
        child_session_id: &str,
        parent_session_id: &str,
    ) -> anyhow::Result<()> {
        self.inner.register_parent_session(child_session_id, parent_session_id).await
    }
}

impl RunningServer {
    fn api_url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.base_url)
    }

    fn manager_token(&self, task_id: &str) -> String {
        self.sdk_issuer.mint_manager_token(task_id).expect("mint manager token")
    }

    /// Drive a session to a terminal status, as its executor would.
    async fn end_session(&self, session_id: &str, status: SessionStatus) {
        self.session_store
            .add_session_event(
                session_id,
                SessionEvent::status(status, chrono::Utc::now().timestamp_millis() as u64),
            )
            .await
            .expect("push terminal session status");
    }

    /// Report a turn's token usage, as the executor does from the provider's
    /// own `usage` block.
    ///
    /// This is the server-side end of M20's `usage:` scenario directive: the
    /// directive tells the mocked provider what to put on the wire, the executor
    /// turns that into `turn_complete`, and this is the event the budget reads.
    /// Pushing the EVENT rather than rewriting a counter is deliberate — it is
    /// the same path a real run takes, and the reason a scripted usage figure can
    /// reach `GET /budget` at all.
    async fn report_usage(&self, session_id: &str, input_tokens: u64, output_tokens: u64) {
        self.session_store
            .add_session_event(
                session_id,
                SessionEvent::turn_complete(
                    "end_turn",
                    input_tokens,
                    output_tokens,
                    chrono::Utc::now().timestamp_millis() as u64,
                ),
            )
            .await
            .expect("push turn_complete");
    }

    async fn session_status(&self, session_id: &str) -> String {
        let events = self
            .session_store
            .get_session_events(session_id)
            .await
            .expect("read session events");
        let mut status = "queued".to_string();
        for event in &events {
            if let SessionEvent::Status(event) = event {
                status = event.status.to_string();
            }
        }
        status
    }
}

async fn stop(server: RunningServer) {
    server.handle.abort();
    let _ = server.handle.await;
}

async fn start_server(temp: &Path) -> anyhow::Result<RunningServer> {
    start_server_with_key(temp, None).await
}

/// [`start_server`], with the shared API key `api_key` (every request then
/// presents it).
async fn start_server_with_key(
    temp: &Path,
    api_key: Option<&str>,
) -> anyhow::Result<RunningServer> {
    start_server_with_keys(temp, api_key, None).await
}

/// A shared copy of the server's state for [`RunningServer::state`].
///
/// A separate, never-inlined function: `AppState` is large, and its clone,
/// built in the async body of [`start_server_with_keys`], would be laid out on
/// that future's poll frame, which in a debug build pushed seven `sdk_budget`
/// tests past their 2 MiB test-thread stack. Here it lives on this call's frame
/// only while it is moved to the heap.
#[inline(never)]
fn shared_state(state: &ah_rest_server::state::AppState) -> Arc<ah_rest_server::state::AppState> {
    Arc::new(state.clone())
}

/// [`start_server_with_key`], with per-user API keys too (`api_keys`, key to
/// account), which authenticate each holder as their account.
async fn start_server_with_keys(
    temp: &Path,
    api_key: Option<&str>,
    api_keys: Option<HashMap<String, String>>,
) -> anyhow::Result<RunningServer> {
    // Boxed: each async layer over the server's start-up future is laid out
    // on the debug build's 2 MiB test-thread stack, as `shared_state` says.
    Box::pin(start_server_with(temp, api_key, api_keys, None)).await
}

/// [`start_server_with_key`], with `controller` as the server's task
/// controller (the agent processes it runs).
async fn start_server_with_controller(
    temp: &Path,
    api_key: Option<&str>,
    controller: Arc<dyn ah_rest_server::dependencies::TaskController>,
) -> anyhow::Result<RunningServer> {
    Box::pin(start_server_with(temp, api_key, None, Some(controller))).await
}

async fn start_server_with(
    temp: &Path,
    api_key: Option<&str>,
    api_keys: Option<HashMap<String, String>>,
    controller: Option<Arc<dyn ah_rest_server::dependencies::TaskController>>,
) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        api_key: api_key.map(str::to_string),
        api_keys,
        enable_cors: true,
        // The budget-pause worker passes once, when the server starts, and
        // then not again within a test: a test that releases budget pauses
        // or retires paused processes runs the pass itself at the time it
        // means (`ah_rest_server::test_harness`), and a pause no cap blocks
        // (several tests pause sessions with no cap installed) is never
        // released behind a test's back by a pass at the wall clock.
        budget_pause_poll_interval: Duration::from_secs(24 * 3_600),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await?;
    let (mut state, _abort_handles) = deps.into_state_with_abort_handles();
    if controller.is_some() {
        state.task_controller = controller;
    }

    // Every event-log read the budget makes goes through this decorator, which
    // is how `get_budget_issues_a_bounded_number_of_event_log_reads` can assert
    // on the READ COUNT rather than on wall-clock — a timing assertion would be
    // flaky under contention and would not say what it was measuring.
    let reads = Arc::new(EventReadCounts::default());
    state.session_store = Arc::new(CountingSessionStore {
        inner: Arc::clone(&state.session_store),
        counts: Arc::clone(&reads),
    }) as Arc<dyn SessionStore>;

    let sdk_issuer = Arc::clone(&state.sdk_tokens);
    let session_store = Arc::clone(&state.session_store);
    let cache_warmth = state.cache_warmth.clone();
    let app_state = shared_state(&state);
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });

    let http = Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = http.get(&healthz).send().await {
            if response.status().is_success() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    Ok(RunningServer {
        base_url,
        sdk_issuer,
        session_store,
        reads,
        cache_warmth,
        state: app_state,
        handle,
    })
}

/// Create a task, optionally declaring the spend ceiling it is created with.
///
/// The ceiling is the TYPED `budget` field (M27). It used to ride in `labels`,
/// and a label map has no schema: a caller who misspelled the key got an
/// UNCAPPED task and was told nothing, which
/// [`a_misspelled_budget_key_is_refused_rather_than_uncapping_the_task`] pins.
/// Task creation is still the ONLY place it can be set: every route that could
/// otherwise raise it is refused, which [`no_sdk_route_raises_the_ceiling`]
/// pins.
async fn create_task_with_budget(
    server: &RunningServer,
    workspace: &Path,
    ceiling: Option<f64>,
) -> anyhow::Result<String> {
    std::fs::create_dir_all(workspace)?;
    let request = task_request(workspace, ceiling);
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let created: CreateTaskResponse = client.create_task(&request).await?;
    settle_startup_sessions(server, &created.task_id).await?;
    Ok(created.task_id)
}

/// POST a create-task body the typed struct cannot express.
///
/// The M27 refusals are about keys nobody meant to send — a misspelled label, a
/// near-miss field name, a `unit` that is not a unit — and a Rust struct
/// literal cannot spell any of them. Driving the raw wire is what makes those
/// tests test the thing.
async fn create_task_raw(
    server: &RunningServer,
    workspace: &Path,
    mutate: impl FnOnce(&mut serde_json::Map<String, Value>),
) -> anyhow::Result<(StatusCode, Value)> {
    std::fs::create_dir_all(workspace)?;
    let mut body = match serde_json::to_value(task_request(workspace, None))? {
        Value::Object(object) => object,
        other => anyhow::bail!("a create-task request serializes to an object, got {other}"),
    };
    mutate(&mut body);
    let response = Client::new()
        .post(server.api_url("/tasks"))
        .json(&Value::Object(body))
        .send()
        .await?;
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    Ok((status, body))
}

/// Task creation anchors a startup session, and the read-only test server runs
/// no executor — so it would sit `queued` forever holding its whole reservation
/// and every figure below would be measured against a session that never runs.
/// In a real deployment that session is the Manager and its reservation is
/// correct; here it is settled immediately so the assertions are about the work
/// the test drives.
async fn settle_startup_sessions(server: &RunningServer, task_id: &str) -> anyhow::Result<()> {
    let sessions: Value = Client::new()
        .get(server.api_url(&format!("/tasks/{task_id}/sessions")))
        .send()
        .await?
        .json()
        .await?;
    for session in sessions["sessions"].as_array().cloned().unwrap_or_default() {
        if let Some(id) = session["id"].as_str() {
            server.end_session(id, SessionStatus::Completed).await;
        }
    }
    Ok(())
}

fn task_request(workspace: &Path, ceiling: Option<f64>) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: ceiling.map(|total| TaskBudget {
            unit: BudgetUnit::Tokens,
            total,
        }),
        org_id: None,
        project_id: None,
        prompt: "a campaign that can see its ceiling coming".to_string(),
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
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Claude Sonnet".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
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

async fn read_budget(
    http: &Client,
    server: &RunningServer,
    token: &str,
    task_id: &str,
) -> anyhow::Result<Value> {
    let response = http
        .get(server.api_url(&format!("/tasks/{task_id}/budget")))
        .header("Authorization", format!("AhSdkToken {token}"))
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    anyhow::ensure!(
        status == StatusCode::OK,
        "GET /budget failed {status}: {text}"
    );
    Ok(serde_json::from_str(&text)?)
}

async fn put_graph(
    http: &Client,
    server: &RunningServer,
    token: &str,
    task_id: &str,
    graph: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = http
        .put(server.api_url(&format!("/tasks/{task_id}/graph")))
        .header("Authorization", format!("AhSdkToken {token}"))
        .header("If-Match", "*")
        .json(&graph)
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    let parsed = serde_json::from_str(&text).unwrap_or(Value::String(text));
    Ok((status, parsed))
}

async fn read_graph(
    http: &Client,
    server: &RunningServer,
    token: &str,
    task_id: &str,
) -> anyhow::Result<Value> {
    let response = http
        .get(server.api_url(&format!("/tasks/{task_id}/graph")))
        .header("Authorization", format!("AhSdkToken {token}"))
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    anyhow::ensure!(
        status == StatusCode::OK,
        "readGraph failed {status}: {text}"
    );
    Ok(serde_json::from_str(&text)?)
}

async fn spawn_session(
    http: &Client,
    server: &RunningServer,
    token: &str,
    task_id: &str,
    body: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = http
        .post(server.api_url(&format!("/tasks/{task_id}/sub-sessions")))
        .header("Authorization", format!("AhSdkToken {token}"))
        .json(&body)
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    let parsed = serde_json::from_str(&text).unwrap_or(Value::String(text));
    Ok((status, parsed))
}

async fn submit_result(
    http: &Client,
    server: &RunningServer,
    token: &str,
    session_id: &str,
    body: Value,
) -> anyhow::Result<StatusCode> {
    Ok(http
        .post(server.api_url(&format!("/sessions/{session_id}/result")))
        .header("Authorization", format!("AhSdkToken {token}"))
        .json(&body)
        .send()
        .await?
        .status())
}

fn node<'a>(graph: &'a Value, id: &str) -> &'a Value {
    graph["nodes"]
        .as_array()
        .expect("nodes array")
        .iter()
        .find(|node| node["id"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("node {id} is missing from {graph}"))
}

fn status_of(graph: &Value, id: &str) -> String {
    node(graph, id)["status"].as_str().expect("status").to_string()
}

fn session_of(graph: &Value, id: &str) -> String {
    node(graph, id)["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("node {id} has no bound session in {graph}"))
        .to_string()
}

/// One implementation node, two reviewers that depend on it.
fn review_round_graph() -> Value {
    json!({
        "nodes": [
            { "id": "impl", "role": "implementation", "prompt": "Implement M2." },
            {
                "id": "review-a", "role": "reviewer",
                "prompt": "Review {{ inputs.impl.summary }} for correctness.",
                "dependsOn": ["impl"]
            },
            {
                "id": "review-b", "role": "reviewer",
                "prompt": "Review {{ inputs.impl.summary }} for security.",
                "dependsOn": ["impl"]
            }
        ]
    })
}

// ---------------------------------------------------------------------------
// The endpoint
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_budget_reports_the_ceiling_the_task_was_created_with() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let http = Client::new();

    // A task with no declared ceiling is UNCAPPED, not broke. Every task in the
    // tree predates this milestone, and a default of zero would stop them all.
    let uncapped = create_task_with_budget(&server, &temp.path().join("uncapped"), None).await?;
    let token = server.manager_token(&uncapped);
    let budget = read_budget(&http, &server, &token, &uncapped).await?;
    assert_eq!(budget["unit"], "tokens", "{budget}");
    assert!(budget["total"].is_null(), "uncapped means null: {budget}");
    assert!(
        budget["remaining"].is_null(),
        "JSON has no Infinity; uncapped remaining is null: {budget}"
    );
    assert_eq!(budget["spent"], 0.0, "{budget}");
    assert_eq!(budget["reserved"], 0.0, "{budget}");
    assert_eq!(budget["breakdown"]["asks"], 0.0, "{budget}");
    assert_eq!(budget["breakdown"]["sessions"], 0.0, "{budget}");

    let capped =
        create_task_with_budget(&server, &temp.path().join("capped"), Some(250_000.0)).await?;
    let token = server.manager_token(&capped);
    let budget = read_budget(&http, &server, &token, &capped).await?;
    assert_eq!(budget["total"], 250_000.0, "{budget}");
    assert_eq!(budget["remaining"], 250_000.0, "{budget}");

    // A Manager that has to discover the ceiling by hitting one has already
    // spent the tokens composing the round it cannot afford, so the capability
    // is advertised rather than merely present.
    let capabilities: Value = http
        .get(server.api_url("/sdk"))
        .header("Authorization", format!("AhSdkToken {token}"))
        .send()
        .await?
        .json()
        .await?;
    let names: Vec<&str> = capabilities["capabilities"]
        .as_array()
        .expect("capabilities")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(names.contains(&"budget"), "{names:?}");
    // And no writing counterpart is advertised, because none exists.
    for absent in ["setBudget", "writeBudget", "putBudget"] {
        assert!(!names.contains(&absent), "{names:?} advertises {absent}");
    }

    stop(server).await;
    Ok(())
}

/// The M20 link: a session's reported token usage is what `GET /budget` reports.
///
/// M20 made per-turn usage a scenario DIRECTIVE — without it no M17 case could
/// be written at all. This asserts the server-side half of that chain: the
/// `turn_complete` event an executor emits from the provider's `usage` block is
/// exactly what the budget counts, in the numbers reported rather than in a
/// behaviour that could pass for another reason.
#[tokio::test]
async fn the_budget_reports_the_token_usage_the_sessions_reported() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let task_id =
        create_task_with_budget(&server, &temp.path().join("workspace"), Some(500_000.0)).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = spawn_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "reviewer", "prompt": "Review the diff." }),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let session_id = body["id"].as_str().expect("session id").to_string();

    // Two turns, exactly as a scripted `usage:` block would produce.
    server.report_usage(&session_id, 41_000, 850).await;
    server.report_usage(&session_id, 12_000, 300).await;
    server.end_session(&session_id, SessionStatus::Completed).await;

    let budget = read_budget(&http, &server, &token, &task_id).await?;
    let expected = (41_000 + 850 + 12_000 + 300) as f64;
    assert_eq!(
        budget["spent"], expected,
        "the budget must report exactly what the turns reported: {budget}"
    );
    assert_eq!(budget["breakdown"]["sessions"], expected, "{budget}");
    assert_eq!(budget["breakdown"]["asks"], 0.0, "{budget}");
    assert_eq!(budget["remaining"], 500_000.0 - expected, "{budget}");
    assert_eq!(
        budget["reserved"], 0.0,
        "a finished session reserves nothing: {budget}"
    );

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Admission is checked BEFORE work starts
// ---------------------------------------------------------------------------

/// A ceiling that covers the implementation node and exactly ONE of the two
/// reviewers that follow it.
///
/// The arithmetic is stated here rather than derived inline because it is the
/// whole scenario: `impl` is admitted against its 120k estimate, SETTLES to
/// [`IMPL_SPEND`], and what is left over is enough for one 40k reviewer's
/// reservation and not for a second.
const CEILING: f64 = 200_000.0;
const IMPL_SPEND: u64 = 140_000;

/// **The load-bearing one.** A session admitted just under the ceiling runs to
/// completion; the NEXT one is refused.
///
/// The assertion that matters is what was NOT touched: nothing already running
/// is killed, cancelled or stopped when the budget runs out. A half-finished
/// implementation session is worse than no session at all, because someone then
/// has to work out which half happened.
#[tokio::test]
async fn an_admitted_session_runs_to_completion_and_the_next_one_is_refused() -> anyhow::Result<()>
{
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let task_id =
        create_task_with_budget(&server, &temp.path().join("workspace"), Some(CEILING)).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = put_graph(&http, &server, &token, &task_id, review_round_graph()).await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The implementation node was admitted and is in flight: its whole estimate
    // is reserved even though it has spent nothing yet.
    let graph = read_graph(&http, &server, &token, &task_id).await?;
    assert_eq!(status_of(&graph, "impl"), "running", "{graph}");
    let impl_session = session_of(&graph, "impl");
    let snapshot = read_budget(&http, &server, &token, &task_id).await?;
    assert_eq!(
        snapshot["reserved"],
        budget::role_estimate_tokens("implementation"),
        "an admitted session holds its whole reservation: {snapshot}"
    );

    // It finishes, having spent enough that only one reviewer will fit after it.
    server.report_usage(&impl_session, IMPL_SPEND - 1_000, 1_000).await;
    assert_eq!(
        submit_result(
            &http,
            &server,
            &token,
            &impl_session,
            json!({ "summary": "rotated the refresh token" })
        )
        .await?,
        StatusCode::OK
    );
    server.end_session(&impl_session, SessionStatus::Completed).await;

    // Now both reviewers become ready, and only one fits.
    let graph = read_graph(&http, &server, &token, &task_id).await?;
    assert_eq!(
        status_of(&graph, "review-a"),
        "running",
        "the reviewer that fits must be admitted: {graph}"
    );
    assert_eq!(
        status_of(&graph, "review-b"),
        "deferred",
        "the reviewer that does not fit is DEFERRED, not failed and not silently \
         pending: {graph}"
    );
    assert!(
        !node(&graph, "review-b").as_object().expect("object").contains_key("sessionId"),
        "a refused node must not have been started at all: {graph}"
    );

    // NOTHING WAS KILLED MID-FLIGHT. The admitted reviewer is still running and
    // so was never cancelled to make room, and the implementation session that
    // already finished still reads `completed`.
    let review_session = session_of(&graph, "review-a");
    let live = server.session_status(&review_session).await;
    assert!(
        !matches!(live.as_str(), "failed" | "cancelled" | "stopped"),
        "an admitted session must run to completion, not be killed to make room: {live}"
    );
    assert_eq!(server.session_status(&impl_session).await, "completed");

    // And it does run to completion: the refusal did not poison it.
    server.report_usage(&review_session, 3_000, 400).await;
    assert_eq!(
        submit_result(
            &http,
            &server,
            &token,
            &review_session,
            json!({ "findings": [] })
        )
        .await?,
        StatusCode::OK
    );
    server.end_session(&review_session, SessionStatus::Completed).await;
    let graph = read_graph(&http, &server, &token, &task_id).await?;
    assert_eq!(status_of(&graph, "review-a"), "succeeded", "{graph}");

    // The 429 shape, on the direct route: `{remaining, required}`.
    let (status, refusal) = spawn_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "implementation", "prompt": "Start the next milestone." }),
    )
    .await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{refusal}");
    assert_eq!(refusal["error"], "budget_exhausted", "{refusal}");
    assert_eq!(
        refusal["required"],
        budget::role_estimate_tokens("implementation"),
        "{refusal}"
    );
    assert!(
        refusal["remaining"].as_f64().is_some(),
        "the refusal must carry the numbers, not only prose: {refusal}"
    );

    stop(server).await;
    Ok(())
}

/// `reserved` is released and settled to ACTUAL on completion, and a task whose
/// estimates all overshot can still admit work afterwards.
#[tokio::test]
async fn reserved_is_released_and_settled_to_actual_on_completion() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    // Enough for one implementation node and nothing else in flight beside it.
    let ceiling = budget::role_estimate_tokens("implementation") + 10_000.0;
    let task_id =
        create_task_with_budget(&server, &temp.path().join("workspace"), Some(ceiling)).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = spawn_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "implementation", "prompt": "Implement M2." }),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let impl_session = body["id"].as_str().expect("session id").to_string();

    let snapshot = read_budget(&http, &server, &token, &task_id).await?;
    assert_eq!(
        snapshot["reserved"],
        budget::role_estimate_tokens("implementation"),
        "{snapshot}"
    );
    assert_eq!(snapshot["spent"], 0.0, "{snapshot}");

    // While it is in flight there is no room for a reviewer: `remaining` alone
    // would say there is, and that is exactly the reading `reserved` exists to
    // correct.
    let (status, refusal) = spawn_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "reviewer", "prompt": "Review it." }),
    )
    .await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{refusal}");
    assert_eq!(
        refusal["remaining"], ceiling,
        "nothing has been SPENT yet — the refusal is about the reservation: {refusal}"
    );
    assert_eq!(refusal["reserved"], snapshot["reserved"], "{refusal}");

    // The estimate overshot by a factor of forty. On completion the reservation
    // is released and the spend settles to what actually happened.
    server.report_usage(&impl_session, 2_500, 500).await;
    server.end_session(&impl_session, SessionStatus::Completed).await;

    let settled = read_budget(&http, &server, &token, &task_id).await?;
    assert_eq!(settled["reserved"], 0.0, "{settled}");
    assert_eq!(settled["spent"], 3_000.0, "{settled}");
    assert_eq!(settled["remaining"], ceiling - 3_000.0, "{settled}");

    // And the freed headroom is real: the same reviewer is admitted now.
    let (status, body) = spawn_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "reviewer", "prompt": "Review it." }),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "an overshooting estimate that settled must free real headroom: {body}"
    );

    stop(server).await;
    Ok(())
}

/// `ask` consults the ceiling BEFORE a provider is reached.
///
/// The discriminator needs no stub and no mock: this server has no ask engine
/// installed, so an ask that gets PAST the budget check fails `503` on the
/// fan-out. A `429` therefore proves the refusal happened before any provider
/// was contacted, and the `503` control proves the check is not simply refusing
/// everything. By the time a provider has answered the money is spent, so
/// checking afterwards would be checking nothing.
#[tokio::test]
async fn an_ask_is_refused_before_a_provider_is_reached() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let http = Client::new();

    let ask = |task_id: String, token: String| {
        let http = http.clone();
        let url = server.api_url("/ask");
        async move {
            http.post(url)
                .header("Authorization", format!("AhSdkToken {token}"))
                .json(&json!({ "prompt": "Is the refresh-token rotation safe?" }))
                .send()
                .await
                .map(|response| (response.status(), task_id))
        }
    };

    // A ceiling far below one ask's estimate.
    let broke = create_task_with_budget(&server, &temp.path().join("broke"), Some(100.0)).await?;
    let (status, _) = ask(broke.clone(), server.manager_token(&broke)).await?;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "an ask that does not fit must be refused before the fan-out"
    );

    // The CONTROL: uncapped, so the same ask gets through the budget check and
    // fails on the absent engine instead. Without this the test above would
    // pass against a server that refused every ask for any reason.
    let funded = create_task_with_budget(&server, &temp.path().join("funded"), None).await?;
    let (status, _) = ask(funded.clone(), server.manager_token(&funded)).await?;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "an affordable ask must reach the fan-out, which this server does not have"
    );

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// A deferred node is excluded from the convergence gate
// ---------------------------------------------------------------------------

/// M16's rule, re-asserted at the path budget exhaustion actually takes.
///
/// Budget exhaustion arrives LATE in a long campaign — exactly when accepting a
/// thinner review is most tempting. This drives the deferral through the real
/// ledger rather than through a stubbed `AdmissionFunding`, so it pins the
/// production path.
///
/// It carries its own CONTROL below, because a gate that never converges would
/// pass this test while being no gate at all.
#[tokio::test]
async fn a_deferred_reviewer_is_excluded_from_the_convergence_gate() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let task_id =
        create_task_with_budget(&server, &temp.path().join("workspace"), Some(CEILING)).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = put_graph(&http, &server, &token, &task_id, review_round_graph()).await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    let impl_session = session_of(&graph, "impl");
    server.report_usage(&impl_session, IMPL_SPEND - 1_000, 1_000).await;
    submit_result(
        &http,
        &server,
        &token,
        &impl_session,
        json!({ "summary": "rotated the refresh token" }),
    )
    .await?;
    server.end_session(&impl_session, SessionStatus::Completed).await;

    // One reviewer fits, one does not. The one that reports is CLEAN — so the
    // only thing standing between this round and convergence is the reviewer
    // the budget could not fund.
    let graph = read_graph(&http, &server, &token, &task_id).await?;
    assert_eq!(status_of(&graph, "review-b"), "deferred", "{graph}");
    // THE MANAGER IS NOTIFIED, and notified with numbers it can act on. The
    // plan is the notification: a stateless Manager's first act on waking is
    // `readGraph`, so a second channel carrying this would be a second source of
    // truth that could disagree with the document the scheduler runs on.
    let deferral = node(&graph, "review-b")["reason"].as_str().unwrap_or_default().to_string();
    for expected in [
        &budget::role_estimate_tokens("reviewer").to_string(),
        "available",
        "feedback.ask",
    ] {
        assert!(
            deferral.contains(expected),
            "the deferral must tell the Manager what it would take and where to get it \
             ('{expected}' missing): {deferral}"
        );
    }
    let review_session = session_of(&graph, "review-a");
    submit_result(
        &http,
        &server,
        &token,
        &review_session,
        json!({ "findings": [] }),
    )
    .await?;
    server.end_session(&review_session, SessionStatus::Completed).await;

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    let gate = &graph["convergence"];
    assert_eq!(
        gate["cleanReviewers"], 1,
        "the deferred reviewer must not be counted clean: {gate}"
    );
    assert_eq!(
        gate["converged"], false,
        "budget exhaustion must not buy a clean round: {gate}"
    );
    assert_eq!(gate["stalled"], true, "{gate}");
    assert_eq!(
        gate["uncountedReviewers"].as_array().expect("list").len(),
        1,
        "{gate}"
    );
    assert!(
        gate["reason"].as_str().unwrap_or_default().contains("deferred"),
        "the reason must name the deferral: {gate}"
    );

    stop(server).await;
    Ok(())
}

/// The CONTROL for the test above: the same round, a ceiling that covers both
/// reviewers, and it converges.
#[tokio::test]
async fn the_same_round_converges_when_the_ceiling_covers_both_reviewers() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let task_id =
        create_task_with_budget(&server, &temp.path().join("workspace"), Some(1_000_000.0)).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = put_graph(&http, &server, &token, &task_id, review_round_graph()).await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    let impl_session = session_of(&graph, "impl");
    submit_result(
        &http,
        &server,
        &token,
        &impl_session,
        json!({ "summary": "rotated the refresh token" }),
    )
    .await?;
    server.end_session(&impl_session, SessionStatus::Completed).await;

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    for reviewer in ["review-a", "review-b"] {
        assert_eq!(status_of(&graph, reviewer), "running", "{graph}");
        let session = session_of(&graph, reviewer);
        submit_result(&http, &server, &token, &session, json!({ "findings": [] })).await?;
        server.end_session(&session, SessionStatus::Completed).await;
    }

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    let gate = &graph["convergence"];
    assert_eq!(gate["cleanReviewers"], 2, "{gate}");
    assert_eq!(gate["converged"], true, "{gate}");
    assert_eq!(gate["stalled"], false, "{gate}");

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// The two defects inherited from M16's verification pass
// ---------------------------------------------------------------------------

/// INHERITED FROM M16 — a SPAWN failure is not a FUNDING failure.
///
/// `advance_graph` routed a node whose `create_sub_session` ERRORED to
/// `mark_deferred`, contradicting the comment beside it claiming it went through
/// the same `onFailure` table. The consequence is the one that matters: a node
/// declaring the default `onFailure: fail` did NOT halt the graph, so a halt
/// became a silent continue and the recorded reason said "unfunded" when the
/// budget had nothing to do with it.
///
/// Driven entirely through the public API: `review-a`'s prompt is nothing but
/// its dependency's `summary`, and `impl` reports an empty one — so the rendered
/// prompt is empty and `create_sub_session` refuses it with `400`. The task is
/// UNCAPPED, so no reading of the budget can explain this node's fate.
#[tokio::test]
async fn a_spawn_failure_halts_the_graph_rather_than_being_called_unfunded() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let task_id = create_task_with_budget(&server, &temp.path().join("workspace"), None).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        json!({
            "nodes": [
                { "id": "impl", "role": "implementation", "prompt": "Implement M2." },
                {
                    "id": "review-a", "role": "reviewer",
                    "prompt": "{{ inputs.impl.summary }}",
                    "dependsOn": ["impl"]
                },
                {
                    "id": "review-b", "role": "reviewer",
                    "prompt": "Review {{ inputs.impl.summary }} for security.",
                    "dependsOn": ["impl"]
                }
            ]
        }),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    let impl_session = session_of(&graph, "impl");
    submit_result(
        &http,
        &server,
        &token,
        &impl_session,
        json!({ "summary": "" }),
    )
    .await?;
    server.end_session(&impl_session, SessionStatus::Completed).await;

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    assert_eq!(
        status_of(&graph, "review-a"),
        "failed",
        "a node that could not be STARTED is a node failure, not an unfunded one: {graph}"
    );
    assert_ne!(
        status_of(&graph, "review-a"),
        "deferred",
        "`deferred` means unfunded, and only unfunded: {graph}"
    );
    assert!(
        graph["halted"].is_string(),
        "onFailure defaults to `fail`, which HALTS admission: {graph}"
    );
    assert!(
        graph["halted"].as_str().unwrap_or_default().contains("review-a"),
        "the halt must name the node that caused it: {graph}"
    );
    // The halt is real: the sibling reviewer was not started either.
    assert_eq!(
        status_of(&graph, "review-b"),
        "pending",
        "a halted graph admits nothing new: {graph}"
    );

    stop(server).await;
    Ok(())
}

/// INHERITED FROM M16 — a `deferred` node reaches its dependents, and a graph
/// that cannot proceed reports itself stalled.
///
/// M16's own reproduction, driven through the real ledger: `impl` succeeds,
/// `review-a` is deferred for want of budget, and `decide` depends on
/// `review-a`. Before the fix nothing was admitted, `decide` stayed `pending`
/// forever, and the gate reported `converged=false stalled=false` — which reads
/// to a Manager as "still working".
#[tokio::test]
async fn a_deferred_node_reaches_its_dependents_and_the_gate_stalls() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    // Room for the implementation node and nothing after it.
    let ceiling = budget::role_estimate_tokens("implementation") + 1_000.0;
    let task_id =
        create_task_with_budget(&server, &temp.path().join("workspace"), Some(ceiling)).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        json!({
            "nodes": [
                { "id": "impl", "role": "implementation", "prompt": "Implement M2." },
                {
                    "id": "review-a", "role": "reviewer",
                    "prompt": "Review {{ inputs.impl.summary }}.",
                    "dependsOn": ["impl"]
                },
                {
                    "id": "decide", "role": "supervisor",
                    "prompt": "Decide on {{ inputs.review-a.verdict }}.",
                    "dependsOn": ["review-a"]
                }
            ]
        }),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    let impl_session = session_of(&graph, "impl");
    // Spend the whole estimate, so there is genuinely nothing left.
    server.report_usage(&impl_session, ceiling as u64, 0).await;
    submit_result(
        &http,
        &server,
        &token,
        &impl_session,
        json!({ "summary": "rotated the refresh token" }),
    )
    .await?;
    server.end_session(&impl_session, SessionStatus::Completed).await;

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    assert_eq!(status_of(&graph, "review-a"), "deferred", "{graph}");
    assert_eq!(
        status_of(&graph, "decide"),
        "deferred",
        "a dependent of an unfunded node must not sit `pending` forever: {graph}"
    );
    assert!(
        node(&graph, "decide")["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("review-a"),
        "the dependent's reason must name what blocked it: {graph}"
    );
    let gate = &graph["convergence"];
    assert_eq!(gate["converged"], false, "{gate}");
    assert_eq!(
        gate["stalled"], true,
        "a graph that can never proceed must report itself stalled: {gate}"
    );
    assert!(
        gate["reason"].as_str().unwrap_or_default().contains("deferred"),
        "and it must say why: {gate}"
    );

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// The envelope: no SDK route raises the ceiling
// ---------------------------------------------------------------------------

/// The ceiling is set at task creation and NOTHING in the SDK moves it.
///
/// Asserted as three explicit refusals rather than as the absence of a setter,
/// because an absent route is a thing a later author adds without noticing what
/// it means, while three refusals are three tests they have to delete.
#[tokio::test]
async fn no_sdk_route_raises_the_ceiling() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let task_id =
        create_task_with_budget(&server, &temp.path().join("workspace"), Some(100_000.0)).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    // 1. There is no writing verb on the budget endpoint itself.
    for method in [Method::PUT, Method::POST, Method::PATCH, Method::DELETE] {
        let response = http
            .request(
                method.clone(),
                server.api_url(&format!("/tasks/{task_id}/budget")),
            )
            .header("Authorization", format!("AhSdkToken {token}"))
            .json(&json!({ "total": 10_000_000 }))
            .send()
            .await?;
        assert!(
            response.status().is_client_error(),
            "{method} on /budget must be refused, got {}",
            response.status()
        );
        assert_ne!(response.status(), StatusCode::OK);
    }

    // 2. A sub-session may not carry a ceiling label — which would otherwise
    //    RAISE the task's budget, since the ceiling is read off session labels.
    for key in ["agentHarbor.budgetTotal", "agentHarborBudgetTotal"] {
        let (status, body) = spawn_session(
            &http,
            &server,
            &token,
            &task_id,
            json!({
                "role": "reviewer",
                "prompt": "Review the diff.",
                "labels": { key: "999999999" }
            }),
        )
        .await?;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "a sub-session naming '{key}' must be refused, got {body}"
        );
        assert!(
            body["detail"].as_str().unwrap_or_default().contains(key),
            "the refusal must NAME the knob that was reached for: {body}"
        );
    }

    // 3. A graph node may not name a budget, the same way it may not name an
    //    agent, a model or an executor.
    let (status, body) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        json!({
            "nodes": [{
                "id": "impl", "role": "implementation", "prompt": "go",
                "budget": { "total": 10_000_000 }
            }]
        }),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "graph_node_names_infrastructure", "{body}");
    assert!(
        body["detail"].as_str().unwrap_or_default().contains("budget"),
        "{body}"
    );

    // And after all of that, the ceiling is exactly what task creation set.
    let budget = read_budget(&http, &server, &token, &task_id).await?;
    assert_eq!(budget["total"], 100_000.0, "{budget}");

    stop(server).await;
    Ok(())
}

/// SECURITY: a spawned session cannot rewrite its own spend.
///
/// An ask carries its charge as a LABEL, because a browser fan-out reports no
/// token counts. A spawner chooses its child's labels — so if that label were
/// honoured on any session, a prompt-injected Manager could stamp a NEGATIVE
/// one on an ordinary sub-session and inflate the task's headroom outright,
/// which is strictly worse than merely under-reporting: it manufactures budget
/// that was never authorized.
///
/// Two things stop it and both are asserted: the label is only read on the `ask`
/// role, which `validate_sub_session_role` will not mint, and a charge is
/// floored at zero.
#[tokio::test]
async fn a_spawned_session_cannot_rewrite_its_own_spend() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let task_id =
        create_task_with_budget(&server, &temp.path().join("workspace"), Some(200_000.0)).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = spawn_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({
            "role": "reviewer",
            "prompt": "Review the diff.",
            "labels": { "ask.budgetTokens": "-1000000" }
        }),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let budget = read_budget(&http, &server, &token, &task_id).await?;
    assert_eq!(
        budget["spent"], 0.0,
        "a session cannot credit itself spend it never made: {budget}"
    );
    assert_eq!(
        budget["remaining"], 200_000.0,
        "the ceiling's headroom must be exactly what creation set: {budget}"
    );
    assert_eq!(
        budget["reserved"],
        budget::role_estimate_tokens("reviewer"),
        "and it still holds its own reservation: {budget}"
    );

    // The role that WOULD be believed cannot be minted at all.
    let (status, body) = spawn_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "ask", "prompt": "Ask something." }),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "'ask' is a server-written role, not a spawnable one: {body}"
    );

    stop(server).await;
    Ok(())
}

/// A ceiling that cannot be read is refused AT CREATION.
///
/// Silently ignoring it would tell a caller who asked for a bound that they had
/// one, and they would find out otherwise only when the run cost more than they
/// authorized.
///
/// Driven over the raw wire because that is where the unusable shapes live: a
/// `total` that is a word, a `unit` that is not a unit, a field name that is a
/// near-miss. A struct literal cannot spell any of them.
#[tokio::test]
async fn an_unusable_ceiling_is_refused_at_task_creation() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;

    let unusable: &[(&str, Value)] = &[
        ("word", json!({ "total": "lots" })),
        ("negative", json!({ "total": -5 })),
        ("unit-only", json!({ "unit": "tokens" })),
        ("unknown-unit", json!({ "total": 100, "unit": "credits" })),
        // `usd` is enforced from the price table (EP14), and this task's agent
        // runs `sonnet` — an agent alias the table does not price, because what
        // it resolves to depends on the agent's version. A dollar ceiling over
        // spend it cannot price is refused rather than mis-enforced.
        (
            "usd-on-an-unpriced-model",
            json!({ "total": 100, "unit": "usd" }),
        ),
        // A misspelling INSIDE the budget object. `deny_unknown_fields` is what
        // makes this a refusal rather than a ceiling of nothing.
        ("inner-typo", json!({ "totl": 250_000 })),
    ];

    for (name, budget) in unusable {
        let (status, body) = create_task_raw(&server, &temp.path().join(name), |request| {
            request.insert("budget".to_string(), budget.clone());
        })
        .await?;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "a '{name}' ceiling must be refused rather than ignored: {body}"
        );
    }

    stop(server).await;
    Ok(())
}

/// SECURITY: a MISSPELLED budget key refuses the task; it never uncaps it.
///
/// **This is the M27 defect, and it is the one failure every other guard in the
/// budget is blind to.** Until M27 the ceiling rode in the create-task `labels`
/// map, and `BudgetCeiling::from_labels` returned `Ok(None)` for a key it did
/// not recognise. So a caller who typed `agentHarbor.budgetTotl` got a `201`, a
/// running task, and NO CEILING — and nothing downstream could tell, because
/// from admission's point of view an uncapped task is simply a task with no
/// ceiling. Every refusal M17 built stayed sound and none of them fired.
///
/// Asserted at both doors a misspelling can arrive through, with a control that
/// keeps it from passing for the wrong reason.
#[tokio::test]
async fn a_misspelled_budget_key_is_refused_rather_than_uncapping_the_task() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;

    // 1. The old LABEL spelling, misspelled. This is the exact wire a client
    //    written against M17 sends with one character wrong.
    for typo in [
        "agentHarbor.budgetTotl",
        "agentHarbor.budgettotal",
        "agentHarborBudgetTotl",
        "agentHarbor.spendCeiling",
    ] {
        let (status, body) = create_task_raw(&server, &temp.path().join("typo"), |request| {
            request.insert("labels".to_string(), json!({ typo: "200000" }));
        })
        .await?;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "'{typo}' must refuse the task rather than produce an UNCAPPED one: {body}"
        );
        assert!(
            body["detail"].as_str().unwrap_or_default().contains(typo),
            "the refusal must name the key the caller got wrong: {body}"
        );
    }

    // 2. The old label spelling, spelled RIGHT. A caller one release behind is
    //    redirected to the typed field rather than silently obeyed — obeying it
    //    would leave two ways to set the ceiling, and the label way is the one
    //    with no schema.
    let (status, body) = create_task_raw(&server, &temp.path().join("legacy"), |request| {
        request.insert(
            "labels".to_string(),
            json!({ "agentHarbor.budgetTotal": "200000" }),
        );
    })
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["detail"].as_str().unwrap_or_default().contains("budget"),
        "the refusal must point at the typed field: {body}"
    );

    // 3. A near-miss of the typed field NAME. serde drops unknown fields on the
    //    request, so without this guard `budgt` is the same silent uncapping one
    //    level up.
    for near_miss in ["budgt", "budgetTotal", "Budget"] {
        let (status, body) = create_task_raw(&server, &temp.path().join("near"), |request| {
            request.insert(near_miss.to_string(), json!({ "total": 200_000 }));
        })
        .await?;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "'{near_miss}' must refuse the task rather than uncap it: {body}"
        );
    }

    // 4. THE CONTROL. A correctly spelled ceiling is created and enforced, so
    //    the refusals above are refusing something that otherwise works — a
    //    server that refused every create-task would pass 1-3 for free.
    let task_id =
        create_task_with_budget(&server, &temp.path().join("spelled-right"), Some(200_000.0))
            .await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();
    let budget = read_budget(&http, &server, &token, &task_id).await?;
    assert_eq!(budget["total"], 200_000.0, "{budget}");
    assert_eq!(budget["unit"], "tokens", "{budget}");

    stop(server).await;
    Ok(())
}

/// A create-task body that still sends the per-task Extension overrides under
/// their retired key `extras` is refused, naming `extensions`.
///
/// The same silent-ignore door as the budget's near-misses: serde drops the
/// unknown key, so an old client's `{"extras": {"without": [...]}}` would
/// launch the task WITH the Extensions it asked to remove. The control, the
/// same body under `extensions`, is created.
#[tokio::test]
async fn a_retired_extras_key_is_refused_naming_extensions() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;

    let (status, body) = create_task_raw(&server, &temp.path().join("retired"), |request| {
        request.insert("extras".to_string(), json!({ "without": ["spec-review"] }));
    })
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let detail = body["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("\"extensions\"") && detail.contains("\"extras\""),
        "the refusal names the retired key and its replacement: {body}"
    );

    let (status, body) = create_task_raw(&server, &temp.path().join("current"), |request| {
        request.insert(
            "extensions".to_string(),
            json!({ "without": ["spec-review"] }),
        );
    })
    .await?;
    assert!(
        status.is_success(),
        "the same overrides under `extensions` are accepted: {body}"
    );

    stop(server).await;
    Ok(())
}

/// An unknown `agentHarbor.*` label key is refused, budget or not.
///
/// The silent-ignore behaviour is the MECHANISM; the budget key was one
/// instance of it. Pinning the general rule is what stops a future typed field
/// from regressing to the same hole through the same door — the next author who
/// reaches for `labels` as an extension point inherits a namespace that refuses
/// what it does not understand.
#[tokio::test]
async fn an_unknown_agent_harbor_label_is_refused() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;

    let (status, body) = create_task_raw(&server, &temp.path().join("unknown"), |request| {
        request.insert(
            "labels".to_string(),
            json!({ "agentHarbor.reviewerFloor": "3" }),
        );
    })
    .await?;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "an unrecognised key in the daemon's own namespace must be refused: {body}"
    );

    // The CONTROL, and it is what keeps this from being a refuse-everything
    // test: the keys clients actually send still work, and labels outside the
    // daemon's namespace are a user annotation surface that must stay open.
    let (status, body) = create_task_raw(&server, &temp.path().join("known"), |request| {
        request.insert(
            "labels".to_string(),
            json!({
                "agentHarbor.taskTitle": "Implement M27",
                "agentHarborTaskTitle": "Implement M27",
                "agentHarbor.taskId": "task-7",
                "agentHarbor.source": "vscode",
                "team": "platform",
                "sdk.role": "startup",
            }),
        );
    })
    .await?;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "the keys real clients send must still be accepted: {body}"
    );

    stop(server).await;
    Ok(())
}

/// The typed ceiling round-trips: what creation declared is what `GET /budget`
/// reports, over the wire at both ends.
#[tokio::test]
async fn the_typed_ceiling_round_trips_through_create_task_and_get_budget() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let http = Client::new();

    let (status, body) = create_task_raw(&server, &temp.path().join("typed"), |request| {
        request.insert(
            "budget".to_string(),
            json!({ "total": 321_000, "unit": "tokens" }),
        );
    })
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let task_id = created_task_id(&body);
    settle_startup_sessions(&server, &task_id).await?;

    let budget = read_budget(&http, &server, &server.manager_token(&task_id), &task_id).await?;
    assert_eq!(budget["total"], 321_000.0, "{budget}");
    assert_eq!(budget["unit"], "tokens", "{budget}");
    assert_eq!(budget["remaining"], 321_000.0, "{budget}");

    // `unit` may be omitted; tokens is the default, and the report says so
    // rather than leaving the client to assume it.
    let (status, body) = create_task_raw(&server, &temp.path().join("default-unit"), |request| {
        request.insert("budget".to_string(), json!({ "total": 50_000 }));
    })
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let defaulted = created_task_id(&body);
    settle_startup_sessions(&server, &defaulted).await?;
    let budget = read_budget(
        &http,
        &server,
        &server.manager_token(&defaulted),
        &defaulted,
    )
    .await?;
    assert_eq!(budget["total"], 50_000.0, "{budget}");
    assert_eq!(budget["unit"], "tokens", "{budget}");

    stop(server).await;
    Ok(())
}

/// `GET /budget` issues a BOUNDED number of event-log reads, not one per session.
///
/// Asserted on the READ COUNT rather than on wall-clock. A timing assertion
/// would be flaky under contention and, worse, would not say what it measured:
/// a run that got slower for an unrelated reason would fail this test, and a
/// genuine regression on a fast machine would pass it.
///
/// M17 derived spend from the sessions' event logs — which is the right shape,
/// and the milestone's verification pass said so — but read them one at a time.
/// `GET /budget` therefore degraded linearly in sessions, with no cap, cache or
/// checkpoint behind it, and one `advance_graph` pass over N sessions admitting
/// K nodes cost O(N + K·N) loads. `get_session_events_batch` already existed.
#[tokio::test]
async fn get_budget_issues_a_bounded_number_of_event_log_reads() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let http = Client::new();

    // Two tasks whose only difference is how many sessions they carry. The
    // assertion is that the read count does not move between them — a bound,
    // not a magic number, so it survives the harness gaining a session.
    let mut counts = Vec::new();
    for (name, extra_sessions) in [("small", 1usize), ("large", 8usize)] {
        let task_id =
            create_task_with_budget(&server, &temp.path().join(name), Some(5_000_000.0)).await?;
        let token = server.manager_token(&task_id);

        for index in 0..extra_sessions {
            let (status, body) = spawn_session(
                &http,
                &server,
                &token,
                &task_id,
                json!({ "role": "reviewer", "prompt": format!("Review round {index}.") }),
            )
            .await?;
            assert_eq!(status, StatusCode::CREATED, "{body}");
            let session_id = body["id"].as_str().expect("a spawned session has an id").to_string();
            server.report_usage(&session_id, 1_000, 500).await;
            server.end_session(&session_id, SessionStatus::Completed).await;
        }

        // Reset AFTER the setup: creation and spawning read event logs too, and
        // this test is about what ONE `GET /budget` costs.
        server.reads.reset();
        let budget = read_budget(&http, &server, &token, &task_id).await?;
        assert_eq!(
            budget["breakdown"]["sessions"],
            (extra_sessions as f64) * 1_500.0,
            "the budget must actually be reading the sessions it is being \
             measured on: {budget}"
        );
        counts.push((
            name,
            extra_sessions,
            server.reads.per_session(),
            server.reads.batched(),
        ));
    }

    for (name, sessions, per_session, batched) in &counts {
        assert_eq!(
            *per_session, 0,
            "'{name}' ({sessions} extra sessions): `GET /budget` must not read event logs one \
             session at a time; that is the N+1 this closes"
        );
        assert_eq!(
            *batched, 1,
            "'{name}' ({sessions} extra sessions): one budget read is one batched event-log call"
        );
    }
    assert_eq!(
        counts[0].3, counts[1].3,
        "the read count must not grow with the session count: {counts:?}"
    );

    stop(server).await;
    Ok(())
}

/// Two concurrent `spawnSession` calls against a ceiling with room for one
/// admit exactly one.
///
/// The unsafe interleaving is read-snapshot / create-session: without a lock
/// both callers see the same headroom and each admit against it. M17 measured
/// this and judged the over-admission acceptable — bounded at one reservation
/// per racing caller, and never killing work in flight, which is strictly better
/// than an incremental ledger's unbounded stranded reservation. But the property
/// held by INHERITANCE: the graph path was serialized by `loop_state_lock`, a
/// mutex belonging to loop-state, and `spawnSession` took no lock at all.
///
/// M27 gives admission its own per-task lock, so within one daemon the answer is
/// exactly one. M9 puts the lock in the database on PostgreSQL, so across
/// server processes too; `spend_admission_across_servers.rs` races two servers.
#[tokio::test]
async fn two_concurrent_spawns_against_room_for_one_admit_exactly_one() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;

    // Room for one reviewer and not two, with no slack either side.
    let reviewer = budget::role_estimate_tokens("reviewer");
    let task_id = create_task_with_budget(
        &server,
        &temp.path().join("workspace"),
        Some(reviewer * 1.5),
    )
    .await?;
    let token = server.manager_token(&task_id);

    let racers = (0..2).map(|index| {
        let base_url = server.base_url.clone();
        let token = token.clone();
        let task_id = task_id.clone();
        tokio::spawn(async move {
            let response = Client::new()
                .post(format!("{base_url}/api/v1/tasks/{task_id}/sub-sessions"))
                .header("Authorization", format!("AhSdkToken {token}"))
                .json(&json!({
                    "role": "reviewer",
                    "prompt": format!("Review the diff ({index})."),
                }))
                .send()
                .await
                .expect("the spawn request reaches the server");
            response.status()
        })
    });

    let mut admitted = 0usize;
    let mut refused = 0usize;
    for racer in futures::future::join_all(racers).await {
        match racer? {
            StatusCode::CREATED => admitted += 1,
            StatusCode::TOO_MANY_REQUESTS => refused += 1,
            other => panic!("a racing spawn answered {other}, which is neither"),
        }
    }

    assert_eq!(
        admitted, 1,
        "a ceiling with room for one reviewer must admit exactly one, not both"
    );
    assert_eq!(
        refused, 1,
        "the loser is told it ran out of money, not dropped"
    );

    // And nothing was killed to make room: the admitted session is alive, which
    // is the property admission exists to hold. The refusal is "the next thing
    // did not start", never "the thing that was running got stopped".
    let sessions: Value = Client::new()
        .get(server.api_url(&format!("/tasks/{task_id}/sessions")))
        .send()
        .await?
        .json()
        .await?;
    let reviewers = sessions["sessions"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|session| session["role"] == "reviewer")
        .count();
    assert_eq!(
        reviewers, 1,
        "exactly one reviewer session exists: {sessions}"
    );

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// EP14: a `usd` ceiling, enforced from the versioned price table
// ---------------------------------------------------------------------------

/// The priced model the usd task runs: Claude Opus 5.5 at $4 input, $20
/// output, $5 / $8 for 5-minute / 1-hour cache writes and $0.20 for cache reads
/// per million tokens (`crates/ah-llm-cost/data/price-table.toml`).
const USD_TASK_MODEL: &str = "claude-opus-5-5";

fn agent_choice(model: &str) -> AgentChoice {
    AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: model.to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
        tier: None,
    }
}

impl RunningServer {
    /// Report one captured LLM request, as the recorder does from the proxy's
    /// `LlmApiCall`: model plus typed usage with cache reads and tiered writes.
    async fn report_llm_request(&self, session_id: &str, model: &str, usage: TokenUsage) {
        self.session_store
            .add_session_event(
                session_id,
                SessionEvent::LlmRequest(SessionLlmRequestEvent {
                    model: model.as_bytes().to_vec(),
                    message_count: 3,
                    response_summary: b"ok".to_vec(),
                    has_tool_calls: false,
                    usage: Some(usage.into()),
                    serving_credential_account: None,
                    is_session_tied: true,
                    timestamp: chrono::Utc::now().timestamp() as u64,
                    capture: Some(std::sync::Arc::new(SessionLlmRequestCapture {
                        session_id: Some(session_id.as_bytes().to_vec()),
                        provider_host: Some(b"api.anthropic.com".to_vec()),
                        ..Default::default()
                    })),
                }),
            )
            .await
            .expect("push llm_request");
    }
}

/// EP14: a task with a `usd` ceiling admits sub-sessions while spend PRICED
/// FROM THE TABLE leaves room, returns `budget_exhausted` once it does not, and
/// refuses a sub-session on a model the table does not price.
#[tokio::test]
async fn e2e_cost_usd_budget_enforced_from_price_table() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let mut request = task_request(&workspace, None);
    request.budget = Some(TaskBudget {
        unit: BudgetUnit::Usd,
        total: 0.5,
    });
    request.agents = vec![agent_choice(USD_TASK_MODEL)];
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let created: CreateTaskResponse = client.create_task(&request).await?;
    settle_startup_sessions(&server, &created.task_id).await?;
    let task_id = created.task_id;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let budget = read_budget(&http, &server, &token, &task_id).await?;
    assert_eq!(budget["unit"], "usd", "{budget}");
    assert_eq!(budget["total"], 0.5, "{budget}");

    // A sub-session on a model the table does not price is refused admission
    // under the usd ceiling, even with the whole budget free.
    let (status, refusal) = spawn_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({
            "role": "reviewer",
            "prompt": "Review the diff.",
            "agent": serde_json::to_value(agent_choice("sonnet"))?,
        }),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refusal}");
    let text = refusal.to_string();
    assert!(
        text.contains("'sonnet'") && text.contains("price table"),
        "{refusal}"
    );

    // A priced reviewer fits: its reservation is the 40k-token role estimate
    // priced at the model's rates (90% base input, 10% output).
    let reviewer_reservation = (36_000.0 * 4.0 + 4_000.0 * 20.0) / 1_000_000.0;
    let (status, body) = spawn_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "reviewer", "prompt": "Review the diff." }),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let session_id = body["id"].as_str().expect("session id").to_string();
    let budget = read_budget(&http, &server, &token, &task_id).await?;
    let reserved = budget["reserved"].as_f64().expect("reserved");
    assert!((reserved - reviewer_reservation).abs() < 1e-9, "{budget}");

    // It spends $0.30 at table prices: 40k uncached input ($0.16), 100k cache
    // reads ($0.02), 10k 5-minute writes ($0.05), 5k 1-hour writes ($0.04)
    // and 1.5k output ($0.03).
    server
        .report_llm_request(
            &session_id,
            USD_TASK_MODEL,
            TokenUsage {
                source: TokenUsageSource::ProxyResponse,
                input_tokens: Some(40_000),
                output_tokens: Some(1_500),
                cache_read_input_tokens: Some(100_000),
                cache_creation_input_tokens: Some(15_000),
                cache_creation_ephemeral_5m_input_tokens: Some(10_000),
                cache_creation_ephemeral_1h_input_tokens: Some(5_000),
                ..TokenUsage::default()
            },
        )
        .await;
    server.end_session(&session_id, SessionStatus::Completed).await;

    let budget = read_budget(&http, &server, &token, &task_id).await?;
    let spent = budget["spent"].as_f64().expect("spent");
    assert!(
        (spent - 0.30).abs() < 1e-9,
        "spend is priced from the table: {budget}"
    );
    assert_eq!(budget["reserved"], 0.0, "{budget}");
    let remaining = budget["remaining"].as_f64().expect("remaining");
    assert!((remaining - 0.20).abs() < 1e-9, "{budget}");

    // $0.20 left is less than a reviewer's $0.224 reservation: refused.
    let (status, refusal) = spawn_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "reviewer", "prompt": "Review it again." }),
    )
    .await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{refusal}");
    assert_eq!(refusal["error"], "budget_exhausted", "{refusal}");
    assert_eq!(refusal["unit"], "usd", "{refusal}");
    let required = refusal["required"].as_f64().expect("required");
    assert!((required - reviewer_reservation).abs() < 1e-9, "{refusal}");

    stop(server).await;
    Ok(())
}

fn created_task_id(body: &Value) -> String {
    body["taskId"]
        .as_str()
        .or_else(|| body["task_id"].as_str())
        .unwrap_or_else(|| panic!("a created task carries its id: {body}"))
        .to_string()
}

// ---------------------------------------------------------------------------
// M4: hierarchical dispatch admission (`specs/Spend-Circuit-Breakers.md`
// §"Boundary 2"). Department caps come from the org layer's
// `[spend.departments.<slug>]`, role caps from its `[[org.roles]]` budgets, and
// committed spend from the ledger the proxies write, all opened here on the
// same SQLite file the server uses.
//
// Mocks: none. Two fixtures are written straight to that database, each the
// same row its production writer makes: the org configuration layer (what
// `PUT /api/v1/config` stores) and the spend ledger (what the proxies' turn
// settlement stores; the proxies are not running here). A task is put in a team
// with SQL because the unauthenticated local server has no team context: a team
// is selected by a signed-in user's `x-ah-team` header, which this harness does
// not have, and the dispatch reads the team from the task row either way.
// ---------------------------------------------------------------------------

/// The model the implementation sessions run; priced, so no usd rule applies.
const M4_MODEL: &str = "claude-sonnet-5-5";

/// The department the M4 tasks belong to, by its team slug.
const M4_DEPARTMENT: &str = "platform-engineering";

/// The server's own database file, opened beside it.
async fn open_server_db(db_path: &Path) -> anyhow::Result<ah_local_db::Database> {
    use ah_local_db::{Database, PoolConfig};
    Ok(Database::open_sqlite_path(db_path, &PoolConfig::default()).await?)
}

/// Replace the organization database layer's spend caps with `document`. The
/// server reads the layer at each admission, so no restart is needed.
async fn install_org_caps(db_path: &Path, document: Value) -> anyhow::Result<()> {
    use ah_local_db::{ConfigFragmentsStore, FragmentScope, NewConfigFragment};
    let db = open_server_db(db_path).await?;
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    ConfigFragmentsStore::for_database(&db)
        .upsert_fragment(
            &org,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "m4-caps".to_string(),
                document,
                enforced: Vec::new(),
                updated_by: None,
            },
        )
        .await?;
    Ok(())
}

/// An `[[org.roles]]` entry of `role` whose budget is `budget`.
fn role_budget(role: &str, budget: Value) -> Value {
    json!({ "org": { "roles": [{ "id": role, "budget": budget }] } })
}

/// Make a new team with `slug` and move `task_id` into it.
async fn assign_task_to_team(db_path: &Path, task_id: &str, slug: &str) -> anyhow::Result<()> {
    let db = open_server_db(db_path).await?;
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let team = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO teams (id, org_id, name, slug, status) VALUES (?, ?, ?, ?, 'active')")
        .bind(&team)
        .bind(&org)
        .bind(slug)
        .bind(slug)
        .execute(db.pool())
        .await?;
    let moved = sqlx::query("UPDATE tasks SET team_id = ? WHERE id = ?")
        .bind(&team)
        .bind(task_id)
        .execute(db.pool())
        .await?;
    anyhow::ensure!(
        moved.rows_affected() == 1,
        "task {task_id} is in the database"
    );
    Ok(())
}

/// Record one settled turn of `session_id` in the spend ledger, as the proxy
/// does after a response completes, on the server's own database file.
async fn record_ledger_turn(
    db_path: &Path,
    task_id: &str,
    department: Option<&str>,
    session_id: &str,
    role: &str,
    tokens: u64,
) -> anyhow::Result<()> {
    use ah_domain_types::spend::SpendTurnUsage;
    use ah_local_db::{SpendLedgerStore, SpendRecordOutcome, SpendTurn, SpendTurnScopes};
    let db = open_server_db(db_path).await?;
    let outcome = SpendLedgerStore::new(db.pool())
        .record_turn(&SpendTurn {
            scopes: SpendTurnScopes {
                org_id: ah_local_db::TenantContext::default().org_id().as_str().to_string(),
                team_id: department.map(str::to_string),
                campaign_id: Some(task_id.to_string()),
                session_id: session_id.to_string(),
                role: role.to_string(),
            },
            request_id: format!("{session_id}-{}", uuid::Uuid::new_v4()),
            provider: "anthropic".to_string(),
            model: M4_MODEL.to_string(),
            credential_account: None,
            usage: SpendTurnUsage {
                uncached_input: tokens,
                ..SpendTurnUsage::default()
            },
            cost_microdollars: None,
            recorded_at_ms: chrono::Utc::now().timestamp_millis(),
        })
        .await?;
    anyhow::ensure!(
        matches!(outcome, SpendRecordOutcome::Recorded { .. }),
        "the turn was recorded"
    );
    Ok(())
}

/// Two concurrent `spawnSession` calls of `role` into `task_id`. Returns how
/// many were admitted and the loser's refusal body, if one was refused.
async fn race_two_spawns(
    server: &RunningServer,
    token: &str,
    task_id: &str,
    role: &str,
) -> anyhow::Result<(usize, Option<Value>)> {
    let racers = (0..2).map(|index| {
        let base_url = server.base_url.clone();
        let token = token.to_string();
        let task_id = task_id.to_string();
        let role = role.to_string();
        tokio::spawn(async move {
            let response = Client::new()
                .post(format!("{base_url}/api/v1/tasks/{task_id}/sub-sessions"))
                .header("Authorization", format!("AhSdkToken {token}"))
                .json(
                    &json!({ "role": role, "prompt": format!("Implement the change ({index}).") }),
                )
                .send()
                .await
                .expect("the spawn request reaches the server");
            let status = response.status();
            let body: Value = response.json().await.unwrap_or(Value::Null);
            (status, body)
        })
    });
    let mut admitted = 0usize;
    let mut refusal: Option<Value> = None;
    for racer in futures::future::join_all(racers).await {
        match racer? {
            (StatusCode::CREATED, _) => admitted += 1,
            (StatusCode::TOO_MANY_REQUESTS, body) => refusal = Some(body),
            (other, body) => anyhow::bail!("a racing spawn answered {other}: {body}"),
        }
    }
    Ok((admitted, refusal))
}

/// The ids of `task_id`'s sessions of `role`.
async fn sessions_of_role(
    server: &RunningServer,
    task_id: &str,
    role: &str,
) -> anyhow::Result<Vec<String>> {
    let sessions: Value = Client::new()
        .get(server.api_url(&format!("/tasks/{task_id}/sessions")))
        .send()
        .await?
        .json()
        .await?;
    Ok(sessions["sessions"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|session| session["role"] == role)
        .filter_map(|session| session["id"].as_str().map(str::to_string))
        .collect())
}

/// `POST /api/v1/ask` with a one-provider prompt under `token`. Returns the
/// status and the JSON body (`null` when the body is not JSON).
async fn post_ask(server: &RunningServer, token: &str) -> anyhow::Result<(StatusCode, Value)> {
    let response = Client::new()
        .post(server.api_url("/ask"))
        .header("Authorization", format!("AhSdkToken {token}"))
        .json(&json!({ "prompt": "Is the refresh-token rotation safe?" }))
        .send()
        .await?;
    let status = response.status();
    Ok((status, response.json().await.unwrap_or(Value::Null)))
}

/// Assert `session_id` was not stopped to make room for anything.
async fn assert_alive(server: &RunningServer, session_id: &str) {
    let live = server.session_status(session_id).await;
    assert!(
        !matches!(live.as_str(), "failed" | "cancelled" | "stopped"),
        "an admitted session must not be killed to make room: {live}"
    );
}

/// Two concurrent `spawnSession` calls against a department's daily cap, and
/// then a role's, each with room for one reservation, admit exactly one; the
/// loser is refused with 429 `budget_exhausted` naming the department or the
/// role, and the admitted sibling's reservation is what it counts. An `ask`
/// into the department is refused while the sibling's reservation leaves no
/// room for it, and admitted once the sibling finishes. Once the
/// admitted session finishes with actual spend well below its reservation, the
/// next spawn fits; once committed spend fills the cap, nothing does.
#[tokio::test]
async fn test_manager_dispatch_enforces_department_and_role_caps_with_reservations()
-> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let db_path = temp.path().join("rest.sqlite");

    // Room for one implementation reservation (120,000 tokens) and not two,
    // and not for that reservation and one ask (25,000 tokens) together.
    let estimate = budget::role_estimate_tokens("implementation") as u64;
    let ask_estimate = budget::ask_estimate_tokens(1) as u64;
    let cap = estimate + ask_estimate - 1;
    // The task itself is uncapped, so only the hierarchy can refuse.
    let task_id = create_task_with_budget(&server, &temp.path().join("workspace"), None).await?;
    assign_task_to_team(&db_path, &task_id, M4_DEPARTMENT).await?;
    let token = server.manager_token(&task_id);

    // The department's cap, with the role uncapped.
    install_org_caps(
        &db_path,
        json!({ "spend": { "departments": { M4_DEPARTMENT: { "daily_tokens": cap } } } }),
    )
    .await?;
    let (admitted, refusal) = race_two_spawns(&server, &token, &task_id, "implementation").await?;
    assert_eq!(
        admitted, 1,
        "room for one department reservation admits exactly one"
    );
    let refusal = refusal.expect("the loser is refused, not dropped");
    assert_eq!(refusal["error"], "budget_exhausted", "{refusal}");
    assert_eq!(
        refusal["scope"],
        format!("department:{M4_DEPARTMENT}"),
        "{refusal}"
    );
    assert_eq!(refusal["window"], "daily", "{refusal}");
    assert_eq!(
        refusal["reserved"].as_f64(),
        Some(estimate as f64),
        "the admitted sibling's reservation is counted against the department: {refusal}"
    );
    assert_eq!(
        refusal["required"].as_f64(),
        Some(estimate as f64),
        "{refusal}"
    );
    let first = sessions_of_role(&server, &task_id, "implementation").await?;
    assert_eq!(
        first.len(),
        1,
        "exactly one implementation session: {first:?}"
    );
    assert_alive(&server, &first[0]).await;

    // An ask is a dispatch into the same department: the in-flight sibling's
    // reservation leaves no room for it, so it is refused before any provider
    // is reached.
    let (status, refusal) = post_ask(&server, &token).await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{refusal}");
    assert_eq!(refusal["error"], "budget_exhausted", "{refusal}");
    assert_eq!(
        refusal["scope"],
        format!("department:{M4_DEPARTMENT}"),
        "{refusal}"
    );
    assert_eq!(
        refusal["reserved"].as_f64(),
        Some(estimate as f64),
        "{refusal}"
    );
    assert_eq!(
        refusal["required"].as_f64(),
        Some(ask_estimate as f64),
        "{refusal}"
    );
    assert_alive(&server, &first[0]).await;
    server.end_session(&first[0], SessionStatus::Completed).await;
    // Once the sibling finishes it holds nothing, and the same ask passes the
    // spend checks and reaches the fan-out, which this server does not have.
    let (status, body) = post_ask(&server, &token).await?;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "an ask that fits reaches the fan-out: {body}"
    );

    // The role's cap, with the department uncapped.
    install_org_caps(
        &db_path,
        role_budget("implementation", json!({ "daily_tokens": cap })),
    )
    .await?;
    let (admitted, refusal) = race_two_spawns(&server, &token, &task_id, "implementation").await?;
    assert_eq!(
        admitted, 1,
        "room for one role reservation admits exactly one"
    );
    let refusal = refusal.expect("the loser is refused, not dropped");
    assert_eq!(refusal["error"], "budget_exhausted", "{refusal}");
    assert_eq!(refusal["scope"], "role:implementation", "{refusal}");
    assert_eq!(refusal["window"], "daily", "{refusal}");
    assert_eq!(
        refusal["reserved"].as_f64(),
        Some(estimate as f64),
        "the admitted sibling's reservation is counted against the role, and the finished \
         session's is not: {refusal}"
    );
    let admitted_session = sessions_of_role(&server, &task_id, "implementation")
        .await?
        .into_iter()
        .find(|id| *id != first[0])
        .expect("the role phase admitted a second implementation session");
    assert_alive(&server, &admitted_session).await;

    // Negative control: the admitted session finishes having spent 10,000
    // tokens, far below its 120,000 reservation. Its reservation is released
    // and its ledger spend is committed, so a spawn that fits the cap now
    // (10,000 + 120,000 <= 144,999) is admitted.
    record_ledger_turn(
        &db_path,
        &task_id,
        Some(M4_DEPARTMENT),
        &admitted_session,
        "implementation",
        10_000,
    )
    .await?;
    server.end_session(&admitted_session, SessionStatus::Completed).await;
    let (status, body) = spawn_session(
        &Client::new(),
        &server,
        &token,
        &task_id,
        json!({ "role": "implementation", "prompt": "Implement the follow-up." }),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "a spawn that fits actual spend is admitted: {body}"
    );

    // Committed spend now stands at 140,000 of the 144,999 cap, so the next
    // 120,000 reservation does not fit, although nothing is in flight.
    let second = body["id"].as_str().unwrap_or_default().to_string();
    record_ledger_turn(
        &db_path,
        &task_id,
        Some(M4_DEPARTMENT),
        &second,
        "implementation",
        130_000,
    )
    .await?;
    server.end_session(&second, SessionStatus::Completed).await;
    let (status, body) = spawn_session(
        &Client::new(),
        &server,
        &token,
        &task_id,
        json!({ "role": "implementation", "prompt": "Implement the third change." }),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "committed spend counts: {body}"
    );
    assert_eq!(body["scope"], "role:implementation", "{body}");

    stop(server).await;
    Ok(())
}

/// A role's daily cap is shared by every campaign of the organization, so the
/// in-flight work of ANOTHER campaign holds part of it: with room for one
/// reservation, a spawn in a second task is refused while the first task's
/// session runs, and admitted once it finishes. A department's daily cap is
/// shared the same way by the campaigns of its team.
#[tokio::test]
async fn dispatch_counts_the_in_flight_reservations_of_other_campaigns() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let db_path = temp.path().join("rest.sqlite");
    let estimate = budget::role_estimate_tokens("implementation") as u64;
    install_org_caps(
        &db_path,
        role_budget(
            "implementation",
            json!({ "daily_tokens": estimate + estimate / 4 }),
        ),
    )
    .await?;
    let task_a = create_task_with_budget(&server, &temp.path().join("a"), None).await?;
    let task_b = create_task_with_budget(&server, &temp.path().join("b"), None).await?;
    let (token_a, token_b) = (server.manager_token(&task_a), server.manager_token(&task_b));
    let http = Client::new();

    let (status, body) = spawn_session(
        &http,
        &server,
        &token_a,
        &task_a,
        json!({ "role": "implementation", "prompt": "Implement A." }),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let running = body["id"].as_str().unwrap_or_default().to_string();

    let (status, refusal) = spawn_session(
        &http,
        &server,
        &token_b,
        &task_b,
        json!({ "role": "implementation", "prompt": "Implement B." }),
    )
    .await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{refusal}");
    assert_eq!(refusal["scope"], "role:implementation", "{refusal}");
    assert_eq!(
        refusal["reserved"].as_f64(),
        Some(estimate as f64),
        "task A's in-flight session holds its reservation against task B's dispatch: {refusal}"
    );
    assert_alive(&server, &running).await;

    server.end_session(&running, SessionStatus::Completed).await;
    let (status, body) = spawn_session(
        &http,
        &server,
        &token_b,
        &task_b,
        json!({ "role": "implementation", "prompt": "Implement B again." }),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "the finished session holds nothing: {body}"
    );

    // The same across a department: both tasks belong to it, and task A's
    // in-flight session holds its reservation against task B's dispatch,
    // which a department lookup of task B alone would not see.
    let admitted_b = body["id"].as_str().unwrap_or_default().to_string();
    server.end_session(&admitted_b, SessionStatus::Completed).await;
    assign_task_to_team(&db_path, &task_a, M4_DEPARTMENT).await?;
    // Task B joins task A's team, so both carry the one department.
    let db = open_server_db(&db_path).await?;
    sqlx::query("UPDATE tasks SET team_id = (SELECT team_id FROM tasks WHERE id = ?) WHERE id = ?")
        .bind(&task_a)
        .bind(&task_b)
        .execute(db.pool())
        .await?;
    install_org_caps(
        &db_path,
        json!({ "spend": { "departments": { M4_DEPARTMENT: { "daily_tokens": estimate + estimate / 4 } } } }),
    )
    .await?;
    let (status, body) = spawn_session(
        &http,
        &server,
        &token_a,
        &task_a,
        json!({ "role": "implementation", "prompt": "Implement A in the department." }),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let running = body["id"].as_str().unwrap_or_default().to_string();
    let (status, refusal) = spawn_session(
        &http,
        &server,
        &token_b,
        &task_b,
        json!({ "role": "implementation", "prompt": "Implement B in the department." }),
    )
    .await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{refusal}");
    assert_eq!(
        refusal["scope"],
        format!("department:{M4_DEPARTMENT}"),
        "{refusal}"
    );
    assert_eq!(
        refusal["reserved"].as_f64(),
        Some(estimate as f64),
        "task A's in-flight session holds its reservation against the department: {refusal}"
    );
    assert_alive(&server, &running).await;

    stop(server).await;
    Ok(())
}

/// A dispatch starts a branch, so its reservation must fit the `per_branch`
/// caps of its role and of the organization's `[spend]` default: one token
/// short of the estimate refuses it, naming the window; exactly the estimate
/// admits it.
#[tokio::test]
async fn dispatch_refuses_work_whose_reservation_exceeds_a_per_branch_cap() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let db_path = temp.path().join("rest.sqlite");
    let estimate = budget::role_estimate_tokens("implementation") as u64;
    let task_id = create_task_with_budget(&server, &temp.path().join("workspace"), None).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();
    let spawn = || {
        spawn_session(
            &http,
            &server,
            &token,
            &task_id,
            json!({ "role": "implementation", "prompt": "Implement the change." }),
        )
    };

    install_org_caps(
        &db_path,
        role_budget(
            "implementation",
            json!({ "per_branch_tokens": estimate - 1 }),
        ),
    )
    .await?;
    let (status, refusal) = spawn().await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{refusal}");
    assert_eq!(refusal["scope"], "role:implementation", "{refusal}");
    assert_eq!(refusal["window"], "per_branch", "{refusal}");
    assert_eq!(
        refusal["limit"].as_f64(),
        Some((estimate - 1) as f64),
        "{refusal}"
    );
    assert_eq!(
        refusal["required"].as_f64(),
        Some(estimate as f64),
        "{refusal}"
    );

    install_org_caps(
        &db_path,
        json!({ "spend": { "per_branch_tokens": estimate - 1 } }),
    )
    .await?;
    let (status, refusal) = spawn().await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{refusal}");
    assert_eq!(
        refusal["scope"], "branch",
        "the organization's per_branch default: {refusal}"
    );
    assert_eq!(refusal["window"], "per_branch", "{refusal}");

    install_org_caps(
        &db_path,
        role_budget("implementation", json!({ "per_branch_tokens": estimate })),
    )
    .await?;
    let (status, body) = spawn().await?;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "a reservation exactly at the cap fits: {body}"
    );

    stop(server).await;
    Ok(())
}

/// `sdk.budget()` (`GET /api/v1/tasks/{taskId}/budget`) reports, beside the
/// task-level snapshot, the status of every hierarchical scope (committed,
/// reserved, percentage, state), each in-flight branch's `per_branch` row,
/// the active soft warning and the campaign's prompt-cache efficiency. The
/// warning is absent at 79% of the role's daily cap and present, with the
/// figures, at 80%.
#[tokio::test]
async fn sdk_budget_reports_scope_status_soft_warning_and_cache_efficiency() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let db_path = temp.path().join("rest.sqlite");
    let estimate = budget::role_estimate_tokens("implementation") as u64;
    install_org_caps(
        &db_path,
        role_budget(
            "implementation",
            json!({ "daily_tokens": 1_000_000, "per_branch_tokens": 2_000_000 }),
        ),
    )
    .await?;
    let task_id = create_task_with_budget(&server, &temp.path().join("workspace"), None).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();
    let (status, body) = spawn_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "implementation", "prompt": "Implement the change." }),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let session = body["id"].as_str().unwrap_or_default().to_string();

    let row = |budget: &Value, window: &str| -> Value {
        budget["scopes"]
            .as_array()
            .expect("scopes array")
            .iter()
            .find(|row| {
                row["scope"] == "role:implementation"
                    && row["window"] == window
                    && row["unit"] == "tokens"
            })
            .cloned()
            .unwrap_or_else(|| panic!("no role:implementation {window} row in {budget}"))
    };

    // 79%: the scope reads `ok` and there is no warning.
    record_ledger_turn(
        &db_path,
        &task_id,
        None,
        &session,
        "implementation",
        790_000,
    )
    .await?;
    let budget = read_budget(&http, &server, &token, &task_id).await?;
    assert!(budget["warning"].is_null(), "no warning at 79%: {budget}");
    let daily = row(&budget, "daily");
    assert_eq!(daily["limit"].as_f64(), Some(1_000_000.0), "{daily}");
    assert_eq!(daily["spent"].as_f64(), Some(790_000.0), "{daily}");
    assert_eq!(
        daily["reserved"].as_f64(),
        Some(estimate as f64),
        "the running session's reservation: {daily}"
    );
    assert_eq!(daily["usedPercent"].as_f64(), Some(79.0), "{daily}");
    assert_eq!(daily["status"], "ok", "{daily}");
    let branch = row(&budget, "per_branch");
    assert_eq!(
        branch["sessionId"],
        session.as_str(),
        "the in-flight branch's own row: {branch}"
    );
    assert_eq!(branch["spent"].as_f64(), Some(790_000.0), "{branch}");
    assert_eq!(branch["limit"].as_f64(), Some(2_000_000.0), "{branch}");

    // 80%: the warning names the scope, the window and what is left.
    record_ledger_turn(&db_path, &task_id, None, &session, "implementation", 10_000).await?;
    let budget = read_budget(&http, &server, &token, &task_id).await?;
    let warning = &budget["warning"];
    assert_eq!(warning["scope"], "role:implementation", "{budget}");
    assert_eq!(warning["window"], "daily", "{budget}");
    assert_eq!(warning["usedPercent"].as_f64(), Some(80.0), "{budget}");
    assert_eq!(
        warning["remainingTokens"].as_u64(),
        Some(200_000),
        "{budget}"
    );
    assert!(
        warning["remainingUsd"].is_null(),
        "the role has no usd cap: {budget}"
    );
    assert_eq!(row(&budget, "daily")["status"], "warning", "{budget}");
    // The task-level snapshot is still there, flattened beside the enrichment.
    assert_eq!(budget["unit"], "tokens", "{budget}");
    assert!(budget["total"].is_null(), "{budget}");

    // Cache efficiency over the campaign's captured requests.
    assert!(
        budget["cache"]["hitRatio"].is_null(),
        "no input yet: {budget}"
    );
    server
        .report_llm_request(
            &session,
            M4_MODEL,
            TokenUsage {
                source: TokenUsageSource::ProxyResponse,
                input_tokens: Some(40_000),
                output_tokens: Some(1_500),
                cache_read_input_tokens: Some(100_000),
                cache_creation_input_tokens: Some(15_000),
                cache_creation_ephemeral_5m_input_tokens: Some(10_000),
                cache_creation_ephemeral_1h_input_tokens: Some(5_000),
                ..TokenUsage::default()
            },
        )
        .await;
    let budget = read_budget(&http, &server, &token, &task_id).await?;
    let cache = &budget["cache"];
    assert_eq!(cache["cacheReadTokens"].as_u64(), Some(100_000), "{budget}");
    assert_eq!(cache["cacheWriteTokens"].as_u64(), Some(15_000), "{budget}");
    assert_eq!(
        cache["uncachedInputTokens"].as_u64(),
        Some(40_000),
        "{budget}"
    );
    let ratio = cache["hitRatio"].as_f64().expect("a hit ratio once there is input");
    assert!((ratio - 100_000.0 / 155_000.0).abs() < 1e-9, "{budget}");

    stop(server).await;
    Ok(())
}

/// Three independent implementation nodes under a shared cap with room for
/// one: the first starts, the second is refused, and the campaign pauses, so
/// the third is deferred too although it was never tried. Both deferred nodes
/// carry `error: { error: "budget_exhausted" }` and no session; the running
/// sibling is not stopped and finishes its work. The same holds whichever
/// shared scope trips: the organization's daily cap, the campaign's
/// `per_campaign` cap, the department's daily cap and the role's daily cap.
#[tokio::test]
async fn a_hierarchical_trip_defers_pending_graph_nodes_while_running_siblings_finish()
-> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let db_path = temp.path().join("rest.sqlite");
    let http = Client::new();
    let graph = json!({
        "nodes": [
            { "id": "a", "role": "implementation", "prompt": "Implement part A." },
            { "id": "b", "role": "implementation", "prompt": "Implement part B." },
            { "id": "c", "role": "implementation", "prompt": "Implement part C." }
        ]
    });

    // Negative control: with no cap, all three start.
    let control = create_task_with_budget(&server, &temp.path().join("control"), None).await?;
    let control_token = server.manager_token(&control);
    let (status, body) = put_graph(&http, &server, &control_token, &control, graph.clone()).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let started = read_graph(&http, &server, &control_token, &control).await?;
    for id in ["a", "b", "c"] {
        assert_eq!(status_of(&started, id), "running", "{started}");
        server.end_session(&session_of(&started, id), SessionStatus::Completed).await;
    }

    // Room for one implementation reservation and not two, in each shared
    // scope in turn. Each case replaces the previous case's caps, and the
    // previous case's running node has finished, so it holds no reservation.
    let estimate = budget::role_estimate_tokens("implementation") as u64;
    let cap = estimate + estimate / 4;
    let cases = [
        ("org", json!({ "spend": { "daily_tokens": cap } })),
        (
            "campaign",
            json!({ "spend": { "per_campaign_tokens": cap } }),
        ),
        (
            "department",
            json!({ "spend": { "departments": { M4_DEPARTMENT: { "daily_tokens": cap } } } }),
        ),
        (
            "role",
            role_budget("implementation", json!({ "daily_tokens": cap })),
        ),
    ];
    for (index, (kind, caps)) in cases.into_iter().enumerate() {
        install_org_caps(&db_path, caps).await?;
        let task_id =
            create_task_with_budget(&server, &temp.path().join(format!("w{index}")), None).await?;
        // Only the department case puts the task in a team: SDK session
        // routes do not address a team-owned session (the SDK token's team
        // refinement is org-level, `middleware/tenant.rs`), so the other
        // cases also show the running sibling submitting its result.
        let in_team = kind == "department";
        if in_team {
            assign_task_to_team(&db_path, &task_id, M4_DEPARTMENT).await?;
        }
        let expected_cap = match kind {
            "department" => format!("department:{M4_DEPARTMENT} daily cap"),
            "role" => "role:implementation daily cap".to_string(),
            "campaign" => "campaign per_campaign cap".to_string(),
            _ => "org daily cap".to_string(),
        };
        let token = server.manager_token(&task_id);
        let (status, body) = put_graph(&http, &server, &token, &task_id, graph.clone()).await?;
        assert_eq!(status, StatusCode::OK, "{kind}: {body}");
        let graph = read_graph(&http, &server, &token, &task_id).await?;
        assert_eq!(
            status_of(&graph, "a"),
            "running",
            "{kind}: the node that fits starts: {graph}"
        );
        for id in ["b", "c"] {
            assert_eq!(status_of(&graph, id), "deferred", "{kind}: {graph}");
            let node = node(&graph, id);
            assert_eq!(
                node["error"]["error"], "budget_exhausted",
                "{kind}: {graph}"
            );
            assert!(
                !node.as_object().expect("object").contains_key("sessionId"),
                "{kind}: a deferred node was never started: {graph}"
            );
        }
        assert!(
            node(&graph, "b")["reason"].as_str().unwrap_or_default().contains(&expected_cap),
            "{kind}: the refused node names the {expected_cap}: {graph}"
        );
        assert!(
            node(&graph, "c")["error"]["detail"]
                .as_str()
                .unwrap_or_default()
                .starts_with("the campaign is paused for budget"),
            "{kind}: the untried node is deferred by the pause: {graph}"
        );

        // The running sibling is not stopped, and finishes its turn and its work.
        let running = session_of(&graph, "a");
        assert_alive(&server, &running).await;
        if !in_team {
            assert_eq!(
                submit_result(
                    &http,
                    &server,
                    &token,
                    &running,
                    json!({ "summary": "part A" })
                )
                .await?,
                StatusCode::OK,
                "{kind}: the running sibling submits its result"
            );
        }
        server.end_session(&running, SessionStatus::Completed).await;
        let graph = read_graph(&http, &server, &token, &task_id).await?;
        assert_eq!(status_of(&graph, "a"), "succeeded", "{kind}: {graph}");
        assert_eq!(
            status_of(&graph, "c"),
            "deferred",
            "{kind}: nothing new started after the pause: {graph}"
        );
    }

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// M5: the graceful pause (`specs/Spend-Circuit-Breakers.md` § "Graceful Pause,
// Smart Inbox Escalation, and Resumption Flow").
//
// Mocks: none. A session's trip reaches the server as the event its recorder
// writes from the proxy's breaker signal (`BudgetCircuitBreakerTripped`, built
// with the constructor the recorder uses), pushed through the session store as
// the executor stores every recorder event; this is the seam the M4 tests drive
// status and usage through. The organization context is the org configuration
// layer's `[org]` sections, written where `PUT /api/v1/config` stores them
// (`install_org_caps`), and an approval already made this month is a
// `spend_budget_overrides` row written as the approval path writes it. The
// pages are read from the notification store the server's router writes.
// ---------------------------------------------------------------------------

/// The accounts of the organization's people.
const FOUNDER_ACCOUNT: &str = "11111111-1111-4111-8111-111111111111";
const PRODUCT_OWNER_ACCOUNT: &str = "22222222-2222-4222-8222-222222222222";
const CONTRIBUTOR_ACCOUNT: &str = "33333333-3333-4333-8333-333333333333";

/// The organization: a founder (unlimited envelope) and a product owner ($500)
/// form the `spend.approve` chain, product owner first; a contributor ($1,000)
/// is only in the `default` chain, so a page that reached the contributor was
/// routed by the default chain and not by `spend.approve`.
fn m5_org() -> Value {
    json!({ "org": {
        "roles": [
            { "id": "founder", "grants": ["*"] },
            { "id": "product-owner", "grants": ["spend.approve", "task.create"] },
            { "id": "contributor", "grants": ["task.create", "task.steer"] }
        ],
        "people": [
            { "id": "zahary", "roles": ["founder"], "ah-user-ids": [FOUNDER_ACCOUNT] },
            { "id": "maria", "roles": ["product-owner"], "ah-user-ids": [PRODUCT_OWNER_ACCOUNT] },
            { "id": "sam", "roles": ["contributor"], "ah-user-ids": [CONTRIBUTOR_ACCOUNT] }
        ],
        "escalation": {
            "spend.approve": ["product-owner", "founder"],
            "default": ["contributor"]
        },
        "spend": {
            "founder": { "monthly-usd": "unlimited" },
            "product-owner": { "monthly-usd": 500 },
            "contributor": { "monthly-usd": 1000 }
        }
    } })
}

/// Record that `person` approved a `usd_microdollars` top-up now, as the
/// approval path writes its audit row.
async fn record_approval(
    db_path: &Path,
    person: &str,
    usd_microdollars: i64,
) -> anyhow::Result<()> {
    let db = open_server_db(db_path).await?;
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    sqlx::query(
        "INSERT INTO spend_budget_overrides (override_id, org_id, scope_kind, scope_id, \
         window_kind, window_id, window_start_ms, unit, delta_microdollars, \
         approved_by_person_id, created_at_ms) \
         VALUES (?, ?, 'org', ?, 'monthly', '', 0, 'usd', ?, ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(&org)
    .bind(&org)
    .bind(usd_microdollars)
    .bind(person)
    .bind(chrono::Utc::now().timestamp_millis())
    .execute(db.pool())
    .await?;
    Ok(())
}

/// The budget-approval pages the server's router wrote for `account`.
async fn budget_pages(
    db_path: &Path,
    account: &str,
) -> anyhow::Result<Vec<ah_notification_routing::Notification>> {
    use ah_notification_routing::{
        ListNotificationsFilters, NotificationKindMatcher, NotificationRecipient, NotificationStore,
    };
    let store =
        NotificationStore::open_at_url(&format!("sqlite:{}", db_path.to_string_lossy())).await?;
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let pages = store
        .list_notifications(
            &org,
            &NotificationRecipient::User(account.to_string()),
            &ListNotificationsFilters {
                kind: Some(NotificationKindMatcher::AnyOf(vec![
                    ah_rest_server::budget_pause::BUDGET_APPROVAL_NOTIFICATION_KIND,
                ])),
                ..ListNotificationsFilters::default()
            },
        )
        .await?;
    Ok(pages
        .into_iter()
        .filter(|page| {
            page.payload.extras["type"] == ah_rest_server::budget_pause::BUDGET_APPROVAL_EXTRAS_TYPE
        })
        .collect())
}

/// `GET /api/v1/sessions/{id}`'s `status`.
async fn rest_status(server: &RunningServer, session_id: &str) -> anyhow::Result<String> {
    let session: Value = Client::new()
        .get(server.api_url(&format!("/sessions/{session_id}")))
        .send()
        .await?
        .json()
        .await?;
    Ok(session["status"].as_str().unwrap_or_default().to_string())
}

/// Wait (bounded) until `session_id` is `paused_by_budget` on both the
/// session resource and its timeline.
async fn wait_paused(server: &RunningServer, session_id: &str) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let rest = rest_status(server, session_id).await?;
        let timeline = server.session_status(session_id).await;
        if rest == "paused_by_budget" && timeline == "paused_by_budget" {
            return Ok(());
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "session {session_id} was not paused by budget: GET says {rest}, the timeline {timeline}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A session-tied request to the Claude API that wrote a 150,000-token
/// prefix with the 5-minute default, now: its cache is warm and worth a boost.
fn warm_cache_request() -> SessionEvent {
    SessionEvent::LlmRequest(SessionLlmRequestEvent {
        model: b"claude-sonnet-4-5".to_vec(),
        message_count: 3,
        response_summary: b"done".to_vec(),
        has_tool_calls: false,
        usage: Some(Arc::new(TokenUsage {
            source: TokenUsageSource::ProxyResponse,
            input_tokens: Some(20),
            output_tokens: Some(400),
            cache_read_input_tokens: Some(0),
            cache_creation_input_tokens: Some(150_000),
            ..TokenUsage::default()
        })),
        serving_credential_account: None,
        is_session_tied: true,
        timestamp: chrono::Utc::now().timestamp_millis() as u64,
        capture: Some(Arc::new(SessionLlmRequestCapture {
            session_id: None,
            task_id: None,
            provider_host: Some(b"api.anthropic.com".to_vec()),
            cache_observation: None,
            exchange_id: None,
        })),
    })
}

/// The trip a session's recorder writes when the campaign's `$10.00`
/// `per_campaign_usd` cap trips at `$10.04`.
fn campaign_trip() -> SessionEvent {
    SessionEvent::BudgetCircuitBreakerTripped(
        ah_rest_api_contract::SessionBudgetCircuitBreakerTrippedEvent::new(
            "campaign",
            "per_campaign",
            "usd",
            10_000_000,
            10_040_000,
            100,
            chrono::Utc::now().timestamp_millis() as u64,
        ),
    )
}

/// A campaign whose sub-sessions run OpenCode on the Claude API (a priced,
/// token-billed cache surface), at `priority`, with two running
/// implementation sub-sessions.
async fn m5_campaign(
    server: &RunningServer,
    workspace: &Path,
    priority: ah_domain_types::SessionPriority,
) -> anyhow::Result<(String, Vec<String>)> {
    std::fs::create_dir_all(workspace)?;
    let mut request = task_request(workspace, None);
    request.agents[0].agent.software = AgentSoftware::Opencode;
    request.agents[0].model = "claude-sonnet-4-5".to_string();
    request.priority = Some(priority);
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let created: CreateTaskResponse = client.create_task(&request).await?;
    settle_startup_sessions(server, &created.task_id).await?;
    let task_id = created.task_id;
    let token = server.manager_token(&task_id);
    let http = Client::new();
    let mut sessions = Vec::new();
    for part in ["A", "B"] {
        let (status, body) = spawn_session(
            &http,
            server,
            &token,
            &task_id,
            json!({ "role": "implementation", "prompt": format!("Implement part {part}.") }),
        )
        .await?;
        anyhow::ensure!(
            status == StatusCode::CREATED,
            "spawn {part}: {status} {body}"
        );
        let id = body["sessionId"]
            .as_str()
            .or_else(|| body["id"].as_str())
            .ok_or_else(|| anyhow::anyhow!("a spawned session carries its id: {body}"))?
            .to_string();
        server.end_session(&id, SessionStatus::Running).await;
        sessions.push(id);
    }
    Ok((task_id, sessions))
}

/// The inbox's `budget_approval_required` items.
async fn budget_items(server: &RunningServer) -> anyhow::Result<Vec<Value>> {
    server.cache_warmth.settled().await;
    let inbox: Value = Client::new().get(server.api_url("/inbox")).send().await?.json().await?;
    Ok(inbox["items"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|item| item["kind"] == "budget_approval_required")
        .collect())
}

/// The budget items once the server's inbox lists `count` of them, read
/// again for up to 10 s: on a server that keeps recordings each session's
/// wait state is advanced from its recording by the recording-summary
/// maintainer, one fold after the event (specs/Session-Activity-States.md
/// § The wait state is kept per session, milestone M16). The last read is
/// returned whatever its count, for the caller's assertion to show.
async fn budget_items_eventually(
    server: &RunningServer,
    count: usize,
) -> anyhow::Result<Vec<Value>> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let items = budget_items(server).await?;
        if items.len() == count || std::time::Instant::now() >= deadline {
            return Ok(items);
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// A campaign cap trips while two sibling sub-sessions run. The one whose turn
/// tripped it is paused, and so is the sibling once its next turn is refused;
/// both are `paused_by_budget` with the pause metadata in their timelines.
/// They are ONE high-priority `budget_approval_required` item, boosted while
/// the first session's prompt cache is warm, with the seconds left before it
/// expires. The primary approver of the `spend.approve` chain with room in
/// their monthly envelope is paged once: the product owner's envelope is all
/// but used this month, so the founder is. The contributor, who is only in
/// the `default` chain, is never paged. A second, urgent campaign's pause is
/// its own item, `urgent`, and its own page.
#[tokio::test]
async fn test_paused_by_budget_creates_smart_inbox_item_and_routes_escalation() -> anyhow::Result<()>
{
    use ah_domain_types::SessionPriority;
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let db_path = temp.path().join("rest.sqlite");
    install_org_caps(&db_path, m5_org()).await?;
    // $499 of the product owner's $500 is used this month: $1 is left, short
    // of the suggested top-up below ($2.54).
    record_approval(&db_path, "maria", 499_000_000).await?;

    let (task_id, sessions) =
        m5_campaign(&server, &temp.path().join("w1"), SessionPriority::Normal).await?;
    let (first, sibling) = (sessions[0].clone(), sessions[1].clone());

    // Negative control: before any trip, nothing is paused, nothing waits for
    // a budget and nobody is paged.
    assert_eq!(rest_status(&server, &first).await?, "running");
    assert!(budget_items(&server).await?.is_empty());

    server.session_store.add_session_event(&first, warm_cache_request()).await?;
    server.session_store.add_session_event(&first, campaign_trip()).await?;
    wait_paused(&server, &first).await?;
    // The sibling finished its turn; its next one is refused by the gate,
    // which its recorder reports the same way.
    assert_eq!(rest_status(&server, &sibling).await?, "running");
    server.session_store.add_session_event(&sibling, campaign_trip()).await?;
    wait_paused(&server, &sibling).await?;

    // A second campaign, urgent, pauses on its own cap.
    let (urgent_task, urgent_sessions) =
        m5_campaign(&server, &temp.path().join("w2"), SessionPriority::Urgent).await?;
    server
        .session_store
        .add_session_event(&urgent_sessions[0], campaign_trip())
        .await?;
    wait_paused(&server, &urgent_sessions[0]).await?;

    // The pause metadata is in the timeline.
    let events = server.session_store.get_session_events(&first).await?;
    let pause = events
        .iter()
        .find_map(|event| match event {
            SessionEvent::BudgetCircuitBreakerTripped(trip) => Some(trip.budget_pause()),
            _ => None,
        })
        .expect("the trip is in the paused session's timeline");
    assert_eq!(
        (
            pause.scope.as_str(),
            pause.window.as_str(),
            pause.unit.as_str()
        ),
        ("campaign", "per_campaign", "usd")
    );
    assert_eq!(
        (pause.limit_value, pause.spent_value),
        (10_000_000, 10_040_000)
    );
    assert_eq!(pause.suggested_top_up, 40_000 + 2_500_000);

    // One item for the campaign, both sessions in it, high, cache-boosted.
    let items = budget_items_eventually(&server, 2).await?;
    assert_eq!(items.len(), 2, "one item per paused campaign: {items:#?}");
    let item = items
        .iter()
        .find(|item| item["budget"]["campaignId"] == task_id.as_str())
        .expect("the first campaign's item");
    assert_eq!(item["session"]["id"], first.as_str(), "{item}");
    assert_eq!(item["session"]["status"], "paused_by_budget", "{item}");
    assert_eq!(
        item["budget"]["pausedSessions"],
        json!([first, sibling]),
        "{item}"
    );
    assert_eq!(item["priority"], "high", "{item}");
    assert_eq!(item["budget"]["pause"]["scope"], "campaign", "{item}");
    assert_eq!(item["budget"]["pause"]["limitValue"], 10_000_000, "{item}");
    assert_eq!(item["budget"]["pause"]["spentValue"], 10_040_000, "{item}");
    assert_eq!(
        item["budget"]["pause"]["suggestedTopUp"], 2_540_000,
        "{item}"
    );
    assert_eq!(item["cacheWarmth"]["state"], "warm", "{item}");
    assert!(
        item["boost"]["reasons"]
            .as_array()
            .is_some_and(|reasons| reasons.contains(&json!("cache_warm"))),
        "the warm cache boosts the item: {item}"
    );
    let left = item["budget"]["cacheExpiresInSecs"]
        .as_u64()
        .unwrap_or_else(|| panic!("the item says how long the cache stays warm: {item}"));
    assert!(left > 0 && left <= 300, "within the 5-minute cache: {item}");
    let urgent = items
        .iter()
        .find(|item| item["budget"]["campaignId"] == urgent_task.as_str())
        .expect("the urgent campaign's item");
    assert_eq!(urgent["priority"], "urgent", "{urgent}");
    assert_eq!(
        urgent["budget"]["pausedSessions"],
        json!([urgent_sessions[0]])
    );

    // The founder is paged once per campaign pause; the product owner (no
    // room left) and the contributor (not in the chain) are not.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let founder = loop {
        let pages = budget_pages(&db_path, FOUNDER_ACCOUNT).await?;
        if pages.len() >= 2 || tokio::time::Instant::now() >= deadline {
            break pages;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(
        founder.len(),
        2,
        "one page per paused campaign: {founder:#?}"
    );
    let campaigns: HashSet<String> = founder
        .iter()
        .map(|page| page.payload.extras["campaignId"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(
        campaigns,
        HashSet::from([task_id.clone(), urgent_task.clone()])
    );
    for page in &founder {
        assert_eq!(page.payload.extras["person"], "zahary");
        assert_eq!(page.payload.extras["pause"]["suggestedTopUp"], 2_540_000);
    }
    assert!(budget_pages(&db_path, PRODUCT_OWNER_ACCOUNT).await?.is_empty());
    assert!(
        budget_pages(&db_path, CONTRIBUTOR_ACCOUNT).await?.is_empty(),
        "a contributor outside the spend.approve chain is not paged"
    );

    stop(server).await;
    Ok(())
}

/// The shared API key of [`test_an_approval_raises_the_ceiling_the_policy_holds_now`]'s
/// server: a solo workspace's operator (no `[org]`).
const SOLO_OPERATOR_KEY: &str = "m5c-solo-operator-key";

/// A client that presents [`SOLO_OPERATOR_KEY`] on every request.
fn operator_client() -> anyhow::Result<Client> {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::AUTHORIZATION,
        format!("ApiKey {SOLO_OPERATOR_KEY}").parse()?,
    );
    Ok(Client::builder().default_headers(headers).no_proxy().build()?)
}

/// Approve `body` for `session_id`: the status and the response body.
async fn approve_session(
    http: &Client,
    server: &RunningServer,
    session_id: &str,
    body: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = http
        .post(server.api_url(&format!("/sessions/{session_id}/approve-budget")))
        .json(&body)
        .send()
        .await?;
    let status = response.status();
    Ok((status, response.json().await.unwrap_or(Value::Null)))
}

/// A solo workspace's campaign whose `$10.00` `per_campaign_usd` cap tripped at
/// `$10.04`: the server (the operator presents [`SOLO_OPERATOR_KEY`]), its
/// database, the task and its session, which the server has paused by budget.
struct SoloPausedCampaign {
    server: RunningServer,
    db: ah_local_db::Database,
    db_path: std::path::PathBuf,
    org_id: String,
    task_id: String,
    session_id: String,
}

const SOLO_CAP: u64 = 10_000_000;
const SOLO_SPENT: u64 = 10_040_000;

/// One settled turn in the ledger, as the proxy records it.
#[allow(clippy::too_many_arguments)]
async fn record_campaign_turn(
    db: &ah_local_db::Database,
    org_id: &str,
    campaign: &str,
    session_id: &str,
    request_id: &str,
    model: &str,
    usage: ah_domain_types::spend::SpendTurnUsage,
    cost_microdollars: u64,
) -> anyhow::Result<()> {
    ah_local_db::SpendLedgerStore::new(db.pool())
        .record_turn(&ah_local_db::SpendTurn {
            scopes: ah_local_db::SpendTurnScopes {
                org_id: org_id.to_string(),
                team_id: None,
                campaign_id: Some(campaign.to_string()),
                session_id: session_id.to_string(),
                role: "implementation".to_string(),
            },
            request_id: request_id.to_string(),
            provider: "anthropic".to_string(),
            model: model.to_string(),
            credential_account: None,
            usage,
            cost_microdollars: Some(cost_microdollars),
            recorded_at_ms: chrono::Utc::now().timestamp_millis(),
        })
        .await?;
    Ok(())
}

async fn solo_paused_campaign(temp: &Path) -> anyhow::Result<SoloPausedCampaign> {
    let server = start_server_with_key(temp, Some(SOLO_OPERATOR_KEY)).await?;
    let db_path = temp.join("rest.sqlite");
    install_org_caps(&db_path, json!({ "spend": { "per_campaign_usd": 10 } })).await?;

    let workspace = temp.join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let client = RestClient::from_url(
        &server.base_url,
        AuthConfig::with_api_key(SOLO_OPERATOR_KEY),
    )?;
    let created: CreateTaskResponse = client.create_task(&task_request(&workspace, None)).await?;
    let task_id = created.task_id.clone();
    let session_id = created
        .session_ids
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("the task has a session: {created:?}"))?;

    // The proxy settled a $10.04 turn of the campaign, and its recorder
    // wrote the trip; the server pauses the session.
    let org_id = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let db = open_server_db(&db_path).await?;
    record_campaign_turn(
        &db,
        &org_id,
        &task_id,
        &session_id,
        "turn-1",
        "claude-sonnet-4-5",
        ah_domain_types::spend::SpendTurnUsage {
            uncached_input: 1_000,
            output: 1_000,
            ..Default::default()
        },
        SOLO_SPENT,
    )
    .await?;
    server
        .session_store
        .add_session_event(
            &session_id,
            SessionEvent::BudgetCircuitBreakerTripped(
                ah_rest_api_contract::SessionBudgetCircuitBreakerTrippedEvent::new(
                    "campaign",
                    "per_campaign",
                    "usd",
                    SOLO_CAP,
                    SOLO_SPENT,
                    100,
                    u64::try_from(chrono::Utc::now().timestamp_millis())?,
                ),
            ),
        )
        .await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while server.session_status(&session_id).await != "paused_by_budget" {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "session {session_id} was not paused by budget"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(SoloPausedCampaign {
        server,
        db,
        db_path,
        org_id,
        task_id,
        session_id,
    })
}

/// The approval transaction recomputes the effective ceiling as
/// `base_policy_ceiling + sum(active_overrides)`
/// (`specs/Spend-Circuit-Breakers.md` § "Authority Check and Audit Trail",
/// step 3) from the policy as it stands at the approval, not from the ceiling
/// the trip recorded. The campaign trips its $10.00 `per_campaign_usd` cap at
/// $10.04, and the operator then tightens the cap to $5.00. A +$1.00 top-up
/// leaves a $6.00 ceiling below the spend, so it is refused and writes
/// nothing; a +$6.00 top-up makes the ceiling $11.00 ($5.00 + $6.00), which
/// is the ceiling the gates weigh (`GET /tasks/{id}/budget`). Against the
/// trip's recorded $10.00, the +$1.00 would have been approved and the
/// +$6.00 would have reported $16.00.
#[tokio::test]
async fn test_an_approval_raises_the_ceiling_the_policy_holds_now() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let SoloPausedCampaign {
        server,
        db,
        db_path,
        task_id,
        session_id,
        ..
    } = solo_paused_campaign(temp.path()).await?;
    let http = operator_client()?;

    // The operator tightens the campaign default since the trip.
    install_org_caps(&db_path, json!({ "spend": { "per_campaign_usd": 5 } })).await?;

    // +$1.00 on the $5.00 now in force is $6.00, below the $10.04 spent.
    let (status, body) = approve_session(
        &http,
        &server,
        &session_id,
        json!({ "unit": "usd", "mode": "add", "amount": 1_000_000 }),
    )
    .await?;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"], "spend_top_up_invalid", "{body}");
    assert!(
        body["detail"].as_str().unwrap_or_default().contains("$6.00"),
        "the refusal names the recomputed ceiling: {body}"
    );
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM spend_budget_overrides")
        .fetch_one(db.pool())
        .await?;
    assert_eq!(rows, 0, "a refused approval writes no audit row");
    assert_eq!(server.session_status(&session_id).await, "paused_by_budget");

    // +$6.00 makes it $11.00: approved, and the session resumes.
    let (status, body) = approve_session(
        &http,
        &server,
        &session_id,
        json!({ "unit": "usd", "mode": "add", "amount": 6_000_000 }),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["newLimit"], 11_000_000, "{body}");
    assert_eq!(body["spent"], SOLO_SPENT, "{body}");
    assert_ne!(server.session_status(&session_id).await, "paused_by_budget");

    // The gates weigh the same ceiling: the campaign's per_campaign row of
    // the budget report is $11.00.
    let report = read_budget(&http, &server, &server.manager_token(&task_id), &task_id).await?;
    let campaign = report["scopes"]
        .as_array()
        .and_then(|scopes| {
            scopes.iter().find(|scope| {
                scope["scope"] == "campaign"
                    && scope["window"] == "per_campaign"
                    && scope["unit"] == "usd"
            })
        })
        .cloned()
        .unwrap_or_else(|| panic!("the report has the campaign's usd row: {report}"));
    assert_eq!(campaign["limit"].as_f64(), Some(11.0), "{campaign}");

    stop(server).await;
    Ok(())
}

/// The budget item carries what consumed the tripped window, from the spend
/// ledger: its tokens by category (the three cache-write lifetimes summed),
/// its cost, and the sessions and models that spent most of it, by cost for
/// a USD cap. A turn of another campaign is not in the window.
#[tokio::test]
async fn test_the_budget_item_breaks_down_the_tripped_window() -> anyhow::Result<()> {
    use ah_domain_types::spend::SpendTurnUsage;
    let temp = tempfile::tempdir()?;
    let SoloPausedCampaign {
        server,
        db,
        org_id,
        task_id,
        session_id,
        ..
    } = solo_paused_campaign(temp.path()).await?;
    // A sibling branch of the campaign spent less, on another model, with
    // cache writes of two lifetimes and cache reads.
    record_campaign_turn(
        &db,
        &org_id,
        &task_id,
        "sibling-branch",
        "turn-1",
        "claude-haiku-4-5",
        SpendTurnUsage {
            uncached_input: 10,
            cache_read: 5_000,
            cache_write_5m: 300,
            cache_write_1h: 200,
            output: 40,
            ..Default::default()
        },
        250_000,
    )
    .await?;
    // Another campaign's turn: not in this window.
    record_campaign_turn(
        &db,
        &org_id,
        "another-campaign",
        "elsewhere",
        "turn-1",
        "claude-opus-4-5",
        SpendTurnUsage {
            uncached_input: 99_999,
            ..Default::default()
        },
        99_000_000,
    )
    .await?;

    server.cache_warmth.settled().await;
    let inbox: Value =
        operator_client()?.get(server.api_url("/inbox")).send().await?.json().await?;
    let item = inbox["items"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["kind"] == "budget_approval_required"))
        .cloned()
        .unwrap_or_else(|| panic!("the paused campaign is an item: {inbox}"));
    let spend = &item["budget"]["spend"];
    assert_eq!(
        spend["tokens"],
        json!({ "uncachedInput": 1_010, "cacheRead": 5_000, "cacheWrite": 500, "output": 1_040 }),
        "{item}"
    );
    assert_eq!(spend["costMicrodollars"], SOLO_SPENT + 250_000, "{item}");
    assert_eq!(spend["unpricedTurns"], 0, "{item}");
    assert_eq!(
        spend["topSessions"],
        json!([
            { "id": session_id, "tokens": 2_000, "costMicrodollars": SOLO_SPENT },
            { "id": "sibling-branch", "tokens": 5_550, "costMicrodollars": 250_000 }
        ]),
        "a USD cap ranks by cost: {item}"
    );
    assert_eq!(spend["topModels"][0]["id"], "claude-sonnet-4-5", "{item}");
    assert_eq!(
        spend["topModels"].as_array().map(Vec::len),
        Some(2),
        "{item}"
    );

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// M5 round D: explicit ancestor top-ups (`specs/Spend-Circuit-Breakers.md`
// § "CLI: `ah session resume <id> --approve-budget <delta>`" and § "Authority
// Check and Audit Trail", round D). The operator decided on 2026-11-17 that
// nothing is topped up automatically: when raising the tripped ceiling alone
// would leave an ancestor ceiling (campaign, role, department, org) tripping
// again, the approval is refused unless each such level gets its own amount.
//
// Mocks: none. The server, its SQLite database, its policy layers and its
// spend ledger are the production ones; the policy is the organization
// database layer and the spend is a settled turn in the ledger, each written
// as its production writer writes it (see the M4 note above).
// ---------------------------------------------------------------------------

/// The session's own `per_branch_usd` cap: $10.00. It trips.
const BRANCH_CAP_USD: f64 = 10.0;
/// The campaign's `per_campaign_usd` cap: $8.00, which the same spend
/// exceeds by $2.04.
const CAMPAIGN_CAP_USD: f64 = 8.0;
/// The organization's `monthly_usd` cap: $10.00, exceeded by $0.04.
const ORG_MONTHLY_CAP_USD: f64 = 10.0;
/// What the session spent: $10.04 (the campaign's and the month's spend too).
const BRANCH_SPENT: u64 = 10_040_000;
/// The campaign's minimum: $10.04 spent needs a ceiling above $10.04, which
/// is $2.040001 over its $8.00.
const CAMPAIGN_MINIMUM: u64 = 2_040_001;
/// The organization's minimum over its $10.00.
const ORG_MINIMUM: u64 = 40_001;

/// The three caps in one `[spend]` section of the organization layer.
fn ancestor_caps() -> Value {
    json!({
        "per_branch_usd": BRANCH_CAP_USD,
        "per_campaign_usd": CAMPAIGN_CAP_USD,
        "monthly_usd": ORG_MONTHLY_CAP_USD,
    })
}

/// Wait (bounded) until `session_id`'s timeline is `paused_by_budget`. The
/// server of these tests requires an API key, so its REST status is read
/// with the caller's client where a test needs it.
async fn wait_timeline_paused(server: &RunningServer, session_id: &str) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while server.session_status(session_id).await != "paused_by_budget" {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "session {session_id} was not paused by budget: its timeline says {}",
            server.session_status(session_id).await
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

/// A session whose `$10.00` `per_branch_usd` cap tripped at `$10.04`, while
/// the campaign ($8.00) and the organization's month ($10.00) stand below the
/// same spend: the server, its database, the task and the session, paused by
/// budget on its branch ceiling. `document` is the organization layer
/// (`[spend]`, and `[org]` when the workspace has one).
async fn paused_on_branch(
    temp: &Path,
    document: Value,
    api_keys: Option<HashMap<String, String>>,
) -> anyhow::Result<SoloPausedCampaign> {
    paused_on(
        temp,
        document,
        api_keys,
        ("branch", "per_branch", 10_000_000),
    )
    .await
}

/// A session that spent `$10.04` in one turn and whose `(scope, window,
/// limit)` USD ceiling tripped on it: the server, its database, the task and
/// the session, paused by budget on that ceiling. `document` is the
/// organization layer, as for [`paused_on_branch`].
async fn paused_on(
    temp: &Path,
    document: Value,
    api_keys: Option<HashMap<String, String>>,
    (scope, window, limit): (&str, &str, u64),
) -> anyhow::Result<SoloPausedCampaign> {
    let server = start_server_with_keys(temp, Some(SOLO_OPERATOR_KEY), api_keys).await?;
    let db_path = temp.join("rest.sqlite");
    install_org_caps(&db_path, document).await?;

    let workspace = temp.join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let client = RestClient::from_url(
        &server.base_url,
        AuthConfig::with_api_key(SOLO_OPERATOR_KEY),
    )?;
    let created: CreateTaskResponse = client.create_task(&task_request(&workspace, None)).await?;
    let task_id = created.task_id.clone();
    let session_id = created
        .session_ids
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("the task has a session: {created:?}"))?;

    let org_id = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let db = open_server_db(&db_path).await?;
    record_campaign_turn(
        &db,
        &org_id,
        &task_id,
        &session_id,
        "turn-1",
        "claude-sonnet-4-5",
        ah_domain_types::spend::SpendTurnUsage {
            uncached_input: 1_000,
            output: 1_000,
            ..Default::default()
        },
        BRANCH_SPENT,
    )
    .await?;
    server
        .session_store
        .add_session_event(
            &session_id,
            SessionEvent::BudgetCircuitBreakerTripped(
                ah_rest_api_contract::SessionBudgetCircuitBreakerTrippedEvent::new(
                    scope,
                    window,
                    "usd",
                    limit,
                    BRANCH_SPENT,
                    100,
                    u64::try_from(chrono::Utc::now().timestamp_millis())?,
                ),
            ),
        )
        .await?;
    wait_timeline_paused(&server, &session_id).await?;
    Ok(SoloPausedCampaign {
        server,
        db,
        db_path,
        org_id,
        task_id,
        session_id,
    })
}

/// The `spend_budget_overrides` rows: `(scope kind, delta microdollars,
/// approval id)`, by scope kind.
async fn override_rows(
    db: &ah_local_db::Database,
) -> anyhow::Result<Vec<(String, Option<i64>, Option<String>)>> {
    Ok(sqlx::query_as(
        "SELECT scope_kind, delta_microdollars, approval_id FROM spend_budget_overrides \
         ORDER BY scope_kind",
    )
    .fetch_all(db.pool())
    .await?)
}

/// Round D Verification `test_an_approval_that_leaves_ancestors_tripping_names_their_gaps`:
/// the tripped ceiling is the session's own (`per_branch`), and the
/// campaign's and the organization's would trip again. Approving +$5.00 on
/// the branch alone is refused with `409 spend_ancestor_top_up_required`,
/// naming each level with its minimum, in the body and in the detail; an
/// insufficient top-up of one level is refused the same way; a top-up of a
/// level the session has no ceiling at, or in a unit that would not trip
/// again, is `422 spend_top_up_not_required`. Every refusal writes nothing
/// and leaves the session paused.
#[tokio::test]
async fn test_an_approval_that_leaves_ancestors_tripping_names_their_gaps() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let SoloPausedCampaign {
        server,
        db,
        session_id,
        ..
    } = paused_on_branch(temp.path(), json!({ "spend": ancestor_caps() }), None).await?;
    let http = operator_client()?;

    let (status, body) = approve_session(
        &http,
        &server,
        &session_id,
        json!({ "unit": "usd", "mode": "add", "amount": 5_000_000 }),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "spend_ancestor_top_up_required", "{body}");
    // In the order the policy resolves its caps: the organization's, then
    // the campaign's.
    assert_eq!(
        body["topUpGaps"],
        json!([
            { "level": "org", "unit": "usd", "minimum": ORG_MINIMUM },
            { "level": "campaign", "unit": "usd", "minimum": CAMPAIGN_MINIMUM }
        ]),
        "{body}"
    );
    let detail = body["detail"].as_str().unwrap_or_default();
    for needed in [
        "campaign needs at least +$2.05",
        "org needs at least +$0.05",
        "--top-up org=+$0.05 --top-up campaign=+$2.05",
    ] {
        assert!(detail.contains(needed), "{needed:?} in {detail}");
    }

    // Enough for the organization, a microdollar short for the campaign.
    let (status, body) = approve_session(
        &http,
        &server,
        &session_id,
        json!({ "unit": "usd", "mode": "add", "amount": 5_000_000, "topUps": [
            { "level": "org", "unit": "usd", "amount": ORG_MINIMUM },
            { "level": "campaign", "unit": "usd", "amount": CAMPAIGN_MINIMUM - 1 }
        ] }),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body["topUpGaps"].as_array().map(Vec::len),
        Some(2),
        "{body}"
    );

    // A level with no ceiling over the session, and a unit with no ceiling
    // that would trip again.
    for (top_up, says) in [
        (
            json!({ "level": "department", "unit": "usd", "amount": 1_000_000 }),
            "no usd ceiling at the department level",
        ),
        (
            json!({ "level": "org", "unit": "tokens", "amount": 1_000 }),
            "no tokens ceiling at the org level",
        ),
    ] {
        let (status, body) = approve_session(
            &http,
            &server,
            &session_id,
            json!({ "unit": "usd", "mode": "add", "amount": 5_000_000, "topUps": [
                { "level": "org", "unit": "usd", "amount": ORG_MINIMUM },
                { "level": "campaign", "unit": "usd", "amount": CAMPAIGN_MINIMUM },
                top_up
            ] }),
        )
        .await?;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["error"], "spend_top_up_not_required", "{body}");
        assert!(
            body["detail"].as_str().unwrap_or_default().contains(says),
            "{says:?}: {body}"
        );
    }

    assert!(
        override_rows(&db).await?.is_empty(),
        "a refused approval writes no audit row"
    );
    assert_eq!(server.session_status(&session_id).await, "paused_by_budget");
    let session: Value = http
        .get(server.api_url(&format!("/sessions/{session_id}")))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(session["status"], "paused_by_budget", "{session}");

    stop(server).await;
    Ok(())
}

/// Round D Verification `test_explicit_ancestor_top_ups_resume_the_session`:
/// with an explicit top-up of each level at least its minimum, the approval
/// resumes the session, writes one `spend_budget_overrides` row per raised
/// level (the branch, the campaign, the organization), all of one approval,
/// and the ceilings the gates weigh are raised: the campaign's to $10.05 and
/// the organization's month to $10.05 (`GET /tasks/{id}/budget`).
#[tokio::test]
async fn test_explicit_ancestor_top_ups_resume_the_session() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let SoloPausedCampaign {
        server,
        db,
        task_id,
        session_id,
        ..
    } = paused_on_branch(temp.path(), json!({ "spend": ancestor_caps() }), None).await?;
    let http = operator_client()?;

    let (status, body) = approve_session(
        &http,
        &server,
        &session_id,
        json!({ "unit": "usd", "mode": "add", "amount": 5_000_000, "reason": "one more round",
                "topUps": [
                    { "level": "campaign", "unit": "usd", "amount": 2_050_000 },
                    { "level": "org", "unit": "usd", "amount": 50_000 }
                ] }),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["newLimit"], 15_000_000, "{body}");
    let ancestors = body["ancestors"].as_array().cloned().unwrap_or_default();
    let raised: Vec<(Value, Value, Value)> = ancestors
        .iter()
        .map(|ancestor| {
            (
                ancestor["scope"].clone(),
                ancestor["window"].clone(),
                ancestor["newLimit"].clone(),
            )
        })
        .collect();
    assert_eq!(
        raised,
        vec![
            (json!("org"), json!("monthly"), json!(10_050_000)),
            (json!("campaign"), json!("per_campaign"), json!(10_050_000)),
        ],
        "{body}"
    );
    assert_ne!(server.session_status(&session_id).await, "paused_by_budget");
    assert_eq!(
        body["resumed"][0]["sessionId"],
        session_id.as_str(),
        "{body}"
    );

    let rows = override_rows(&db).await?;
    let override_id = body["overrideId"].as_str().unwrap_or_default().to_string();
    assert_eq!(
        rows,
        vec![
            (
                "branch".to_string(),
                Some(5_000_000),
                Some(override_id.clone())
            ),
            (
                "campaign".to_string(),
                Some(2_050_000),
                Some(override_id.clone())
            ),
            ("org".to_string(), Some(50_000), Some(override_id.clone())),
        ],
        "one row per raised level, all of one approval"
    );

    let report = read_budget(&http, &server, &server.manager_token(&task_id), &task_id).await?;
    let limit_of = |scope: &str, window: &str| {
        report["scopes"].as_array().and_then(|scopes| {
            scopes
                .iter()
                .find(|row| {
                    row["scope"] == scope && row["window"] == window && row["unit"] == "usd"
                })
                .and_then(|row| row["limit"].as_f64())
        })
    };
    assert_eq!(
        limit_of("campaign", "per_campaign"),
        Some(10.05),
        "{report}"
    );
    assert_eq!(limit_of("org", "monthly"), Some(10.05), "{report}");

    stop(server).await;
    Ok(())
}

/// The account of the product owner of [`max_not_sum_org`].
const ENVELOPE_OWNER_ACCOUNT: &str = "66666666-6666-4666-8666-666666666666";
/// Her per-user API key.
const ENVELOPE_OWNER_KEY: &str = "m5d-maria-key";

/// An organization whose product owner, maria, holds `spend.approve` with a
/// $500 monthly envelope, with the three caps of [`ancestor_caps`].
fn max_not_sum_org() -> Value {
    json!({
        "org": {
            "roles": [{ "id": "product-owner", "grants": ["spend.approve", "task.create"] }],
            "people": [
                { "id": "maria", "roles": ["product-owner"], "ah-user-ids": [ENVELOPE_OWNER_ACCOUNT] }
            ],
            "escalation": { "spend.approve": ["product-owner"] },
            "spend": { "product-owner": { "monthly-usd": 500 } }
        },
        "spend": ancestor_caps(),
    })
}

/// Round D Verification `test_an_approval_charges_the_envelope_its_largest_top_up`:
/// one approval charges the approver's monthly envelope the largest single
/// top-up among the levels it raises, the tripped one included, not their
/// sum. Maria's envelope is $500. She approves +$250 on the branch with
/// +$300 on the campaign and +$5 on the organization: the sum ($555) would
/// exceed it, the largest ($300) does not, so the approval is recorded, and
/// her envelope's use this month is $300. The largest is an ancestor's, so a
/// charge of the tripped top-up alone ($250) fails too (the ledger-level test
/// `an_approval_raises_each_ancestor_ceiling_with_its_own_top_up` of
/// `ah-spend-gate` covers the refusal of a charge over what is left).
#[tokio::test]
async fn test_an_approval_charges_the_envelope_its_largest_top_up() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let SoloPausedCampaign {
        server,
        db,
        org_id,
        session_id,
        ..
    } = paused_on_branch(
        temp.path(),
        max_not_sum_org(),
        Some(HashMap::from([(
            ENVELOPE_OWNER_KEY.to_string(),
            ENVELOPE_OWNER_ACCOUNT.to_string(),
        )])),
    )
    .await?;
    let maria = {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::AUTHORIZATION,
            format!("ApiKey {ENVELOPE_OWNER_KEY}").parse()?,
        );
        Client::builder().default_headers(headers).no_proxy().build()?
    };

    let (status, body) = approve_session(
        &maria,
        &server,
        &session_id,
        json!({ "unit": "usd", "mode": "add", "amount": 250_000_000, "topUps": [
            { "level": "campaign", "unit": "usd", "amount": 300_000_000 },
            { "level": "org", "unit": "usd", "amount": 5_000_000 }
        ] }),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "the largest top-up fits the envelope: {body}"
    );
    assert_eq!(body["approvedBy"], "maria", "{body}");
    let month_start = ah_domain_types::spend::SpendWindowKind::Monthly
        .window_start_ms(chrono::Utc::now().timestamp_millis());
    let used = ah_local_db::SpendLedgerStore::new(db.pool())
        .approved_usd_microdollars_since(&org_id, "maria", month_start)
        .await?;
    assert_eq!(
        used, 300_000_000,
        "the envelope is charged the largest top-up (the campaign's), not $555 nor the \
         tripped $250"
    );
    assert_eq!(override_rows(&db).await?.len(), 3);
    assert_ne!(server.session_status(&session_id).await, "paused_by_budget");

    stop(server).await;
    Ok(())
}

/// An organization whose product owner, maria, holds `spend.approve` with a
/// $500 monthly envelope and is its only approver, with the campaign's
/// `$10.00` `per_campaign_usd` cap alone.
fn retrip_org() -> Value {
    json!({
        "org": {
            "roles": [{ "id": "product-owner", "grants": ["spend.approve", "task.create"] }],
            "people": [
                { "id": "maria", "roles": ["product-owner"], "ah-user-ids": [ENVELOPE_OWNER_ACCOUNT] }
            ],
            "escalation": { "spend.approve": ["product-owner"] },
            "spend": { "product-owner": { "monthly-usd": 500 } }
        },
        "spend": { "per_campaign_usd": 10 },
    })
}

/// Round E Verification `test_a_re_trip_after_an_approval_pauses_the_session_again`
/// (`specs/Spend-Circuit-Breakers.md` § "`SessionStatus::PausedByBudget`":
/// the server pauses the session unless a later approval or resume released
/// the trip; § "Smart Inbox Escalation & Notification Routing" item 2: a
/// re-trip after an approval pages again). The campaign trips its $10.00 cap
/// and maria, its approver, is paged. She approves +$5.00 and the session
/// resumes. It spends $5.00 more, and its recorder writes the trip of the
/// raised $15.00 ceiling at the resume's own millisecond (or the next one,
/// if the approval's audit row holds that millisecond): the same second as
/// the resume, and a tie that only the store's order breaks. The session is
/// `paused_by_budget` again, on the session row and in its timeline, and
/// maria is paged again, for the raised ceiling. While the
/// trip and the approval carried whole seconds, the re-trip sorted before
/// the resume, which released it, and the session stayed `running`.
#[tokio::test]
async fn test_a_re_trip_after_an_approval_pauses_the_session_again() -> anyhow::Result<()> {
    re_trip_after_an_approval(TripUnit::Milliseconds).await
}

/// The re-trip of [`test_a_re_trip_after_an_approval_pauses_the_session_again`]
/// recorded by a recorder older than round E, whose trip `timestamp` is whole
/// seconds (`tripped_at_ms / 1000`) while the server dates the approval and
/// the resume in milliseconds: the history orders the trip by its own
/// `tripped_at_ms` (`specs/Spend-Circuit-Breakers.md`
/// § "`SessionStatus::PausedByBudget`", round E), so it still follows the
/// resume and pauses the session.
#[tokio::test]
async fn test_a_seconds_era_re_trip_after_an_approval_pauses_the_session_again()
-> anyhow::Result<()> {
    re_trip_after_an_approval(TripUnit::LegacySeconds).await
}

/// The unit a re-trip's `timestamp` is recorded in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TripUnit {
    /// Round E on: the trip's `tripped_at_ms`.
    Milliseconds,
    /// Before round E: `tripped_at_ms / 1000`.
    LegacySeconds,
}

async fn re_trip_after_an_approval(unit: TripUnit) -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let SoloPausedCampaign {
        server,
        db,
        db_path,
        org_id,
        task_id,
        session_id,
    } = paused_on(
        temp.path(),
        retrip_org(),
        Some(HashMap::from([(
            ENVELOPE_OWNER_KEY.to_string(),
            ENVELOPE_OWNER_ACCOUNT.to_string(),
        )])),
        ("campaign", "per_campaign", 10_000_000),
    )
    .await?;
    let maria = {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::AUTHORIZATION,
            format!("ApiKey {ENVELOPE_OWNER_KEY}").parse()?,
        );
        Client::builder().default_headers(headers).no_proxy().build()?
    };
    let row_status = |client: Client| {
        let url = server.api_url(&format!("/sessions/{session_id}"));
        async move {
            let session: Value = client.get(url).send().await?.json().await?;
            anyhow::Ok(session["status"].as_str().unwrap_or_default().to_string())
        }
    };
    let pages_after = |count: usize| {
        let db_path = db_path.clone();
        async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
            loop {
                let pages = budget_pages(&db_path, ENVELOPE_OWNER_ACCOUNT).await?;
                if pages.len() >= count || tokio::time::Instant::now() >= deadline {
                    return anyhow::Ok(pages);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    };
    assert_eq!(row_status(maria.clone()).await?, "paused_by_budget");
    assert_eq!(pages_after(1).await?.len(), 1, "the first trip pages maria");

    let (status, body) = approve_session(
        &maria,
        &server,
        &session_id,
        json!({ "unit": "usd", "mode": "add", "amount": 5_000_000 }),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["newLimit"], 15_000_000, "{body}");
    assert_eq!(server.session_status(&session_id).await, "running");
    assert_eq!(row_status(maria.clone()).await?, "running");

    // The approval and its resume, as the server stored them.
    let events = server.session_store.get_session_events(&session_id).await?;
    let approved_at = events
        .iter()
        .find_map(|event| match event {
            SessionEvent::BudgetOverrideApproved(approved) => Some(approved.timestamp),
            _ => None,
        })
        .expect("the approval is in the timeline");
    let resumed_at = events
        .iter()
        .rev()
        .find_map(|event| match event {
            SessionEvent::SessionResumed(resumed) => Some(resumed.timestamp),
            _ => None,
        })
        .expect("the resume is in the timeline");
    assert!(
        approved_at > 10_000_000_000 && approved_at <= resumed_at,
        "the approval is dated in milliseconds, at or before its resume: {approved_at} vs \
         {resumed_at}"
    );
    let override_at: i64 = sqlx::query_scalar(
        "SELECT MAX(created_at_ms) FROM spend_budget_overrides WHERE scope_kind = 'campaign'",
    )
    .fetch_one(db.pool())
    .await?;
    // A trip at or before the audit row's time was decided against the old
    // ceiling (round B), so the re-trip is dated after it.
    let retrip_at = resumed_at.max(u64::try_from(override_at)? + 1);

    record_campaign_turn(
        &db,
        &org_id,
        &task_id,
        &session_id,
        "turn-2",
        "claude-sonnet-4-5",
        ah_domain_types::spend::SpendTurnUsage {
            uncached_input: 1_000,
            output: 1_000,
            ..Default::default()
        },
        5_000_000,
    )
    .await?;
    let mut retrip = ah_rest_api_contract::SessionBudgetCircuitBreakerTrippedEvent::new(
        "campaign",
        "per_campaign",
        "usd",
        15_000_000,
        BRANCH_SPENT + 5_000_000,
        100,
        retrip_at,
    );
    if unit == TripUnit::LegacySeconds {
        retrip.timestamp = retrip_at / 1_000;
    }
    let retrip_timestamp = retrip.timestamp;
    server
        .session_store
        .add_session_event(
            &session_id,
            SessionEvent::BudgetCircuitBreakerTripped(retrip),
        )
        .await?;
    wait_timeline_paused(&server, &session_id).await?;
    assert_eq!(row_status(maria.clone()).await?, "paused_by_budget");

    let pages = pages_after(2).await?;
    assert_eq!(pages.len(), 2, "the re-trip pages maria again: {pages:#?}");
    assert!(
        pages
            .iter()
            .any(|page| page.payload.extras["pause"]["limitValue"] == 15_000_000),
        "the second page is the raised ceiling's: {pages:#?}"
    );
    let stored_retrip = server
        .session_store
        .get_session_events(&session_id)
        .await?
        .iter()
        .rev()
        .find_map(|event| match event {
            SessionEvent::BudgetCircuitBreakerTripped(trip) => Some(trip.timestamp),
            _ => None,
        });
    assert_eq!(
        stored_retrip,
        Some(retrip_timestamp),
        "the re-trip is stored as recorded ({unit:?})"
    );
    if unit == TripUnit::Milliseconds {
        assert_eq!(
            retrip_timestamp, retrip_at,
            "a trip is dated at its millisecond trip time"
        );
    }

    stop(server).await;
    Ok(())
}

/// The `spend_budget_overrides` rows: `(scope kind, window kind, delta
/// microdollars, approval id)`, by scope and window kind.
async fn override_windows(
    db: &ah_local_db::Database,
) -> anyhow::Result<Vec<(String, String, Option<i64>, Option<String>)>> {
    Ok(sqlx::query_as(
        "SELECT scope_kind, window_kind, delta_microdollars, approval_id \
         FROM spend_budget_overrides ORDER BY scope_kind, window_kind",
    )
    .fetch_all(db.pool())
    .await?)
}

/// The USD ceiling `GET /tasks/{id}/budget` reports for `scope` and
/// `window`, in dollars.
async fn usd_limit_of(
    http: &Client,
    server: &RunningServer,
    task_id: &str,
    scope: &str,
    window: &str,
) -> anyhow::Result<Option<f64>> {
    let report = read_budget(http, server, &server.manager_token(task_id), task_id).await?;
    Ok(report["scopes"].as_array().and_then(|scopes| {
        scopes
            .iter()
            .find(|row| row["scope"] == scope && row["window"] == window && row["unit"] == "usd")
            .and_then(|row| row["limit"].as_f64())
    }))
}

/// Assert that `session_id` is still paused by budget, by its timeline and
/// by REST, and that no audit row was written.
async fn assert_refused_and_paused(
    http: &Client,
    server: &RunningServer,
    db: &ah_local_db::Database,
    session_id: &str,
) -> anyhow::Result<()> {
    assert!(
        override_windows(db).await?.is_empty(),
        "a refused approval writes no audit row"
    );
    assert_eq!(server.session_status(session_id).await, "paused_by_budget");
    let session: Value = http
        .get(server.api_url(&format!("/sessions/{session_id}")))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(session["status"], "paused_by_budget", "{session}");
    Ok(())
}

/// Round D2 Verification `test_a_narrower_ceiling_that_would_trip_again_needs_a_top_up`
/// (the operator's answer 1 of 2026-11-18): a ceiling that is not an
/// ancestor of the tripped one gets the same rule. The campaign's $10.00
/// `per_campaign_usd` cap tripped at $10.04, and the session's own $10.00
/// `per_branch_usd` cap, a narrower level, stands at the same spend. A
/// +$5.00 approval of the campaign alone is refused with
/// `409 spend_ancestor_top_up_required`, naming the branch level and its
/// minimum, writes nothing and leaves the session paused; with
/// `--top-up branch=+$0.05` the approval raises both and resumes it.
#[tokio::test]
async fn test_a_narrower_ceiling_that_would_trip_again_needs_a_top_up() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let SoloPausedCampaign {
        server,
        db,
        session_id,
        ..
    } = paused_on(
        temp.path(),
        json!({ "spend": { "per_branch_usd": 10, "per_campaign_usd": 10 } }),
        None,
        ("campaign", "per_campaign", 10_000_000),
    )
    .await?;
    let http = operator_client()?;

    let (status, body) = approve_session(
        &http,
        &server,
        &session_id,
        json!({ "unit": "usd", "mode": "add", "amount": 5_000_000 }),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "spend_ancestor_top_up_required", "{body}");
    assert_eq!(
        body["topUpGaps"],
        json!([{ "level": "branch", "unit": "usd", "minimum": 40_001 }]),
        "{body}"
    );
    let detail = body["detail"].as_str().unwrap_or_default();
    for needed in ["branch needs at least +$0.05", "--top-up branch=+$0.05"] {
        assert!(detail.contains(needed), "{needed:?} in {detail}");
    }
    assert_refused_and_paused(&http, &server, &db, &session_id).await?;

    let (status, body) = approve_session(
        &http,
        &server,
        &session_id,
        json!({ "unit": "usd", "mode": "add", "amount": 5_000_000, "topUps": [
            { "level": "branch", "unit": "usd", "amount": 50_000 }
        ] }),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (
            &body["ancestors"][0]["level"],
            &body["ancestors"][0]["scope"],
            &body["ancestors"][0]["window"],
            &body["ancestors"][0]["newLimit"]
        ),
        (
            &json!("branch"),
            &json!("branch"),
            &json!("per_branch"),
            &json!(10_050_000)
        ),
        "{body}"
    );
    assert_ne!(server.session_status(&session_id).await, "paused_by_budget");
    let override_id = body["overrideId"].as_str().unwrap_or_default().to_string();
    assert_eq!(
        override_windows(&db).await?,
        vec![
            (
                "branch".to_string(),
                "per_branch".to_string(),
                Some(50_000),
                Some(override_id.clone())
            ),
            (
                "campaign".to_string(),
                "per_campaign".to_string(),
                Some(5_000_000),
                Some(override_id.clone())
            ),
        ]
    );
    stop(server).await;
    Ok(())
}

/// Round D2 Verification `test_another_window_of_the_tripped_level_needs_a_top_up`
/// (answer 1): another window of the tripped level gets the same rule, and
/// is named by the level. The organization's $10.00 `daily_usd` cap tripped
/// at $10.04, and its $10.00 `monthly_usd` cap stands at the same spend. A
/// +$5.00 approval of the day alone is refused naming `org` and the month's
/// minimum, and writes nothing. A top-up of a level with no ceiling (the
/// campaign) is still `422 spend_top_up_not_required`.
#[tokio::test]
async fn test_another_window_of_the_tripped_level_needs_a_top_up() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let SoloPausedCampaign {
        server,
        db,
        session_id,
        ..
    } = paused_on(
        temp.path(),
        json!({ "spend": { "daily_usd": 10, "monthly_usd": 10 } }),
        None,
        ("org", "daily", 10_000_000),
    )
    .await?;
    let http = operator_client()?;

    let (status, body) = approve_session(
        &http,
        &server,
        &session_id,
        json!({ "unit": "usd", "mode": "add", "amount": 5_000_000 }),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "spend_ancestor_top_up_required", "{body}");
    assert_eq!(
        body["topUpGaps"],
        json!([{ "level": "org", "unit": "usd", "minimum": 40_001 }]),
        "{body}"
    );
    let detail = body["detail"].as_str().unwrap_or_default();
    for needed in ["org needs at least +$0.05", "--top-up org=+$0.05"] {
        assert!(detail.contains(needed), "{needed:?} in {detail}");
    }

    let (status, body) = approve_session(
        &http,
        &server,
        &session_id,
        json!({ "unit": "usd", "mode": "add", "amount": 5_000_000, "topUps": [
            { "level": "org", "unit": "usd", "amount": 40_001 },
            { "level": "campaign", "unit": "usd", "amount": 1_000_000 }
        ] }),
    )
    .await?;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"], "spend_top_up_not_required", "{body}");
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("no usd ceiling at the campaign level"),
        "{body}"
    );
    assert_refused_and_paused(&http, &server, &db, &session_id).await?;

    stop(server).await;
    Ok(())
}

/// The organization's caps of [`test_one_level_amount_raises_each_window_that_would_trip_again`]:
/// $10.00 a day (the tripped one), $9.00 a week and $8.00 a month, all
/// below the $10.04 spent. The week needs at least $1.040001 and the month
/// $2.040001.
fn three_org_windows() -> Value {
    json!({ "spend": { "daily_usd": 10, "weekly_usd": 9, "monthly_usd": 8 } })
}

/// Round D2 Verification `test_one_level_amount_raises_each_window_that_would_trip_again`
/// (the operator's answer 2 of 2026-11-18): one amount per level. The
/// organization's day tripped; its week and month would trip again. The
/// refusal names one `org` gap, the month's (the largest). `+$1.05` covers
/// the week but not the month and is refused naming the month's gap; an
/// absolute `org=$10.04` is not above the spend and is
/// `422 spend_top_up_invalid` (round G1: until the operator's answer M5-1 (b)
/// of 2026-11-24 this step sent `org=$20`, which round D2 refused because two
/// windows would trip again; that is now each window's new ceiling, covered by
/// `test_an_absolute_top_up_sets_each_window_that_would_trip_again`).
/// `org=+$2.05` raises the week and the month
/// by $2.05 each, one audit row per window, all of one approval, and resumes
/// the session.
#[tokio::test]
async fn test_one_level_amount_raises_each_window_that_would_trip_again() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let SoloPausedCampaign {
        server,
        db,
        task_id,
        session_id,
        ..
    } = paused_on(
        temp.path(),
        three_org_windows(),
        None,
        ("org", "daily", 10_000_000),
    )
    .await?;
    let http = operator_client()?;

    for top_ups in [
        json!([]),
        json!([{ "level": "org", "unit": "usd", "amount": 1_050_000 }]),
    ] {
        let (status, body) = approve_session(
            &http,
            &server,
            &session_id,
            json!({ "unit": "usd", "mode": "add", "amount": 5_000_000, "topUps": top_ups }),
        )
        .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{top_ups}: {body}");
        assert_eq!(body["error"], "spend_ancestor_top_up_required", "{body}");
        assert_eq!(
            body["topUpGaps"],
            json!([{ "level": "org", "unit": "usd", "minimum": 2_040_001 }]),
            "one entry for the level, with its largest gap: {body}"
        );
        assert!(
            body["detail"]
                .as_str()
                .unwrap_or_default()
                .contains("org needs at least +$2.05"),
            "{body}"
        );
    }
    let (status, body) = approve_session(
        &http,
        &server,
        &session_id,
        json!({ "unit": "usd", "mode": "add", "amount": 5_000_000, "topUps": [
            { "level": "org", "unit": "usd", "mode": "set", "amount": 10_040_000 }
        ] }),
    )
    .await?;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"], "spend_top_up_invalid", "{body}");
    assert_refused_and_paused(&http, &server, &db, &session_id).await?;

    let (status, body) = approve_session(
        &http,
        &server,
        &session_id,
        json!({ "unit": "usd", "mode": "add", "amount": 5_000_000, "topUps": [
            { "level": "org", "unit": "usd", "amount": 2_050_000 }
        ] }),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut raised: Vec<(String, u64, u64)> = body["ancestors"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|raised| {
            (
                raised["window"].as_str().unwrap_or_default().to_string(),
                raised["delta"].as_u64().unwrap_or_default(),
                raised["newLimit"].as_u64().unwrap_or_default(),
            )
        })
        .collect();
    raised.sort();
    assert_eq!(
        raised,
        vec![
            ("monthly".to_string(), 2_050_000, 10_050_000),
            ("weekly".to_string(), 2_050_000, 11_050_000),
        ],
        "{body}"
    );
    let override_id = body["overrideId"].as_str().unwrap_or_default().to_string();
    let row = |window: &str, delta: i64| {
        (
            "org".to_string(),
            window.to_string(),
            Some(delta),
            Some(override_id.clone()),
        )
    };
    assert_eq!(
        override_windows(&db).await?,
        vec![
            row("daily", 5_000_000),
            row("monthly", 2_050_000),
            row("weekly", 2_050_000),
        ],
        "one row per raised window, all of one approval"
    );
    assert_ne!(server.session_status(&session_id).await, "paused_by_budget");
    assert_eq!(
        body["resumed"][0]["sessionId"],
        session_id.as_str(),
        "{body}"
    );
    assert_eq!(
        usd_limit_of(&http, &server, &task_id, "org", "weekly").await?,
        Some(11.05)
    );
    assert_eq!(
        usd_limit_of(&http, &server, &task_id, "org", "monthly").await?,
        Some(10.05)
    );

    stop(server).await;
    Ok(())
}

/// Round D2 Verification `test_an_absolute_top_up_sets_the_level_ceiling`
/// (the operator's answer 3 of 2026-11-18): `--top-up` takes an absolute
/// value. The session's branch cap tripped at $10.04 with the campaign
/// ($8.00) and the organization's month ($10.00) below the same spend. A new
/// organization ceiling of $10.04 (the spend) or a new campaign ceiling of
/// $9.00 (above its $8.00, below the spend) is `422 spend_top_up_invalid`
/// and writes nothing. New ceilings of $10.05 and $10.06 are recorded as
/// their differences from the ceilings in force (+$2.05 and +$0.06), and
/// the session resumes.
#[tokio::test]
async fn test_an_absolute_top_up_sets_the_level_ceiling() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let SoloPausedCampaign {
        server,
        db,
        task_id,
        session_id,
        ..
    } = paused_on_branch(temp.path(), json!({ "spend": ancestor_caps() }), None).await?;
    let http = operator_client()?;

    for (campaign, org, says) in [
        (
            10_050_000,
            10_040_000,
            "not above the $10.04 its window already spent",
        ),
        (
            9_000_000,
            10_060_000,
            "not above the $10.04 its window already spent",
        ),
    ] {
        let (status, body) = approve_session(
            &http,
            &server,
            &session_id,
            json!({ "unit": "usd", "mode": "add", "amount": 5_000_000, "topUps": [
                { "level": "campaign", "unit": "usd", "mode": "set", "amount": campaign },
                { "level": "org", "unit": "usd", "mode": "set", "amount": org }
            ] }),
        )
        .await?;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["error"], "spend_top_up_invalid", "{body}");
        assert!(
            body["detail"].as_str().unwrap_or_default().contains(says),
            "{says:?}: {body}"
        );
    }
    assert_refused_and_paused(&http, &server, &db, &session_id).await?;

    let (status, body) = approve_session(
        &http,
        &server,
        &session_id,
        json!({ "unit": "usd", "mode": "add", "amount": 5_000_000, "topUps": [
            { "level": "campaign", "unit": "usd", "mode": "set", "amount": 10_050_000 },
            { "level": "org", "unit": "usd", "mode": "set", "amount": 10_060_000 }
        ] }),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let override_id = body["overrideId"].as_str().unwrap_or_default().to_string();
    let row = |scope: &str, window: &str, delta: i64| {
        (
            scope.to_string(),
            window.to_string(),
            Some(delta),
            Some(override_id.clone()),
        )
    };
    assert_eq!(
        override_windows(&db).await?,
        vec![
            row("branch", "per_branch", 5_000_000),
            row("campaign", "per_campaign", 2_050_000),
            row("org", "monthly", 60_000),
        ],
        "an absolute top-up is recorded as its difference"
    );
    assert_ne!(server.session_status(&session_id).await, "paused_by_budget");
    assert_eq!(
        usd_limit_of(&http, &server, &task_id, "campaign", "per_campaign").await?,
        Some(10.05)
    );
    assert_eq!(
        usd_limit_of(&http, &server, &task_id, "org", "monthly").await?,
        Some(10.06)
    );

    stop(server).await;
    Ok(())
}

/// The round D review's residual: the tripped ceiling's own `amount` beyond
/// the ledger's signed 64-bit integer is `422 spend_top_up_invalid`, an
/// invalid delta, as a `topUps` amount is since round D, not a 500 from the
/// ledger's insert. Nothing is written and the session stays paused.
#[tokio::test]
async fn test_a_tripped_amount_beyond_the_ledger_integer_is_invalid() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let SoloPausedCampaign {
        server,
        db,
        session_id,
        ..
    } = solo_paused_campaign(temp.path()).await?;
    let http = operator_client()?;

    let too_large = u64::try_from(i64::MAX)? + 1;
    for mode in ["add", "set"] {
        let (status, body) = approve_session(
            &http,
            &server,
            &session_id,
            json!({ "unit": "usd", "mode": mode, "amount": too_large }),
        )
        .await?;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{mode}: {body}");
        assert_eq!(body["error"], "spend_top_up_invalid", "{body}");
    }
    assert_refused_and_paused(&http, &server, &db, &session_id).await?;

    stop(server).await;
    Ok(())
}

/// Round D2 Verification `test_an_absolute_top_up_charges_the_envelope_its_difference`
/// (the operator's answers 2 and 3 of 2026-11-18): the envelope is charged
/// the approval's largest single top-up, and an absolute top-up counts as
/// its recorded difference from the ceiling in force, in the check and in
/// the recorded use. Maria's envelope is $500 and the campaign's ceiling in
/// force is $8.00. A new campaign ceiling of $509.00 is +$501.00, which
/// exceeds it: `403 spend_envelope_exceeded` naming the $501.00 charge,
/// nothing written. A new ceiling of $505.00 is +$497.00, which fits
/// although the absolute $505.00 would not, and her use this month is
/// $497.00.
#[tokio::test]
async fn test_an_absolute_top_up_charges_the_envelope_its_difference() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let SoloPausedCampaign {
        server,
        db,
        org_id,
        session_id,
        ..
    } = paused_on_branch(
        temp.path(),
        max_not_sum_org(),
        Some(HashMap::from([(
            ENVELOPE_OWNER_KEY.to_string(),
            ENVELOPE_OWNER_ACCOUNT.to_string(),
        )])),
    )
    .await?;
    let maria = {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::AUTHORIZATION,
            format!("ApiKey {ENVELOPE_OWNER_KEY}").parse()?,
        );
        Client::builder().default_headers(headers).no_proxy().build()?
    };
    let with_campaign_ceiling = |campaign: u64| {
        json!({ "unit": "usd", "mode": "add", "amount": 5_000_000, "topUps": [
            { "level": "campaign", "unit": "usd", "mode": "set", "amount": campaign },
            { "level": "org", "unit": "usd", "amount": 5_000_000 }
        ] })
    };

    let (status, body) = approve_session(
        &maria,
        &server,
        &session_id,
        with_campaign_ceiling(509_000_000),
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "spend_envelope_exceeded", "{body}");
    assert!(
        body["detail"].as_str().unwrap_or_default().contains("charging $501.00"),
        "the charge is the difference, $509.00 - $8.00: {body}"
    );
    assert!(
        override_windows(&db).await?.is_empty(),
        "a refused approval writes no audit row"
    );
    assert_eq!(server.session_status(&session_id).await, "paused_by_budget");

    let (status, body) = approve_session(
        &maria,
        &server,
        &session_id,
        with_campaign_ceiling(505_000_000),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "the difference fits the envelope although the absolute value does not: {body}"
    );
    let month_start = ah_domain_types::spend::SpendWindowKind::Monthly
        .window_start_ms(chrono::Utc::now().timestamp_millis());
    let used = ah_local_db::SpendLedgerStore::new(db.pool())
        .approved_usd_microdollars_since(&org_id, "maria", month_start)
        .await?;
    assert_eq!(
        used, 497_000_000,
        "the envelope is charged the campaign's recorded difference, not its $505.00"
    );
    let campaign_rows: Vec<Option<i64>> = override_windows(&db)
        .await?
        .into_iter()
        .filter(|(scope, ..)| scope == "campaign")
        .map(|(_, _, delta, _)| delta)
        .collect();
    assert_eq!(campaign_rows, vec![Some(497_000_000)]);
    assert_ne!(server.session_status(&session_id).await, "paused_by_budget");

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// M5 round G1: the operator's answers of 2026-11-24 (relayed by fm-mgr).
//
// Mocks: none in the M5-1 and M5-2 tests (the server, its SQLite database,
// policy layers and ledger are the production ones, written as their
// production writers write them, as in round D). The M5-4 test replaces one
// boundary, the agent processes, with [`ProcessLedger`]: retiring and
// launching an agent process is the executor's work, which needs a real agent
// binary and a sandbox this harness does not run. The executor's own
// retirement is tested against a real executor
// (`executor::tests::test_a_budget_retirement_keeps_the_pause`); this test
// pins the server's half: which sessions are retired, when, with their pause
// kept, and that an approval of a retired session resumes it through the
// dormant continuation, which launches a fresh process.
// ---------------------------------------------------------------------------

/// The organization's caps of [`test_an_absolute_top_up_sets_each_window_that_would_trip_again`]
/// with a hard threshold of 80%: $10.00 a day (the tripped one), $12.00 a
/// week and $8.00 a month. At $10.04 spent the week trips again ($9.60 is its
/// threshold) although its ceiling is above the spend, and so does the month.
fn three_org_windows_at_80_percent() -> Value {
    json!({ "spend": {
        "daily_usd": 10, "weekly_usd": 12, "monthly_usd": 8, "hard_limit_percent": 80
    } })
}

/// `{ (window, delta, new limit) }` of an approval's raised ceilings, sorted.
fn raised_windows(body: &Value) -> Vec<(String, u64, u64)> {
    let mut raised: Vec<(String, u64, u64)> = body["ancestors"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|raised| {
            (
                raised["window"].as_str().unwrap_or_default().to_string(),
                raised["delta"].as_u64().unwrap_or_default(),
                raised["newLimit"].as_u64().unwrap_or_default(),
            )
        })
        .collect();
    raised.sort();
    raised
}

/// Round G1 Verification `test_an_absolute_top_up_sets_each_window_that_would_trip_again`
/// (the operator's answer M5-1 (b) of 2026-11-24): an absolute `--top-up
/// <level>=$X` is the new ceiling of each of the level's windows that would
/// trip again, each recorded as its own difference from its ceiling in force.
///
/// 1. The organization's day tripped at $10.04; its week ($9.00) and month
///    ($8.00) would trip again. Vacuity guard: the bare approval is refused
///    naming the `org` gap, so both windows do trip again. `org=$10.04` is
///    `422 spend_top_up_invalid` naming the week (the first window it fails)
///    and the spend; `org=$20` sets both to $20.00: +$11.00 on the week and
///    +$12.00 on the month, one row each, and the session resumes.
/// 2. Negative controls at an 80% hard threshold, where a window can trip
///    again below its ceiling: `org=$11` would lower the week's $12.00 and is
///    refused naming the week and the lowering; `org=$12.50` is above every
///    ceiling and the spend but leaves the week at its threshold and is
///    refused naming the week and the threshold; `org=$13` clears both.
///    Every refusal writes nothing and leaves the session paused.
#[tokio::test]
async fn test_an_absolute_top_up_sets_each_window_that_would_trip_again() -> anyhow::Result<()> {
    Box::pin(an_absolute_top_up_sets_each_window()).await?;
    Box::pin(an_absolute_top_up_never_lowers_or_leaves_a_window_tripping()).await
}

async fn an_absolute_top_up_sets_each_window() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let SoloPausedCampaign {
        server,
        db,
        task_id,
        session_id,
        ..
    } = Box::pin(paused_on(
        temp.path(),
        three_org_windows(),
        None,
        ("org", "daily", 10_000_000),
    ))
    .await?;
    let http = operator_client()?;
    let approve = |top_up: u64| {
        json!({ "unit": "usd", "mode": "add", "amount": 5_000_000, "topUps": [
            { "level": "org", "unit": "usd", "mode": "set", "amount": top_up }
        ] })
    };

    let (status, body) = approve_session(
        &http,
        &server,
        &session_id,
        json!({ "unit": "usd", "mode": "add", "amount": 5_000_000 }),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "both windows trip again: {body}"
    );
    assert_eq!(
        body["topUpGaps"],
        json!([{ "level": "org", "unit": "usd", "minimum": 2_040_001 }]),
        "{body}"
    );

    let (status, body) = approve_session(&http, &server, &session_id, approve(10_040_000)).await?;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"], "spend_top_up_invalid", "{body}");
    let detail = body["detail"].as_str().unwrap_or_default();
    for says in ["org weekly", "$10.04", "already spent"] {
        assert!(detail.contains(says), "{says:?} in {detail}");
    }
    assert_refused_and_paused(&http, &server, &db, &session_id).await?;

    let (status, body) = approve_session(&http, &server, &session_id, approve(20_000_000)).await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "$20.00 is each window's new ceiling: {body}"
    );
    assert_eq!(
        raised_windows(&body),
        vec![
            ("monthly".to_string(), 12_000_000, 20_000_000),
            ("weekly".to_string(), 11_000_000, 20_000_000),
        ],
        "{body}"
    );
    let override_id = body["overrideId"].as_str().unwrap_or_default().to_string();
    let row = |window: &str, delta: i64| {
        (
            "org".to_string(),
            window.to_string(),
            Some(delta),
            Some(override_id.clone()),
        )
    };
    assert_eq!(
        override_windows(&db).await?,
        vec![
            row("daily", 5_000_000),
            row("monthly", 12_000_000),
            row("weekly", 11_000_000),
        ],
        "one row per window, each its own difference"
    );
    assert_ne!(server.session_status(&session_id).await, "paused_by_budget");
    for window in ["weekly", "monthly"] {
        assert_eq!(
            usd_limit_of(&http, &server, &task_id, "org", window).await?,
            Some(20.0),
            "the gates weigh $20.00 for the {window} window"
        );
    }
    stop(server).await;
    Ok(())
}

async fn an_absolute_top_up_never_lowers_or_leaves_a_window_tripping() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let SoloPausedCampaign {
        server,
        db,
        session_id,
        ..
    } = Box::pin(paused_on(
        temp.path(),
        three_org_windows_at_80_percent(),
        None,
        ("org", "daily", 10_000_000),
    ))
    .await?;
    let http = operator_client()?;
    let approve = |top_up: u64| {
        json!({ "unit": "usd", "mode": "add", "amount": 5_000_000, "topUps": [
            { "level": "org", "unit": "usd", "mode": "set", "amount": top_up }
        ] })
    };
    for (top_up, says) in [
        (11_000_000, ["org weekly", "$12.00", "lower"]),
        (12_500_000, ["org weekly", "$12.50", "80% hard threshold"]),
    ] {
        let (status, body) = approve_session(&http, &server, &session_id, approve(top_up)).await?;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{top_up}: {body}");
        assert_eq!(body["error"], "spend_top_up_invalid", "{body}");
        let detail = body["detail"].as_str().unwrap_or_default();
        for says in says {
            assert!(detail.contains(says), "{top_up}: {says:?} in {detail}");
        }
        assert_refused_and_paused(&http, &server, &db, &session_id).await?;
    }
    let (status, body) = approve_session(&http, &server, &session_id, approve(13_000_000)).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        raised_windows(&body),
        vec![
            ("monthly".to_string(), 5_000_000, 13_000_000),
            ("weekly".to_string(), 1_000_000, 13_000_000),
        ],
        "{body}"
    );
    stop(server).await;
    Ok(())
}

/// `POST /api/v1/tasks/{taskId}/approve-budget` with `body`.
async fn approve_task(
    http: &Client,
    server: &RunningServer,
    task_id: &str,
    body: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = http
        .post(server.api_url(&format!("/tasks/{task_id}/approve-budget")))
        .json(&body)
        .send()
        .await?;
    let status = response.status();
    Ok((status, response.json().await.unwrap_or(Value::Null)))
}

/// The `spend_budget_overrides` rows of `scope_kind`: `(scope id, window
/// kind, delta microdollars)`.
async fn override_scopes(
    db: &ah_local_db::Database,
    scope_kind: &str,
) -> anyhow::Result<Vec<(String, String, Option<i64>)>> {
    Ok(sqlx::query_as(
        "SELECT scope_id, window_kind, delta_microdollars FROM spend_budget_overrides \
         WHERE scope_kind = ? ORDER BY scope_id",
    )
    .bind(scope_kind)
    .fetch_all(db.pool())
    .await?)
}

/// A campaign of two sessions paused on its `$10.00` `per_campaign_usd`
/// cap, which `$10.04` tripped: the task's own session (`first`, $4.00 spent,
/// paused first) and a sibling sub-session (`sibling`, $6.04 spent). Every
/// session's own `per_branch_usd` ceiling is $6.00, so the sibling's would
/// trip again and the first session's would not.
struct PausedSiblings {
    server: RunningServer,
    db: ah_local_db::Database,
    task_id: String,
    first: String,
    sibling: String,
}

async fn paused_siblings(temp: &Path) -> anyhow::Result<PausedSiblings> {
    let server = start_server_with_keys(temp, Some(SOLO_OPERATOR_KEY), None).await?;
    let db_path = temp.join("rest.sqlite");
    let workspace = temp.join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let client = RestClient::from_url(
        &server.base_url,
        AuthConfig::with_api_key(SOLO_OPERATOR_KEY),
    )?;
    let created: CreateTaskResponse = client.create_task(&task_request(&workspace, None)).await?;
    let task_id = created.task_id.clone();
    let first = created
        .session_ids
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("the task has a session: {created:?}"))?;
    let (status, body) = spawn_session(
        &Client::new(),
        &server,
        &server.manager_token(&task_id),
        &task_id,
        json!({ "role": "implementation", "prompt": "Implement the other half." }),
    )
    .await?;
    anyhow::ensure!(status == StatusCode::CREATED, "spawn: {status} {body}");
    let sibling = body["sessionId"]
        .as_str()
        .or_else(|| body["id"].as_str())
        .ok_or_else(|| anyhow::anyhow!("a spawned session carries its id: {body}"))?
        .to_string();
    server.end_session(&sibling, SessionStatus::Running).await;
    // The caps are installed once both sessions run: the sibling's spawn is
    // not what this test weighs (its model is an alias the price table does
    // not price, which a USD cap would refuse at dispatch).
    install_org_caps(
        &db_path,
        json!({ "spend": { "per_campaign_usd": 10, "per_branch_usd": 6 } }),
    )
    .await?;

    let org_id = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let db = open_server_db(&db_path).await?;
    let usage = ah_domain_types::spend::SpendTurnUsage {
        uncached_input: 1_000,
        output: 1_000,
        ..Default::default()
    };
    for (session, request, spent) in [
        (&first, "turn-1", 4_000_000),
        (&sibling, "turn-2", 6_040_000),
    ] {
        record_campaign_turn(
            &db,
            &org_id,
            &task_id,
            session,
            request,
            "claude-sonnet-4-5",
            usage,
            spent,
        )
        .await?;
    }
    // The first session's refused turn tripped the campaign first, then the
    // sibling's.
    let tripped_at = u64::try_from(chrono::Utc::now().timestamp_millis())?;
    for (offset, session) in [(0, &first), (1, &sibling)] {
        server
            .session_store
            .add_session_event(
                session,
                SessionEvent::BudgetCircuitBreakerTripped(
                    ah_rest_api_contract::SessionBudgetCircuitBreakerTrippedEvent::new(
                        "campaign",
                        "per_campaign",
                        "usd",
                        10_000_000,
                        10_040_000,
                        100,
                        tripped_at + offset,
                    ),
                ),
            )
            .await?;
        wait_timeline_paused(&server, session).await?;
    }
    Ok(PausedSiblings {
        server,
        db,
        task_id,
        first,
        sibling,
    })
}

/// Round G1 Verification `test_an_approval_checks_each_resumed_siblings_own_ceilings`
/// (the operator's answer M5-2 (a) of 2026-11-24): an approval checks the
/// ceilings of every sibling it resumes, not only those of the session the
/// pause stands for. Both sessions of the campaign are paused on its $10.00
/// cap; the sibling's own $6.00 `per_branch` ceiling stands at its $6.04
/// spend, the first session's at $4.00. A +$5.00 approval of the campaign,
/// by the task route or by the first session's route, is
/// `409 spend_ancestor_top_up_required` naming the `branch` gap and the
/// sibling with its gap, writes nothing and resumes nobody. With
/// `branch=+$0.05` it raises the campaign and the sibling's own ceiling (and
/// not the first session's, which would not trip again), and resumes both.
#[tokio::test]
async fn test_an_approval_checks_each_resumed_siblings_own_ceilings() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let PausedSiblings {
        server,
        db,
        task_id,
        first,
        sibling,
    } = Box::pin(paused_siblings(temp.path())).await?;
    let http = operator_client()?;
    let campaign_only = json!({ "unit": "usd", "mode": "add", "amount": 5_000_000 });

    for route in ["task", "session"] {
        let (status, body) = if route == "task" {
            approve_task(&http, &server, &task_id, campaign_only.clone()).await?
        } else {
            approve_session(&http, &server, &first, campaign_only.clone()).await?
        };
        assert_eq!(status, StatusCode::CONFLICT, "{route}: {body}");
        assert_eq!(body["error"], "spend_ancestor_top_up_required", "{body}");
        assert_eq!(
            body["topUpGaps"],
            json!([{ "level": "branch", "unit": "usd", "minimum": 40_001 }]),
            "{route}: {body}"
        );
        let detail = body["detail"].as_str().unwrap_or_default();
        for says in [
            format!("session {sibling}"),
            "+$0.05".to_string(),
            "--top-up branch=+$0.05".to_string(),
        ] {
            assert!(detail.contains(&says), "{route}: {says:?} in {detail}");
        }
        assert!(
            !detail.contains(&format!("session {first}")),
            "the first session's own ceiling would not trip again: {detail}"
        );
        assert!(
            override_windows(&db).await?.is_empty(),
            "a refused approval writes no audit row"
        );
        for session in [&first, &sibling] {
            assert_eq!(server.session_status(session).await, "paused_by_budget");
        }
    }

    let (status, body) = approve_task(
        &http,
        &server,
        &task_id,
        json!({ "unit": "usd", "mode": "add", "amount": 5_000_000, "topUps": [
            { "level": "branch", "unit": "usd", "amount": 50_000 }
        ] }),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        override_scopes(&db, "branch").await?,
        vec![(sibling.clone(), "per_branch".to_string(), Some(50_000))],
        "the sibling's own ceiling is raised, the first session's is not"
    );
    assert_eq!(
        override_scopes(&db, "campaign").await?,
        vec![(task_id.clone(), "per_campaign".to_string(), Some(5_000_000))]
    );
    let mut resumed: Vec<String> = body["resumed"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|session| session["sessionId"].as_str().unwrap_or_default().to_string())
        .collect();
    resumed.sort();
    let mut both = vec![first.clone(), sibling.clone()];
    both.sort();
    assert_eq!(resumed, both, "{body}");
    for session in [&first, &sibling] {
        assert_ne!(server.session_status(session).await, "paused_by_budget");
    }
    stop(server).await;
    Ok(())
}

/// The agent processes of the M5-4 test, as the server's task controller
/// sees them (see the section's note on why this boundary is replaced): each
/// session has a live process until it is retired, and a retired session
/// gets a fresh one when its dormant continuation launches it.
#[derive(Default)]
struct ProcessLedger {
    retired: std::sync::Mutex<Vec<String>>,
    launched: std::sync::Mutex<Vec<String>>,
    /// A session moved to `running` the next time its ownership is read
    /// (once), with the store to move it in: an approval that resumed it into
    /// its live process after the retirement listed it as paused (the round
    /// G1 review's race; see [`ProcessLedger::resume_on_next_ownership_read`]).
    resume_on_ownership: std::sync::Mutex<Option<(String, Arc<dyn SessionStore>)>>,
}

impl ProcessLedger {
    fn retired(&self) -> Vec<String> {
        self.retired.lock().expect("lock").clone()
    }

    fn launched(&self) -> Vec<String> {
        self.launched.lock().expect("lock").clone()
    }

    /// Resume `session_id` (`paused_by_budget` to `running`, as an approval's
    /// resume does) the next time the server reads who runs its process.
    /// The retirement reads it after listing the paused sessions, so the
    /// listing it acts on is then stale.
    fn resume_on_next_ownership_read(&self, session_id: &str, store: Arc<dyn SessionStore>) {
        *self.resume_on_ownership.lock().expect("lock") = Some((session_id.to_string(), store));
    }
}

#[async_trait::async_trait]
impl ah_rest_server::dependencies::TaskController for ProcessLedger {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn retire_agent_process(&self, session_id: &str) -> anyhow::Result<bool> {
        let mut retired = self.retired.lock().expect("lock");
        if retired.iter().any(|id| id == session_id) {
            return Ok(false);
        }
        retired.push(session_id.to_string());
        Ok(true)
    }

    async fn agent_process_ownership(
        &self,
        session_id: &str,
    ) -> ah_rest_server::dependencies::AgentProcessOwnership {
        use ah_rest_server::dependencies::AgentProcessOwnership;
        let resume = {
            let mut armed = self.resume_on_ownership.lock().expect("lock");
            if armed.as_ref().is_some_and(|(id, _)| id == session_id) {
                armed.take()
            } else {
                None
            }
        };
        if let Some((id, store)) = resume {
            let resumed = store
                .transition_session_status(
                    &id,
                    &[SessionStatus::PausedByBudget],
                    SessionStatus::Running,
                )
                .await
                .expect("resume the session");
            assert!(resumed, "{id} was paused by budget");
        }
        let gone = self.retired().iter().any(|id| id == session_id)
            && !self.launched().iter().any(|id| id == session_id);
        if gone {
            AgentProcessOwnership::NotRunning
        } else {
            AgentProcessOwnership::DaemonManaged
        }
    }

    async fn resume_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.launched.lock().expect("lock").push(session_id.to_string());
        Ok(())
    }

    async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
        true
    }

    async fn send_prompt(
        &self,
        _session_id: &str,
        _message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        Ok(())
    }
}

/// A task whose session the server paused on its $10.00 `per_campaign_usd`
/// cap, tripped at `$10.04`: the task and its session, and the trip's time.
async fn pause_a_campaign(
    server: &RunningServer,
    db: &ah_local_db::Database,
    workspace: &Path,
) -> anyhow::Result<(String, String, i64)> {
    std::fs::create_dir_all(workspace)?;
    let client = RestClient::from_url(
        &server.base_url,
        AuthConfig::with_api_key(SOLO_OPERATOR_KEY),
    )?;
    let created: CreateTaskResponse = client.create_task(&task_request(workspace, None)).await?;
    let task_id = created.task_id.clone();
    let session_id = created
        .session_ids
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("the task has a session: {created:?}"))?;
    let org_id = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    record_campaign_turn(
        db,
        &org_id,
        &task_id,
        &session_id,
        &format!("turn-{task_id}"),
        "claude-sonnet-4-5",
        ah_domain_types::spend::SpendTurnUsage {
            uncached_input: 1_000,
            output: 1_000,
            ..Default::default()
        },
        SOLO_SPENT,
    )
    .await?;
    let tripped_at = chrono::Utc::now().timestamp_millis();
    server
        .session_store
        .add_session_event(
            &session_id,
            SessionEvent::BudgetCircuitBreakerTripped(
                ah_rest_api_contract::SessionBudgetCircuitBreakerTrippedEvent::new(
                    "campaign",
                    "per_campaign",
                    "usd",
                    SOLO_CAP,
                    SOLO_SPENT,
                    100,
                    u64::try_from(tripped_at)?,
                ),
            ),
        )
        .await?;
    wait_timeline_paused(server, &session_id).await?;
    Ok((task_id, session_id, tripped_at))
}

/// One pass of the server's paused-process retirement at `now_ms`: the
/// sessions whose agent process it retired.
async fn retire_at(server: &RunningServer, now_ms: i64) -> anyhow::Result<Vec<String>> {
    ah_rest_server::test_harness::retire_paused_processes_at(&server.state, now_ms).await
}

/// Round G1 Verification `test_a_paused_process_is_retired_after_the_grace_and_resumes_fresh`
/// (the operator's answer M5-4 of 2026-11-24): the agent process of a
/// session paused by budget is retired once `[spend]
/// paused_process_retire_after_secs` (default 5400) has passed since the
/// trip with no approval. The session stays `paused_by_budget`, and an
/// approval resumes it through the dormant continuation, which launches a
/// fresh process.
///
/// - Default: one second before 5400 s nothing is retired (negative
///   control); at 5400 s the process is, once, and the session is still
///   paused by budget, refusing a plain resume.
/// - The knob: with `paused_process_retire_after_secs = 60` another paused
///   session is kept at 59 s and retired at 60 s.
/// - Resume: approving the retired session answers it `paused` (dormant,
///   not `running` in a live process) and its continuation launches a fresh
///   process.
/// - The race (round G1 review): a due session that an approval resumes
///   after the pass listed it (the controller moves it to `running` when the
///   pass reads its process's ownership) is not retired, because the pass
///   re-reads the status under the retirement lock.
#[tokio::test]
async fn test_a_paused_process_is_retired_after_the_grace_and_resumes_fresh() -> anyhow::Result<()>
{
    let temp = tempfile::tempdir()?;
    let processes = Arc::new(ProcessLedger::default());
    let server = Box::pin(start_server_with_controller(
        temp.path(),
        Some(SOLO_OPERATOR_KEY),
        processes.clone(),
    ))
    .await?;
    let db_path = temp.path().join("rest.sqlite");
    install_org_caps(&db_path, json!({ "spend": { "per_campaign_usd": 10 } })).await?;
    let db = open_server_db(&db_path).await?;
    let (_, first, first_trip) =
        Box::pin(pause_a_campaign(&server, &db, &temp.path().join("first"))).await?;

    const GRACE_MS: i64 = 5_400_000;
    assert_eq!(
        retire_at(&server, first_trip + GRACE_MS - 1_000).await?,
        Vec::<String>::new(),
        "kept within the default grace"
    );
    assert!(processes.retired().is_empty());
    assert_eq!(
        retire_at(&server, first_trip + GRACE_MS).await?,
        vec![first.clone()],
        "retired at the default grace"
    );
    assert_eq!(processes.retired(), vec![first.clone()]);
    assert_eq!(
        retire_at(&server, first_trip + GRACE_MS + 60_000).await?,
        Vec::<String>::new(),
        "a retired process is retired once"
    );
    assert_eq!(server.session_status(&first).await, "paused_by_budget");
    let http = operator_client()?;
    let session: Value = http
        .get(server.api_url(&format!("/sessions/{first}")))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(session["status"], "paused_by_budget", "{session}");
    let plain = http.post(server.api_url(&format!("/sessions/{first}/resume"))).send().await?;
    assert_eq!(
        plain.status(),
        StatusCode::CONFLICT,
        "still paused by budget"
    );

    // The knob: a minute.
    install_org_caps(
        &db_path,
        json!({ "spend": { "per_campaign_usd": 10, "paused_process_retire_after_secs": 60 } }),
    )
    .await?;
    let (_, second, second_trip) =
        Box::pin(pause_a_campaign(&server, &db, &temp.path().join("second"))).await?;
    assert_eq!(
        retire_at(&server, second_trip + 59_000).await?,
        Vec::<String>::new()
    );
    assert_eq!(
        retire_at(&server, second_trip + 60_000).await?,
        vec![second.clone()]
    );
    assert_eq!(server.session_status(&second).await, "paused_by_budget");

    // Round G1 review: an approval that resumes a session after the pass
    // listed it as paused keeps its process. The third session is due, and
    // is resumed into its live process just after the listing.
    let (_, third, third_trip) =
        Box::pin(pause_a_campaign(&server, &db, &temp.path().join("third"))).await?;
    processes.resume_on_next_ownership_read(&third, server.session_store.clone());
    assert_eq!(
        retire_at(&server, third_trip + 60_000).await?,
        Vec::<String>::new(),
        "an approved session's process is not retired"
    );
    assert!(
        !processes.retired().contains(&third),
        "{:?}",
        processes.retired()
    );
    assert_eq!(server.session_status(&third).await, "running");

    // An approval resumes the retired session on a fresh process.
    let (status, body) = approve_session(
        &http,
        &server,
        &first,
        json!({ "unit": "usd", "mode": "add", "amount": 5_000_000 }),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["resumed"][0]["sessionId"], first.as_str(), "{body}");
    assert_eq!(
        body["resumed"][0]["status"], "paused",
        "a session with no process resumes through the dormant continuation: {body}"
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while !processes.launched().contains(&first) {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "no fresh process was launched for {first}: {body}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// M6: the Workspace-Template circuit breaker at dispatch
// (`specs/Spend-Circuit-Breakers.md` §"Workspace-Template Circuit Breaker").
// The breaker's ceilings come from a workspace's database configuration layer
// written from the REAL embedded `solo-full-company` manifest; its spend is
// the organization's `daily` and `monthly` rollups of the real ledger.
//
// Mocks: none. As in M4, two fixtures are written straight to the server's
// own SQLite file, each the row its production writer makes: the workspace
// configuration layer (what `PUT /api/v1/workspaces/{id}/configuration` and
// the server-side template apply store) and the spend ledger (what the
// proxies' turn settlement stores; no proxy runs here).
// ---------------------------------------------------------------------------

/// The model the M6 tasks run: priced, so a dispatch carries a USD
/// reservation the breaker weighs.
const M6_MODEL: &str = USD_TASK_MODEL;

/// `POST /api/v1/workspaces`: a new organization-level workspace's identity.
async fn create_catalog_workspace(server: &RunningServer, name: &str) -> anyhow::Result<String> {
    let response = Client::new()
        .post(server.api_url("/workspaces"))
        .json(&json!({ "name": name }))
        .send()
        .await?;
    let status = response.status();
    let body: Value = response.json().await?;
    anyhow::ensure!(
        status.is_success(),
        "create workspace answered {status}: {body}"
    );
    Ok(body["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("a workspace has an id: {body}"))?
        .to_string())
}

/// Store `document` as workspace `uid`'s database configuration layer.
async fn put_workspace_layer(db_path: &Path, uid: &str, document: Value) -> anyhow::Result<()> {
    use ah_local_db::{ConfigFragmentsStore, FragmentScope, NewConfigFragment};
    let db = open_server_db(db_path).await?;
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    ConfigFragmentsStore::for_database(&db)
        .upsert_fragment(
            &org,
            &NewConfigFragment {
                scope: FragmentScope::Workspace,
                scope_key: uid.to_string(),
                fragment_name: "workspace-file".to_string(),
                document,
                enforced: Vec::new(),
                updated_by: None,
            },
        )
        .await?;
    Ok(())
}

/// The keys `ah workspace init --template <template>` writes for the
/// template's defaults (`org` roles, escalation and `[org.spend]`,
/// `workspace_template`, `extensions.<template>.options`), from the real
/// embedded manifest, with the template's monthly ceiling in USD.
fn template_workspace_config(template: &str) -> anyhow::Result<(Value, f64)> {
    use ah_extensions::builtin::BuiltinCatalog;
    use ah_extensions::schema::OptionValue;
    let catalog = BuiltinCatalog::discover(&ah_lib_loader::AhLib::embedded());
    let manifest = &catalog
        .get(template)
        .ok_or_else(|| anyhow::anyhow!("{template} is a built-in template"))?
        .manifest;
    let none = std::collections::BTreeMap::new();
    let spec = manifest.resolve_workspace_template(&none)?;
    let options = manifest.resolve_options(&none)?;
    let monthly: f64 = options
        .get("monthly_spend_cap_usd")
        .ok_or_else(|| anyhow::anyhow!("{template} declares a monthly ceiling"))?
        .parse()?;
    let roles: Vec<Value> = spec
        .roles
        .iter()
        .map(|role| json!({ "id": role.id, "description": role.title, "grants": role.grants }))
        .collect();
    let mut spend = serde_json::Map::new();
    for role in &spec.roles {
        match &role.monthly_spend_usd {
            Some(OptionValue::Int(n)) => spend.insert(role.id.clone(), json!({ "monthly-usd": n })),
            Some(OptionValue::Str(s)) => spend.insert(role.id.clone(), json!({ "monthly-usd": s })),
            _ => None,
        };
    }
    let config = json!({
        "org": { "name": "Acme", "roles": roles, "escalation": spec.escalation, "spend": spend },
        "workspace_template": {
            "name": template,
            "autonomy_mode": "department-owner",
            "enabled_practices": spec.enabled_practices,
        },
        "extensions": { template: { "enabled": true, "options": {
            "monthly_spend_cap_usd": monthly
        } } },
    });
    Ok((config, monthly))
}

/// Create a task on `M6_MODEL` that runs for catalog workspace `uid`.
async fn create_workspace_task(
    server: &RunningServer,
    dir: &Path,
    uid: &str,
) -> anyhow::Result<String> {
    std::fs::create_dir_all(dir)?;
    let mut request = task_request(dir, None);
    request.agents = vec![agent_choice(M6_MODEL)];
    request.workspace = Some(ah_rest_api_contract::WorkspaceConfig {
        id: Some(uid.to_string()),
        snapshot_preference: Vec::new(),
    });
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let created: CreateTaskResponse = client.create_task(&request).await?;
    settle_startup_sessions(server, &created.task_id).await?;
    Ok(created.task_id)
}

/// Record one settled, priced turn of `microdollars` in the ledger, as the
/// proxy does after a response completes.
async fn record_priced_turn(
    db_path: &Path,
    task_id: &str,
    session_id: &str,
    microdollars: u64,
) -> anyhow::Result<()> {
    let now = chrono::Utc::now().timestamp_millis();
    record_priced_turn_at(db_path, task_id, session_id, microdollars, now).await
}

/// [`record_priced_turn`], settled at `recorded_at_ms`.
async fn record_priced_turn_at(
    db_path: &Path,
    task_id: &str,
    session_id: &str,
    microdollars: u64,
    recorded_at_ms: i64,
) -> anyhow::Result<()> {
    use ah_domain_types::spend::SpendTurnUsage;
    use ah_local_db::{SpendLedgerStore, SpendRecordOutcome, SpendTurn, SpendTurnScopes};
    let db = open_server_db(db_path).await?;
    let outcome = SpendLedgerStore::new(db.pool())
        .record_turn(&SpendTurn {
            scopes: SpendTurnScopes {
                org_id: ah_local_db::TenantContext::default().org_id().as_str().to_string(),
                team_id: None,
                campaign_id: Some(task_id.to_string()),
                session_id: session_id.to_string(),
                role: "implementation".to_string(),
            },
            request_id: format!("{session_id}-{}", uuid::Uuid::new_v4()),
            provider: "anthropic".to_string(),
            model: M6_MODEL.to_string(),
            credential_account: None,
            usage: SpendTurnUsage {
                uncached_input: 1_000,
                ..SpendTurnUsage::default()
            },
            cost_microdollars: Some(microdollars),
            recorded_at_ms,
        })
        .await?;
    anyhow::ensure!(
        matches!(outcome, SpendRecordOutcome::Recorded { .. }),
        "the turn was recorded"
    );
    Ok(())
}

/// Every recorded window epoch of workspace `uid`'s breaker.
async fn recorded_breaker(
    db_path: &Path,
    uid: &str,
) -> anyhow::Result<Vec<ah_local_db::WorkspaceBreakerRecord>> {
    let db = open_server_db(db_path).await?;
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    Ok(ah_local_db::WorkspaceBreakerStore::new(db.pool()).list(&org, uid).await?)
}

/// The recorded `monthly` window of the current epoch.
fn recorded_monthly(
    records: &[ah_local_db::WorkspaceBreakerRecord],
) -> Option<&ah_local_db::WorkspaceBreakerReading> {
    let epoch = ah_domain_types::spend::SpendWindowKind::Monthly
        .window_start_ms(chrono::Utc::now().timestamp_millis());
    records.iter().map(|record| &record.reading).find(|reading| {
        reading.window_kind == ah_domain_types::spend::SpendWindowKind::Monthly
            && reading.window_start_ms == epoch
    })
}

/// The M6 scenario's servers, workspaces and tasks.
struct BreakerScenario {
    _temp: tempfile::TempDir,
    server: RunningServer,
    db_path: std::path::PathBuf,
    /// The template-configured workspace and the task that runs for it.
    capped: String,
    task_id: String,
    token: String,
    /// The workspace with no ceiling and its task.
    uncapped: String,
    other_task: String,
    other_token: String,
    ceiling_usd: f64,
}

/// One `spawnSession` of an implementation session into `task_id`.
async fn spawn_implementation(
    server: &RunningServer,
    token: &str,
    task_id: &str,
    prompt: &str,
) -> anyhow::Result<(StatusCode, Value)> {
    spawn_session(
        &Client::new(),
        server,
        token,
        task_id,
        json!({ "role": "implementation", "prompt": prompt }),
    )
    .await
}

/// A server with a `solo-full-company` workspace (its configuration layer
/// from the real manifest) and a workspace with no template, each with a
/// task on [`M6_MODEL`].
async fn breaker_scenario() -> anyhow::Result<BreakerScenario> {
    let temp = tempfile::tempdir()?;
    let server = Box::pin(start_server(temp.path())).await?;
    let db_path = temp.path().join("rest.sqlite");
    let capped = create_catalog_workspace(&server, "zero-overspend").await?;
    let (mut config, ceiling_usd) = template_workspace_config("solo-full-company")?;
    // A capped workspace resolves only with someone its trip can page.
    config["org"]["people"] =
        json!([{ "id": "zahary", "roles": ["founder_owner"], "ah-user-ids": [FOUNDER_ACCOUNT] }]);
    put_workspace_layer(&db_path, &capped, config).await?;
    let uncapped = create_catalog_workspace(&server, "no-template").await?;
    let task_id = Box::pin(create_workspace_task(
        &server,
        &temp.path().join("capped"),
        &capped,
    ))
    .await?;
    let other_task = Box::pin(create_workspace_task(
        &server,
        &temp.path().join("uncapped"),
        &uncapped,
    ))
    .await?;
    let token = server.manager_token(&task_id);
    let other_token = server.manager_token(&other_task);
    Ok(BreakerScenario {
        _temp: temp,
        server,
        db_path,
        capped,
        task_id,
        token,
        uncapped,
        other_task,
        other_token,
        ceiling_usd,
    })
}

/// A workspace configured by the `solo-full-company` template (a $2,500
/// monthly ceiling) has its breaker measured from the ledger's organization
/// totals: at 99% of the ceiling a dispatch is admitted and the breaker is
/// recorded `armed`; one more turn reaches the ceiling, the breaker is
/// recorded `tripped` once, and every further `spawnSession` is refused with
/// 429 `budget_exhausted` naming the organization's monthly window, starting
/// nothing. A workspace with no ceiling stays `unlimited` and is admitted
/// whatever the ledger holds.
///
/// Each phase is its own boxed future: a debug build lays out every awaited
/// future of one async body on the poll's stack frame, and one body holding
/// them all overflows the test thread's 2 MiB stack.
#[tokio::test]
async fn test_workspace_template_breaker_trips_from_ledger_totals_and_freezes_dispatch()
-> anyhow::Result<()> {
    let scenario = Box::pin(breaker_scenario()).await?;
    assert_eq!(
        scenario.ceiling_usd, 2500.0,
        "the template's default monthly ceiling"
    );
    Box::pin(breaker_armed_at_99_percent(&scenario)).await?;
    Box::pin(breaker_trips_at_the_ceiling(&scenario)).await?;
    Box::pin(unlimited_workspace_is_admitted(&scenario)).await?;
    stop(scenario.server).await;
    Ok(())
}

/// 99% of the ceiling: armed, and a dispatch is admitted.
async fn breaker_armed_at_99_percent(s: &BreakerScenario) -> anyhow::Result<()> {
    use ah_local_db::WorkspaceBreakerState;
    // The implementation reservation fits in the last 1% of the ceiling, so
    // the armed breaker admits it and only the ledger total can refuse.
    let reservation = budget::role_estimate(BudgetUnit::Usd, "implementation", M6_MODEL)
        .map_err(anyhow::Error::msg)?;
    assert!(
        reservation > 0.0 && reservation < s.ceiling_usd / 100.0,
        "{reservation}"
    );
    for share in [1_000_000_000u64, 1_000_000_000, 475_000_000] {
        record_priced_turn(&s.db_path, &s.task_id, "ledger-turns", share).await?;
    }
    let (status, body) = Box::pin(spawn_implementation(
        &s.server,
        &s.token,
        &s.task_id,
        "Implement it.",
    ))
    .await?;
    assert_eq!(status, StatusCode::CREATED, "armed at 99% admits: {body}");
    let admitted = body["id"].as_str().unwrap_or_default().to_string();
    s.server.end_session(&admitted, SessionStatus::Completed).await;
    // M6-4 (b), the operator's answer of 2026-11-24: armed, work the price
    // table cannot price counts as zero. An ask reserves no USD amount, so
    // the breaker admits it and it reaches the fan-out, which this server
    // does not have (503), instead of being refused (429).
    let (status, body) = Box::pin(post_ask(&s.server, &s.token)).await?;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "an armed breaker counts an ask as zero: {body}"
    );
    let records = recorded_breaker(&s.db_path, &s.capped).await?;
    let monthly = recorded_monthly(&records).expect("the monthly epoch is recorded");
    assert_eq!(monthly.state, WorkspaceBreakerState::Armed, "{records:?}");
    assert_eq!(monthly.spent_microdollars, 2_475_000_000, "{records:?}");
    assert_eq!(monthly.ceiling_microdollars, Some(2_500_000_000));
    Ok(())
}

/// One more turn reaches the ceiling: the next dispatch is refused naming
/// the org's monthly window, starts nothing, and the trip is recorded once.
async fn breaker_trips_at_the_ceiling(s: &BreakerScenario) -> anyhow::Result<()> {
    use ah_local_db::WorkspaceBreakerState;
    record_priced_turn(&s.db_path, &s.task_id, "ledger-turns", 25_000_000).await?;
    let before = sessions_of_role(&s.server, &s.task_id, "implementation").await?;
    let (status, refusal) = Box::pin(spawn_implementation(
        &s.server,
        &s.token,
        &s.task_id,
        "Implement the next change.",
    ))
    .await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{refusal}");
    assert_eq!(refusal["error"], "budget_exhausted", "{refusal}");
    assert_eq!(refusal["scope"], "org", "{refusal}");
    assert_eq!(refusal["window"], "monthly", "{refusal}");
    assert_eq!(refusal["unit"], "usd", "{refusal}");
    assert_eq!(refusal["limit"].as_f64(), Some(s.ceiling_usd), "{refusal}");
    assert_eq!(refusal["spent"].as_f64(), Some(s.ceiling_usd), "{refusal}");
    assert!(
        refusal["detail"].as_str().unwrap_or_default().contains(&s.capped),
        "the refusal names the workspace: {refusal}"
    );
    assert_eq!(
        sessions_of_role(&s.server, &s.task_id, "implementation").await?,
        before,
        "a refused dispatch starts nothing"
    );
    let records = recorded_breaker(&s.db_path, &s.capped).await?;
    let tripped = recorded_monthly(&records).expect("the monthly epoch is recorded").clone();
    assert_eq!(tripped.state, WorkspaceBreakerState::Tripped, "{records:?}");
    assert_eq!(tripped.spent_microdollars, 2_500_000_000, "{records:?}");

    // Tripped, it refuses work that reserves nothing too (an ask is weighed
    // with no USD amount), and the trip is recorded once for the epoch.
    let (status, body) = Box::pin(post_ask(&s.server, &s.token)).await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["scope"], "org", "{body}");
    let (status, body) = Box::pin(spawn_implementation(
        &s.server,
        &s.token,
        &s.task_id,
        "Try once more.",
    ))
    .await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    let records = recorded_breaker(&s.db_path, &s.capped).await?;
    assert_eq!(
        recorded_monthly(&records),
        Some(&tripped),
        "a measurement in the recorded state records nothing"
    );

    // M6-6 (a), the operator's answer of 2026-11-24: creating a task spends
    // nothing, so a task (and a scheduled fire, which creates one the same
    // way, through `create_task`) is created in a tripped workspace; its first
    // dispatch is what the breaker refuses.
    let queued = Box::pin(create_workspace_task(
        &s.server,
        &s._temp.path().join("created-while-tripped"),
        &s.capped,
    ))
    .await?;
    let (status, body) = Box::pin(spawn_implementation(
        &s.server,
        &s.server.manager_token(&queued),
        &queued,
        "Implement it once the breaker is raised.",
    ))
    .await?;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "its first dispatch is refused: {body}"
    );
    assert_eq!(body["error"], "budget_exhausted", "{body}");
    Ok(())
}

/// Negative control: a workspace with no ceiling is unlimited and is
/// admitted, although the organization's ledger total is at the ceiling.
async fn unlimited_workspace_is_admitted(s: &BreakerScenario) -> anyhow::Result<()> {
    use ah_local_db::WorkspaceBreakerState;
    let (status, body) = Box::pin(spawn_implementation(
        &s.server,
        &s.other_token,
        &s.other_task,
        "Implement elsewhere.",
    ))
    .await?;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "an unlimited workspace admits: {body}"
    );
    let records = recorded_breaker(&s.db_path, &s.uncapped).await?;
    assert_eq!(records.len(), 2, "both windows are recorded: {records:?}");
    assert!(
        records
            .iter()
            .all(|record| record.reading.state == WorkspaceBreakerState::Unlimited),
        "{records:?}"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// M7: the circuit-breaker trip escalation page.
//
// Mocks: none. The fixtures of M6 (the workspace configuration layer and the
// ledger turns) are written as their production writers write them; the
// pages are read from the notification store the server's router writes. The
// next window epoch is reached by measuring the breaker at a time in the next
// month (`ah_rest_server::test_harness::measure_workspace_breaker_at`, the
// measurement a dispatch makes, at a chosen time) over turns dated in it.
// ---------------------------------------------------------------------------

/// The account of the finance owner, the first person of the
/// `solo-full-company` template's `spend.approve` chain.
const FINANCE_OWNER_ACCOUNT: &str = "77777777-7777-4777-8777-777777777777";

/// The `solo-full-company` configuration of M6 with two people: the founder
/// (`founder_owner`, first in the roster) and the finance owner
/// (`finance_legal_owner`). The template's `spend.approve` chain is
/// `finance_legal_owner`, then `founder_owner` (the human of last resort), and
/// its `default` chain is `founder_owner` alone, so chain order, roster order
/// and the default chain each give a different list.
fn m7_workspace_config() -> anyhow::Result<(Value, f64)> {
    let (mut config, ceiling) = template_workspace_config("solo-full-company")?;
    config["org"]["people"] = json!([
        { "id": "zahary", "roles": ["founder_owner"], "ah-user-ids": [FOUNDER_ACCOUNT] },
        { "id": "fiona", "roles": ["finance_legal_owner"], "ah-user-ids": [FINANCE_OWNER_ACCOUNT] }
    ]);
    Ok((config, ceiling))
}

/// The trip pages the server's router wrote for `account`.
async fn trip_pages_for(
    db_path: &Path,
    account: &str,
) -> anyhow::Result<Vec<ah_notification_routing::Notification>> {
    use ah_notification_routing::{
        ListNotificationsFilters, NotificationKindMatcher, NotificationRecipient, NotificationStore,
    };
    use ah_rest_server::workspace_breaker_escalation::{TRIP_EXTRAS_TYPE, TRIP_NOTIFICATION_KIND};
    let store =
        NotificationStore::open_at_url(&format!("sqlite:{}", db_path.to_string_lossy())).await?;
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let pages = store
        .list_notifications(
            &org,
            &NotificationRecipient::User(account.to_string()),
            &ListNotificationsFilters {
                kind: Some(NotificationKindMatcher::AnyOf(vec![TRIP_NOTIFICATION_KIND])),
                ..ListNotificationsFilters::default()
            },
        )
        .await?;
    Ok(pages
        .into_iter()
        .filter(|page| page.payload.extras["type"] == TRIP_EXTRAS_TYPE)
        .collect())
}

/// Every trip page of the organization's two people.
async fn trip_pages(db_path: &Path) -> anyhow::Result<Vec<ah_notification_routing::Notification>> {
    let mut pages = trip_pages_for(db_path, FINANCE_OWNER_ACCOUNT).await?;
    pages.extend(trip_pages_for(db_path, FOUNDER_ACCOUNT).await?);
    Ok(pages)
}

/// The trip pages, once there are at least `count` (the page is published
/// off the dispatch's spend lock, so it lands just after the refusal).
async fn trip_pages_eventually(
    db_path: &Path,
    count: usize,
) -> anyhow::Result<Vec<ah_notification_routing::Notification>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let pages = trip_pages(db_path).await?;
        if pages.len() >= count || tokio::time::Instant::now() >= deadline {
            return Ok(pages);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Assert that the trip pages stay exactly `count` for a while after the
/// last measurement: a page a measurement started lands within milliseconds,
/// so a second page for the same trip would show here.
async fn assert_trip_pages_stay(db_path: &Path, count: usize, when: &str) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(1_500);
    loop {
        let pages = trip_pages(db_path).await?;
        assert_eq!(pages.len(), count, "{when}: {pages:#?}");
        if tokio::time::Instant::now() >= deadline {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The M7 scenario: a server with a `solo-full-company` workspace (two
/// people) and a task on [`M6_MODEL`] running for it.
struct TripScenario {
    temp: tempfile::TempDir,
    server: RunningServer,
    db_path: std::path::PathBuf,
    workspace: String,
    task_id: String,
    token: String,
    ceiling_usd: f64,
    /// `circuit_breaker_escalation_people()` of the workspace's configuration.
    escalation_people: Vec<String>,
}

async fn trip_scenario() -> anyhow::Result<TripScenario> {
    let temp = tempfile::tempdir()?;
    let server = Box::pin(start_server(temp.path())).await?;
    let db_path = temp.path().join("rest.sqlite");
    let workspace = create_catalog_workspace(&server, "breaker-page").await?;
    let (config, ceiling_usd) = m7_workspace_config()?;
    let escalation_people = ah_org_context::OrgContext::from_workspace_config(&config)?
        .circuit_breaker_escalation_people()
        .into_iter()
        .map(str::to_string)
        .collect();
    put_workspace_layer(&db_path, &workspace, config).await?;
    let task_id = Box::pin(create_workspace_task(
        &server,
        &temp.path().join("paged"),
        &workspace,
    ))
    .await?;
    let token = server.manager_token(&task_id);
    Ok(TripScenario {
        temp,
        server,
        db_path,
        workspace,
        task_id,
        token,
        ceiling_usd,
        escalation_people,
    })
}

/// Tripping a template-configured workspace breaker creates exactly one
/// escalation page, addressed to the `spend.approve` chain's people in chain
/// order and delivered to the first of them with an account. Three more
/// turns and dispatches after the trip, and a server restart, create none; a
/// trip in the next window creates one more. A workspace with a ceiling and
/// nobody reachable on its `spend.approve` (or `default`) chain is refused
/// when its configuration is resolved, rather than tripping with nobody to
/// page.
///
/// "A further turn" is a settled ledger turn followed by a dispatch: the
/// breaker is measured at dispatch (M6, Spec Changes D), so a turn alone
/// measures nothing.
///
/// Each phase is its own boxed future, as in M6 (the debug build's 2 MiB
/// test-thread stack).
#[tokio::test]
async fn test_workspace_breaker_trip_pages_the_spend_approve_chain_once_per_window()
-> anyhow::Result<()> {
    let mut scenario = Box::pin(trip_scenario()).await?;
    assert_eq!(
        scenario.escalation_people,
        ["fiona", "zahary"],
        "the chain's people in chain order, not the roster's or the default chain's"
    );
    Box::pin(armed_pages_nobody(&scenario)).await?;
    Box::pin(the_trip_pages_the_chain_once(&scenario)).await?;
    Box::pin(further_turns_page_nothing(&scenario)).await?;
    Box::pin(a_workspace_without_a_chain_is_refused_at_configuration(
        &scenario,
    ))
    .await?;
    Box::pin(a_restart_pages_nothing(&mut scenario)).await?;
    Box::pin(the_next_window_pages_once_more(&scenario)).await?;
    stop(scenario.server).await;
    Ok(())
}

/// 99% of the ceiling: armed, admitted, and nobody is paged.
async fn armed_pages_nobody(s: &TripScenario) -> anyhow::Result<()> {
    for share in [1_000_000_000u64, 1_000_000_000, 475_000_000] {
        record_priced_turn(&s.db_path, &s.task_id, "ledger-turns", share).await?;
    }
    let (status, body) = Box::pin(spawn_implementation(
        &s.server,
        &s.token,
        &s.task_id,
        "Implement it.",
    ))
    .await?;
    assert_eq!(status, StatusCode::CREATED, "armed at 99% admits: {body}");
    let admitted = body["id"].as_str().unwrap_or_default().to_string();
    s.server.end_session(&admitted, SessionStatus::Completed).await;
    // M6-4 (b), the operator's answer of 2026-11-24: armed, work the price
    // table cannot price counts as zero. An ask reserves no USD amount, so
    // the breaker admits it and it reaches the fan-out, which this server
    // does not have (503), instead of being refused (429).
    let (status, body) = Box::pin(post_ask(&s.server, &s.token)).await?;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "an armed breaker counts an ask as zero: {body}"
    );
    assert_trip_pages_stay(&s.db_path, 0, "an armed breaker pages nobody").await
}

/// The turn that reaches the ceiling: the next dispatch is refused, records
/// the trip and pages the chain once.
async fn the_trip_pages_the_chain_once(s: &TripScenario) -> anyhow::Result<()> {
    use ah_local_db::WorkspaceBreakerState;
    record_priced_turn(&s.db_path, &s.task_id, "ledger-turns", 25_000_000).await?;
    let (status, refusal) = Box::pin(spawn_implementation(
        &s.server,
        &s.token,
        &s.task_id,
        "Implement the next change.",
    ))
    .await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{refusal}");
    let records = recorded_breaker(&s.db_path, &s.workspace).await?;
    let tripped = recorded_monthly(&records).expect("the monthly epoch is recorded").clone();
    assert_eq!(tripped.state, WorkspaceBreakerState::Tripped, "{records:?}");

    let pages = trip_pages_eventually(&s.db_path, 1).await?;
    assert_eq!(pages.len(), 1, "one page for the trip: {pages:#?}");
    let page = &pages[0];
    assert_eq!(
        page.recipient,
        ah_notification_routing::NotificationRecipient::User(FINANCE_OWNER_ACCOUNT.to_string()),
        "the first person of the chain is paged"
    );
    let extras = &page.payload.extras;
    assert_eq!(extras["recipients"], json!(s.escalation_people), "{extras}");
    assert_eq!(extras["person"], "fiona", "{extras}");
    assert_eq!(
        extras["escalationChain"],
        json!(["finance_legal_owner", "founder_owner"]),
        "{extras}"
    );
    assert_eq!(extras["humanOfLastResort"], "founder_owner", "{extras}");
    assert_eq!(extras["workspaceId"], s.workspace.as_str(), "{extras}");
    assert_eq!(extras["template"], "solo-full-company", "{extras}");
    assert_eq!(extras["window"], "monthly", "{extras}");
    assert_eq!(extras["windowStartMs"], tripped.window_start_ms, "{extras}");
    assert_eq!(
        extras["ceilingMicrodollars"].as_f64(),
        Some(s.ceiling_usd * 1_000_000.0),
        "{extras}"
    );
    assert_eq!(extras["trippedAtMs"], tripped.measured_at_ms, "{extras}");
    // M7 part 2 (spec item 11): the page offers the approval of its window,
    // which is a route, not an answer to the page.
    assert!(
        !page.expect_response,
        "the approval is a route, not a response"
    );
    assert_eq!(
        extras["approval"]["route"],
        format!("/api/v1/workspaces/{}/breaker/approve", s.workspace),
        "{extras}"
    );
    assert_eq!(extras["approval"]["window"], "monthly", "{extras}");
    assert!(
        trip_pages_for(&s.db_path, FOUNDER_ACCOUNT).await?.is_empty(),
        "the human of last resort is not paged while an earlier person is reachable"
    );
    Ok(())
}

/// Three more turns after the trip, each followed by a refused dispatch:
/// the trip is recorded once and paged once.
async fn further_turns_page_nothing(s: &TripScenario) -> anyhow::Result<()> {
    let before = recorded_breaker(&s.db_path, &s.workspace).await?;
    for n in 0..3 {
        record_priced_turn(&s.db_path, &s.task_id, "ledger-turns", 1_000_000).await?;
        let (status, body) = Box::pin(spawn_implementation(
            &s.server,
            &s.token,
            &s.task_id,
            &format!("Try again ({n})."),
        ))
        .await?;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    }
    assert_eq!(
        recorded_breaker(&s.db_path, &s.workspace).await?,
        before,
        "the trip is recorded once"
    );
    assert_trip_pages_stay(&s.db_path, 1, "three turns after the trip").await
}

/// Negative control: a workspace with a breaker ceiling and nobody reachable
/// on its `spend.approve` (else `default`) chain is refused when its
/// configuration is resolved, whatever its autonomy mode: its org-chart
/// answers 422 and a dispatch into it 500, so its breaker, which the
/// organization's spend has passed, records nothing and pages nobody. Two such
/// workspaces: a `zero-human` one with no chain, and a `department-owner` one
/// whose chain's people are bound to no account (Spend Circuit-Breakers
/// M7-2 (a)).
async fn a_workspace_without_a_chain_is_refused_at_configuration(
    s: &TripScenario,
) -> anyhow::Result<()> {
    let (mut no_chain, _) = m7_workspace_config()?;
    no_chain["workspace_template"]["autonomy_mode"] = json!("zero-human");
    no_chain["org"]["escalation"] = json!({});
    let (mut unbound, _) = m7_workspace_config()?;
    assert_eq!(
        unbound["workspace_template"]["autonomy_mode"],
        "department-owner"
    );
    for person in unbound["org"]["people"].as_array_mut().expect("people") {
        person.as_object_mut().expect("person").remove("ah-user-ids");
    }
    for (name, config) in [("nobody-to-page", no_chain), ("nobody-bound", unbound)] {
        assert!(
            matches!(
                ah_org_context::OrgContext::from_workspace_config(&config),
                Err(ah_org_context::OrgContextError::Governance { ref key, .. })
                    if key == "org.escalation.spend.approve"
            ),
            "{name}: the configuration is refused for its spend.approve chain"
        );
        let workspace = create_catalog_workspace(&s.server, name).await?;
        put_workspace_layer(&s.db_path, &workspace, config).await?;
        let chart = Client::new()
            .get(s.server.api_url(&format!("/workspaces/{workspace}/org-chart")))
            .send()
            .await?;
        assert_eq!(chart.status(), StatusCode::UNPROCESSABLE_ENTITY, "{name}");
        let task_id = Box::pin(create_workspace_task(
            &s.server,
            &s.temp.path().join(name),
            &workspace,
        ))
        .await?;
        let (status, body) = Box::pin(spawn_implementation(
            &s.server,
            &s.server.manager_token(&task_id),
            &task_id,
            "Implement it.",
        ))
        .await?;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{name}: {body}");
        assert!(
            recorded_breaker(&s.db_path, &workspace).await?.is_empty(),
            "{name}: an unresolved configuration measures no breaker"
        );
    }
    assert_trip_pages_stay(&s.db_path, 1, "a workspace with nobody to page").await
}

/// A restart, and a dispatch into the tripped workspace after it: no page.
async fn a_restart_pages_nothing(s: &mut TripScenario) -> anyhow::Result<()> {
    let restarted = Box::pin(start_server(s.temp.path())).await?;
    let previous = std::mem::replace(&mut s.server, restarted);
    stop(previous).await;
    s.token = s.server.manager_token(&s.task_id);
    let (status, body) = Box::pin(spawn_implementation(
        &s.server,
        &s.token,
        &s.task_id,
        "Implement it after the restart.",
    ))
    .await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_trip_pages_stay(&s.db_path, 1, "after a restart").await
}

/// The next month's window trips too: one more page, for that epoch, and a
/// second measurement of it pages nothing.
async fn the_next_window_pages_once_more(s: &TripScenario) -> anyhow::Result<()> {
    use ah_domain_types::spend::SpendWindowKind;
    use ah_local_db::WorkspaceBreakerState;
    let now = chrono::Utc::now().timestamp_millis();
    let this_month = SpendWindowKind::Monthly.window_start_ms(now);
    let next_month = SpendWindowKind::Monthly.window_start_ms(this_month + 32 * 86_400_000);
    let ceiling = (s.ceiling_usd * 1_000_000.0) as u64;
    record_priced_turn_at(
        &s.db_path,
        &s.task_id,
        "next-month",
        ceiling,
        next_month + 1_000,
    )
    .await?;
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    for at in [next_month + 2_000, next_month + 3_000] {
        let readings = ah_rest_server::test_harness::measure_workspace_breaker_at(
            &s.server.state,
            &org,
            &s.workspace,
            at,
        )
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
        let monthly = readings
            .iter()
            .find(|reading| reading.window_kind == SpendWindowKind::Monthly)
            .expect("the monthly window is measured");
        assert_eq!(
            monthly.state,
            WorkspaceBreakerState::Tripped,
            "{readings:?}"
        );
        assert_eq!(monthly.window_start_ms, next_month, "{readings:?}");
    }
    let pages = trip_pages_eventually(&s.db_path, 2).await?;
    assert_eq!(pages.len(), 2, "one page per window epoch: {pages:#?}");
    let epochs: HashSet<i64> = pages
        .iter()
        .filter_map(|page| page.payload.extras["windowStartMs"].as_i64())
        .collect();
    assert_eq!(epochs, HashSet::from([this_month, next_month]));
    assert_trip_pages_stay(&s.db_path, 2, "a second measurement of the next window").await
}

/// A trip recorded by a server that stopped before its page was stored is
/// paged by the next measurement of that epoch (the next dispatch into the
/// workspace), once.
#[tokio::test]
async fn a_trip_recorded_without_its_page_is_paged_at_the_next_dispatch() -> anyhow::Result<()> {
    Box::pin(recorded_trip_is_paged_after_a_crash()).await
}

async fn recorded_trip_is_paged_after_a_crash() -> anyhow::Result<()> {
    use ah_domain_types::spend::SpendWindowKind;
    use ah_local_db::{WorkspaceBreakerReading, WorkspaceBreakerState, WorkspaceBreakerStore};
    let s = Box::pin(trip_scenario()).await?;
    let ceiling = (s.ceiling_usd * 1_000_000.0) as u64;
    record_priced_turn(&s.db_path, &s.task_id, "ledger-turns", ceiling).await?;
    // What the measurement that tripped the breaker recorded before the
    // server stopped: the monthly epoch tripped at the ceiling, and no page.
    let now = chrono::Utc::now().timestamp_millis();
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let db = open_server_db(&s.db_path).await?;
    let store = WorkspaceBreakerStore::new(db.pool());
    for (kind, state, ceiling) in [
        (
            SpendWindowKind::Daily,
            WorkspaceBreakerState::Unlimited,
            None,
        ),
        (
            SpendWindowKind::Monthly,
            WorkspaceBreakerState::Tripped,
            Some(ceiling),
        ),
    ] {
        assert!(
            store
                .record(&WorkspaceBreakerReading {
                    org_id: org.clone(),
                    workspace_uid: s.workspace.clone(),
                    window_kind: kind,
                    window_start_ms: kind.window_start_ms(now),
                    state,
                    ceiling_microdollars: ceiling,
                    spent_microdollars: ceiling.unwrap_or(0),
                    measured_at_ms: now,
                })
                .await?
        );
    }
    assert_trip_pages_stay(&s.db_path, 0, "the recorded trip has no page yet").await?;

    for prompt in ["Implement it.", "Implement it again."] {
        let (status, body) = Box::pin(spawn_implementation(
            &s.server, &s.token, &s.task_id, prompt,
        ))
        .await?;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    }
    let pages = trip_pages_eventually(&s.db_path, 1).await?;
    assert_eq!(pages.len(), 1, "{pages:#?}");
    assert_eq!(pages[0].payload.extras["trippedAtMs"], now);
    assert_trip_pages_stay(&s.db_path, 1, "a second dispatch after the recovery").await?;
    stop(s.server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// M7 round H1: the trip page escalates down the chain (the operator's answer
// M7-3 (b) of 2026-11-29).
//
// Mocks: none. The trips are recorded and paged by the real measurement
// (`ah_rest_server::test_harness::measure_workspace_breaker_at`, the one a
// dispatch runs) over the SQLite ledger and notification store; the page is
// acknowledged through the real `POST /api/v1/notifications/{id}/acknowledge`
// route. The escalation timeout is reached by running the escalator's pass at
// a chosen time (`ah_rest_server::test_harness::escalate_trip_pages_at`, the
// pass the server's trip escalator runs at the wall clock), never by
// sleeping.
// ---------------------------------------------------------------------------

/// One day, in milliseconds.
const ESCALATION_DAY_MS: i64 = 86_400_000;

/// The test's clock, pinned to window epochs rather than to the wall clock,
/// so that no run depends on the date it starts at.
///
/// A trip page is stored at the wall clock (the notification store stamps
/// its `created_at`), while the escalator escalates only the trips of the
/// window epochs current at the time it is given. So the trips are recorded
/// in two whole months ahead of the wall clock (`first_month`, the month
/// after next, and `second_month`, the one after it), and the timeout is set
/// so that a page stored when the test starts falls due one day into
/// `first_month`. Every time the test passes to the escalator is then inside
/// the epoch it means, however close to the end of a month the run starts,
/// and the server's own escalator, which runs at the wall clock, never sees
/// those trips as current.
struct EscalationClock {
    /// The start of the month of the trip that escalates.
    first_month: i64,
    /// The start of the month of the trip that is acknowledged.
    second_month: i64,
    /// `[spend] breaker_escalation_after_secs`, as configured.
    after_secs: i64,
}

impl EscalationClock {
    fn pinned() -> EscalationClock {
        use ah_domain_types::spend::SpendWindowKind;
        // A month start plus 32 days falls in the next month: months have
        // 28 to 31 days.
        let month_after =
            |start: i64| SpendWindowKind::Monthly.window_start_ms(start + 32 * ESCALATION_DAY_MS);
        let now = chrono::Utc::now().timestamp_millis();
        let first_month = month_after(month_after(SpendWindowKind::Monthly.window_start_ms(now)));
        let second_month = month_after(first_month);
        let after_secs = (first_month + ESCALATION_DAY_MS - now) / 1_000;
        EscalationClock {
            first_month,
            second_month,
            after_secs,
        }
    }

    /// When a page stored at `stored_at_ms` falls due.
    fn due(&self, stored_at_ms: i64) -> i64 {
        stored_at_ms + self.after_secs * 1_000
    }
}

/// When `page` was stored, Unix milliseconds: the escalation timer's start.
fn stored_at_ms(page: &ah_notification_routing::Notification) -> i64 {
    page.created_at.timestamp_millis()
}

/// Run one pass of the trip escalation at `now_ms`.
async fn escalate_at(
    server: &RunningServer,
    now_ms: i64,
) -> anyhow::Result<Vec<ah_rest_server::workspace_breaker_escalation::EscalationPage>> {
    ah_rest_server::test_harness::escalate_trip_pages_at(&server.state, now_ms).await
}

/// Trip the workspace's monthly breaker in the month starting at
/// `month_start`: a turn of the whole ceiling, then the measurement a
/// dispatch would run, both just after the month starts.
async fn trip_in_month(s: &TripScenario, month_start: i64, session: &str) -> anyhow::Result<()> {
    let ceiling = (s.ceiling_usd * 1_000_000.0) as u64;
    record_priced_turn_at(
        &s.db_path,
        &s.task_id,
        session,
        ceiling,
        month_start + 1_000,
    )
    .await?;
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    ah_rest_server::test_harness::measure_workspace_breaker_at(
        &s.server.state,
        &org,
        &s.workspace,
        month_start + 2_000,
    )
    .await
    .map_err(|error| anyhow::anyhow!("{error}"))?;
    Ok(())
}

/// A trip page nobody acknowledges escalates down the `spend.approve` chain
/// after `[spend] breaker_escalation_after_secs`:
///
/// - a page before its timeout does not escalate, nor one whose trip's epoch
///   is over;
/// - the escalation survives a restart, because its timer is the stored page
///   time: the first pass of a new server after the timeout pages the next
///   person, exactly once however often it runs;
/// - the end of the chain stops: past the human of last resort nobody more
///   is paged;
/// - an acknowledged page does not escalate (a later month's trip,
///   acknowledged through the REST route, stays one page after its timeout).
///
/// The chain is the `solo-full-company` template's: `fiona` (finance owner),
/// then `zahary` (founder, the human of last resort). The times are pinned
/// to window epochs ([`EscalationClock`]), so the run is the same whatever
/// date it starts at.
#[tokio::test]
async fn test_an_unacknowledged_trip_page_escalates_down_the_chain() -> anyhow::Result<()> {
    let clock = EscalationClock::pinned();
    assert_ne!(
        clock.after_secs,
        i64::try_from(ah_org_context::spend_policy::DEFAULT_BREAKER_ESCALATION_AFTER_SECS)?,
        "the configured timeout is not the default, so the pass is shown to read it"
    );
    let mut scenario = Box::pin(trip_scenario()).await?;
    install_org_caps(
        &scenario.db_path,
        json!({ "spend": { "breaker_escalation_after_secs": clock.after_secs } }),
    )
    .await?;
    let first = Box::pin(trip_and_first_page(&scenario, &clock)).await?;
    Box::pin(no_escalation_before_the_timeout(&scenario, &clock, &first)).await?;
    Box::pin(escalation_survives_a_restart(&mut scenario, &clock, &first)).await?;
    Box::pin(the_end_of_the_chain_stops(&scenario, &clock)).await?;
    Box::pin(an_acknowledged_page_does_not_escalate(&scenario, &clock)).await?;
    stop(scenario.server).await;
    Ok(())
}

/// The trip: one page, to the first person of the chain (index 0), falling
/// due inside the trip's epoch.
async fn trip_and_first_page(
    s: &TripScenario,
    clock: &EscalationClock,
) -> anyhow::Result<ah_notification_routing::Notification> {
    Box::pin(trip_in_month(s, clock.first_month, "first-month")).await?;
    let pages = trip_pages_eventually(&s.db_path, 1).await?;
    assert_eq!(pages.len(), 1, "one page for the trip: {pages:#?}");
    let page = pages[0].clone();
    assert_eq!(
        page.recipient,
        ah_notification_routing::NotificationRecipient::User(FINANCE_OWNER_ACCOUNT.to_string())
    );
    assert_eq!(page.payload.extras["person"], "fiona");
    assert_eq!(page.payload.extras["recipientIndex"], 0);
    assert_eq!(page.payload.extras["windowStartMs"], clock.first_month);
    // Vacuity guard: the timeout ends inside the trip's epoch, a day after it
    // starts, so the passes below are told apart by the timer alone.
    let due = clock.due(stored_at_ms(&page));
    assert!(
        (clock.first_month..clock.second_month - ESCALATION_DAY_MS).contains(&(due - 1)),
        "the page falls due inside the first month: {due}"
    );
    Ok(page)
}

/// One millisecond before the timeout, nothing is escalated.
async fn no_escalation_before_the_timeout(
    s: &TripScenario,
    clock: &EscalationClock,
    first: &ah_notification_routing::Notification,
) -> anyhow::Result<()> {
    let due = clock.due(stored_at_ms(first));
    let paged = escalate_at(&s.server, due - 1).await?;
    assert!(paged.is_empty(), "before the timeout: {paged:?}");
    // Past the timeout but after the trip's epoch: the window rolled over
    // and the breaker admits work again, so the trip is not escalated.
    let later = clock.second_month + ESCALATION_DAY_MS;
    assert!(later > due);
    let paged = escalate_at(&s.server, later).await?;
    assert!(paged.is_empty(), "after the trip's epoch: {paged:?}");
    assert_trip_pages_stay(&s.db_path, 1, "before the timeout").await
}

/// A new server over the same database escalates at the stored page's
/// timeout: the next person, once, whatever the number of passes.
async fn escalation_survives_a_restart(
    s: &mut TripScenario,
    clock: &EscalationClock,
    first: &ah_notification_routing::Notification,
) -> anyhow::Result<()> {
    let restarted = Box::pin(start_server(s.temp.path())).await?;
    let previous = std::mem::replace(&mut s.server, restarted);
    stop(previous).await;
    s.token = s.server.manager_token(&s.task_id);

    let due = clock.due(stored_at_ms(first));
    let paged = escalate_at(&s.server, due).await?;
    assert_eq!(paged.len(), 1, "the next person is paged: {paged:?}");
    assert_eq!(paged[0].person, "zahary");
    assert_eq!(paged[0].recipient_index, 1);
    assert_eq!(paged[0].workspace_uid, s.workspace);
    assert_eq!(paged[0].window_start_ms, clock.first_month);
    for again in [due, due + 1_000] {
        let paged = escalate_at(&s.server, again).await?;
        assert!(
            paged.is_empty(),
            "the escalation page is sent once: {paged:?}"
        );
    }
    let pages = trip_pages(&s.db_path).await?;
    assert_eq!(pages.len(), 2, "{pages:#?}");
    let escalated = trip_pages_for(&s.db_path, FOUNDER_ACCOUNT).await?;
    assert_eq!(escalated.len(), 1, "{escalated:#?}");
    let extras = &escalated[0].payload.extras;
    assert_eq!(extras["person"], "zahary", "{extras}");
    assert_eq!(extras["recipientIndex"], 1, "{extras}");
    assert_eq!(extras["escalatedFrom"], "fiona", "{extras}");
    assert_eq!(extras["escalationAfterSecs"], clock.after_secs, "{extras}");
    assert_eq!(
        extras["windowStartMs"],
        first.payload.extras["windowStartMs"]
    );
    assert_eq!(escalated[0].correlation_id, first.correlation_id);
    assert_eq!(
        trip_pages_for(&s.db_path, FINANCE_OWNER_ACCOUNT).await?.len(),
        1,
        "the first person is not paged again"
    );
    Ok(())
}

/// The human of last resort's page, unacknowledged past its own timeout,
/// pages nobody more. Both passes are inside the trip's epoch, so only the
/// end of the chain stops them.
async fn the_end_of_the_chain_stops(
    s: &TripScenario,
    clock: &EscalationClock,
) -> anyhow::Result<()> {
    let last = trip_pages_for(&s.db_path, FOUNDER_ACCOUNT).await?;
    let due = clock.due(stored_at_ms(&last[0]));
    for at in [due, due + ESCALATION_DAY_MS] {
        assert!(at < clock.second_month, "inside the trip's epoch: {at}");
        let paged = escalate_at(&s.server, at).await?;
        assert!(paged.is_empty(), "past the end of the chain: {paged:?}");
    }
    assert_trip_pages_stay(&s.db_path, 2, "past the end of the chain").await
}

/// The next month's trip pages the first person again; acknowledged through
/// the REST route, its page does not escalate after the timeout.
async fn an_acknowledged_page_does_not_escalate(
    s: &TripScenario,
    clock: &EscalationClock,
) -> anyhow::Result<()> {
    use ah_notification_routing::{DeliveryState, NotificationStore};
    Box::pin(trip_in_month(s, clock.second_month, "second-month")).await?;
    let pages = trip_pages_eventually(&s.db_path, 3).await?;
    assert_eq!(pages.len(), 3, "{pages:#?}");
    let page = pages
        .iter()
        .find(|page| page.payload.extras["windowStartMs"] == clock.second_month)
        .expect("the second month's trip is paged")
        .clone();
    assert_eq!(page.payload.extras["person"], "fiona");

    // The page is acknowledged once it is delivered, as its recipient sees
    // it. It is published off the measurement's spend lock, so its row can
    // exist before its delivery does; an acknowledgement then finds no
    // delivery to record on (issues/2026-11-29-an-acknowledgement-before-
    // or-during-a-notifications-delivery-is-lost.org).
    let store =
        NotificationStore::open_at_url(&format!("sqlite:{}", s.db_path.to_string_lossy())).await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let deliveries = store.list_deliveries(page.id).await?;
        if deliveries.iter().any(|delivery| delivery.state == DeliveryState::Delivered) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the page is delivered: {deliveries:#?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let response = Client::new()
        .post(s.server.api_url(&format!("/notifications/{}/acknowledge", page.id)))
        .json(&json!({}))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    // Vacuity guard: the acknowledgement is recorded on a delivery of the
    // page, the state the escalation reads.
    let deliveries = store.list_deliveries(page.id).await?;
    assert!(
        deliveries.iter().any(|delivery| delivery.state == DeliveryState::Acknowledged),
        "{deliveries:#?}"
    );

    // Past the page's timeout and inside its epoch: only the acknowledgement
    // can stop the escalation.
    let overdue = clock.second_month + 2 * ESCALATION_DAY_MS;
    assert!(overdue >= clock.due(stored_at_ms(&page)));
    let paged = escalate_at(&s.server, overdue).await?;
    assert!(
        paged.is_empty(),
        "an acknowledged page does not escalate: {paged:?}"
    );
    assert_trip_pages_stay(&s.db_path, 3, "after an acknowledged page's timeout").await
}

// ---------------------------------------------------------------------------
// M7 part 2: the trip's approval (spec § "Workspace-Template Circuit
// Breaker", item 11).
//
// Mocks: none. A real server over SQLite: the workspace is a catalog row and a
// configuration layer written as their production writers write them, the
// spend is ledger turns as the proxies' settlement stores them, the breaker is
// measured as a dispatch measures it
// (`ah_rest_server::test_harness::measure_workspace_breaker_at`, at the wall
// clock), and the approvals go through the real route, authenticated by
// per-user API keys (the server's own account binding).
// ---------------------------------------------------------------------------

/// The shared key of the approval scenarios' server: an authenticated caller
/// who is no person of the organization.
const BREAKER_OPERATOR_KEY: &str = "m7i-operator-key";
/// Fiona's per-user key: the finance owner, first of the `spend.approve`
/// chain, with a $2,500 monthly envelope.
const FIONA_KEY: &str = "m7i-fiona-key";
/// Zahary's per-user key: the founder, the human of last resort, with a
/// $2,500 monthly envelope.
const ZAHARY_KEY: &str = "m7i-zahary-key";
/// Mark's per-user key: the marketing owner, who does not hold
/// `spend.approve`.
const MARK_KEY: &str = "m7i-mark-key";
/// Mark's account.
const MARKETING_OWNER_ACCOUNT: &str = "88888888-8888-4888-8888-888888888888";

/// The per-user keys of the approval scenarios, key to account.
fn breaker_approver_keys() -> HashMap<String, String> {
    HashMap::from([
        (FIONA_KEY.to_string(), FINANCE_OWNER_ACCOUNT.to_string()),
        (ZAHARY_KEY.to_string(), FOUNDER_ACCOUNT.to_string()),
        (MARK_KEY.to_string(), MARKETING_OWNER_ACCOUNT.to_string()),
    ])
}

/// A client presenting `key` on every request.
fn keyed_client(key: &str) -> anyhow::Result<Client> {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::AUTHORIZATION,
        format!("ApiKey {key}").parse()?,
    );
    Ok(Client::builder().default_headers(headers).no_proxy().build()?)
}

/// The M7 configuration (fiona, then zahary, in the `spend.approve` chain)
/// with mark, who holds no `spend.approve`, and, when `daily` is given, a
/// daily ceiling beside the template's $2,500 monthly one.
fn breaker_approval_config(daily: Option<f64>) -> anyhow::Result<Value> {
    let (mut config, _) = m7_workspace_config()?;
    config["org"]["people"]
        .as_array_mut()
        .ok_or_else(|| anyhow::anyhow!("the M7 configuration lists people"))?
        .push(json!({
            "id": "mark",
            "roles": ["marketing_owner"],
            "ah-user-ids": [MARKETING_OWNER_ACCOUNT]
        }));
    if let Some(daily) = daily {
        config["extensions"]["solo-full-company"]["options"]["daily_spend_cap_usd"] = json!(daily);
    }
    Ok(config)
}

/// Register catalog workspace `uid` in the default tenant, as
/// `POST /api/v1/workspaces` does.
async fn register_catalog_workspace(server: &RunningServer, uid: &str) -> anyhow::Result<()> {
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let mut tx = server.state.db.begin_tenant_tx(&org).await?;
    let created = ah_local_db::WorkspaceCatalog::create(tx.as_mut(), &org, None, uid, uid).await?;
    tx.commit().await?;
    anyhow::ensure!(
        matches!(created, ah_local_db::CreateOutcome::Created(_)),
        "workspace {uid} is created: {created:?}"
    );
    Ok(())
}

/// A server whose per-user keys authenticate fiona, zahary and mark, and a
/// catalog workspace configured by [`breaker_approval_config`].
struct ApprovalScenario {
    _temp: tempfile::TempDir,
    server: RunningServer,
    db_path: std::path::PathBuf,
    db: ah_local_db::Database,
    workspace: String,
}

async fn approval_scenario(daily: Option<f64>) -> anyhow::Result<ApprovalScenario> {
    let temp = tempfile::tempdir()?;
    let server = Box::pin(start_server_with_keys(
        temp.path(),
        Some(BREAKER_OPERATOR_KEY),
        Some(breaker_approver_keys()),
    ))
    .await?;
    let db_path = temp.path().join("rest.sqlite");
    let workspace = ah_core::workspace::WorkspaceUid::generate().as_str().to_string();
    register_catalog_workspace(&server, &workspace).await?;
    put_workspace_layer(&db_path, &workspace, breaker_approval_config(daily)?).await?;
    let db = open_server_db(&db_path).await?;
    Ok(ApprovalScenario {
        _temp: temp,
        server,
        db_path,
        db,
        workspace,
    })
}

/// `POST /api/v1/workspaces/{workspace}/breaker/approve` with `body`: the
/// status and the response body.
async fn approve_breaker(
    http: &Client,
    server: &RunningServer,
    workspace: &str,
    body: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = http
        .post(server.api_url(&format!("/workspaces/{workspace}/breaker/approve")))
        .json(&body)
        .send()
        .await?;
    let status = response.status();
    Ok((status, response.json().await.unwrap_or(Value::Null)))
}

/// Measure the workspace's breaker now, as a dispatch does: each window's
/// state, `(daily, monthly)`.
async fn breaker_states_now(
    server: &RunningServer,
    workspace: &str,
) -> anyhow::Result<(
    ah_local_db::WorkspaceBreakerState,
    ah_local_db::WorkspaceBreakerState,
)> {
    use ah_domain_types::spend::SpendWindowKind;
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let readings = ah_rest_server::test_harness::measure_workspace_breaker_at(
        &server.state,
        &org,
        workspace,
        chrono::Utc::now().timestamp_millis(),
    )
    .await
    .map_err(|error| anyhow::anyhow!("{error}"))?;
    let state_of = |kind: SpendWindowKind| {
        readings
            .iter()
            .find(|reading| reading.window_kind == kind)
            .map(|reading| reading.state)
            .ok_or_else(|| anyhow::anyhow!("the {} window is measured", kind.as_str()))
    };
    Ok((
        state_of(SpendWindowKind::Daily)?,
        state_of(SpendWindowKind::Monthly)?,
    ))
}

/// The `spend_budget_overrides` rows in the order they were written:
/// `(scope kind, window, delta, approver, approval id)`.
async fn breaker_overrides(
    db: &ah_local_db::Database,
) -> anyhow::Result<Vec<(String, String, Option<i64>, Option<String>, Option<String>)>> {
    Ok(sqlx::query_as(
        "SELECT scope_kind, window_kind, delta_microdollars, approved_by_person_id, approval_id \
         FROM spend_budget_overrides ORDER BY created_at_ms, override_id",
    )
    .fetch_all(db.pool())
    .await?)
}

/// What `person` approved this month, as the envelope check sums it.
async fn envelope_used(db: &ah_local_db::Database, person: &str) -> anyhow::Result<u64> {
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let month_start = ah_domain_types::spend::SpendWindowKind::Monthly
        .window_start_ms(chrono::Utc::now().timestamp_millis());
    Ok(ah_local_db::SpendLedgerStore::new(db.pool())
        .approved_usd_microdollars_since(&org, person, month_start)
        .await?)
}

/// The organization's ledger turn of `microdollars` now (no proxy runs here).
async fn org_turn(s: &ApprovalScenario, microdollars: u64) -> anyhow::Result<()> {
    record_priced_turn(&s.db_path, "breaker-campaign", "ledger-turns", microdollars).await
}

/// M7 part 2 Verification `test_a_trip_is_approved_through_the_override_store_and_re_arms_the_breaker`:
/// the trip page offers the approval of its window; a `spend.approve`
/// holder's approval of it is an M5 override of the organization's window,
/// refused for anyone without the authority, for a top-up that would not
/// clear the window or would not raise it, for a window that is not tripped
/// and beyond the approver's envelope, each refusal writing nothing; a
/// recorded approval raises the ceiling in force, re-arms the breaker at
/// once (the escalation no longer lists the trip), and a later spend that
/// reaches the raised ceiling trips and pages again. An absolute top-up is
/// recorded as its difference from the ceiling in force.
///
/// Each phase is its own boxed future (the debug build's 2 MiB test-thread
/// stack, as in M6).
#[tokio::test]
async fn test_a_trip_is_approved_through_the_override_store_and_re_arms_the_breaker()
-> anyhow::Result<()> {
    let s = Box::pin(approval_scenario(None)).await?;
    Box::pin(an_armed_breaker_is_not_approved(&s)).await?;
    Box::pin(the_trip_page_offers_the_approval(&s)).await?;
    Box::pin(refused_approvals_write_nothing(&s)).await?;
    Box::pin(an_approval_raises_and_re_arms(&s)).await?;
    Box::pin(a_re_trip_is_paged_and_set_as_a_difference(&s)).await?;
    Box::pin(the_envelope_bounds_the_approval(&s)).await?;
    stop(s.server).await;
    Ok(())
}

/// Negative control: at 99% of the ceiling the breaker is armed, and an
/// approval of it is `409 breaker_not_tripped`, writing nothing.
async fn an_armed_breaker_is_not_approved(s: &ApprovalScenario) -> anyhow::Result<()> {
    use ah_local_db::WorkspaceBreakerState::{Armed, Unlimited};
    org_turn(s, 2_475_000_000).await?;
    assert_eq!(
        breaker_states_now(&s.server, &s.workspace).await?,
        (Unlimited, Armed)
    );
    let (status, body) = approve_breaker(
        &keyed_client(FIONA_KEY)?,
        &s.server,
        &s.workspace,
        json!({ "window": "monthly", "unit": "usd", "mode": "add", "amount": 100_000_000 }),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "breaker_not_tripped", "{body}");
    assert!(breaker_overrides(&s.db).await?.is_empty());
    Ok(())
}

/// The turn that reaches the ceiling trips the breaker; its page, to fiona,
/// names the approval of the monthly window and quotes no dollar amount.
async fn the_trip_page_offers_the_approval(s: &ApprovalScenario) -> anyhow::Result<()> {
    use ah_local_db::WorkspaceBreakerState::{Tripped, Unlimited};
    org_turn(s, 50_000_000).await?;
    assert_eq!(
        breaker_states_now(&s.server, &s.workspace).await?,
        (Unlimited, Tripped)
    );
    let pages = trip_pages_eventually(&s.db_path, 1).await?;
    assert_eq!(pages.len(), 1, "{pages:#?}");
    let page = &pages[0];
    let approval = &page.payload.extras["approval"];
    assert_eq!(approval["method"], "POST", "{approval}");
    assert_eq!(
        approval["route"],
        format!("/api/v1/workspaces/{}/breaker/approve", s.workspace),
        "{approval}"
    );
    assert_eq!(approval["window"], "monthly", "{approval}");
    let command = format!(
        "ah workspace approve-breaker {} --window monthly --approve-budget <delta>",
        s.workspace
    );
    assert_eq!(approval["command"], command.as_str(), "{approval}");
    let body = page.payload.body.as_deref().unwrap_or_default();
    assert!(
        body.contains(&command),
        "the text says how to approve: {body}"
    );
    assert!(!body.contains('$'), "no dollar figure (WUI-AREQ1): {body}");
    Ok(())
}

/// Every refused approval writes nothing and leaves the breaker tripped:
/// mark (no `spend.approve`) and the operator's shared key (no person of
/// the organization) are forbidden; a token top-up, a new ceiling that is
/// not above the spend, an addition that leaves the window reached, a
/// top-up of a window the breaker does not have and an unknown window are
/// refused.
async fn refused_approvals_write_nothing(s: &ApprovalScenario) -> anyhow::Result<()> {
    use ah_local_db::WorkspaceBreakerState::{Tripped, Unlimited};
    let monthly_add = |amount: u64| json!({ "window": "monthly", "unit": "usd", "mode": "add", "amount": amount });
    let (status, body) = approve_breaker(
        &keyed_client(MARK_KEY)?,
        &s.server,
        &s.workspace,
        monthly_add(100_000_000),
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "spend_approval_forbidden", "{body}");
    assert!(
        body["detail"].as_str().unwrap_or_default().contains("mark"),
        "{body}"
    );
    let (status, body) = approve_breaker(
        &keyed_client(BREAKER_OPERATOR_KEY)?,
        &s.server,
        &s.workspace,
        monthly_add(100_000_000),
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "spend_approval_forbidden", "{body}");
    assert_eq!(body["nextApprover"]["people"], json!(["fiona"]), "{body}");

    let fiona = keyed_client(FIONA_KEY)?;
    for (request, status_expected, code, why) in [
        (
            json!({ "window": "monthly", "unit": "tokens", "mode": "add", "amount": 1_000 }),
            StatusCode::UNPROCESSABLE_ENTITY,
            "spend_top_up_invalid",
            "a token top-up",
        ),
        (
            json!({ "window": "monthly", "unit": "usd", "mode": "set", "amount": 2_525_000_000u64 }),
            StatusCode::UNPROCESSABLE_ENTITY,
            "spend_top_up_invalid",
            "a new ceiling equal to the spend",
        ),
        (
            monthly_add(10_000_000),
            StatusCode::UNPROCESSABLE_ENTITY,
            "spend_top_up_invalid",
            "an addition that leaves the window reached",
        ),
        (
            json!({ "window": "monthly", "unit": "usd", "mode": "add", "amount": 100_000_000,
                    "topUps": [{ "level": "org", "unit": "usd", "amount": 5_000_000 }] }),
            StatusCode::UNPROCESSABLE_ENTITY,
            "spend_top_up_not_required",
            "a top-up of a daily window the breaker does not have",
        ),
    ] {
        let (status, body) = approve_breaker(&fiona, &s.server, &s.workspace, request).await?;
        assert_eq!(status, status_expected, "{why}: {body}");
        assert_eq!(body["error"], code, "{why}: {body}");
    }
    let (status, body) = approve_breaker(
        &fiona,
        &s.server,
        &s.workspace,
        json!({ "window": "weekly", "unit": "usd", "mode": "add", "amount": 100_000_000 }),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "an unknown window: {body}");
    assert!(
        breaker_overrides(&s.db).await?.is_empty(),
        "nothing was written"
    );
    assert_eq!(
        breaker_states_now(&s.server, &s.workspace).await?,
        (Unlimited, Tripped)
    );
    Ok(())
}

/// A top-up of the organization's monthly window that does not clear the
/// breaker ($5, an M5 approval of that window) leaves it tripped, and does
/// not stop the breaker's own approval. Fiona's +$100 is then recorded: one
/// more override of the organization's window, the ceiling in force $2,605
/// ($2,500 + $5 + $100), the breaker recorded `armed` by the approval
/// itself (so the trip escalation no longer lists it), and a second
/// approval finds nothing to approve.
async fn an_approval_raises_and_re_arms(s: &ApprovalScenario) -> anyhow::Result<()> {
    use ah_domain_types::spend::SpendWindowKind;
    use ah_local_db::WorkspaceBreakerState::{Armed, Tripped, Unlimited};
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let now = chrono::Utc::now().timestamp_millis();
    sqlx::query(
        "INSERT INTO spend_budget_overrides (override_id, org_id, scope_kind, scope_id, \
         window_kind, window_id, window_start_ms, unit, delta_microdollars, \
         approved_by_person_id, created_at_ms) \
         VALUES (?, ?, 'org', ?, 'monthly', '', ?, 'usd', 5000000, 'zahary', ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(&org)
    .bind(&org)
    .bind(SpendWindowKind::Monthly.window_start_ms(now))
    .bind(now)
    .execute(s.db.pool())
    .await?;
    assert_eq!(
        breaker_states_now(&s.server, &s.workspace).await?,
        (Unlimited, Tripped),
        "a $5 top-up leaves the breaker tripped at $2,525 of $2,505"
    );

    let fiona = keyed_client(FIONA_KEY)?;
    let (status, body) = approve_breaker(
        &fiona,
        &s.server,
        &s.workspace,
        json!({ "window": "monthly", "unit": "usd", "mode": "add", "amount": 100_000_000,
                "reason": "launch week" }),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["workspaceId"], s.workspace.as_str(), "{body}");
    assert_eq!(body["window"], "monthly", "{body}");
    assert_eq!(body["delta"], 100_000_000u64, "{body}");
    assert_eq!(body["newLimit"], 2_605_000_000u64, "{body}");
    assert_eq!(body["spent"], 2_525_000_000u64, "{body}");
    assert_eq!(body["approvedBy"], "fiona", "{body}");
    assert_eq!(
        body["state"], "armed",
        "the approval re-arms the breaker: {body}"
    );
    let rows = breaker_overrides(&s.db).await?;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(
        (
            rows[1].0.as_str(),
            rows[1].1.as_str(),
            rows[1].2,
            rows[1].3.as_deref()
        ),
        ("org", "monthly", Some(100_000_000), Some("fiona")),
        "an override of the organization's monthly window: {rows:?}"
    );
    // The recorded state, which the escalation and the Org-Chart read, is
    // already armed at the raised ceiling, before any dispatch.
    let records = recorded_breaker(&s.db_path, &s.workspace).await?;
    let monthly = recorded_monthly(&records).expect("the monthly epoch is recorded");
    assert_eq!(monthly.state, Armed, "{records:?}");
    assert_eq!(
        monthly.ceiling_microdollars,
        Some(2_605_000_000),
        "{records:?}"
    );
    let current = ah_local_db::WorkspaceBreakerStore::new(s.db.pool())
        .list_tripped_since(SpendWindowKind::Monthly.window_start_ms(now))
        .await?;
    assert!(
        current.iter().all(|trip| trip.reading.workspace_uid != s.workspace),
        "the trip escalation no longer lists the approved trip: {current:?}"
    );
    assert_eq!(envelope_used(&s.db, "fiona").await?, 100_000_000);

    let (status, body) = approve_breaker(
        &fiona,
        &s.server,
        &s.workspace,
        json!({ "window": "monthly", "unit": "usd", "mode": "add", "amount": 100_000_000 }),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "breaker_not_tripped", "{body}");
    assert_eq!(breaker_overrides(&s.db).await?.len(), 2);
    Ok(())
}

/// Spend that reaches the raised ceiling trips the breaker again, a new
/// transition paged under a new key; an absolute top-up to $2,700 is
/// recorded as its $95 difference from the ceiling in force.
async fn a_re_trip_is_paged_and_set_as_a_difference(s: &ApprovalScenario) -> anyhow::Result<()> {
    use ah_local_db::WorkspaceBreakerState::{Armed, Tripped, Unlimited};
    org_turn(s, 80_000_000).await?;
    assert_eq!(
        breaker_states_now(&s.server, &s.workspace).await?,
        (Unlimited, Tripped)
    );
    let pages = trip_pages_eventually(&s.db_path, 2).await?;
    assert_eq!(pages.len(), 2, "the re-trip is paged: {pages:#?}");
    let ceilings: HashSet<u64> = pages
        .iter()
        .filter_map(|page| page.payload.extras["ceilingMicrodollars"].as_u64())
        .collect();
    assert_eq!(ceilings, HashSet::from([2_500_000_000, 2_605_000_000]));

    let (status, body) = approve_breaker(
        &keyed_client(FIONA_KEY)?,
        &s.server,
        &s.workspace,
        json!({ "window": "monthly", "unit": "usd", "mode": "set", "amount": 2_700_000_000u64 }),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["delta"], 95_000_000u64,
        "a new ceiling is its difference: {body}"
    );
    assert_eq!(body["newLimit"], 2_700_000_000u64, "{body}");
    assert_eq!(body["state"], "armed", "{body}");
    assert_eq!(
        breaker_states_now(&s.server, &s.workspace).await?,
        (Unlimited, Armed)
    );
    assert_eq!(envelope_used(&s.db, "fiona").await?, 195_000_000);
    Ok(())
}

/// Fiona has $2,305 of her $2,500 envelope left: a new ceiling of $5,100
/// ($2,400 more) is `403 spend_envelope_exceeded` naming the next role
/// (zahary's), writing nothing; zahary then approves.
async fn the_envelope_bounds_the_approval(s: &ApprovalScenario) -> anyhow::Result<()> {
    use ah_local_db::WorkspaceBreakerState::{Armed, Tripped, Unlimited};
    org_turn(s, 95_000_000).await?;
    assert_eq!(
        breaker_states_now(&s.server, &s.workspace).await?,
        (Unlimited, Tripped)
    );
    let before = breaker_overrides(&s.db).await?;
    let (status, body) = approve_breaker(
        &keyed_client(FIONA_KEY)?,
        &s.server,
        &s.workspace,
        json!({ "window": "monthly", "unit": "usd", "mode": "set", "amount": 5_100_000_000u64 }),
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "spend_envelope_exceeded", "{body}");
    assert_eq!(body["nextApprover"]["role"], "founder_owner", "{body}");
    assert_eq!(body["nextApprover"]["people"], json!(["zahary"]), "{body}");
    assert_eq!(
        breaker_overrides(&s.db).await?,
        before,
        "nothing was written"
    );

    let (status, body) = approve_breaker(
        &keyed_client(ZAHARY_KEY)?,
        &s.server,
        &s.workspace,
        json!({ "window": "monthly", "unit": "usd", "mode": "add", "amount": 10_000_000 }),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["approvedBy"], "zahary", "{body}");
    assert_eq!(
        breaker_states_now(&s.server, &s.workspace).await?,
        (Unlimited, Armed)
    );
    Ok(())
}

/// The breaker's other window: with a $100 daily ceiling beside the $2,500
/// monthly one, $2,500 of spend today trips both. Approving the monthly
/// window alone would leave the breaker tripped, so it is refused naming the
/// daily window's minimum (an addition below it too), writing nothing; with
/// an absolute top-up of the daily window to $2,500.01 the approval raises
/// both windows, each with its own row of one approval, the envelope charged
/// the larger, and both windows re-arm.
#[tokio::test]
async fn test_a_breaker_approval_needs_its_other_tripped_window_topped_up() -> anyhow::Result<()> {
    Box::pin(other_window_needs_a_top_up()).await
}

async fn other_window_needs_a_top_up() -> anyhow::Result<()> {
    use ah_local_db::WorkspaceBreakerState::{Armed, Tripped};
    let s = Box::pin(approval_scenario(Some(100.0))).await?;
    org_turn(&s, 2_500_000_000).await?;
    assert_eq!(
        breaker_states_now(&s.server, &s.workspace).await?,
        (Tripped, Tripped)
    );
    let fiona = keyed_client(FIONA_KEY)?;
    let (status, body) = approve_breaker(
        &fiona,
        &s.server,
        &s.workspace,
        json!({ "window": "monthly", "unit": "usd", "mode": "add", "amount": 10_000_000 }),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "spend_ancestor_top_up_required", "{body}");
    assert_eq!(
        body["topUpGaps"],
        json!([{ "level": "org", "unit": "usd", "minimum": 2_400_000_001u64 }]),
        "{body}"
    );
    assert!(
        body["detail"].as_str().unwrap_or_default().contains("--top-up org=+$2400.01"),
        "{body}"
    );
    let (status, body) = approve_breaker(
        &fiona,
        &s.server,
        &s.workspace,
        json!({ "window": "monthly", "unit": "usd", "mode": "add", "amount": 10_000_000,
                "topUps": [{ "level": "org", "unit": "usd", "amount": 5_000_000 }] }),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "below the minimum: {body}");
    assert!(
        breaker_overrides(&s.db).await?.is_empty(),
        "nothing was written"
    );
    assert_eq!(
        breaker_states_now(&s.server, &s.workspace).await?,
        (Tripped, Tripped)
    );

    let (status, body) = approve_breaker(
        &fiona,
        &s.server,
        &s.workspace,
        json!({ "window": "monthly", "unit": "usd", "mode": "add", "amount": 10_000_000,
                "topUps": [{ "level": "org", "unit": "usd", "mode": "set",
                             "amount": 2_500_010_000u64 }] }),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["newLimit"], 2_510_000_000u64, "{body}");
    assert_eq!(body["state"], "armed", "{body}");
    let ancestors = body["ancestors"].as_array().cloned().unwrap_or_default();
    assert_eq!(ancestors.len(), 1, "{body}");
    assert_eq!(ancestors[0]["window"], "daily", "{body}");
    assert_eq!(ancestors[0]["scope"], "org", "{body}");
    assert_eq!(ancestors[0]["delta"], 2_400_010_000u64, "{body}");
    assert_eq!(ancestors[0]["newLimit"], 2_500_010_000u64, "{body}");
    let rows = breaker_overrides(&s.db).await?;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(
        rows.iter().all(|row| row.4.is_some() && row.4 == rows[0].4),
        "one approval: {rows:?}"
    );
    assert_eq!(
        envelope_used(&s.db, "fiona").await?,
        2_400_010_000,
        "charged the larger row"
    );
    assert_eq!(
        breaker_states_now(&s.server, &s.workspace).await?,
        (Armed, Armed)
    );
    stop(s.server).await;
    Ok(())
}

/// A session paused by budget on the organization's `[spend]` monthly cap of
/// the window the breaker's approval raises is resumed with it (its own
/// approval would now be refused as already approved), told which window
/// was raised and by whom.
#[tokio::test]
async fn test_a_breaker_approval_resumes_sessions_paused_on_its_organization_window()
-> anyhow::Result<()> {
    Box::pin(paused_sessions_resume_with_the_breaker()).await
}

async fn paused_sessions_resume_with_the_breaker() -> anyhow::Result<()> {
    use ah_local_db::WorkspaceBreakerState::Tripped;
    let temp = tempfile::tempdir()?;
    // The session's $10.04 turn reaches the organization's $10 monthly cap.
    let SoloPausedCampaign {
        server,
        db_path,
        session_id,
        ..
    } = paused_on(
        temp.path(),
        json!({ "spend": { "monthly_usd": 10.0 } }),
        Some(breaker_approver_keys()),
        ("org", "monthly", 10_000_000),
    )
    .await?;
    let workspace = ah_core::workspace::WorkspaceUid::generate().as_str().to_string();
    register_catalog_workspace(&server, &workspace).await?;
    let mut config = breaker_approval_config(None)?;
    config["extensions"]["solo-full-company"]["options"]["monthly_spend_cap_usd"] = json!(10.0);
    put_workspace_layer(&db_path, &workspace, config).await?;
    assert_eq!(breaker_states_now(&server, &workspace).await?.1, Tripped);
    // Vacuity guard: the session is paused on that cap before the approval.
    assert_eq!(server.session_status(&session_id).await, "paused_by_budget");

    let (status, body) = approve_breaker(
        &keyed_client(FIONA_KEY)?,
        &server,
        &workspace,
        json!({ "window": "monthly", "unit": "usd", "mode": "add", "amount": 1_000_000 }),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "armed", "{body}");
    let resumed = body["resumed"].as_array().cloned().unwrap_or_default();
    assert_eq!(resumed.len(), 1, "{body}");
    assert_eq!(resumed[0]["sessionId"], session_id.as_str(), "{body}");
    assert_ne!(server.session_status(&session_id).await, "paused_by_budget");
    let events = server.session_store.get_session_events(&session_id).await?;
    let approved = events
        .iter()
        .find_map(|event| match event {
            SessionEvent::BudgetOverrideApproved(approved) => Some(approved.clone()),
            _ => None,
        })
        .ok_or_else(|| anyhow::anyhow!("the session is told of the approval: {events:?}"))?;
    assert_eq!(String::from_utf8_lossy(&approved.scope), "org");
    assert_eq!(String::from_utf8_lossy(&approved.window), "monthly");
    assert_eq!(approved.delta, 1_000_000);
    assert_eq!(
        approved.new_limit, 11_000_000,
        "the [spend] cap plus the top-up"
    );
    assert_eq!(String::from_utf8_lossy(&approved.approved_by), "fiona");
    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// The task's own ceiling at the proxies' turn gate
// (`Task-Orchestration-SDK.md` § "Spend budget", "Admitted work stays under the
// ceiling"; `Spend-Circuit-Breakers.md` § "Boundary 1", item 1)
// ---------------------------------------------------------------------------

/// The model the scripted turns name: priced by the built-in table, so a turn
/// settles with a cost as well as its tokens.
const CEILING_TURN_MODEL: &str = "claude-sonnet-5-5";

/// Tokens one scripted turn reports: 100,000 uncached input and 100,000
/// output.
const CEILING_TURN_TOKENS: u64 = 200_000;

/// The ceiling the third scripted turn reaches exactly.
const SPENT_ON_THE_THIRD_TURN: u64 = 3 * CEILING_TURN_TOKENS;

/// One scripted Anthropic turn, streamed: 100,000 uncached input tokens
/// (`message_start`) and 100,000 output tokens (`message_delta`).
const CEILING_TURN_STREAM: &str = "event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_ceiling\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5-5\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":100000,\"cache_read_input_tokens\":0,\"cache_creation_input_tokens\":0,\"output_tokens\":1}}}\n\n\
event: content_block_start\n\
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Step done.\"}}\n\n\
event: content_block_stop\n\
data: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
event: message_delta\n\
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":100000}}\n\n\
event: message_stop\n\
data: {\"type\":\"message_stop\"}\n\n";

/// A local provider-shaped upstream that streams [`CEILING_TURN_STREAM`] for
/// every request and counts the requests it receives (the stand-in the file
/// header justifies).
struct ScriptedUpstream {
    addr: std::net::SocketAddr,
    requests: Arc<AtomicUsize>,
}

impl ScriptedUpstream {
    async fn start() -> anyhow::Result<Self> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&requests);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let counter = Arc::clone(&counter);
                tokio::spawn(async move {
                    // Read the request head, then its declared body, so a
                    // request is counted only once it fully arrived.
                    let mut buffer = Vec::new();
                    let mut chunk = [0u8; 8192];
                    let header_end = loop {
                        let read = match socket.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(read) => read,
                        };
                        buffer.extend_from_slice(&chunk[..read]);
                        if let Some(at) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                            break at + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
                    let length: usize = head
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse().ok())?
                        })
                        .unwrap_or(0);
                    while buffer.len() < header_end + length {
                        match socket.read(&mut chunk).await {
                            Ok(0) | Err(_) => break,
                            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
                        }
                    }
                    counter.fetch_add(1, AtomicOrdering::SeqCst);
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                         content-length: {}\r\nconnection: close\r\n\r\n{CEILING_TURN_STREAM}",
                        CEILING_TURN_STREAM.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        Ok(Self { addr, requests })
    }

    fn received(&self) -> usize {
        self.requests.load(AtomicOrdering::SeqCst)
    }
}

/// A proxy session of `api_key` routed to `upstream`, its turns gated by
/// `gate` (the gate the server builds for the session).
async fn gated_proxy(
    upstream: &ScriptedUpstream,
    api_key: &str,
    gate: ah_spend_gate::SpendGate,
) -> anyhow::Result<llm_api_proxy::LlmApiProxy> {
    use llm_api_proxy::proxy::{ExtendedProviderDefinition, ProviderDefinition};
    let proxy = llm_api_proxy::LlmApiProxy::new(llm_api_proxy::ProxyConfig::default()).await?;
    proxy
        .prepare_session_extended(
            api_key.to_string(),
            vec![ExtendedProviderDefinition {
                provider: ProviderDefinition {
                    name: "anthropic".into(),
                    base_url: format!("http://{}", upstream.addr),
                    headers: HashMap::from([("x-api-key".into(), "sk-ant-upstream".into())]),
                    auth_mode: Default::default(),
                    cloaking: false,
                    browser_backend: None,
                },
                alternate_credentials: vec![],
                dynamic_credential_source: None,
            }],
            vec![],
            "anthropic".into(),
            false,
        )
        .await?;
    proxy.install_session_spend_gate(api_key, Some(gate)).await;
    Ok(proxy)
}

/// One streamed model request of the session `api_key`.
fn ceiling_turn(api_key: &str, request_id: &str) -> llm_api_proxy::proxy::ProxyRequest {
    llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::ApiFormat::Anthropic,
        mode: llm_api_proxy::proxy::ProxyMode::Live,
        streaming: true,
        payload: json!({
            "model": CEILING_TURN_MODEL,
            "stream": true,
            "max_tokens": 1024,
            "messages": [{ "role": "user", "content": "run the next step" }],
        }),
        headers: HashMap::from([("x-api-key".to_string(), api_key.to_string())]),
        request_id: request_id.to_string(),
    }
}

/// What the session's recorder writes for the breaker signals the proxy
/// forwards over the notification socket: one `BudgetCircuitBreakerTripped`
/// per ceiling (scope, window, unit, limit), built with the recorder's own
/// constructor (`ah_tui::record::session_event_from_spend_signal`, kind 1,
/// deduplicated as `BudgetTripDedupe` does). Returns the events and how many
/// breaker signals arrived.
fn recorded_trips(
    signals: &[llm_api_proxy::notification_socket::SpendSignalData],
) -> (Vec<SessionEvent>, usize) {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let mut seen = HashSet::new();
    let mut trips = Vec::new();
    let mut breakers = 0;
    for data in signals.iter().filter(|data| data.kind == 1) {
        breakers += 1;
        let ceiling = (
            text(&data.scope),
            text(&data.window),
            text(&data.unit),
            data.limit,
        );
        if !seen.insert(ceiling) {
            continue;
        }
        trips.push(SessionEvent::BudgetCircuitBreakerTripped(
            ah_rest_api_contract::SessionBudgetCircuitBreakerTrippedEvent::new(
                &text(&data.scope),
                &text(&data.window),
                &text(&data.unit),
                data.limit,
                data.spent,
                data.hard_limit_percent,
                data.recorded_at_ms,
            ),
        ));
    }
    (trips, breakers)
}

/// What one run of four model requests of an admitted sub-session did.
struct CeilingRun {
    server: RunningServer,
    _temp: tempfile::TempDir,
    task_id: String,
    session_id: String,
    /// The status the proxy answered each request with, in order.
    statuses: Vec<u16>,
    /// The fourth request's answer.
    last: Value,
    /// Requests the upstream received.
    upstream_requests: usize,
    /// Every spend signal the proxy forwarded to the recorder.
    signals: Vec<llm_api_proxy::notification_socket::SpendSignalData>,
    /// The task's `campaign` `per_campaign` ledger row, in tokens.
    task_tokens: u64,
}

/// Create a task with a token ceiling of `ceiling`, admit one implementation
/// sub-session into it (its 120,000-token role estimate far below the
/// ceiling), and send four of the session's model requests through a real
/// proxy holding the gate the server builds for the session. The recorder's
/// events for the forwarded signals are stored as the recorder stores them.
async fn run_four_turns_under_the_task_ceiling(ceiling: u64) -> anyhow::Result<CeilingRun> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let task_id =
        create_task_with_budget(&server, &temp.path().join("w"), Some(ceiling as f64)).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();
    let estimate = budget::role_estimate_tokens("implementation") as u64;
    anyhow::ensure!(
        estimate * 4 <= ceiling,
        "the role estimate ({estimate}) is far below the ceiling ({ceiling})"
    );
    let (status, body) = spawn_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "implementation", "prompt": "Implement the change in steps." }),
    )
    .await?;
    anyhow::ensure!(
        status == StatusCode::CREATED,
        "the sub-session is admitted: {status} {body}"
    );
    let session_id = body["sessionId"]
        .as_str()
        .or_else(|| body["id"].as_str())
        .ok_or_else(|| anyhow::anyhow!("a spawned session carries its id: {body}"))?
        .to_string();
    server.end_session(&session_id, SessionStatus::Running).await;

    let gate = Box::pin(ah_rest_server::test_harness::session_turn_gate(
        &server.state,
        &session_id,
    ))
    .await?;
    let upstream = ScriptedUpstream::start().await?;
    let api_key = format!("sk-task-ceiling-{ceiling}");
    let proxy = Box::pin(gated_proxy(&upstream, &api_key, gate)).await?;
    let (tx, mut rx) = tokio::sync::broadcast::channel(64);

    let mut statuses = Vec::new();
    let mut last = Value::Null;
    for turn in 1..=4 {
        let response =
            Box::pin(proxy.proxy_request(ceiling_turn(&api_key, &format!("req-{turn}")))).await?;
        llm_api_proxy::spend_gate::send_signals(&tx, &response.spend_signals);
        statuses.push(response.status);
        last = response.payload.clone();
    }
    let mut signals = Vec::new();
    while let Ok(request) = rx.try_recv() {
        if let llm_api_proxy::notification_socket::ExpectedEventRequest::SpendSignal(data) = request
        {
            signals.push(data);
        }
    }
    let (trips, _) = recorded_trips(&signals);
    for trip in trips {
        server.session_store.add_session_event(&session_id, trip).await?;
    }

    let db = open_server_db(&temp.path().join("rest.sqlite")).await?;
    let key = ah_local_db::SpendRollupKey {
        scope_kind: ah_domain_types::spend::SpendScopeKind::Campaign,
        scope_id: task_id.clone(),
        window_kind: ah_domain_types::spend::SpendWindowKind::PerCampaign,
        window_id: task_id.clone(),
        window_start_ms: 0,
    };
    let task_tokens = ah_local_db::SpendLedgerStore::new(db.pool())
        .rollup(
            ah_local_db::TenantContext::default().org_id().as_str(),
            &key,
        )
        .await?
        .map_or(0, |row| row.spent_tokens);

    Ok(CeilingRun {
        server,
        _temp: temp,
        task_id,
        session_id,
        statuses,
        last,
        upstream_requests: upstream.received(),
        signals,
        task_tokens,
    })
}

/// Spend Circuit-Breakers M10: a task's own ceiling is a scope of the
/// proxies' turn gate. An implementation sub-session is admitted against its
/// 120,000-token role estimate under a 600,000-token ceiling; each of its
/// turns reports 200,000 tokens, so the third reaches the ceiling. That turn
/// streams to completion, the fourth request is not sent upstream and is
/// answered `429 budget_exhausted` naming the task's scope (`campaign`,
/// `per_campaign`, tokens), and the session parks in `paused_by_budget`, one
/// budget item naming the same ceiling.
#[tokio::test]
async fn test_admitted_session_parks_when_the_task_ceiling_is_spent() -> anyhow::Result<()> {
    let run = Box::pin(run_four_turns_under_the_task_ceiling(
        SPENT_ON_THE_THIRD_TURN,
    ))
    .await?;

    // Vacuity guard: three turns reached the upstream and were answered, and
    // the ledger's task row holds exactly the ceiling.
    assert_eq!(run.statuses, [200, 200, 200, 429], "{}", run.last);
    assert_eq!(
        run.upstream_requests, 3,
        "the fourth request was never forwarded upstream"
    );
    assert_eq!(
        run.task_tokens, SPENT_ON_THE_THIRD_TURN,
        "the task's committed spend reached the ceiling on the third turn"
    );

    let error = &run.last["error"];
    assert_eq!(error["type"], "budget_circuit_breaker_tripped", "{error}");
    assert_eq!(error["code"], "budget_exhausted", "{error}");
    assert_eq!(error["scope"], "campaign", "{error}");
    assert_eq!(error["window"], "per_campaign", "{error}");
    assert_eq!(error["unit"], "tokens", "{error}");
    assert_eq!(error["limit"], SPENT_ON_THE_THIRD_TURN, "{error}");
    assert_eq!(error["spent"], SPENT_ON_THE_THIRD_TURN, "{error}");
    assert_eq!(error["campaignId"], run.task_id.as_str(), "{error}");
    assert_eq!(error["sessionId"], run.session_id.as_str(), "{error}");

    // The third turn's settlement armed the breaker and the fourth's refusal
    // raised it again: two signals of one ceiling, one trip recorded.
    let (trips, breakers) = recorded_trips(&run.signals);
    assert_eq!(breakers, 2, "armed on turn 3, refused on turn 4");
    assert_eq!(trips.len(), 1, "one trip per ceiling");

    wait_paused(&run.server, &run.session_id).await?;
    let items = budget_items_eventually(&run.server, 1).await?;
    assert_eq!(items.len(), 1, "one budget item: {items:#?}");
    let pause = &items[0]["budget"]["pause"];
    assert_eq!(pause["scope"], "campaign", "{pause}");
    assert_eq!(pause["window"], "per_campaign", "{pause}");
    assert_eq!(pause["unit"], "tokens", "{pause}");
    assert_eq!(pause["limitValue"], SPENT_ON_THE_THIRD_TURN, "{pause}");
    assert_eq!(pause["spentValue"], SPENT_ON_THE_THIRD_TURN, "{pause}");
    assert_eq!(
        items[0]["budget"]["pausedSessions"],
        json!([run.session_id]),
        "{}",
        items[0]
    );

    stop(run.server).await;
    Ok(())
}

/// Negative control: the same session under a ceiling above the scripted
/// total (four turns, 800,000 tokens) completes all four turns, raises no
/// breaker and stays running.
#[tokio::test]
async fn test_admitted_session_parks_when_the_task_ceiling_is_spent_negative_control()
-> anyhow::Result<()> {
    let run = Box::pin(run_four_turns_under_the_task_ceiling(
        4 * CEILING_TURN_TOKENS + 1,
    ))
    .await?;
    assert_eq!(run.statuses, [200, 200, 200, 200], "{}", run.last);
    assert_eq!(run.upstream_requests, 4, "every turn reached the upstream");
    assert_eq!(run.task_tokens, 4 * CEILING_TURN_TOKENS);
    let (trips, breakers) = recorded_trips(&run.signals);
    assert_eq!(
        (trips.len(), breakers),
        (0, 0),
        "no breaker under the ceiling"
    );
    assert_eq!(rest_status(&run.server, &run.session_id).await?, "running");
    stop(run.server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Spend Circuit-Breakers M5: a budget pause releases itself once no cap
// blocks it (`specs/Spend-Circuit-Breakers.md` § "Release when no cap
// blocks").
//
// The server, its session store, its spend ledger and policy layers, its
// budget-pause coordinator and its Smart Inbox are all real. The one stand-in
// is the clock of the release: a window rolls over by running the release's
// pass at a chosen time (`ah_rest_server::test_harness::release_unblocked_budget_pauses_at`,
// the pass the server's budget-pause worker runs at the wall clock, which the
// servers of this file run only when they start), never by waiting for
// midnight. The race test also uses the `ProcessLedger` task controller of
// the paused-process retirement tests, whose ownership read lands an
// approval's resume at a chosen point (justified in that section).
// ---------------------------------------------------------------------------

/// One day, in milliseconds.
const RELEASE_DAY_MS: i64 = 86_400_000;

/// One pass of the release of budget pauses no cap blocks, at `now_ms`: the
/// sessions it released.
async fn release_at(server: &RunningServer, now_ms: i64) -> anyhow::Result<Vec<String>> {
    let mut released =
        ah_rest_server::test_harness::release_unblocked_budget_pauses_at(&server.state, now_ms)
            .await?;
    released.sort();
    Ok(released)
}

/// A task created by the operator, with no cap installed yet (its own
/// dispatch is not what these tests weigh): its id and its session's.
async fn release_campaign(
    server: &RunningServer,
    workspace: &Path,
) -> anyhow::Result<(String, String)> {
    std::fs::create_dir_all(workspace)?;
    let client = RestClient::from_url(
        &server.base_url,
        AuthConfig::with_api_key(SOLO_OPERATOR_KEY),
    )?;
    let created: CreateTaskResponse = client.create_task(&task_request(workspace, None)).await?;
    let session_id = created
        .session_ids
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("the task has a session: {created:?}"))?;
    Ok((created.task_id, session_id))
}

/// One settled turn of `session_id` in `campaign` at `at_ms`, as the proxy
/// records it: `usd` microdollars and `tokens` uncached input tokens.
#[allow(clippy::too_many_arguments)]
async fn record_turn_at(
    db: &ah_local_db::Database,
    campaign: &str,
    session_id: &str,
    request_id: &str,
    usd: u64,
    tokens: u64,
    at_ms: i64,
) -> anyhow::Result<()> {
    ah_local_db::SpendLedgerStore::new(db.pool())
        .record_turn(&ah_local_db::SpendTurn {
            scopes: ah_local_db::SpendTurnScopes {
                org_id: ah_local_db::TenantContext::default().org_id().as_str().to_string(),
                team_id: None,
                campaign_id: Some(campaign.to_string()),
                session_id: session_id.to_string(),
                role: "implementation".to_string(),
            },
            request_id: request_id.to_string(),
            provider: "anthropic".to_string(),
            model: "claude-sonnet-4-5".to_string(),
            credential_account: None,
            usage: ah_domain_types::spend::SpendTurnUsage {
                uncached_input: tokens,
                ..Default::default()
            },
            cost_microdollars: Some(usd),
            recorded_at_ms: at_ms,
        })
        .await?;
    Ok(())
}

/// The trip `session_id`'s recorder writes for the `(scope, window, unit)`
/// ceiling of `limit` at `spent`, at `at_ms`; the server pauses the session.
async fn trip_at(
    server: &RunningServer,
    session_id: &str,
    (scope, window, unit): (&str, &str, &str),
    (limit, spent): (u64, u64),
    at_ms: i64,
) -> anyhow::Result<()> {
    server
        .session_store
        .add_session_event(
            session_id,
            SessionEvent::BudgetCircuitBreakerTripped(
                ah_rest_api_contract::SessionBudgetCircuitBreakerTrippedEvent::new(
                    scope,
                    window,
                    unit,
                    limit,
                    spent,
                    100,
                    u64::try_from(at_ms)?,
                ),
            ),
        )
        .await?;
    wait_timeline_paused(server, session_id).await
}

/// What a session's timeline records of the releases of its budget pause.
#[derive(Debug, Default, PartialEq, Eq)]
struct ReleaseRecord {
    /// Each `BudgetConstraintExpired`: its scope, window and unit.
    expired: Vec<(String, String, String)>,
    /// Each `SessionResumed`'s deliverer.
    resumed_by: Vec<ah_rest_api_contract::SessionDeliverer>,
    /// How many `BudgetOverrideApproved` it holds.
    approved: usize,
}

async fn release_record(server: &RunningServer, session_id: &str) -> anyhow::Result<ReleaseRecord> {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let mut record = ReleaseRecord::default();
    for event in server.session_store.get_session_events(session_id).await? {
        match event {
            SessionEvent::BudgetConstraintExpired(expired) => record.expired.push((
                text(&expired.scope),
                text(&expired.window),
                text(&expired.unit),
            )),
            SessionEvent::SessionResumed(resumed) => record.resumed_by.push(resumed.deliverer),
            SessionEvent::BudgetOverrideApproved(_) => record.approved += 1,
            _ => {}
        }
    }
    Ok(record)
}

/// The record of a session released once, by the system, from the ceiling
/// `(scope, window, unit)`.
fn released_once(scope: &str, window: &str, unit: &str) -> ReleaseRecord {
    ReleaseRecord {
        expired: vec![(scope.to_string(), window.to_string(), unit.to_string())],
        resumed_by: vec![ah_rest_api_contract::SessionDeliverer::System],
        approved: 0,
    }
}

/// The row status of `session_id`, read from the session store.
async fn row_status_of(server: &RunningServer, session_id: &str) -> anyhow::Result<SessionStatus> {
    Ok(server
        .session_store
        .get_session(session_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("session {session_id} exists"))?
        .session
        .status)
}

/// How many `spend_budget_overrides` rows exist.
async fn override_count(db: &ah_local_db::Database) -> anyhow::Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM spend_budget_overrides")
            .fetch_one(db.pool())
            .await?,
    )
}

/// The ids of the sessions the Smart Inbox's budget items hold.
async fn budget_item_sessions(
    server: &RunningServer,
    http: &Client,
) -> anyhow::Result<Vec<String>> {
    server.cache_warmth.settled().await;
    let inbox: Value = http.get(server.api_url("/inbox")).send().await?.json().await?;
    let mut sessions: Vec<String> = inbox["items"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter(|item| item["kind"] == "budget_approval_required")
        .flat_map(|item| item["budget"]["pausedSessions"].as_array().cloned().unwrap_or_default())
        .filter_map(|session| session.as_str().map(str::to_string))
        .collect();
    sessions.sort();
    Ok(sessions)
}

/// `POST /sessions/{id}/resume` and `POST /sessions/{id}/prompt` of
/// `session_id` are both refused with `409 session_paused_by_budget`, the
/// reply naming the `campaign` `per_campaign` cap of `limit` that blocks it
/// and how to approve.
async fn assert_refused_naming_the_campaign_cap(
    server: &RunningServer,
    http: &Client,
    session_id: &str,
    limit: &str,
) -> anyhow::Result<()> {
    for (path, body) in [
        ("resume", Value::Null),
        ("prompt", json!({ "prompt": "Carry on." })),
    ] {
        let mut request = http.post(server.api_url(&format!("/sessions/{session_id}/{path}")));
        if !body.is_null() {
            request = request.json(&body);
        }
        let response = request.send().await?;
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        assert_eq!(status, StatusCode::CONFLICT, "{path}: {body}");
        assert_eq!(body["error"], "session_paused_by_budget", "{path}: {body}");
        let detail = body["detail"].as_str().unwrap_or_default();
        assert!(
            detail.contains(&format!("campaign per_campaign ceiling of {limit}")),
            "{path}: the reply names the cap that blocks: {body}"
        );
        assert!(
            detail.contains("--approve-budget"),
            "{path}: the reply says how to approve: {body}"
        );
    }
    Ok(())
}

/// M5 Verification `test_a_budget_pause_is_released_when_its_window_rolls_over`:
/// a session's `daily` USD cap trips at 23:59 UTC and the session is
/// `paused_by_budget`. At 00:01 UTC the server's re-evaluation finds no
/// current cap blocking it: it leaves `paused_by_budget` by itself, its
/// timeline holds `BudgetConstraintExpired` (the daily window that tripped)
/// and `SessionResumed` (deliverer `system`), its Smart Inbox item is
/// released, and no `spend_budget_overrides` row exists. A second session,
/// paused on a `per_campaign` cap at the same time, stays paused, and its
/// plain `POST /sessions/{id}/resume` (and a prompt) is refused with
/// `409 session_paused_by_budget` naming that cap. A third session's cap
/// (the `per_campaign` token cap) is removed from the policy while it is
/// paused, and it is released the same way.
///
/// The organization's daily cap is $10.00 and every campaign's
/// `per_campaign` caps are $20.00 and 5,000 tokens. Today at 23:59 the first
/// session spends $10.04 (the day trips) and the third $0.50 and 6,000
/// tokens (its campaign's tokens trip). The second spent $30.00 yesterday,
/// so its campaign's $20.00 is the most used cap it stands on now (150%,
/// above the day's 105%), which the refusal names.
#[tokio::test]
async fn test_a_budget_pause_is_released_when_its_window_rolls_over() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = Box::pin(start_server_with_keys(
        temp.path(),
        Some(SOLO_OPERATOR_KEY),
        None,
    ))
    .await?;
    let http = operator_client()?;
    let db_path = temp.path().join("rest.sqlite");
    let db = open_server_db(&db_path).await?;
    let (day_task, day) = release_campaign(&server, &temp.path().join("day")).await?;
    let (campaign_task, campaign) =
        release_campaign(&server, &temp.path().join("campaign")).await?;
    let (tokens_task, tokens) = release_campaign(&server, &temp.path().join("tokens")).await?;
    let caps = |tokens_cap: bool| {
        let mut spend = json!({ "daily_usd": 10, "per_campaign_usd": 20 });
        if tokens_cap {
            spend["per_campaign_tokens"] = json!(5_000);
        }
        json!({ "spend": spend })
    };
    install_org_caps(&db_path, caps(true)).await?;

    // Today at 23:59 UTC, and tomorrow at 00:01.
    let midnight = ah_domain_types::spend::SpendWindowKind::Daily
        .window_start_ms(chrono::Utc::now().timestamp_millis())
        + RELEASE_DAY_MS;
    let (late, next_day) = (midnight - 60_000, midnight + 60_000);
    record_turn_at(&db, &day_task, &day, "day-1", 10_040_000, 1_000, late).await?;
    record_turn_at(
        &db,
        &campaign_task,
        &campaign,
        "campaign-1",
        30_000_000,
        1_000,
        late - RELEASE_DAY_MS,
    )
    .await?;
    record_turn_at(&db, &tokens_task, &tokens, "tokens-1", 500_000, 6_000, late).await?;
    trip_at(
        &server,
        &day,
        ("org", "daily", "usd"),
        (10_000_000, 10_040_000),
        late,
    )
    .await?;
    trip_at(
        &server,
        &campaign,
        ("campaign", "per_campaign", "usd"),
        (20_000_000, 30_000_000),
        late + 1,
    )
    .await?;
    trip_at(
        &server,
        &tokens,
        ("campaign", "per_campaign", "tokens"),
        (5_000, 6_000),
        late + 2,
    )
    .await?;

    // Vacuity guard: each session is paused by budget on its row and in its
    // timeline, each is in a budget item, and the override table is read and
    // empty.
    let mut all = vec![day.clone(), campaign.clone(), tokens.clone()];
    all.sort();
    for session in &all {
        assert_eq!(
            row_status_of(&server, session).await?,
            SessionStatus::PausedByBudget
        );
        assert_eq!(
            release_record(&server, session).await?,
            ReleaseRecord::default()
        );
    }
    assert_eq!(budget_item_sessions(&server, &http).await?, all);
    assert_eq!(override_count(&db).await?, 0);

    // Negative control: a pass in the same day, with every cap in place,
    // releases nobody.
    assert_eq!(
        release_at(&server, late + 20_000).await?,
        Vec::<String>::new()
    );
    for session in &all {
        assert_eq!(
            row_status_of(&server, session).await?,
            SessionStatus::PausedByBudget
        );
    }

    // The campaign token cap is removed from the policy while the third
    // session is paused (the day still blocks it until midnight).
    install_org_caps(&db_path, caps(false)).await?;
    assert_refused_naming_the_campaign_cap(&server, &http, &campaign, "$20.00").await?;

    // 00:01 UTC: the day rolled over, so the first session is released; the
    // third, whose token cap is gone, too; the second stays paused on its
    // campaign's cap.
    let mut released = vec![day.clone(), tokens.clone()];
    released.sort();
    assert_eq!(release_at(&server, next_day).await?, released);
    assert_eq!(
        release_record(&server, &day).await?,
        released_once("org", "daily", "usd")
    );
    assert_eq!(
        release_record(&server, &tokens).await?,
        released_once("campaign", "per_campaign", "tokens")
    );
    for session in [&day, &tokens] {
        assert_eq!(
            row_status_of(&server, session).await?,
            SessionStatus::Running
        );
    }
    assert_eq!(
        override_count(&db).await?,
        0,
        "a release writes no override row"
    );
    assert_eq!(
        budget_item_sessions(&server, &http).await?,
        vec![campaign.clone()],
        "the released sessions' items are released"
    );

    // The second session stays paused, and a plain resume or a prompt is
    // still refused naming its campaign's cap.
    assert_eq!(
        row_status_of(&server, &campaign).await?,
        SessionStatus::PausedByBudget
    );
    assert_eq!(
        release_record(&server, &campaign).await?,
        ReleaseRecord::default()
    );
    assert_refused_naming_the_campaign_cap(&server, &http, &campaign, "$20.00").await?;

    // A second pass releases nobody again.
    assert_eq!(release_at(&server, next_day).await?, Vec::<String>::new());
    assert_eq!(
        release_record(&server, &day).await?,
        released_once("org", "daily", "usd")
    );

    stop(server).await;
    Ok(())
}

/// The policy-change trigger: a session paused on its campaign's $10.00
/// `per_campaign_usd` cap stays paused through a pass while the cap stands
/// (negative control), and the first pass after the operator removes the cap
/// releases it, with no override row.
#[tokio::test]
async fn test_a_budget_pause_is_released_when_its_cap_is_lifted() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let SoloPausedCampaign {
        server,
        db,
        db_path,
        session_id,
        ..
    } = Box::pin(solo_paused_campaign(temp.path())).await?;
    let now = chrono::Utc::now().timestamp_millis();
    assert_eq!(release_at(&server, now).await?, Vec::<String>::new());
    assert_eq!(
        row_status_of(&server, &session_id).await?,
        SessionStatus::PausedByBudget
    );

    install_org_caps(&db_path, json!({ "spend": {} })).await?;
    assert_eq!(release_at(&server, now).await?, vec![session_id.clone()]);
    assert_eq!(
        release_record(&server, &session_id).await?,
        released_once("campaign", "per_campaign", "usd")
    );
    assert_eq!(
        row_status_of(&server, &session_id).await?,
        SessionStatus::Running
    );
    assert_eq!(override_count(&db).await?, 0);
    stop(server).await;
    Ok(())
}

/// The approval's fallback to the trip's recorded ceiling is gone: once the
/// policy no longer caps the tripped window, an approval has nothing to
/// approve. It is answered `409 not_paused_by_budget`, writes no override
/// row, and the session is released instead (`BudgetConstraintExpired`,
/// `SessionResumed` by the system).
#[tokio::test]
async fn test_an_approval_of_a_lifted_cap_releases_the_session() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let SoloPausedCampaign {
        server,
        db,
        db_path,
        session_id,
        ..
    } = Box::pin(solo_paused_campaign(temp.path())).await?;
    install_org_caps(&db_path, json!({ "spend": {} })).await?;
    // Vacuity guard: nothing has released it yet.
    assert_eq!(
        row_status_of(&server, &session_id).await?,
        SessionStatus::PausedByBudget
    );

    let (status, body) = approve_session(
        &operator_client()?,
        &server,
        &session_id,
        json!({ "unit": "usd", "mode": "add", "amount": 1_000_000 }),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "not_paused_by_budget", "{body}");
    assert!(
        body["detail"].as_str().unwrap_or_default().contains("nothing to approve"),
        "{body}"
    );
    assert_eq!(override_count(&db).await?, 0, "no top-up is recorded");
    assert_eq!(
        release_record(&server, &session_id).await?,
        released_once("campaign", "per_campaign", "usd")
    );
    assert_eq!(
        row_status_of(&server, &session_id).await?,
        SessionStatus::Running
    );
    stop(server).await;
    Ok(())
}

/// The server-start trigger: an approval whose ledger transaction committed
/// (+$5.00 on the campaign's $10.00 cap, spent $10.04) and whose server
/// stopped before resuming the session is completed when the server starts
/// again: the pass at start finds no cap blocking the session and releases
/// it. The approval's own row is the only override row.
#[tokio::test]
async fn test_an_approval_the_server_outlived_is_completed_at_the_next_start() -> anyhow::Result<()>
{
    use ah_domain_types::spend::{SpendScopeKind, SpendWindowKind};
    use ah_local_db::{
        BudgetApproval, BudgetApprovalOutcome, BudgetCeilingBase, SpendApprovalUnit,
    };
    let temp = tempfile::tempdir()?;
    let SoloPausedCampaign {
        server,
        db,
        org_id,
        task_id,
        session_id,
        ..
    } = Box::pin(solo_paused_campaign(temp.path())).await?;

    // The approval's transaction, as `POST /approve-budget` runs it.
    let now = chrono::Utc::now().timestamp_millis();
    let key = ah_local_db::SpendTurnScopes {
        org_id: org_id.clone(),
        team_id: None,
        campaign_id: Some(task_id.clone()),
        session_id: session_id.clone(),
        role: "implementation".to_string(),
    }
    .rollup_key(
        SpendScopeKind::Campaign,
        &task_id,
        SpendWindowKind::PerCampaign,
        now,
    )
    .ok_or_else(|| anyhow::anyhow!("the campaign's window"))?;
    let outcome = ah_local_db::SpendLedgerStore::new(db.pool())
        .approve_budget(&BudgetApproval {
            org_id,
            team_id: None,
            key,
            unit: SpendApprovalUnit::Usd,
            delta: 5_000_000,
            ceiling: BudgetCeilingBase::Policy(SOLO_CAP),
            hard_limit_percent: 100,
            tripped_at_ms: now - 1_000,
            ancestors: Vec::new(),
            ancestor_top_ups: Vec::new(),
            approved_by_user_id: None,
            approved_by_person_id: None,
            envelope_microdollars: None,
            month_start_ms: SpendWindowKind::Monthly.window_start_ms(now),
            reason: None,
            created_at_ms: now,
        })
        .await?;
    assert!(
        matches!(outcome, BudgetApprovalOutcome::Approved { .. }),
        "{outcome:?}"
    );
    // Vacuity guard: the committed approval resumed nobody.
    assert_eq!(
        row_status_of(&server, &session_id).await?,
        SessionStatus::PausedByBudget
    );
    stop(server).await;

    let server = Box::pin(start_server_with_key(temp.path(), Some(SOLO_OPERATOR_KEY))).await?;
    // The pass at start runs beside the test: the status is written first,
    // then the release's two events.
    let released = released_once("campaign", "per_campaign", "usd");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while row_status_of(&server, &session_id).await? == SessionStatus::PausedByBudget
        || release_record(&server, &session_id).await? != released
    {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "session {session_id} was not released when the server started: it is {}, its \
             timeline {:?}",
            row_status_of(&server, &session_id).await?,
            release_record(&server, &session_id).await?
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(release_record(&server, &session_id).await?, released);
    assert_eq!(
        override_count(&db).await?,
        1,
        "the approval's row only; the release writes none"
    );
    stop(server).await;
    Ok(())
}

/// Sessions paused on the same ceiling (the same `pause_key`) are released
/// together. Two sub-sessions of one campaign are paused on its $10.00
/// `per_campaign_usd` cap. The operator removes the cap; a plain resume of
/// the first session finds no cap blocking it and releases both.
///
/// The pause's page is not asserted: a budget page expects no response, so
/// the in-process router completes it as soon as it is published, and a
/// completed page has nothing left to retract (as after an approval).
#[tokio::test]
async fn test_sessions_paused_on_one_ceiling_are_released_together() -> anyhow::Result<()> {
    use ah_domain_types::SessionPriority;
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let db_path = temp.path().join("rest.sqlite");
    install_org_caps(&db_path, m5_org()).await?;
    let (task_id, sessions) =
        m5_campaign(&server, &temp.path().join("w"), SessionPriority::Normal).await?;
    let (first, sibling) = (sessions[0].clone(), sessions[1].clone());
    // The cap is installed once both sessions run (their spawns are not
    // weighed here).
    let mut capped = m5_org();
    capped["spend"] = json!({ "per_campaign_usd": 10 });
    install_org_caps(&db_path, capped).await?;
    let db = open_server_db(&db_path).await?;
    record_turn_at(
        &db,
        &task_id,
        &first,
        "turn-1",
        10_040_000,
        1_000,
        chrono::Utc::now().timestamp_millis(),
    )
    .await?;
    for session in [&first, &sibling] {
        server.session_store.add_session_event(session, campaign_trip()).await?;
        wait_paused(&server, session).await?;
    }
    // Vacuity guard: both are paused, in one item.
    let mut both = vec![first.clone(), sibling.clone()];
    both.sort();
    assert_eq!(budget_item_sessions(&server, &Client::new()).await?, both);

    // The cap is lifted; a plain resume of the first session releases both.
    install_org_caps(&db_path, m5_org()).await?;
    let response = Client::new()
        .post(server.api_url(&format!("/sessions/{first}/resume")))
        .send()
        .await?;
    let status = response.status();
    assert!(
        status.is_success(),
        "{status}: {}",
        response.text().await.unwrap_or_default()
    );
    for session in [&first, &sibling] {
        assert_eq!(
            row_status_of(&server, session).await?,
            SessionStatus::Running,
            "{session}"
        );
        assert_eq!(
            release_record(&server, session).await?,
            released_once("campaign", "per_campaign", "usd"),
            "{session}"
        );
    }
    assert!(budget_item_sessions(&server, &Client::new()).await?.is_empty());
    assert_eq!(override_count(&db).await?, 0);
    stop(server).await;
    Ok(())
}

/// A release and an approval of the same pause resume the session once.
///
/// 1. Interleaved at the worst point: the release's pass weighs a session
///    whose cap was lifted, and an approval's resume lands after that and
///    before the release's write (the `ProcessLedger` controller moves the
///    session to `running` when the release reads who runs its process,
///    under the per-session lock both take). The release's conditional write
///    finds it no longer paused and records nothing.
/// 2. Concurrently: a session paused on the organization's day is approved
///    (+$5.00) while a pass at 00:01 the next day releases it. Exactly one of
///    them resumes it: one `SessionResumed`, and one of
///    `BudgetOverrideApproved` and `BudgetConstraintExpired`.
#[tokio::test]
async fn test_a_release_and_an_approval_of_one_pause_resume_it_once() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let processes = Arc::new(ProcessLedger::default());
    let server = Box::pin(start_server_with_controller(
        temp.path(),
        Some(SOLO_OPERATOR_KEY),
        processes.clone(),
    ))
    .await?;
    let db_path = temp.path().join("rest.sqlite");
    let db = open_server_db(&db_path).await?;
    let (lifted_task, lifted) = release_campaign(&server, &temp.path().join("lifted")).await?;
    let (_, day) = release_campaign(&server, &temp.path().join("day")).await?;
    let now = chrono::Utc::now().timestamp_millis();

    // 1. The approval lands between the release's weighing and its write.
    install_org_caps(&db_path, json!({ "spend": { "per_campaign_usd": 10 } })).await?;
    record_turn_at(
        &db,
        &lifted_task,
        &lifted,
        "lifted-1",
        10_040_000,
        1_000,
        now,
    )
    .await?;
    trip_at(
        &server,
        &lifted,
        ("campaign", "per_campaign", "usd"),
        (10_000_000, 10_040_000),
        now,
    )
    .await?;
    install_org_caps(&db_path, json!({ "spend": {} })).await?;
    processes.resume_on_next_ownership_read(&lifted, server.session_store.clone());
    assert_eq!(
        release_at(&server, now).await?,
        Vec::<String>::new(),
        "the release found the session resumed by the approval"
    );
    assert_eq!(
        row_status_of(&server, &lifted).await?,
        SessionStatus::Running
    );
    assert_eq!(
        release_record(&server, &lifted).await?,
        ReleaseRecord::default(),
        "the release recorded nothing"
    );

    // 2. An approval and a release, concurrently. The day's $10.00 is spent
    // by the first session's $10.04 today.
    install_org_caps(&db_path, json!({ "spend": { "daily_usd": 10 } })).await?;
    trip_at(
        &server,
        &day,
        ("org", "daily", "usd"),
        (10_000_000, 10_040_000),
        now + 1,
    )
    .await?;
    let next_day = ah_domain_types::spend::SpendWindowKind::Daily.window_start_ms(now)
        + RELEASE_DAY_MS
        + 60_000;
    let http = operator_client()?;
    let (approval, released) = tokio::join!(
        approve_session(
            &http,
            &server,
            &day,
            json!({ "unit": "usd", "mode": "add", "amount": 5_000_000 }),
        ),
        release_at(&server, next_day),
    );
    let (status, body) = approval?;
    let released = released?;
    assert!(
        status == StatusCode::OK || status == StatusCode::CONFLICT,
        "{status}: {body}"
    );
    let record = release_record(&server, &day).await?;
    assert_eq!(
        record.resumed_by.len(),
        1,
        "resumed once: {record:?} (approval {status} {body}, released {released:?})"
    );
    assert_eq!(
        record.approved + record.expired.len(),
        1,
        "by one of the two: {record:?}"
    );
    assert_ne!(
        row_status_of(&server, &day).await?,
        SessionStatus::PausedByBudget
    );
    stop(server).await;
    Ok(())
}
