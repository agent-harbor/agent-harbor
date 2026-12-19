// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable operations — `specs/Graph-Workflows.md` §"Shared operation API",
//! milestone GW1 of `milestones/2026-10-06-Graph-Workflows-and-Triggers.milestones.org`.
//!
//! [`e2e_gw_operation_contract_and_idempotency`] is the milestone's
//! verification. It runs against real servers over real task storage — the
//! server's database (`tasks`, `sessions`, and the `task_operations` rows the
//! operation API keeps; the local daemon's backend is SQLite, and the hosted
//! PostgreSQL store with its forced tenant isolation is proved separately by
//! `test_task_operations_signed_request_role_pg` in `hosted_rls_boot.rs`) —
//! the real placement matcher over the `executor_features` table, the real
//! spend ceiling, and the real TypeScript and Python SDK wrappers run as
//! separate processes. It checks, in order:
//!
//! 1. capability negotiation — `GET /sdk` advertises the contracts and the
//!    executable kinds, role-filtered;
//! 2. compatible SDK clients — both wrappers negotiate, start, replay, detect a
//!    key conflict, refuse a kind the server does not execute before sending, and wait for a
//!    validated result;
//! 3. typed refusals of incompatible or malformed requests, none of which
//!    leaves an operation behind;
//! 4. same-key recovery across a server restart and across the crash window
//!    between creating a session and recording it;
//! 5. placement errors (`blocked` with `unmet`), ETag preconditions, a crash
//!    between claiming a dispatch and performing it (the live claim is
//!    honoured, then taken over exactly once when its lease lapses), `resume`
//!    onto a newly enrolled executor, and budget refusals (`deferred`) resumed
//!    once the budget frees up;
//! 6. authority — role gates, cross-task scope, and malformed ids;
//! 7. adoption of an existing task-graph session with the legacy graph
//!    endpoint unchanged, and the lifecycle (cancel stops the session,
//!    output_missing);
//! 8. two replicas over one database: racing creates of one key record one
//!    operation and start one session, racing takeovers of a lapsed claim
//!    dispatch it once, and racing adoptions of one session under different
//!    keys bind it once (the rest are `session_not_adoptable`);
//! 9. races INSIDE one dispatch, on a third replica held at its in-doubt
//!    points: (a) its claim lapses while it is alive and creating the session
//!    — the takeover binds its own session, and the holder stops the session
//!    it created, leaving one live session; (b) a cancel lands before the
//!    holder's session exists, and (c) after it exists but before it is
//!    recorded; (d) the holder stalls past its lease, the operation succeeds
//!    through the takeover's session, the holder creates its session and
//!    stops — a read of the settled operation stops that orphan; (e) the same
//!    after a cancel, with the holder gone and nobody reading — a surviving
//!    replica's periodic sweep stops it.
//!
//! [`a_live_claim_is_recorded_by_its_holder_while_its_session_is_visible`]
//! pins one more window inside a dispatch: its session is visible by its
//! labels and its claim is live, but its binding is not yet written. Every
//! other replica's reads, replays, waits and progress passes honour the claim,
//! and the dispatcher records its own dispatch as `dispatched`.
//!
//! ## Test doubles, and why each is unavoidable
//!
//! - **No executor runs the sessions.** The server is built with
//!   `DefaultServerDependencies::new_read_only`, so a spawned session stays
//!   `queued` until something reports otherwise. The test reports outcomes by
//!   pushing status EVENTS into the session store — the same path an executor
//!   uses and the one the operation API reads — and submits results through the
//!   real `POST /sessions/{id}/result`. Running real agents would make the
//!   outcome of each session nondeterministic and cost provider spend without
//!   exercising any operation code the events do not.
//! - **The fleet is seeded rows.** `executor_features` is written directly,
//!   which is exactly what an enrolled executor's `Hello` writes; the placement
//!   matcher queried is the production one.
//! - **The crash windows are reproduced by editing the operation's database
//!   row.** A process cannot be stopped deterministically between two awaits
//!   of one request, so the test rewrites the `task_operations` row into the
//!   precise state a server that stopped right after its dispatch claim leaves
//!   ([`rewind_to_first_claim`]): the intent and the claim, nothing after them
//!   — status `pending`, no attempt, no session, no receipt, the event log
//!   ending at `dispatch_claimed`, the claim columns holding the attempt and
//!   its lease deadline, the binding column empty, and the revision the claim
//!   was written at. The
//!   recovery code then runs exactly as it would after a real crash. Where the
//!   crashed server is a separate replica, the row is rewritten while the
//!   surviving servers keep running, as a crash would leave it.
//! - **The dispatch lease is short** (`DISPATCH_LEASE`), so the test can wait
//!   out a crashed replica's claim; the lease length is configuration, and the
//!   takeover logic does not depend on it.
//! - **The races inside one dispatch are placed by a gate**
//!   ([`DispatchGate`], the server's test-support `OperationDispatchProbe`
//!   seam). The windows of section 9 lie between two awaits of one request
//!   on one replica; no sleep can put another replica's takeover or cancel
//!   inside them reliably. The gate holds that one dispatch at the named
//!   point until the scenario has acted, then lets it continue or makes it
//!   behave as a server that stopped there (it writes nothing more and fails
//!   the request). Everything else — the claim, the takeover, the session
//!   creation, the losing compare-and-swap, the stops — is the production
//!   code path. In 9(e) the replica that "stopped" is then shut down for real
//!   before any other replica sweeps.
//! - **The periodic orphan sweep is quiet by default** (`QUIET_SWEEP_INTERVAL`)
//!   so that it cannot be what stops an orphan in a scenario about a
//!   different mechanism; scenario 9(e), which is about the sweep, starts a
//!   replica with a short interval.

use std::{
    collections::HashMap,
    fs::{self, File},
    future::Future,
    io::Write as _,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{Database, ExecutorFeaturesStore};
use ah_rest_api_contract::workflow::{OperationScope, operation_id};
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType, SessionEvent, SessionStatus,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::handlers::operations::drive_unsettled_operations;
use ah_rest_server::task_operations::{DispatchPoint, DispatchProbeAction, OperationDispatchProbe};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, models::SessionStore,
    sdk_auth::SdkTokenIssuer, state::AppState,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::{process::Command, sync::oneshot, task::JoinHandle};

// ---------------------------------------------------------------------------
// Logging (one file per test; printed only on failure)
// ---------------------------------------------------------------------------

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ah-gw1-{name}-{}.log", uuid::Uuid::new_v4()));
        let file = File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", line.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.path.display());
        }
    }
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct RunningServer {
    base_url: String,
    /// The replica's application state, for driving its operation progress
    /// pass directly ([`drive_unsettled_operations`]).
    state: AppState,
    sdk_issuer: Arc<SdkTokenIssuer>,
    session_store: Arc<dyn SessionStore>,
    db: Arc<ah_local_db::Database>,
    handle: JoinHandle<()>,
}

impl RunningServer {
    fn api_url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.base_url)
    }

    fn manager_token(&self, task_id: &str) -> String {
        self.sdk_issuer.mint_manager_token(task_id).expect("mint manager token")
    }

    fn role_token(&self, task_id: &str, role: &str) -> String {
        self.sdk_issuer
            .mint_token_for_role(task_id, role, None, None)
            .expect("mint role token")
    }

    async fn end_session(&self, session_id: &str, status: SessionStatus) {
        self.session_store
            .add_session_event(
                session_id,
                SessionEvent::status(status, chrono::Utc::now().timestamp_millis() as u64),
            )
            .await
            .expect("push session status");
    }

    async fn advertise(&self, executor_id: &str, features: &[FeatureDescriptor]) {
        ExecutorFeaturesStore::new(self.db.pool())
            .replace_features(executor_id, features)
            .await
            .expect("seed executor features");
    }

    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

fn feature(name: &str) -> FeatureDescriptor {
    FeatureDescriptor {
        name: FeatureName::new(name).expect("canonical feature name"),
        version: "1.0.0".to_string(),
        attributes: Default::default(),
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    }
}

/// How long a dispatch claim is honoured in these servers: long enough for a
/// session admission, short enough to wait out a crashed replica's claim.
const DISPATCH_LEASE: Duration = Duration::from_secs(5);

/// The dispatch lease of the gated replica of section 9, whose claims the
/// scenarios wait out rather than rewind.
const HOLDER_LEASE: Duration = Duration::from_secs(3);

/// The claim owner a rewound row names: the server that "crashed".
const CRASHED_REPLICA: &str = "ah-rest-server:crashed-replica";

/// How the replicas of a scenario differ from the default one.
struct ReplicaOptions {
    /// The dispatch gate this replica's dispatches stop at, if any.
    probe: Option<Arc<DispatchGate>>,
    /// How often this replica's orphan sweep runs after its startup pass.
    sweep_interval: Duration,
    /// How long this replica's dispatch claims are honoured.
    lease: Duration,
}

impl Default for ReplicaOptions {
    fn default() -> Self {
        Self {
            probe: None,
            // The periodic sweep stays out of the way of every scenario but
            // the one about it; the startup pass still runs.
            sweep_interval: QUIET_SWEEP_INTERVAL,
            lease: DISPATCH_LEASE,
        }
    }
}

/// A sweep interval no scenario outlasts.
const QUIET_SWEEP_INTERVAL: Duration = Duration::from_secs(3600);

/// A future that lives on the heap.
type HeapFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Builds the future `make` returns and moves it to the heap, both inside
/// this function's own short-lived frame.
///
/// An unoptimized build gives every temporary of an async body its own slot
/// in that body's poll frame, so a future built inline by the body that
/// awaits it — even one passed straight to `Box::pin` — makes that poll frame
/// as large as the future, for as long as the body runs. The server's startup
/// futures, and the scenario sections that await them, are large enough that
/// such frames nested on one test thread outgrow its default stack; built
/// here, they cost their awaiting frames one pointer each.
fn on_heap<'a, Fut>(make: impl FnOnce() -> Fut) -> HeapFuture<'a, Fut::Output>
where
    Fut: Future + Send + 'a,
{
    Box::pin(make())
}

fn start_server(temp: &Path) -> HeapFuture<'_, anyhow::Result<RunningServer>> {
    start_server_with(temp, ReplicaOptions::default())
}

fn start_server_with(
    temp: &Path,
    options: ReplicaOptions,
) -> HeapFuture<'_, anyhow::Result<RunningServer>> {
    on_heap(move || start_replica(temp, options))
}

async fn start_replica(temp: &Path, options: ReplicaOptions) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        api_key: None,
        enable_cors: true,
        operation_dispatch_lease: options.lease,
        operation_orphan_sweep_interval: options.sweep_interval,
        // This scenario checks the recoveries a READ performs (and which
        // read performs them), so the operation progress driver — which
        // performs the same recoveries unread, checked by GW2's
        // `e2e_gw_operation_progress_without_polling` — stays out of the way
        // after its startup pass, like the periodic orphan sweep.
        operation_progress_interval: QUIET_SWEEP_INTERVAL,
        operation_dispatch_probe: options.probe.map(|gate| gate as Arc<dyn OperationDispatchProbe>),
        ..ServerConfig::default()
    };
    let deps = on_heap(|| DefaultServerDependencies::new_read_only(config.clone())).await?;
    let (state, _abort_handles) = deps.into_state_with_abort_handles();
    let sdk_issuer = Arc::clone(&state.sdk_tokens);
    let session_store = Arc::clone(&state.session_store);
    let db = Arc::clone(&state.db);
    let replica_state = state.clone();
    let server = on_heap(move || Server::with_state(config, state)).await?;
    let bound = on_heap(move || server.bind()).await?;
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(on_heap(move || async move {
        bound.serve().await.expect("server should run");
    }));
    let http = Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = http.get(format!("{base_url}/api/v1/healthz")).send().await {
            if response.status().is_success() {
                break;
            }
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(RunningServer {
        base_url,
        state: replica_state,
        sdk_issuer,
        session_store,
        db,
        handle,
    })
}

/// Restart the server over the same database and workspaces — the Manager's
/// whole world goes away and comes back. The executor fleet is re-advertised,
/// as enrolled executors re-send `Hello` to a restarted server.
async fn restart(server: RunningServer, temp: &Path) -> anyhow::Result<RunningServer> {
    server.stop().await;
    let server = start_server(temp).await?;
    server.advertise("linux-executor", &[feature("os.linux")]).await;
    Ok(server)
}

async fn create_task(
    server: &RunningServer,
    workspace: &Path,
    budget: Option<Value>,
) -> anyhow::Result<String> {
    fs::create_dir_all(workspace)?;
    let request = CreateTaskRequest {
        execution_profile: None,
        budget: budget.map(serde_json::from_value).transpose()?,
        org_id: None,
        project_id: None,
        prompt: "a program that starts durable operations".to_string(),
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
            display_name: None,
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
        requires: Vec::new(),
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    };
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let created: CreateTaskResponse = client.create_task(&request).await?;
    Ok(created.task_id)
}

/// One SDK call: `(status, headers' ETag, JSON body)`.
async fn sdk_call(
    server: &RunningServer,
    method: reqwest::Method,
    path: &str,
    token: &str,
    if_match: Option<&str>,
    body: Option<Value>,
) -> anyhow::Result<(StatusCode, Option<String>, Value)> {
    let mut request = Client::new()
        .request(method, server.api_url(path))
        .header("Authorization", format!("AhSdkToken {token}"));
    if let Some(if_match) = if_match {
        request = request.header("If-Match", if_match);
    }
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await?;
    let status = response.status();
    let etag = response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let text = response.text().await?;
    Ok((
        status,
        etag,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    ))
}

async fn start_op(
    server: &RunningServer,
    token: &str,
    task_id: &str,
    body: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let (status, _, body) = sdk_call(
        server,
        reqwest::Method::POST,
        &format!("/tasks/{task_id}/operations"),
        token,
        None,
        Some(body),
    )
    .await?;
    Ok((status, body))
}

async fn read_op(
    server: &RunningServer,
    token: &str,
    task_id: &str,
    id: &str,
) -> anyhow::Result<(Value, String)> {
    let (status, etag, body) = sdk_call(
        server,
        reqwest::Method::GET,
        &format!("/tasks/{task_id}/operations/{id}"),
        token,
        None,
        None,
    )
    .await?;
    anyhow::ensure!(
        status == StatusCode::OK,
        "readOperation {id} failed {status}: {body}"
    );
    Ok((body, etag.expect("read carries an ETag")))
}

async fn list_ops(
    server: &RunningServer,
    token: &str,
    task_id: &str,
    query: &str,
) -> anyhow::Result<Vec<Value>> {
    let (status, _, body) = sdk_call(
        server,
        reqwest::Method::GET,
        &format!("/tasks/{task_id}/operations{query}"),
        token,
        None,
        None,
    )
    .await?;
    anyhow::ensure!(
        status == StatusCode::OK,
        "listOperations failed {status}: {body}"
    );
    Ok(body["operations"].as_array().cloned().unwrap_or_default())
}

/// Every session of the task carrying `sdk.operation == operation_id`, read
/// through the ordinary REST surface rather than the operation API.
async fn sessions_of_operation(
    server: &RunningServer,
    task_id: &str,
    operation_id: &str,
) -> anyhow::Result<Vec<String>> {
    let response = Client::new()
        .get(server.api_url(&format!("/tasks/{task_id}/sessions")))
        .send()
        .await?;
    let body: Value = response.json().await?;
    Ok(body["sessions"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|session| session["labels"]["sdk.operation"] == json!(operation_id))
        .filter_map(|session| session["id"].as_str().map(str::to_string))
        .collect())
}

async fn submit_result(
    server: &RunningServer,
    token: &str,
    session_id: &str,
    result: Value,
) -> anyhow::Result<()> {
    let (status, _, body) = sdk_call(
        server,
        reqwest::Method::POST,
        &format!("/sessions/{session_id}/result"),
        token,
        None,
        Some(result),
    )
    .await?;
    anyhow::ensure!(
        status == StatusCode::OK,
        "submitResult failed {status}: {body}"
    );
    Ok(())
}

/// When the rewound claim was made.
enum ClaimedAt {
    /// When the operation really claimed it — the crash happened then.
    Recorded,
    /// Now — the crash is happening as the row is rewritten.
    Now,
}

/// Rewrite an operation's row into exactly what a server that stopped right
/// after its FIRST dispatch claim leaves, and return the claim's deadline.
///
/// The first two durable writes of every operation are the intent (revision
/// 1, event 0) and the claim of attempt 1 (revision 2, event 1); nothing after
/// them happened. So the row is put back to that second write: `pending`, no
/// attempt, no session, no receipt, no error, result or settle time, the event
/// log ending at `dispatch_claimed`, the claim columns holding attempt 1
/// with the deadline `claimed_at + DISPATCH_LEASE`, and no bound session.
async fn rewind_to_first_claim(
    db: &Database,
    task_id: &str,
    operation_id: &str,
    claimed_at: ClaimedAt,
) -> anyhow::Result<chrono::DateTime<chrono::Utc>> {
    let document: String = sqlx::query_scalar(
        "SELECT document FROM task_operations WHERE task_id = ? AND operation_id = ?",
    )
    .bind(task_id)
    .bind(operation_id)
    .fetch_one(db.pool())
    .await?;
    let mut doc: Value = serde_json::from_str(&document)?;
    let mut events = doc["events"].as_array().cloned().unwrap_or_default();
    anyhow::ensure!(
        events.len() >= 2
            && events[0]["kind"] == "intent_recorded"
            && events[1]["kind"] == "dispatch_claimed"
            && events[1]["seq"] == 1
            && events[1]["attempt"] == 1,
        "operation {operation_id} did not start with intent then the first claim: {events:?}"
    );
    events.truncate(2);
    let claimed_at = match claimed_at {
        ClaimedAt::Recorded => {
            chrono::DateTime::parse_from_rfc3339(events[1]["at"].as_str().unwrap_or_default())?
                .with_timezone(&chrono::Utc)
        }
        ClaimedAt::Now => chrono::Utc::now(),
    };
    let at = claimed_at.to_rfc3339();
    events[1]["at"] = json!(at);
    doc["events"] = Value::Array(events);
    doc["nextEventSeq"] = json!(2);
    let record = doc["record"].as_object_mut().expect("record object");
    record.insert("status".into(), json!("pending"));
    record.insert("attempts".into(), json!(0));
    record.insert("receipts".into(), json!([]));
    record.insert("revision".into(), json!(2));
    record.insert("updatedAt".into(), json!(at));
    for absent in ["sessionId", "error", "result", "settledAt"] {
        record.remove(absent);
    }
    let deadline = claimed_at + chrono::Duration::from_std(DISPATCH_LEASE)?;
    let updated = sqlx::query(
        "UPDATE task_operations SET status = 'pending', revision = 2, claim_attempt = 1, \
             claim_owner = ?, claim_deadline = ?, bound_session_id = NULL, document = ?, \
             updated_at = ? \
         WHERE task_id = ? AND operation_id = ?",
    )
    .bind(CRASHED_REPLICA)
    .bind(deadline.to_rfc3339())
    .bind(serde_json::to_string(&doc)?)
    .bind(&at)
    .bind(task_id)
    .bind(operation_id)
    .execute(db.pool())
    .await?
    .rows_affected();
    anyhow::ensure!(updated == 1, "rewind {operation_id}: {updated} rows");
    Ok(deadline)
}

/// Sleep until just past `deadline`.
async fn sleep_past(deadline: chrono::DateTime<chrono::Utc>) {
    let remaining = (deadline - chrono::Utc::now()).to_std().unwrap_or_default();
    tokio::time::sleep(remaining + Duration::from_millis(250)).await;
}

// ---------------------------------------------------------------------------
// The dispatch gate
// ---------------------------------------------------------------------------

/// One armed stop: the dispatch reports that it got there, then waits to be
/// told whether to carry on or to behave as a server that stopped there.
#[derive(Debug)]
struct ArmedPoint {
    reached: oneshot::Sender<()>,
    release: oneshot::Receiver<DispatchProbeAction>,
}

/// The test's [`OperationDispatchProbe`]: holds a chosen dispatch at a chosen
/// in-doubt point until the scenario has put another replica's action inside
/// that window. Each arm stops one dispatch once; every other dispatch passes.
#[derive(Debug, Default)]
struct DispatchGate {
    armed: std::sync::Mutex<HashMap<(String, DispatchPoint), ArmedPoint>>,
}

/// The scenario's end of one armed stop.
struct GateHandle {
    reached: oneshot::Receiver<()>,
    release: oneshot::Sender<DispatchProbeAction>,
}

impl GateHandle {
    /// Wait until the dispatch is held at the point. Bounded, so a scenario
    /// whose dispatch never gets there fails instead of hanging.
    async fn held(&mut self, what: &str) -> anyhow::Result<()> {
        tokio::time::timeout(Duration::from_secs(60), &mut self.reached)
            .await
            .map_err(|_| anyhow::anyhow!("{what}: the dispatch never reached its stop"))?
            .map_err(|_| anyhow::anyhow!("{what}: the gate was dropped"))
    }

    fn release(self, action: DispatchProbeAction) {
        let _ = self.release.send(action);
    }
}

impl DispatchGate {
    fn arm(&self, operation_id: &str, point: DispatchPoint) -> GateHandle {
        let (reached_tx, reached_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        self.armed.lock().expect("gate lock").insert(
            (operation_id.to_string(), point),
            ArmedPoint {
                reached: reached_tx,
                release: release_rx,
            },
        );
        GateHandle {
            reached: reached_rx,
            release: release_tx,
        }
    }
}

#[async_trait::async_trait]
impl OperationDispatchProbe for DispatchGate {
    async fn reached(
        &self,
        point: DispatchPoint,
        operation_id: &str,
        _attempt: u32,
    ) -> DispatchProbeAction {
        let armed =
            self.armed.lock().expect("gate lock").remove(&(operation_id.to_string(), point));
        let Some(armed) = armed else {
            return DispatchProbeAction::Continue;
        };
        let _ = armed.reached.send(());
        armed.release.await.unwrap_or(DispatchProbeAction::Continue)
    }
}

/// The id the server derives for an unscoped `key` of `task_id`.
fn unscoped_operation_id(task_id: &str, key: &str) -> String {
    operation_id(task_id, &OperationScope::default(), key)
}

/// The deadline of the dispatch claim an operation holds now.
async fn stored_claim_deadline(
    db: &Database,
    operation_id: &str,
) -> anyhow::Result<chrono::DateTime<chrono::Utc>> {
    let deadline: Option<String> =
        sqlx::query_scalar("SELECT claim_deadline FROM task_operations WHERE operation_id = ?")
            .bind(operation_id)
            .fetch_one(db.pool())
            .await?;
    let deadline = deadline.ok_or_else(|| anyhow::anyhow!("{operation_id} holds no claim"))?;
    Ok(chrono::DateTime::parse_from_rfc3339(&deadline)?.with_timezone(&chrono::Utc))
}

/// A session's status as every observer of it sees it.
async fn session_status(server: &RunningServer, session_id: &str) -> anyhow::Result<SessionStatus> {
    let view = session_view(server, session_id).await?;
    serde_json::from_value(view["status"].clone())
        .map_err(|err| anyhow::anyhow!("session {session_id} status in {view}: {err}"))
}

/// The labelled sessions of an operation that have not ended.
async fn live_sessions_of_operation(
    server: &RunningServer,
    task_id: &str,
    operation_id: &str,
) -> anyhow::Result<Vec<String>> {
    let mut live = Vec::new();
    for session_id in sessions_of_operation(server, task_id, operation_id).await? {
        if !session_status(server, &session_id).await?.is_terminal() {
            live.push(session_id);
        }
    }
    Ok(live)
}

/// The labelled session of an operation other than `bound`.
async fn the_other_session(
    server: &RunningServer,
    task_id: &str,
    operation_id: &str,
    bound: Option<&str>,
) -> anyhow::Result<String> {
    let others: Vec<String> = sessions_of_operation(server, task_id, operation_id)
        .await?
        .into_iter()
        .filter(|session_id| Some(session_id.as_str()) != bound)
        .collect();
    anyhow::ensure!(
        others.len() == 1,
        "{operation_id}: expected exactly one labelled session besides {bound:?}, got {others:?}"
    );
    Ok(others[0].clone())
}

/// The id of a task's root session — the one no SDK call spawned.
async fn root_session(server: &RunningServer, task_id: &str) -> anyhow::Result<String> {
    let body: Value = Client::new()
        .get(server.api_url(&format!("/tasks/{task_id}/sessions")))
        .send()
        .await?
        .json()
        .await?;
    body["sessions"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .find(|session| session["labels"].get("sdk.role").is_none())
        .and_then(|session| session["id"].as_str().map(str::to_string))
        .ok_or_else(|| anyhow::anyhow!("task {task_id} has no root session: {body}"))
}

/// A session as the ordinary REST surface shows it.
async fn session_view(server: &RunningServer, session_id: &str) -> anyhow::Result<Value> {
    Ok(Client::new()
        .get(server.api_url(&format!("/sessions/{session_id}")))
        .send()
        .await?
        .json()
        .await?)
}

fn event_kinds(events: &Value) -> Vec<String> {
    events["events"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|event| event["kind"].as_str().map(str::to_string))
        .collect()
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate lives under crates/")
        .to_path_buf()
}

async fn wait_for_file(path: &Path, timeout: Duration) -> anyhow::Result<Value> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Ok(bytes) = fs::read(path) {
            if let Ok(value) = serde_json::from_slice(&bytes) {
                return Ok(value);
            }
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

const VERDICT_SCHEMA: &str = r#"{"type":"object","required":["verdict"],"properties":{"verdict":{"enum":["clean","dirty"]}}}"#;

fn write_ts_driver(path: &Path) -> anyhow::Result<()> {
    let module = url::Url::from_file_path(repo_root().join("js-libs/sdk/src/index.ts"))
        .map_err(|_| anyhow::anyhow!("SDK module URL"))?;
    fs::write(
        path,
        format!(
            r#"
import fs from 'node:fs';
import {{ OperationRejected, TaskOrchestrationSDK, UnsupportedContract, type StartOperationRequest }} from '{module}';

const Verdict = {VERDICT_SCHEMA} as const;

async function main() {{
  const sdk = new TaskOrchestrationSDK({{
    baseUrl: process.env.AH_SDK_BASE_URL,
    token: process.env.AH_SDK_TOKEN,
  }});
  const contracts = await sdk.negotiateContracts();
  const request = {{
    kind: 'session' as const,
    key: 'ts/review',
    role: 'reviewer' as const,
    prompt: 'Review the TypeScript change.',
    input: {{ round: 1 }},
    outputSchema: Verdict,
  }};
  const started = await sdk.startOperation(request);
  const replay = await sdk.startOperation(request);
  let conflict: unknown = null;
  try {{
    await sdk.startOperation({{ ...request, prompt: 'Review something else.' }});
  }} catch (error) {{
    if (!(error instanceof OperationRejected)) throw error;
    conflict = {{ code: error.code, status: error.status, operationId: error.body.operationId }};
  }}
  let unsupported: unknown = null;
  try {{
    await sdk.startOperation({{ kind: 'observation', key: 'ts/observe' }} as unknown as StartOperationRequest);
  }} catch (error) {{
    if (!(error instanceof UnsupportedContract)) throw error;
    unsupported = error.code;
  }}
  fs.writeFileSync(process.env.GW1_PROGRESS!, JSON.stringify({{ contracts, started, replay, conflict, unsupported }}));
  // Passing the record (not just its id) carries the result type inferred
  // from `outputSchema`, so `result.verdict` is checked at compile time.
  const result = await sdk.waitOperation(started.operation, {{ timeoutMs: 120000 }});
  const verdict: 'clean' | 'dirty' = result.verdict;
  const record = await sdk.readOperation(started.operation.id);
  fs.writeFileSync(process.env.GW1_RESULT!, JSON.stringify({{ verdict, record }}));
}}

main().catch(error => {{
  console.error(error);
  process.exit(1);
}});
"#
        ),
    )?;
    Ok(())
}

fn write_python_driver(path: &Path) -> anyhow::Result<()> {
    fs::write(
        path,
        format!(
            r#"
import json
import os
from agent_harbor import OperationRejected, TaskOrchestrationSDK, UnsupportedContract

sdk = TaskOrchestrationSDK(timeout=30)
contracts = sdk.negotiate_contracts()
request = {{
    "kind": "session",
    "key": "py/review",
    "role": "reviewer",
    "prompt": "Review the Python change.",
    "input": {{"round": 1}},
    "outputSchema": json.loads({VERDICT_SCHEMA:?}),
}}
started = sdk.start_operation(request)
replay = sdk.start_operation(request)
conflict = None
try:
    sdk.start_operation({{**request, "prompt": "Review something else."}})
except OperationRejected as error:
    conflict = {{"code": error.code, "status": error.status, "operationId": error.detail.get("operationId")}}
unsupported = None
try:
    sdk.start_operation({{"kind": "observation", "key": "py/observe"}})
except UnsupportedContract as error:
    unsupported = error.code
with open(os.environ["GW1_PROGRESS"], "w", encoding="utf-8") as handle:
    json.dump({{"contracts": contracts, "started": started, "replay": replay, "conflict": conflict, "unsupported": unsupported}}, handle)
result = sdk.wait_operation(started["operation"]["id"], timeout=120)
record = sdk.read_operation(started["operation"]["id"])
with open(os.environ["GW1_RESULT"], "w", encoding="utf-8") as handle:
    json.dump({{"verdict": result["verdict"], "record": record}}, handle)
"#
        ),
    )?;
    Ok(())
}

/// Run one SDK driver to completion while answering its operation: wait for
/// the driver to report the operation it started, submit a validated verdict
/// as the session, complete the session, and collect the driver's result.
async fn drive_sdk_client(
    server: &RunningServer,
    task_id: &str,
    mut command: Command,
    dir: &Path,
    name: &str,
    log: &mut TestLog,
) -> anyhow::Result<(Value, Value)> {
    let progress = dir.join(format!("{name}-progress.json"));
    let result = dir.join(format!("{name}-result.json"));
    let token = server.manager_token(task_id);
    let child = command
        .env("AH_SDK_BASE_URL", format!("{}/api/v1", server.base_url))
        .env("AH_SDK_TOKEN", &token)
        .env("GW1_PROGRESS", &progress)
        .env("GW1_RESULT", &result)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let progress_value = match wait_for_file(&progress, Duration::from_secs(120)).await {
        Ok(value) => value,
        Err(err) => {
            let output = child.wait_with_output().await?;
            log.record(format!(
                "{name} stdout: {}",
                String::from_utf8_lossy(&output.stdout)
            ));
            log.record(format!(
                "{name} stderr: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
            return Err(err);
        }
    };
    log.record(format!("{name} progress: {progress_value}"));
    let session_id = progress_value["started"]["operation"]["sessionId"]
        .as_str()
        .ok_or_else(|| {
            anyhow::anyhow!("{name}: started operation has no session: {progress_value}")
        })?
        .to_string();
    submit_result(server, &token, &session_id, json!({ "verdict": "clean" })).await?;
    server.end_session(&session_id, SessionStatus::Completed).await;
    let output = child.wait_with_output().await?;
    log.record(format!("{name} status={}", output.status));
    log.record(format!(
        "{name} stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    ));
    log.record(format!(
        "{name} stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    ));
    anyhow::ensure!(output.status.success(), "{name} SDK driver failed");
    let result_value: Value = serde_json::from_slice(&fs::read(&result)?)?;
    Ok((progress_value, result_value))
}

fn assert_driver(name: &str, key: &str, progress: &Value, result: &Value, unsupported: &str) {
    assert_eq!(
        progress["contracts"]["operations"]["versions"],
        json!([1]),
        "{name}"
    );
    assert_eq!(progress["started"]["disposition"], "created", "{name}");
    assert_eq!(progress["started"]["operation"]["key"], key, "{name}");
    assert_eq!(
        progress["started"]["operation"]["status"], "running",
        "{name}"
    );
    assert_eq!(
        progress["replay"]["disposition"], "existing",
        "{name}: a retry must replay"
    );
    assert_eq!(
        progress["replay"]["operation"]["id"], progress["started"]["operation"]["id"],
        "{name}: the same key names the same operation"
    );
    assert_eq!(
        progress["replay"]["operation"]["sessionId"], progress["started"]["operation"]["sessionId"],
        "{name}: a replay must not launch a second session"
    );
    assert_eq!(
        progress["conflict"]["code"], "operation_key_conflict",
        "{name}"
    );
    assert_eq!(progress["conflict"]["status"], 409, "{name}");
    assert_eq!(
        progress["conflict"]["operationId"], progress["started"]["operation"]["id"],
        "{name}"
    );
    assert_eq!(
        progress["unsupported"], unsupported,
        "{name}: refused before sending"
    );
    assert_eq!(
        result["verdict"], "clean",
        "{name}: the validated result comes back typed"
    );
    assert_eq!(result["record"]["status"], "succeeded", "{name}");
    assert_eq!(result["record"]["attempts"], 1, "{name}");
    assert_eq!(
        result["record"]["receipts"][0]["kind"], "session_dispatched",
        "{name}"
    );
}

// ---------------------------------------------------------------------------
// The milestone verification
// ---------------------------------------------------------------------------

/// The milestone scenario, sections 1-9 in order (see the module docs).
///
/// Each section is its own async function, whose future the scenario builds
/// on the heap ([`on_heap`]). As one body, the scenario's unoptimized poll
/// frame held a slot for every temporary of every section at once and
/// outgrew a test thread's default stack; split, each frame holds one
/// section's.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_gw_operation_contract_and_idempotency() -> anyhow::Result<()> {
    on_heap(operation_contract_and_idempotency).await
}

/// The operation section 4 records under `impl/M2`, which sections 6 and 7
/// act on.
struct ImplOperation {
    id: String,
    session: String,
}

/// A session operation for the plain reviewer role under `key`.
fn session_op(key: &str) -> Value {
    json!({
        "contractVersion": 1, "kind": "session", "key": key,
        "role": "reviewer", "prompt": "Review it."
    })
}

/// The reviewer operation section 9 races the gated holder's dispatch of.
fn review_once(key: &str) -> Value {
    json!({
        "contractVersion": 1, "kind": "session", "key": key,
        "role": "reviewer", "prompt": "Review it, once."
    })
}

async fn operation_contract_and_idempotency() -> anyhow::Result<()> {
    let mut log = TestLog::new("operation-contract-and-idempotency");
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    server.advertise("linux-executor", &[feature("os.linux")]).await;

    let workspace = temp.path().join("workspace");
    let task_id = create_task(&server, &workspace, None).await?;
    let other_workspace = temp.path().join("other-workspace");
    let other_task = create_task(&server, &other_workspace, None).await?;
    let budget_workspace = temp.path().join("budget-workspace");
    let budget_task = create_task(
        &server,
        &budget_workspace,
        Some(json!({ "total": 200000, "unit": "tokens" })),
    )
    .await?;
    log.record(format!(
        "task={task_id} other={other_task} budget={budget_task}"
    ));

    on_heap(|| negotiate_capabilities(&mut log, &server, &task_id)).await?;
    on_heap(|| drive_compatible_sdk_clients(&mut log, &server, temp.path(), &task_id)).await?;
    on_heap(|| refuse_incompatible_requests(&mut log, &server, &task_id)).await?;
    let (server, implementation) =
        on_heap(|| recover_the_same_key(server, temp.path(), &task_id)).await?;
    let server = on_heap(|| placement_errors(server, temp.path(), &task_id)).await?;
    on_heap(|| budget_errors(&mut log, &server, &budget_task)).await?;
    on_heap(|| authority(&server, &task_id, &other_task, &implementation)).await?;
    on_heap(|| adoption_and_lifecycle(&mut log, &server, &task_id, &implementation)).await?;
    let replica = on_heap(|| two_replicas(&mut log, &server, temp.path(), &task_id)).await?;
    on_heap(|| races_inside_one_dispatch(&mut log, &replica, temp.path(), &task_id)).await?;

    replica.stop().await;
    server.stop().await;
    Ok(())
}

/// Section 1: capability negotiation, role-filtered.
async fn negotiate_capabilities(
    log: &mut TestLog,
    server: &RunningServer,
    task_id: &str,
) -> anyhow::Result<()> {
    let manager = server.manager_token(task_id);
    let reviewer = server.role_token(task_id, "reviewer");
    // --- 1. Capability negotiation -------------------------------------------
    let (status, _, discovered) =
        sdk_call(server, reqwest::Method::GET, "/sdk", &manager, None, None).await?;
    assert_eq!(status, StatusCode::OK, "{discovered}");
    log.record(format!("discovery: {discovered}"));
    let names: Vec<&str> = discovered["capabilities"]
        .as_array()
        .expect("capabilities")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for capability in [
        "startOperation",
        "readOperation",
        "listOperations",
        "waitOperation",
        "operationEvents",
        "cancelOperation",
        "resumeOperation",
        "readGraph",
        "putGraph",
        "spawnSession",
    ] {
        assert!(
            names.contains(&capability),
            "manager discovery lacks {capability}: {names:?}"
        );
    }
    assert_eq!(
        discovered["contracts"]["operations"]["versions"],
        json!([1])
    );
    assert_eq!(
        discovered["contracts"]["operations"]["kinds"],
        json!(["session", "integration", "wait"])
    );
    assert_eq!(
        discovered["contracts"]["operations"]["lifecycle"],
        json!(["cancel", "resume", "reconcile"])
    );
    assert_eq!(
        discovered["contracts"]["workflowGraph"]["schemaVersions"],
        json!([1])
    );
    assert!(
        discovered["contracts"]["workflowGraph"]["nodeKinds"]
            .as_array()
            .expect("node kinds")
            .contains(&json!("repeatUntil"))
    );
    assert_eq!(
        discovered["contracts"]["workflowRegistry"]["versions"],
        json!([1])
    );
    assert_eq!(discovered["limits"]["operations"], 4096);
    assert_eq!(discovered["limits"]["operationWaitMs"], 60000);

    let (_, _, reviewer_discovery) =
        sdk_call(server, reqwest::Method::GET, "/sdk", &reviewer, None, None).await?;
    let reviewer_names: Vec<&str> = reviewer_discovery["capabilities"]
        .as_array()
        .expect("capabilities")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for gated in [
        "startOperation",
        "cancelOperation",
        "resumeOperation",
        "putGraph",
        "spawnSession",
    ] {
        assert!(
            !reviewer_names.contains(&gated),
            "a reviewer must not be offered {gated}"
        );
    }
    for open in [
        "readOperation",
        "listOperations",
        "waitOperation",
        "operationEvents",
        "readGraph",
        "submitResult",
    ] {
        assert!(
            reviewer_names.contains(&open),
            "a reviewer must be offered {open}"
        );
    }
    Ok(())
}

/// Section 2: the real TypeScript and Python SDK wrappers, as separate
/// processes.
async fn drive_compatible_sdk_clients(
    log: &mut TestLog,
    server: &RunningServer,
    temp: &Path,
    task_id: &str,
) -> anyhow::Result<()> {
    // --- 2. Compatible SDK clients (real wrappers, separate processes) --------
    let drivers = temp.join("drivers");
    fs::create_dir_all(&drivers)?;
    let ts_driver = drivers.join("gw1-driver.ts");
    write_ts_driver(&ts_driver)?;
    let mut ts = Command::new(if cfg!(windows) { "yarn.cmd" } else { "yarn" });
    ts.arg("tsx").arg(&ts_driver).current_dir(repo_root());
    let (ts_progress, ts_result) =
        drive_sdk_client(server, task_id, ts, &drivers, "ts", log).await?;
    assert_driver(
        "typescript",
        "ts/review",
        &ts_progress,
        &ts_result,
        "unsupported_operation_kind",
    );

    let py_driver = drivers.join("gw1_driver.py");
    write_python_driver(&py_driver)?;
    let mut py = Command::new(if cfg!(windows) { "python" } else { "python3" });
    py.arg(&py_driver).env(
        "PYTHONPATH",
        repo_root().join("python-libs/agent-harbor-sdk"),
    );
    let (py_progress, py_result) =
        drive_sdk_client(server, task_id, py, &drivers, "py", log).await?;
    assert_driver(
        "python",
        "py/review",
        &py_progress,
        &py_result,
        "unsupported_operation_kind",
    );
    Ok(())
}

/// Section 3: typed refusals, none of which records anything.
async fn refuse_incompatible_requests(
    log: &mut TestLog,
    server: &RunningServer,
    task_id: &str,
) -> anyhow::Result<()> {
    let manager = server.manager_token(task_id);
    // --- 3. Typed refusals, none of which records anything -------------------
    let mut refusals: Vec<(Value, StatusCode, &str, Option<&str>)> = Vec::new();
    let mut newer = session_op("refused/newer");
    newer["contractVersion"] = json!(2);
    refusals.push((
        newer,
        StatusCode::BAD_REQUEST,
        "unsupported_contract_version",
        Some("contractVersion"),
    ));
    let mut unversioned = session_op("refused/unversioned");
    unversioned.as_object_mut().expect("object").remove("contractVersion");
    refusals.push((
        unversioned,
        StatusCode::BAD_REQUEST,
        "invalid_operation",
        Some("contractVersion"),
    ));
    refusals.push((
        json!({ "contractVersion": 1, "kind": "script", "key": "refused/script", "asset": "scripts/verify.mjs" }),
        StatusCode::BAD_REQUEST,
        "unsupported_operation_kind",
        Some("kind"),
    ));
    refusals.push((
        json!({ "contractVersion": 1, "kind": "teleport", "key": "refused/teleport" }),
        StatusCode::BAD_REQUEST,
        "unsupported_operation_kind",
        Some("kind"),
    ));
    let mut names_agent = session_op("refused/agent");
    names_agent["agent"] = json!("codex");
    refusals.push((
        names_agent,
        StatusCode::BAD_REQUEST,
        "policy_violation",
        Some("agent"),
    ));
    let mut names_budget = session_op("refused/budget");
    names_budget["budget"] = json!({ "total": 1 });
    refusals.push((
        names_budget,
        StatusCode::BAD_REQUEST,
        "policy_violation",
        Some("budget"),
    ));
    let mut unknown_field = session_op("refused/unknown");
    unknown_field["colour"] = json!("blue");
    refusals.push((
        unknown_field,
        StatusCode::BAD_REQUEST,
        "invalid_operation",
        None,
    ));
    refusals.push((
        session_op("../escape"),
        StatusCode::BAD_REQUEST,
        "invalid_operation",
        Some("key"),
    ));
    let mut bad_input = session_op("refused/input");
    bad_input["inputSchema"] = json!({ "type": "object", "required": ["revision"] });
    bad_input["input"] = json!({ "branch": "dev" });
    refusals.push((
        bad_input,
        StatusCode::UNPROCESSABLE_ENTITY,
        "input_schema_violation",
        Some("input"),
    ));
    let mut bad_schema = session_op("refused/schema");
    bad_schema["outputSchema"] = json!({ "type": 12 });
    refusals.push((
        bad_schema,
        StatusCode::BAD_REQUEST,
        "schema_invalid",
        Some("outputSchema"),
    ));
    let mut no_prompt = session_op("refused/prompt");
    no_prompt["prompt"] = json!("  ");
    refusals.push((
        no_prompt,
        StatusCode::BAD_REQUEST,
        "invalid_operation",
        Some("prompt"),
    ));
    let mut bad_role = session_op("refused/role");
    bad_role["role"] = json!("manager");
    refusals.push((
        bad_role,
        StatusCode::BAD_REQUEST,
        "invalid_operation",
        Some("role"),
    ));
    for (body, expected_status, code, field) in refusals {
        let (status, refusal) = start_op(server, &manager, task_id, body.clone()).await?;
        log.record(format!("refusal {code}: {refusal}"));
        assert_eq!(status, expected_status, "{body} -> {refusal}");
        assert_eq!(refusal["error"], code, "{body} -> {refusal}");
        assert!(refusal["detail"].as_str().is_some_and(|detail| !detail.is_empty()));
        if let Some(field) = field {
            assert_eq!(refusal["field"], field, "{body} -> {refusal}");
        }
        if code == "unsupported_contract_version" {
            assert_eq!(refusal["supported"], json!(["1"]));
        }
        if code == "input_schema_violation" {
            assert!(!refusal["violations"].as_array().expect("violations").is_empty());
        }
    }
    let (_, script_refusal) = start_op(
        server,
        &manager,
        task_id,
        json!({ "contractVersion": 1, "kind": "script", "key": "refused/script2" }),
    )
    .await?;
    assert_eq!(
        script_refusal["supported"],
        json!(["session", "integration", "wait"]),
        "the refusal names what IS executable"
    );
    let recorded = list_ops(server, &manager, task_id, "").await?;
    assert!(
        recorded
            .iter()
            .all(|op| !op["key"].as_str().unwrap_or("").starts_with("refused/")),
        "a refused request must not leave an operation behind: {recorded:?}"
    );
    assert_eq!(
        recorded.len(),
        2,
        "only the two SDK-client operations exist so far"
    );
    Ok(())
}

/// Section 4: same-key recovery across a restart and across the crash window
/// between creating a session and recording it. Returns the restarted server
/// and the recovered operation.
async fn recover_the_same_key(
    mut server: RunningServer,
    temp: &Path,
    task_id: &str,
) -> anyhow::Result<(RunningServer, ImplOperation)> {
    let manager = server.manager_token(task_id);
    // --- 4. Same-key recovery -------------------------------------------------
    let impl_request = json!({
        "contractVersion": 1, "kind": "session", "key": "impl/M2",
        "role": "implementation", "prompt": "Implement M2.",
        "input": { "milestone": "M2" }
    });
    let (status, created) = start_op(&server, &manager, task_id, impl_request.clone()).await?;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["disposition"], "created");
    let impl_id = created["operation"]["id"].as_str().expect("id").to_string();
    let impl_session = created["operation"]["sessionId"].as_str().expect("session").to_string();
    assert!(impl_id.starts_with("op_"));
    assert_eq!(
        sessions_of_operation(&server, task_id, &impl_id).await?,
        vec![impl_session.clone()]
    );

    // (a) A whole-server restart: the same key replays the same operation.
    server = restart(server, temp).await?;
    let manager = server.manager_token(task_id);
    let (status, replay) = start_op(&server, &manager, task_id, impl_request.clone()).await?;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["disposition"], "existing");
    assert_eq!(replay["operation"]["id"], impl_id.as_str());
    assert_eq!(replay["operation"]["sessionId"], impl_session.as_str());
    assert_eq!(
        sessions_of_operation(&server, task_id, &impl_id).await?,
        vec![impl_session.clone()]
    );

    // (b) The crash window: the session exists, the record never learned it.
    // The server stopped right after its claim and the session it created;
    // the row holds the claim and nothing later.
    let db = Arc::clone(&server.db);
    server.stop().await;
    let crashed_claim_deadline =
        rewind_to_first_claim(&db, task_id, &impl_id, ClaimedAt::Recorded).await?;
    drop(db);
    // A live claim is honoured by every replica, even with its session
    // visible: the crashed holder's claim is recovered once its lease lapses.
    sleep_past(crashed_claim_deadline).await;
    server = start_server(temp).await?;
    server.advertise("linux-executor", &[feature("os.linux")]).await;
    let manager = server.manager_token(task_id);
    let (status, recovered) = start_op(&server, &manager, task_id, impl_request.clone()).await?;
    assert_eq!(status, StatusCode::OK, "{recovered}");
    assert_eq!(recovered["disposition"], "existing");
    assert_eq!(recovered["operation"]["status"], "running");
    assert_eq!(
        recovered["operation"]["sessionId"],
        impl_session.as_str(),
        "recovery must adopt the session the in-doubt dispatch created"
    );
    assert_eq!(recovered["operation"]["attempts"], 1);
    assert_eq!(
        recovered["operation"]["receipts"][0]["kind"],
        "session_recovered"
    );
    assert_eq!(
        sessions_of_operation(&server, task_id, &impl_id).await?,
        vec![impl_session.clone()],
        "recovery must not launch a duplicate"
    );
    let (_, _, impl_events) = sdk_call(
        &server,
        reqwest::Method::GET,
        &format!("/tasks/{task_id}/operations/{impl_id}/events"),
        &reviewer_token(&server, task_id),
        None,
        None,
    )
    .await?;
    // Exactly the history the crash left, then the recovery — nothing the
    // crashed server never wrote.
    assert_eq!(
        event_kinds(&impl_events),
        ["intent_recorded", "dispatch_claimed", "recovered"],
        "{impl_events}"
    );

    // Different input under the same key is a typed conflict naming both digests.
    let mut conflicting = impl_request.clone();
    conflicting["input"] = json!({ "milestone": "M3" });
    let (status, conflict) = start_op(&server, &manager, task_id, conflicting).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["error"], "operation_key_conflict");
    assert_eq!(conflict["operationId"], impl_id.as_str());
    assert_ne!(
        conflict["existingInputDigest"],
        conflict["requestedInputDigest"]
    );
    // ... while the same input spelled differently (key order, a contract
    // version field order) is the same operation.
    let respelled = json!({
        "input": { "milestone": "M2" }, "prompt": "Implement M2.", "role": "implementation",
        "key": "impl/M2", "kind": "session", "contractVersion": 1
    });
    let (status, respelled) = start_op(&server, &manager, task_id, respelled).await?;
    assert_eq!(status, StatusCode::OK, "{respelled}");
    assert_eq!(respelled["operation"]["id"], impl_id.as_str());

    // A scope is part of identity: the same key in another run is new work.
    let mut scoped = impl_request.clone();
    scoped["scope"] = json!({ "runId": "run-2" });
    let (status, scoped) = start_op(&server, &manager, task_id, scoped).await?;
    assert_eq!(status, StatusCode::CREATED, "{scoped}");
    assert_ne!(scoped["operation"]["id"], impl_id.as_str());
    assert_eq!(
        list_ops(&server, &manager, task_id, "?runId=run-2").await?.len(),
        1
    );
    Ok((
        server,
        ImplOperation {
            id: impl_id,
            session: impl_session,
        },
    ))
}

/// Section 5, placement: `blocked` with `unmet`, ETag preconditions, a crash
/// between claiming a dispatch and performing it, and `resume` onto a newly
/// enrolled executor. Returns the restarted server.
async fn placement_errors(
    mut server: RunningServer,
    temp: &Path,
    task_id: &str,
) -> anyhow::Result<RunningServer> {
    let manager = server.manager_token(task_id);
    // --- 5. Placement and budget errors --------------------------------------
    let msi_request = json!({
        "contractVersion": 1, "kind": "session", "key": "build/msi",
        "role": "implementation", "prompt": "Build and sign the MSI.",
        "requires": [{ "feature": "os.windows" }]
    });
    let (status, blocked) = start_op(&server, &manager, task_id, msi_request.clone()).await?;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "the intent is durable even though placement failed: {blocked}"
    );
    let msi_id = blocked["operation"]["id"].as_str().expect("id").to_string();
    assert_eq!(blocked["operation"]["status"], "blocked");
    assert_eq!(
        blocked["operation"]["error"]["error"],
        "placement_unsatisfied"
    );
    assert_eq!(
        blocked["operation"]["error"]["unmet"][0]["name"],
        "os.windows"
    );
    assert!(
        !blocked["operation"]["error"].to_string().contains("linux-executor"),
        "an unmet requirement names the FEATURE, never an executor: {blocked}"
    );
    assert!(blocked["operation"].get("sessionId").is_none());
    assert!(blocked["operation"].get("result").is_none());
    assert!(sessions_of_operation(&server, task_id, &msi_id).await?.is_empty());
    // A blocked operation is settled: wait returns at once.
    let (status, _, waited) = sdk_call(
        &server,
        reqwest::Method::GET,
        &format!("/tasks/{task_id}/operations/{msi_id}/wait?timeoutMs=30000"),
        &manager,
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(waited["status"], "blocked");

    // Lifecycle mutations need the operation's ETag.
    let (_, msi_etag) = read_op(&server, &manager, task_id, &msi_id).await?;
    let resume_path = format!("/tasks/{task_id}/operations/{msi_id}/resume");
    let (status, _, missing) = sdk_call(
        &server,
        reqwest::Method::POST,
        &resume_path,
        &manager,
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED, "{missing}");
    assert_eq!(missing["error"], "precondition_failed");
    let (status, _, stale) = sdk_call(
        &server,
        reqwest::Method::POST,
        &resume_path,
        &manager,
        Some("\"stale\""),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED, "{stale}");
    let (status, _, still_blocked) = sdk_call(
        &server,
        reqwest::Method::POST,
        &resume_path,
        &manager,
        Some(&msi_etag),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{still_blocked}");
    assert_eq!(
        still_blocked["status"], "blocked",
        "the fleet still has no Windows executor"
    );
    assert_eq!(
        still_blocked["attempts"], 0,
        "a refused admission is not an attempt"
    );

    // The crash between claiming a dispatch and performing it. A second
    // Windows-only operation is refused for placement too; then its server
    // "stops" right after its first claim — the claim is durable, no session
    // exists — and while it is down a Windows executor enrolls.
    let (_, installer) = start_op(
        &server,
        &manager,
        task_id,
        json!({
            "contractVersion": 1, "kind": "session", "key": "build/installer",
            "role": "implementation", "prompt": "Build the installer.",
            "requires": [{ "feature": "os.windows" }]
        }),
    )
    .await?;
    let installer_id = installer["operation"]["id"].as_str().expect("id").to_string();
    assert_eq!(installer["operation"]["status"], "blocked", "{installer}");
    let db = Arc::clone(&server.db);
    server.stop().await;
    let claim_deadline = rewind_to_first_claim(&db, task_id, &installer_id, ClaimedAt::Now).await?;
    drop(db);
    server = start_server(temp).await?;
    server.advertise("linux-executor", &[feature("os.linux")]).await;
    server.advertise("windows-executor", &[feature("os.windows")]).await;
    let manager = server.manager_token(task_id);
    // While the claim is live, the replica that holds it may be creating the
    // session right now: nobody else starts the attempt.
    let (held, _) = read_op(&server, &manager, task_id, &installer_id).await?;
    let read_at = chrono::Utc::now();
    assert!(
        read_at < claim_deadline,
        "the restart must finish inside the {DISPATCH_LEASE:?} lease for this check to mean \
         anything (read at {read_at}, deadline {claim_deadline})"
    );
    assert_eq!(held["status"], "pending", "{held}");
    assert_eq!(held["attempts"], 0);
    assert!(held.get("sessionId").is_none(), "{held}");
    assert!(sessions_of_operation(&server, task_id, &installer_id).await?.is_empty());
    // Once the lease lapses the crashed replica is presumed gone, and the
    // claimed attempt — which demonstrably created nothing — runs exactly once.
    sleep_past(claim_deadline).await;
    let (placed, _) = read_op(&server, &manager, task_id, &installer_id).await?;
    assert_eq!(placed["status"], "running", "{placed}");
    assert_eq!(placed["attempts"], 1);
    assert_eq!(placed["receipts"][0]["kind"], "session_dispatched");
    let installer_sessions = sessions_of_operation(&server, task_id, &installer_id).await?;
    assert_eq!(
        installer_sessions.len(),
        1,
        "the claimed attempt ran exactly once"
    );
    assert_eq!(placed["sessionId"], installer_sessions[0].as_str());
    let (_, _, installer_events) = sdk_call(
        &server,
        reqwest::Method::GET,
        &format!("/tasks/{task_id}/operations/{installer_id}/events"),
        &manager,
        None,
        None,
    )
    .await?;
    assert_eq!(
        event_kinds(&installer_events),
        [
            "intent_recorded",
            "dispatch_claimed",
            "dispatch_claimed",
            "dispatched"
        ],
        "the takeover re-claims the same attempt, then dispatches it: {installer_events}"
    );
    assert_eq!(installer_events["events"][2]["attempt"], 1);

    // `resume` onto the newly enrolled executor: the blocked MSI build is
    // admitted now, through the shared matcher, onto the Windows executor.
    let (_, msi_etag) = read_op(&server, &manager, task_id, &msi_id).await?;
    let (status, _, resumed) = sdk_call(
        &server,
        reqwest::Method::POST,
        &resume_path,
        &manager,
        Some(&msi_etag),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    assert_eq!(resumed["status"], "running", "{resumed}");
    assert_eq!(resumed["attempts"], 1);
    assert!(resumed.get("error").is_none(), "{resumed}");
    assert_eq!(resumed["receipts"][0]["kind"], "session_dispatched");
    let msi_sessions = sessions_of_operation(&server, task_id, &msi_id).await?;
    assert_eq!(
        msi_sessions,
        vec![resumed["sessionId"].as_str().expect("session").to_string()]
    );
    let placements: Value = Client::new()
        .get(server.api_url(&format!("/tasks/{task_id}/placements")))
        .send()
        .await?
        .json()
        .await?;
    for session_id in [&msi_sessions[0], &installer_sessions[0]] {
        let placement = placements["placements"]
            .as_array()
            .expect("placements")
            .iter()
            .find(|record| record["sessionId"] == session_id.as_str())
            .cloned()
            .unwrap_or_else(|| panic!("session {session_id} has no placement record"));
        assert_eq!(
            placement["executorId"], "windows-executor",
            "placed by the shared matcher"
        );
    }
    Ok(server)
}

/// Section 5, budget: refusals (`deferred`) resumed once the budget frees up.
async fn budget_errors(
    log: &mut TestLog,
    server: &RunningServer,
    budget_task: &str,
) -> anyhow::Result<()> {
    // Budget: the task's own root session reserves its estimate (120k), so
    // the remaining 80k covers a reviewer (40k estimate), not an implementer
    // (120k).
    let budget_manager = server.manager_token(budget_task);
    let (status, deferred) = start_op(
        server,
        &budget_manager,
        budget_task,
        json!({ "contractVersion": 1, "kind": "session", "key": "impl/big", "role": "implementation", "prompt": "Implement." }),
    )
    .await?;
    log.record(format!("deferred: {deferred}"));
    assert_eq!(status, StatusCode::CREATED, "{deferred}");
    assert_eq!(deferred["operation"]["status"], "deferred");
    assert_eq!(deferred["operation"]["error"]["error"], "budget_exhausted");
    assert_eq!(
        deferred["operation"]["error"]["budget"]["required"],
        120000.0
    );
    assert_eq!(deferred["operation"]["error"]["budget"]["unit"], "tokens");
    let deferred_id = deferred["operation"]["id"].as_str().expect("id").to_string();
    let (status, funded) = start_op(
        server,
        &budget_manager,
        budget_task,
        json!({ "contractVersion": 1, "kind": "session", "key": "review/small", "role": "reviewer", "prompt": "Review." }),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{funded}");
    assert_eq!(funded["operation"]["status"], "running");
    // Resuming while the reservations still stand is refused again, typed.
    let deferred_resume = format!("/tasks/{budget_task}/operations/{deferred_id}/resume");
    let (status, _, still_deferred) = sdk_call(
        server,
        reqwest::Method::POST,
        &deferred_resume,
        &budget_manager,
        Some("*"),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{still_deferred}");
    assert_eq!(still_deferred["status"], "deferred");
    assert_eq!(still_deferred["error"]["error"], "budget_exhausted");
    // The root session and the reviewer finish having spent nothing; their
    // reservations are released and settle to actual, so the deferred
    // implementer now fits and `resume` admits it.
    server
        .end_session(
            &root_session(server, budget_task).await?,
            SessionStatus::Completed,
        )
        .await;
    server
        .end_session(
            funded["operation"]["sessionId"].as_str().expect("session"),
            SessionStatus::Completed,
        )
        .await;
    let (_, deferred_etag) = read_op(server, &budget_manager, budget_task, &deferred_id).await?;
    let (status, _, admitted) = sdk_call(
        server,
        reqwest::Method::POST,
        &deferred_resume,
        &budget_manager,
        Some(&deferred_etag),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{admitted}");
    assert_eq!(admitted["status"], "running", "{admitted}");
    assert_eq!(admitted["attempts"], 1);
    assert!(admitted.get("error").is_none(), "{admitted}");
    assert_eq!(
        sessions_of_operation(server, budget_task, &deferred_id).await?,
        vec![admitted["sessionId"].as_str().expect("session").to_string()]
    );
    Ok(())
}

/// Section 6: authority — role gates, cross-task scope, and malformed ids.
async fn authority(
    server: &RunningServer,
    task_id: &str,
    other_task: &str,
    implementation: &ImplOperation,
) -> anyhow::Result<()> {
    let manager = server.manager_token(task_id);
    let ImplOperation {
        id: impl_id,
        session: impl_session,
    } = implementation;
    // --- 6. Authority ---------------------------------------------------------
    let reviewer = reviewer_token(server, task_id);
    let (status, forbidden) =
        start_op(server, &reviewer, task_id, session_op("reviewer/spawn")).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{forbidden}");
    assert_eq!(forbidden["error"], "role_forbidden");
    let (status, _, cancel_forbidden) = sdk_call(
        server,
        reqwest::Method::POST,
        &format!("/tasks/{task_id}/operations/{impl_id}/cancel"),
        &reviewer,
        Some("*"),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(cancel_forbidden["error"], "role_forbidden");
    // A reviewer reads and waits on the plan it is part of.
    let (read_by_reviewer, _) = read_op(server, &reviewer, task_id, impl_id).await?;
    assert_eq!(read_by_reviewer["id"], impl_id.as_str());
    // Another task's token cannot reach this task's operations at all ...
    let other_manager = server.manager_token(other_task);
    let (status, _, _) = sdk_call(
        server,
        reqwest::Method::GET,
        &format!("/tasks/{task_id}/operations/{impl_id}"),
        &other_manager,
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // ... and this task's operation ids mean nothing inside another task.
    let (status, _, not_there) = sdk_call(
        server,
        reqwest::Method::GET,
        &format!("/tasks/{other_task}/operations/{impl_id}"),
        &other_manager,
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{not_there}");
    assert_eq!(not_there["error"], "operation_not_found");
    let (status, _, malformed) = sdk_call(
        server,
        reqwest::Method::GET,
        &format!("/tasks/{task_id}/operations/not-an-operation-id"),
        &manager,
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{malformed}");
    assert_eq!(malformed["error"], "operation_not_found");
    // Server-owned operation labels cannot be planted through spawnSession.
    let (status, _, planted) = sdk_call(
        server,
        reqwest::Method::POST,
        &format!("/tasks/{task_id}/sub-sessions"),
        &manager,
        None,
        Some(json!({
            "role": "reviewer", "prompt": "plant",
            "labels": { "sdk.operation": impl_id, "sdk.operationAttempt": "1" }
        })),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{planted}");
    assert!(
        planted["labels"].get("sdk.operation").is_none(),
        "{planted}"
    );
    assert_eq!(
        sessions_of_operation(server, task_id, impl_id).await?,
        vec![impl_session.clone()]
    );
    Ok(())
}

/// Section 7: adoption of a task-graph session, the legacy graph endpoint,
/// and the lifecycle.
async fn adoption_and_lifecycle(
    log: &mut TestLog,
    server: &RunningServer,
    task_id: &str,
    implementation: &ImplOperation,
) -> anyhow::Result<()> {
    let manager = server.manager_token(task_id);
    let impl_session = &implementation.session;
    // --- 7. Adoption, the legacy graph endpoint, and lifecycle ----------------
    let (status, _, graph) = sdk_call(
        server,
        reqwest::Method::PUT,
        &format!("/tasks/{task_id}/graph"),
        &manager,
        Some("*"),
        Some(json!({ "nodes": [{ "id": "review", "role": "reviewer", "prompt": "Review M2.", "outputSchema": serde_json::from_str::<Value>(VERDICT_SCHEMA)? }] })),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{graph}");
    let graph_session =
        graph["nodes"][0]["sessionId"].as_str().expect("graph node session").to_string();
    let (status, _, legacy) = sdk_call(
        server,
        reqwest::Method::GET,
        &format!("/tasks/{task_id}/graph"),
        &manager,
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let mut legacy_keys: Vec<&str> =
        legacy.as_object().expect("graph body").keys().map(String::as_str).collect();
    legacy_keys.sort_unstable();
    assert_eq!(
        legacy_keys,
        vec!["convergence", "etag", "graph", "nodes"],
        "readGraph keeps its legacy shape"
    );

    let adopt_request = json!({
        "contractVersion": 1, "kind": "session", "key": "adopt/review",
        "adoptSessionId": graph_session,
        "outputSchema": serde_json::from_str::<Value>(VERDICT_SCHEMA)?
    });
    let (status, adopted) = start_op(server, &manager, task_id, adopt_request.clone()).await?;
    assert_eq!(status, StatusCode::CREATED, "{adopted}");
    let adopt_id = adopted["operation"]["id"].as_str().expect("id").to_string();
    assert_eq!(
        adopted["operation"]["sessionId"],
        graph_session.as_str(),
        "the existing identity is adopted"
    );
    assert_eq!(
        adopted["operation"]["receipts"][0]["kind"],
        "session_adopted"
    );
    let mut twice = adopt_request.clone();
    twice["key"] = json!("adopt/again");
    let (status, refused) = start_op(server, &manager, task_id, twice).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"], "session_not_adoptable");
    let (status, refused) = start_op(
        server,
        &manager,
        task_id,
        json!({ "contractVersion": 1, "kind": "session", "key": "adopt/dispatched", "adoptSessionId": impl_session }),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "another operation's execution is not adoptable: {refused}"
    );
    let (status, refused) = start_op(
        server,
        &manager,
        task_id,
        json!({ "contractVersion": 1, "kind": "session", "key": "adopt/foreign", "adoptSessionId": "no-such-session" }),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"], "session_not_adoptable");

    // The graph node and the operation observe ONE session: completing it
    // succeeds both, with the same validated result.
    submit_result(
        server,
        &manager,
        &graph_session,
        json!({ "verdict": "dirty" }),
    )
    .await?;
    server.end_session(&graph_session, SessionStatus::Completed).await;
    let (adopted_done, _) = read_op(server, &manager, task_id, &adopt_id).await?;
    assert_eq!(adopted_done["status"], "succeeded", "{adopted_done}");
    assert_eq!(adopted_done["result"], json!({ "verdict": "dirty" }));
    let (_, _, graph_done) = sdk_call(
        server,
        reqwest::Method::GET,
        &format!("/tasks/{task_id}/graph"),
        &manager,
        None,
        None,
    )
    .await?;
    assert_eq!(graph_done["nodes"][0]["status"], "succeeded");
    assert_eq!(
        graph_done["nodes"][0]["result"],
        json!({ "verdict": "dirty" })
    );

    // A session that completes without the declared result fails the operation
    // with NO result, never succeeds with an absent one.
    let (_, missing) = start_op(
        server,
        &manager,
        task_id,
        json!({
            "contractVersion": 1, "kind": "session", "key": "review/silent",
            "role": "reviewer", "prompt": "Review quietly.",
            "outputSchema": serde_json::from_str::<Value>(VERDICT_SCHEMA)?
        }),
    )
    .await?;
    let silent_id = missing["operation"]["id"].as_str().expect("id").to_string();
    server
        .end_session(
            missing["operation"]["sessionId"].as_str().expect("session"),
            SessionStatus::Completed,
        )
        .await;
    let (silent, _) = read_op(server, &manager, task_id, &silent_id).await?;
    assert_eq!(silent["status"], "failed");
    assert_eq!(silent["error"]["error"], "output_missing");
    assert!(silent.get("result").is_none());

    // Cancel stops the execution; a terminal operation cannot be cancelled or resumed.
    let (_, running) = start_op(server, &manager, task_id, session_op("cancel/me")).await?;
    let cancel_id = running["operation"]["id"].as_str().expect("id").to_string();
    let cancel_session = running["operation"]["sessionId"].as_str().expect("session").to_string();
    let (_, cancel_etag) = read_op(server, &manager, task_id, &cancel_id).await?;
    let cancel_path = format!("/tasks/{task_id}/operations/{cancel_id}/cancel");
    let (status, _, cancelled) = sdk_call(
        server,
        reqwest::Method::POST,
        &cancel_path,
        &manager,
        Some(&cancel_etag),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(cancelled["error"]["error"], "cancelled");
    // The execution itself is stopped, not merely forgotten: the session the
    // operation was bound to is cancelled, as every observer of it sees.
    let cancelled_session = session_view(server, &cancel_session).await?;
    log.record(format!("cancelled session: {cancelled_session}"));
    assert_eq!(
        cancelled_session["status"], "cancelled",
        "cancelling the operation must stop its session: {cancelled_session}"
    );

    let (status, _, again) = sdk_call(
        server,
        reqwest::Method::POST,
        &cancel_path,
        &manager,
        Some("*"),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{again}");
    assert_eq!(again["error"], "invalid_lifecycle_transition");
    let (status, _, resume_cancelled) = sdk_call(
        server,
        reqwest::Method::POST,
        &format!("/tasks/{task_id}/operations/{cancel_id}/resume"),
        &manager,
        Some("*"),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{resume_cancelled}");
    // The session itself was stopped, which the graph-style observation reads.
    let (cancelled_again, _) = read_op(server, &manager, task_id, &cancel_id).await?;
    assert_eq!(cancelled_again["status"], "cancelled");

    // Status filters over the durable list.
    let succeeded = list_ops(server, &manager, task_id, "?status=succeeded").await?;
    let succeeded_keys: Vec<&str> = succeeded.iter().filter_map(|op| op["key"].as_str()).collect();
    for key in ["ts/review", "py/review", "adopt/review"] {
        assert!(
            succeeded_keys.contains(&key),
            "{key} should be listed succeeded: {succeeded_keys:?}"
        );
    }
    assert!(succeeded.iter().all(|op| op["status"] == "succeeded"));
    Ok(())
}

/// Section 8: two replicas over one database. Returns the second replica,
/// which section 9 races against.
async fn two_replicas(
    log: &mut TestLog,
    server: &RunningServer,
    temp: &Path,
    task_id: &str,
) -> anyhow::Result<RunningServer> {
    let manager = server.manager_token(task_id);
    // --- 8. Two replicas over one database ------------------------------------
    // A second server over the same database is a second replica: it shares
    // the operations, the tasks and the sessions, and nothing in memory.
    let replica = start_server(temp).await?;
    let replicas = [server, &replica];
    let race_request = json!({
        "contractVersion": 1, "kind": "session", "key": "race/one",
        "role": "reviewer", "prompt": "Review the race."
    });
    let racers = (0..8).map(|index| {
        let target = replicas[index % 2];
        let token = target.manager_token(task_id);
        let body = race_request.clone();
        async move { start_op(target, &token, task_id, body).await }
    });
    let raced = futures::future::join_all(racers)
        .await
        .into_iter()
        .collect::<anyhow::Result<Vec<_>>>()?;
    log.record(format!("create race: {raced:?}"));
    let created_count = raced.iter().filter(|(status, _)| *status == StatusCode::CREATED).count();
    assert_eq!(
        created_count, 1,
        "exactly one replica records the key: {raced:?}"
    );
    for (status, body) in &raced {
        assert!(
            *status == StatusCode::CREATED || *status == StatusCode::OK,
            "{status}: {body}"
        );
    }
    let race_id = raced[0].1["operation"]["id"].as_str().expect("id").to_string();
    let race_sessions = sessions_of_operation(server, task_id, &race_id).await?;
    assert_eq!(
        race_sessions.len(),
        1,
        "one key, one session: {race_sessions:?}"
    );
    for (_, body) in &raced {
        assert_eq!(body["operation"]["id"], race_id.as_str(), "{body}");
        // A replay may race the winner's dispatch and see it still pending,
        // but whatever session it names is THE session.
        if let Some(session_id) = body["operation"]["sessionId"].as_str() {
            assert_eq!(session_id, race_sessions[0], "{body}");
        }
    }

    // A third replica claims an attempt and dies before creating anything;
    // the two survivors poll the operation concurrently. Neither starts the
    // attempt while the claim is live, and when it lapses exactly one of them
    // takes it over.
    let (_, unplaceable) = start_op(
        server,
        &manager,
        task_id,
        json!({
            "contractVersion": 1, "kind": "session", "key": "race/takeover",
            "role": "implementation", "prompt": "Build on macOS.",
            "requires": [{ "feature": "os.macos" }]
        }),
    )
    .await?;
    let takeover_id = unplaceable["operation"]["id"].as_str().expect("id").to_string();
    assert_eq!(
        unplaceable["operation"]["status"], "blocked",
        "{unplaceable}"
    );
    server.advertise("macos-executor", &[feature("os.macos")]).await;
    let takeover_deadline =
        rewind_to_first_claim(&server.db, task_id, &takeover_id, ClaimedAt::Now).await?;
    let pollers = (0..6).map(|index| {
        let target = replicas[index % 2];
        let token = target.manager_token(task_id);
        let takeover_id = takeover_id.clone();
        async move {
            let mut seen = Vec::new();
            loop {
                let (record, _) = read_op(target, &token, task_id, &takeover_id).await?;
                let observed_at = chrono::Utc::now();
                let status = record["status"].as_str().unwrap_or_default().to_string();
                seen.push((observed_at, status.clone()));
                if status != "pending" {
                    return anyhow::Ok((record, seen));
                }
                anyhow::ensure!(
                    observed_at < takeover_deadline + chrono::Duration::seconds(30),
                    "the lapsed claim was never taken over: {seen:?}"
                );
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    });
    let polled = futures::future::join_all(pollers)
        .await
        .into_iter()
        .collect::<anyhow::Result<Vec<_>>>()?;
    let takeover_sessions = sessions_of_operation(server, task_id, &takeover_id).await?;
    assert_eq!(
        takeover_sessions.len(),
        1,
        "racing takeovers dispatch the lapsed attempt once: {takeover_sessions:?}"
    );
    for (record, seen) in &polled {
        assert_eq!(record["status"], "running", "{record}");
        assert_eq!(
            record["sessionId"],
            takeover_sessions[0].as_str(),
            "{record}"
        );
        assert_eq!(record["attempts"], 1, "{record}");
        // While the claim was live, every observation was `pending`.
        for (observed_at, status) in seen {
            if *observed_at < takeover_deadline {
                assert_eq!(status, "pending", "{seen:?}");
            }
        }
    }
    let (_, _, takeover_events) = sdk_call(
        server,
        reqwest::Method::GET,
        &format!("/tasks/{task_id}/operations/{takeover_id}/events"),
        &manager,
        None,
        None,
    )
    .await?;
    assert_eq!(
        event_kinds(&takeover_events),
        [
            "intent_recorded",
            "dispatch_claimed",
            "dispatch_claimed",
            "dispatched"
        ],
        "one takeover claim, one dispatch: {takeover_events}"
    );

    // Two adopting creates of ONE session, under different keys and on both
    // replicas, race: the binding is a unique column the insert writes, so
    // the database records exactly one and every other is refused, typed.
    let (status, _, spawned) = sdk_call(
        server,
        reqwest::Method::POST,
        &format!("/tasks/{task_id}/sub-sessions"),
        &manager,
        None,
        Some(json!({ "role": "reviewer", "prompt": "Review, adopted exactly once." })),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{spawned}");
    let contested = spawned["id"].as_str().expect("spawned session").to_string();
    let adopters = (0..8).map(|index| {
        let target = replicas[index % 2];
        let token = target.manager_token(task_id);
        let body = json!({
            "contractVersion": 1, "kind": "session", "key": format!("adopt/race-{index}"),
            "adoptSessionId": contested,
        });
        async move { start_op(target, &token, task_id, body).await }
    });
    let adoptions = futures::future::join_all(adopters)
        .await
        .into_iter()
        .collect::<anyhow::Result<Vec<_>>>()?;
    log.record(format!("adoption race: {adoptions:?}"));
    let adopted_by: Vec<&Value> = adoptions
        .iter()
        .filter(|(status, _)| *status == StatusCode::CREATED)
        .map(|(_, body)| body)
        .collect();
    assert_eq!(
        adopted_by.len(),
        1,
        "exactly one operation adopts the session: {adoptions:?}"
    );
    for (status, body) in &adoptions {
        if *status != StatusCode::CREATED {
            assert_eq!(*status, StatusCode::CONFLICT, "{body}");
            assert_eq!(body["error"], "session_not_adoptable", "{body}");
            assert_eq!(body["field"], "adoptSessionId", "{body}");
        }
    }
    let adoption_ops: Vec<Value> = list_ops(server, &manager, task_id, "")
        .await?
        .into_iter()
        .filter(|op| op["key"].as_str().is_some_and(|key| key.starts_with("adopt/race-")))
        .collect();
    assert_eq!(
        adoption_ops.len(),
        1,
        "a refused adoption records nothing: {adoption_ops:?}"
    );
    assert_eq!(adoption_ops[0]["sessionId"], contested.as_str());
    assert_eq!(adoption_ops[0]["id"], adopted_by[0]["operation"]["id"]);
    Ok(replica)
}

/// Section 9: races inside one dispatch, on a third replica held at its
/// in-doubt points.
async fn races_inside_one_dispatch(
    log: &mut TestLog,
    replica: &RunningServer,
    temp: &Path,
    task_id: &str,
) -> anyhow::Result<()> {
    // --- 9. Races inside one dispatch ------------------------------------------
    // A third replica whose dispatches stop at a gate the scenario holds open,
    // so another replica's action lands INSIDE the dispatch's in-doubt window
    // deterministically rather than by timing.
    let gate = Arc::new(DispatchGate::default());
    let holder = start_server_with(
        temp,
        ReplicaOptions {
            probe: Some(Arc::clone(&gate)),
            // Scenarios (a) and (d) wait this lease out; nothing here needs it
            // longer than one admission plus the live-claim read of (a).
            lease: HOLDER_LEASE,
            ..ReplicaOptions::default()
        },
    )
    .await?;
    on_heap(|| stalled_alive(log, &holder, replica, &gate, task_id)).await?;
    on_heap(|| cancel_before_session(log, &holder, replica, &gate, task_id)).await?;
    on_heap(|| cancel_after_session(log, &holder, replica, &gate, task_id)).await?;
    on_heap(|| stalled_then_died(log, &holder, replica, &gate, task_id)).await?;
    on_heap(|| cancelled_then_died(log, holder, replica, &gate, temp, task_id)).await?;
    Ok(())
}

/// Section 9(a): the holder's claim lapses while it is alive.
async fn stalled_alive(
    log: &mut TestLog,
    holder: &RunningServer,
    replica: &RunningServer,
    gate: &DispatchGate,
    task_id: &str,
) -> anyhow::Result<()> {
    let holder_manager = holder.manager_token(task_id);
    let replica_manager = replica.manager_token(task_id);
    // (a) The holder's claim lapses while it is ALIVE and creating the
    // session: another replica takes the attempt over and binds its own
    // session; the holder then creates its session, loses the write, and
    // stops that session itself.
    let stalled_key = "race/stalled-alive";
    let stalled_id = unscoped_operation_id(task_id, stalled_key);
    let mut claimed = gate.arm(&stalled_id, DispatchPoint::Claimed);
    let (holder_created, takeover) = tokio::join!(
        start_op(holder, &holder_manager, task_id, review_once(stalled_key)),
        async {
            claimed.held("stalled-alive").await?;
            let deadline = stored_claim_deadline(&replica.db, &stalled_id).await?;
            let (live_claim, _) = read_op(replica, &replica_manager, task_id, &stalled_id).await?;
            anyhow::ensure!(
                live_claim["status"] == "pending" && chrono::Utc::now() < deadline,
                "a live claim is honoured: {live_claim}"
            );
            sleep_past(deadline).await;
            let (taken_over, _) = read_op(replica, &replica_manager, task_id, &stalled_id).await?;
            claimed.release(DispatchProbeAction::Continue);
            anyhow::Ok(taken_over)
        }
    );
    let (status, holder_created) = holder_created?;
    let takeover = takeover?;
    log.record(format!(
        "stalled-alive: holder={holder_created} takeover={takeover}"
    ));
    assert_eq!(takeover["status"], "running", "{takeover}");
    let bound = takeover["sessionId"].as_str().expect("takeover session").to_string();
    assert_eq!(status, StatusCode::CREATED, "{holder_created}");
    assert_eq!(
        holder_created["operation"]["sessionId"],
        bound.as_str(),
        "the holder answers with the execution that won, not the session it created"
    );
    assert_eq!(holder_created["operation"]["attempts"], 1);
    let loser = the_other_session(replica, task_id, &stalled_id, Some(&bound)).await?;
    assert_eq!(
        session_status(replica, &loser).await?,
        SessionStatus::Cancelled,
        "the holder stops the session it created once it learns it lost"
    );
    assert_eq!(
        live_sessions_of_operation(replica, task_id, &stalled_id).await?,
        vec![bound.clone()],
        "one live session per operation"
    );
    let stalled_ops: Vec<Value> = list_ops(replica, &replica_manager, task_id, "")
        .await?
        .into_iter()
        .filter(|op| op["key"] == stalled_key)
        .collect();
    assert_eq!(stalled_ops.len(), 1, "{stalled_ops:?}");
    assert_eq!(stalled_ops[0]["sessionId"], bound.as_str());
    let (_, _, stalled_events) = sdk_call(
        replica,
        reqwest::Method::GET,
        &format!("/tasks/{task_id}/operations/{stalled_id}/events"),
        &replica_manager,
        None,
        None,
    )
    .await?;
    assert_eq!(
        event_kinds(&stalled_events),
        [
            "intent_recorded",
            "dispatch_claimed",
            "dispatch_claimed",
            "dispatched"
        ],
        "only the takeover's dispatch is recorded: {stalled_events}"
    );
    Ok(())
}

/// Section 9(b): a cancel lands before the holder's session exists.
async fn cancel_before_session(
    log: &mut TestLog,
    holder: &RunningServer,
    replica: &RunningServer,
    gate: &DispatchGate,
    task_id: &str,
) -> anyhow::Result<()> {
    let holder_manager = holder.manager_token(task_id);
    let replica_manager = replica.manager_token(task_id);
    // (b) A cancel lands between the holder's claim and its session: the
    // cancel settles the operation with no execution; the session the holder
    // then creates is an orphan, which the holder stops.
    let early_key = "race/cancel-before-session";
    let early_id = unscoped_operation_id(task_id, early_key);
    let mut claimed = gate.arm(&early_id, DispatchPoint::Claimed);
    let (holder_created, cancelled) = tokio::join!(
        start_op(holder, &holder_manager, task_id, review_once(early_key)),
        async {
            claimed.held("cancel-before-session").await?;
            let (_, _, cancelled) = sdk_call(
                replica,
                reqwest::Method::POST,
                &format!("/tasks/{task_id}/operations/{early_id}/cancel"),
                &replica_manager,
                Some("*"),
                None,
            )
            .await?;
            claimed.release(DispatchProbeAction::Continue);
            anyhow::Ok(cancelled)
        }
    );
    let (status, holder_created) = holder_created?;
    let cancelled = cancelled?;
    log.record(format!(
        "cancel-before-session: holder={holder_created} cancel={cancelled}"
    ));
    assert_eq!(cancelled["status"], "cancelled", "{cancelled}");
    assert!(cancelled.get("sessionId").is_none(), "{cancelled}");
    assert_eq!(status, StatusCode::CREATED, "{holder_created}");
    assert_eq!(holder_created["operation"]["status"], "cancelled");
    assert!(holder_created["operation"].get("sessionId").is_none());
    let orphan = the_other_session(replica, task_id, &early_id, None).await?;
    assert_eq!(
        session_status(replica, &orphan).await?,
        SessionStatus::Cancelled
    );
    assert!(live_sessions_of_operation(replica, task_id, &early_id).await?.is_empty());
    Ok(())
}

/// Section 9(c): a cancel lands after the holder's session exists but
/// before it is recorded.
async fn cancel_after_session(
    log: &mut TestLog,
    holder: &RunningServer,
    replica: &RunningServer,
    gate: &DispatchGate,
    task_id: &str,
) -> anyhow::Result<()> {
    let holder_manager = holder.manager_token(task_id);
    let replica_manager = replica.manager_token(task_id);
    // (c) A cancel lands after the holder's session exists but before it is
    // recorded: the cancel finds the session by its labels, binds it, and
    // stops it; the holder's own write then loses and changes nothing.
    let late_key = "race/cancel-after-session";
    let late_id = unscoped_operation_id(task_id, late_key);
    let mut created = gate.arm(&late_id, DispatchPoint::SessionCreated);
    let (holder_created, cancelled) = tokio::join!(
        start_op(holder, &holder_manager, task_id, review_once(late_key)),
        async {
            created.held("cancel-after-session").await?;
            let (_, _, cancelled) = sdk_call(
                replica,
                reqwest::Method::POST,
                &format!("/tasks/{task_id}/operations/{late_id}/cancel"),
                &replica_manager,
                Some("*"),
                None,
            )
            .await?;
            created.release(DispatchProbeAction::Continue);
            anyhow::Ok(cancelled)
        }
    );
    let (status, holder_created) = holder_created?;
    let cancelled = cancelled?;
    log.record(format!(
        "cancel-after-session: holder={holder_created} cancel={cancelled}"
    ));
    let late_session = cancelled["sessionId"].as_str().expect("recovered session").to_string();
    assert_eq!(cancelled["status"], "cancelled", "{cancelled}");
    assert_eq!(cancelled["receipts"][0]["kind"], "session_recovered");
    assert_eq!(status, StatusCode::CREATED, "{holder_created}");
    assert_eq!(holder_created["operation"]["status"], "cancelled");
    assert_eq!(
        holder_created["operation"]["sessionId"],
        late_session.as_str()
    );
    assert_eq!(
        sessions_of_operation(replica, task_id, &late_id).await?,
        vec![late_session.clone()]
    );
    assert_eq!(
        session_status(replica, &late_session).await?,
        SessionStatus::Cancelled
    );
    Ok(())
}

/// Section 9(d): the holder stalls past its lease and dies after the
/// operation succeeded; a read stops its orphan.
async fn stalled_then_died(
    log: &mut TestLog,
    holder: &RunningServer,
    replica: &RunningServer,
    gate: &DispatchGate,
    task_id: &str,
) -> anyhow::Result<()> {
    let holder_manager = holder.manager_token(task_id);
    let replica_manager = replica.manager_token(task_id);
    // (d) The holder stalls past its lease, the takeover's session completes
    // the operation, and only THEN does the holder create its session — and
    // stop, before it can learn it lost. Nothing is left that would stop the
    // orphan but a read: any read of the settled operation, on any replica.
    let died_key = "race/stalled-then-died";
    let died_id = unscoped_operation_id(task_id, died_key);
    let mut claimed = gate.arm(&died_id, DispatchPoint::Claimed);
    let mut created = gate.arm(&died_id, DispatchPoint::SessionCreated);
    let (holder_created, settled) = tokio::join!(
        start_op(holder, &holder_manager, task_id, review_once(died_key)),
        async {
            claimed.held("stalled-then-died").await?;
            sleep_past(stored_claim_deadline(&replica.db, &died_id).await?).await;
            let (taken_over, _) = read_op(replica, &replica_manager, task_id, &died_id).await?;
            let execution = taken_over["sessionId"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("no takeover: {taken_over}"))?
                .to_string();
            replica.end_session(&execution, SessionStatus::Completed).await;
            let (settled, _) = read_op(replica, &replica_manager, task_id, &died_id).await?;
            claimed.release(DispatchProbeAction::Continue);
            created.held("stalled-then-died: session").await?;
            created.release(DispatchProbeAction::Abandon);
            anyhow::Ok(settled)
        }
    );
    let (status, holder_created) = holder_created?;
    let settled = settled?;
    log.record(format!(
        "stalled-then-died: holder={holder_created} settled={settled}"
    ));
    assert!(
        status.is_server_error(),
        "the holder stopped mid-request: {status} {holder_created}"
    );
    assert_eq!(settled["status"], "succeeded", "{settled}");
    let execution = settled["sessionId"].as_str().expect("execution").to_string();
    let orphan = the_other_session(replica, task_id, &died_id, Some(&execution)).await?;
    assert!(
        !session_status(replica, &orphan).await?.is_terminal(),
        "the dead holder's session is still running: nobody has stopped it yet"
    );
    let (reread, _) = read_op(replica, &replica_manager, task_id, &died_id).await?;
    assert_eq!(reread["status"], "succeeded");
    assert_eq!(reread["sessionId"], execution.as_str());
    assert_eq!(
        session_status(replica, &orphan).await?,
        SessionStatus::Cancelled,
        "reading a SETTLED operation stops its orphan"
    );
    assert_eq!(
        session_status(replica, &execution).await?,
        SessionStatus::Completed,
        "the execution itself is untouched"
    );
    Ok(())
}

/// Section 9(e): the holder dies after a cancel and nobody reads; a
/// surviving replica's sweep stops the orphan. Shuts the holder down.
async fn cancelled_then_died(
    log: &mut TestLog,
    holder: RunningServer,
    replica: &RunningServer,
    gate: &DispatchGate,
    temp: &Path,
    task_id: &str,
) -> anyhow::Result<()> {
    let holder_manager = holder.manager_token(task_id);
    let replica_manager = replica.manager_token(task_id);
    // (e) The same death after a cancel settled the operation, and this time
    // nobody reads the operation again and the holder is gone for good: the
    // periodic sweep of whichever replica survives stops the orphan. A fresh
    // replica stands in for "any survivor" — its startup pass alone suffices.
    let swept_key = "race/cancelled-then-died";
    let swept_id = unscoped_operation_id(task_id, swept_key);
    let mut claimed = gate.arm(&swept_id, DispatchPoint::Claimed);
    let mut created = gate.arm(&swept_id, DispatchPoint::SessionCreated);
    let (holder_created, cancelled) = tokio::join!(
        start_op(&holder, &holder_manager, task_id, review_once(swept_key)),
        async {
            claimed.held("cancelled-then-died").await?;
            let (_, _, cancelled) = sdk_call(
                replica,
                reqwest::Method::POST,
                &format!("/tasks/{task_id}/operations/{swept_id}/cancel"),
                &replica_manager,
                Some("*"),
                None,
            )
            .await?;
            claimed.release(DispatchProbeAction::Continue);
            created.held("cancelled-then-died: session").await?;
            created.release(DispatchProbeAction::Abandon);
            anyhow::Ok(cancelled)
        }
    );
    let (status, holder_created) = holder_created?;
    let cancelled = cancelled?;
    log.record(format!(
        "cancelled-then-died: holder={holder_created} cancel={cancelled}"
    ));
    assert!(status.is_server_error(), "{status} {holder_created}");
    assert_eq!(cancelled["status"], "cancelled", "{cancelled}");
    holder.stop().await;
    let orphan = the_other_session(replica, task_id, &swept_id, None).await?;
    assert!(
        !session_status(replica, &orphan).await?.is_terminal(),
        "the dead holder's session is still running"
    );
    let survivor = start_server_with(
        temp,
        ReplicaOptions {
            sweep_interval: Duration::from_millis(250),
            ..ReplicaOptions::default()
        },
    )
    .await?;
    let swept_by = tokio::time::Instant::now() + Duration::from_secs(30);
    while !session_status(&survivor, &orphan).await?.is_terminal() {
        anyhow::ensure!(
            tokio::time::Instant::now() < swept_by,
            "no replica's sweep stopped the orphan of {swept_id}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        session_status(&survivor, &orphan).await?,
        SessionStatus::Cancelled
    );
    // The sweep changed sessions only; the operation is as the cancel left it.
    let survivor_manager = survivor.manager_token(task_id);
    let (after_sweep, _) = read_op(&survivor, &survivor_manager, task_id, &swept_id).await?;
    assert_eq!(after_sweep["status"], "cancelled");
    assert_eq!(after_sweep["revision"], cancelled["revision"]);
    survivor.stop().await;
    Ok(())
}

fn reviewer_token(server: &RunningServer, task_id: &str) -> String {
    server.role_token(task_id, "reviewer")
}

// ---------------------------------------------------------------------------
// A live claim whose session is already visible
// ---------------------------------------------------------------------------

/// A replica that reads an operation while its dispatch's session is visible
/// but not yet recorded — `specs/Graph-Workflows.md` §"Shared operation API":
/// "A live claim is honoured by every replica".
///
/// A session's row and its labels commit together, so from that commit every
/// replica can find the session by its `sdk.operation` and
/// `sdk.operationAttempt` labels, before its dispatcher has written the
/// binding. A reader arriving in that window used to bind the session as an
/// in-doubt recovery while the dispatcher's claim was still live; the
/// dispatcher's own write then lost, and the operation's history said
/// `recovered` for a dispatch that was never in doubt. The gate holds the
/// dispatch exactly there — session created, binding unwritten — while
/// another replica reads, lists, replays the same key, waits on and drives
/// the operation; none of them may bind the session, and the dispatcher
/// records its dispatch as `dispatched`.
#[tokio::test(flavor = "multi_thread")]
async fn a_live_claim_is_recorded_by_its_holder_while_its_session_is_visible() -> anyhow::Result<()>
{
    on_heap(live_claim_recorded_by_its_holder).await
}

async fn live_claim_recorded_by_its_holder() -> anyhow::Result<()> {
    let mut log = TestLog::new("live-claim-visible-session");
    let temp = tempfile::tempdir()?;
    let reader = start_server(temp.path()).await?;
    reader.advertise("linux-executor", &[feature("os.linux")]).await;
    let task_id = create_task(&reader, &temp.path().join("workspace"), None).await?;
    let gate = Arc::new(DispatchGate::default());
    let holder = start_server_with(
        temp.path(),
        ReplicaOptions {
            probe: Some(Arc::clone(&gate)),
            // Far longer than the scenario: the claim is live for every look
            // the reader takes, whatever the machine's load.
            lease: Duration::from_secs(600),
            ..ReplicaOptions::default()
        },
    )
    .await?;
    let holder_manager = holder.manager_token(&task_id);
    let reader_manager = reader.manager_token(&task_id);
    let key = "live-claim/visible-session";
    let operation = unscoped_operation_id(&task_id, key);
    let request = json!({
        "contractVersion": 1, "kind": "session", "key": key,
        "role": "reviewer", "prompt": "Review it, recorded by its dispatcher."
    });

    let mut created = gate.arm(&operation, DispatchPoint::SessionCreated);
    let (holder_created, looked) = tokio::join!(
        start_op(&holder, &holder_manager, &task_id, request.clone()),
        async {
            created.held("visible session").await?;
            let visible = sessions_of_operation(&reader, &task_id, &operation).await?;
            let deadline = stored_claim_deadline(&reader.db, &operation).await?;
            let (read, _) = read_op(&reader, &reader_manager, &task_id, &operation).await?;
            let listed = list_ops(&reader, &reader_manager, &task_id, "").await?;
            let (replay_status, replay) =
                start_op(&reader, &reader_manager, &task_id, request.clone()).await?;
            let (wait_status, _, waited) = sdk_call(
                &reader,
                reqwest::Method::GET,
                &format!("/tasks/{task_id}/operations/{operation}/wait?timeoutMs=300"),
                &reader_manager,
                None,
                None,
            )
            .await?;
            let driven = drive_unsettled_operations(&reader.state).await?;
            let (after_drive, _) = read_op(&reader, &reader_manager, &task_id, &operation).await?;
            let still_live = chrono::Utc::now() < deadline;
            created.release(DispatchProbeAction::Continue);
            anyhow::Ok((
                visible,
                read,
                listed,
                (replay_status, replay),
                (wait_status, waited),
                driven,
                after_drive,
                still_live,
            ))
        }
    );
    let (status, holder_created) = holder_created?;
    let (
        visible,
        read,
        listed,
        (replay_status, replay),
        (wait_status, waited),
        driven,
        after_drive,
        still_live,
    ) = looked?;
    log.record(format!(
        "visible={visible:?} read={read} replay={replay_status} {replay} wait={wait_status} \
         {waited} driven={driven:?} after_drive={after_drive} holder={status} {holder_created}"
    ));

    // The window was the one under test: the session existed, labelled, and
    // the claim was live for every look.
    assert_eq!(
        visible.len(),
        1,
        "the dispatch's session is visible: {visible:?}"
    );
    assert!(
        still_live,
        "the claim stayed live throughout the reader's looks"
    );
    // Every look honoured the claim: nothing bound the session.
    for (what, record) in [
        ("read", &read),
        ("replay", &replay["operation"]),
        ("wait", &waited),
        ("read after the drive", &after_drive),
    ] {
        assert_eq!(record["status"], "pending", "{what}: {record}");
        assert!(record.get("sessionId").is_none(), "{what}: {record}");
        assert_eq!(record["receipts"], json!([]), "{what}: {record}");
    }
    let listed_record = listed
        .iter()
        .find(|record| record["id"] == operation.as_str())
        .expect("the operation is listed");
    assert_eq!(listed_record["status"], "pending", "{listed_record}");
    assert_eq!(replay_status, StatusCode::OK, "{replay}");
    assert_eq!(replay["disposition"], "existing", "{replay}");
    assert_eq!(wait_status, StatusCode::OK, "{waited}");
    assert_eq!(driven.advanced, 0, "the drive moved nothing: {driven:?}");

    // The dispatcher recorded its own dispatch, of the session it created.
    assert_eq!(status, StatusCode::CREATED, "{holder_created}");
    let recorded = &holder_created["operation"];
    assert_eq!(recorded["status"], "running", "{recorded}");
    assert_eq!(recorded["sessionId"], visible[0].as_str(), "{recorded}");
    assert_eq!(recorded["attempts"], 1, "{recorded}");
    assert_eq!(
        recorded["receipts"][0]["kind"], "session_dispatched",
        "{recorded}"
    );
    let (_, _, events) = sdk_call(
        &reader,
        reqwest::Method::GET,
        &format!("/tasks/{task_id}/operations/{operation}/events"),
        &reader_manager,
        None,
        None,
    )
    .await?;
    assert_eq!(
        event_kinds(&events),
        ["intent_recorded", "dispatch_claimed", "dispatched"],
        "{events}"
    );
    assert_eq!(
        sessions_of_operation(&reader, &task_id, &operation).await?,
        visible,
        "one session, the dispatcher's"
    );

    holder.stop().await;
    reader.stop().await;
    Ok(())
}
