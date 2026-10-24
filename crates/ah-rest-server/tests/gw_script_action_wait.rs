// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Script, workflow, integration and wait operations — `specs/Graph-Workflows.md`
//! §"Shared operation API" and §"Lowering and durable execution", milestone
//! GW2 of `milestones/2026-10-06-Graph-Workflows-and-Triggers.milestones.org`.
//!
//! [`e2e_gw_script_action_and_wait_recovery`] is the milestone's verification.
//! It runs real REST server replicas over one real database (SQLite: the
//! `task_operations` rows, their execution leases and the `task_wait_events`
//! buffer), real task executors that claim the operations' execution sessions
//! and run their pinned programs as contained processes, local HTTP endpoints
//! shaped like n8n and IFTTT webhooks, the real feedback subsystem, and the
//! real TypeScript and Python SDK wrappers as separate processes. In order:
//!
//! 1. discovery — an executor replica advertises `script`/`workflow`, a
//!    read-only replay replica does not; `reconcile` is a lifecycle action;
//!    the wait-event capabilities are role-filtered;
//! 2. scripts — typed results validated at the boundary; replay without a
//!    second run; pinned bytes (a mismatched digest refused before anything
//!    is recorded, an oversized asset refused); failures, schema violations,
//!    a missing result, an unparsable result and a timeout each typed; a
//!    cancel that stops the running program; DIRECTIVE-SHAPED OUTPUT AS DATA
//!    (a script printing `@run-script …` and returning it in its result runs
//!    nothing, and the text comes back verbatim); and the environment the
//!    program sees (its workspace, a private home, none of the server's own
//!    variables or credentials);
//! 3. registered workflow commands — a typed result under the registration's
//!    output schema, the registration's input schema enforced, an
//!    unregistered command refused, and a program changed after the operation
//!    pinned it refused at execution;
//! 4. integrations — an n8n-shaped webhook performed once with its credential
//!    and idempotency key; non-2xx, unreachable and oversized answers typed
//!    without retry; and four crash windows recovered only as the
//!    registration allows: re-sent under the idempotency key (the receiver
//!    deduplicates), looked up (found performed, and found not performed then
//!    sent), and an IFTTT-shaped action with neither blocked as an ambiguous
//!    effect until a person reconciles it (performed, and not performed); an
//!    answer that never comes is ambiguous in-line; and two replicas taking
//!    over one lapsed effect re-send it once;
//! 5. waits — a deadline; an event buffered before its wait; an event after
//!    it; redelivery and conflicting redelivery; concurrent deliveries of one
//!    event id across replicas buffered once; concurrent waits across replicas
//!    each consuming a distinct event; a consumed-but-unrecorded event
//!    recovered without consuming another; a payload refused by the output
//!    schema; a timeout that leaves later events alone; the buffer limit
//!    (a retryable refusal); waits on other operations; and human-response
//!    waits through the real feedback API, including the crash window between
//!    raising the request and recording it, a cancel and a timeout that
//!    withdraw the request;
//! 6. an executor crash mid-run: a non-idempotent script is blocked as an
//!    ambiguous effect and runs again only once reconciled `notPerformed`; an
//!    idempotent one is retried automatically on a new executor; and two
//!    executors over one database run each execution exactly once;
//! 7. both SDKs pin a script asset from a file, deliver an event and wait for
//!    typed results against the real server.
//!
//! That scenario checks the recoveries a READ performs, so it turns the
//! replicas' operation progress driver down to one pass an hour.
//! [`e2e_gw_operation_progress_without_polling`] checks the same kinds of
//! progress with the driver running and nobody reading: deadlines, delivery
//! to the wait registered first, effects left in doubt reconciled as their
//! registrations allow, a timed-out question withdrawn (and its late answer
//! refused), and an executor crash recovered — every outcome observed in the
//! database itself. [`e2e_gw_progress_driver_races_reads_during_recovery`]
//! runs the driver every 100 ms on the executor replica and both reading
//! replicas (the gated replica, standing for a request that died at a probe
//! point, never drives) while clients read and wait on the very operations
//! being recovered — a lapsed effect taken
//! over, a consumed-but-unrecorded event, an interrupted execution, and
//! timeouts racing answers — and checks that each recovery happens once and
//! that every answer any client got agrees with the one stored outcome.
//!
//! Two narrower tests pin windows a scenario cannot place deterministically,
//! on replicas that never drive (so nothing but the request under test moves
//! an operation): [`a_read_of_the_later_wait_serves_the_earlier_holder_with_the_driver_off`]
//! proves that a read of a later event wait serves the earlier wait holding
//! its event, and [`a_late_answer_racing_its_requests_expiry_or_withdrawal_is_a_conflict`]
//! that an answer whose request expires, is withdrawn or is answered between
//! the handler's checks and the store's write is a `409` (or a `200` replay of
//! the identical answer), never a `500`.
//!
//! ## Test doubles, and why each is unavoidable
//!
//! - **The webhook receivers are local HTTP endpoints, not n8n or IFTTT.** The
//!   acceptance criteria (`Trigger-Bindings.md`) ask for vendor-shaped local
//!   endpoints "without depending on vendor accounts in every test". The
//!   receiver records every request and implements the two behaviours the
//!   recovery paths rely on — deduplicating on an idempotency key, and a
//!   status lookup — exactly as a receiver that offers them would; its slow,
//!   failing and oversized hooks are the misbehaviours the server must
//!   classify.
//! - **The crash windows of in-server effects are placed by a probe.** A
//!   replica built with the server's test-support `OperationDispatchProbe`
//!   abandons chosen dispatches at their in-doubt points (after an effect was
//!   answered, after a feedback request was raised, after an event was
//!   consumed, after a claim) — writing nothing more and failing the request,
//!   which leaves exactly the row a server that stopped there leaves. No
//!   sleep can stop a process between two awaits of one request.
//! - **An answer racing its request is held by a probe.** The answer-race
//!   test installs the server's test-support `FeedbackRespondProbe`, which
//!   holds an armed answer after the respond handler's checks and before the
//!   store's write while the test expires, withdraws or answers the request
//!   through the real API; the store's own write then decides. As above, only
//!   a probe can place another actor inside one request.
//! - **An executor crash is a real loss of the executor's runtime.** Executor
//!   replicas run in a runtime of their own; "crashing" one shuts that runtime
//!   down without letting it finish anything, which drops the contained
//!   program's process group (killed, as a cgroup teardown would) and leaves
//!   the database exactly as the crash found it: a running execution session,
//!   a lease that is no longer renewed, no report.
//! - **Leases are short** (dispatch 4 s, execution 3 s) so the scenario can
//!   wait them out; their lengths are configuration and nothing depends on
//!   them otherwise.
//! - **The executor fleet is seeded rows**, as in GW1: `executor_features` is
//!   written directly, which is what an enrolled executor's `Hello` writes;
//!   the placement matcher is the production one.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::Write as _,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
};
use ah_local_db::ExecutorFeaturesStore;
use ah_rest_api_contract::workflow::{OperationScope, bytes_digest, operation_id};
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::handlers::feedback::FeedbackRespondProbe;
use ah_rest_server::task_operations::{DispatchPoint, DispatchProbeAction, OperationDispatchProbe};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, sdk_auth::SdkTokenIssuer,
};
use axum::{
    Json, Router,
    extract::{Path as AxumPath, State as AxumState},
    http::{HeaderMap, StatusCode as AxumStatus},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::{process::Command, task::JoinHandle};

// ---------------------------------------------------------------------------
// Logging (one file per test; printed only on failure)
// ---------------------------------------------------------------------------

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ah-gw2-{name}-{}.log", uuid::Uuid::new_v4()));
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
// Local webhook receivers (n8n- and IFTTT-shaped)
// ---------------------------------------------------------------------------

/// One request a receiver saw.
#[derive(Debug, Clone)]
struct Received {
    path: String,
    method: String,
    key: Option<String>,
    authorization: Option<String>,
    body: Value,
}

#[derive(Default)]
struct ReceiverState {
    requests: Mutex<Vec<Received>>,
    /// Effects performed, by the key the request carried.
    effects: Mutex<BTreeMap<String, Value>>,
    performed: AtomicUsize,
}

impl ReceiverState {
    fn record(&self, path: &str, method: &str, headers: &HeaderMap, body: Value) -> Received {
        let header = |name: &str| {
            headers.get(name).and_then(|value| value.to_str().ok()).map(str::to_string)
        };
        let received = Received {
            path: path.to_string(),
            method: method.to_string(),
            key: header("idempotency-key").or_else(|| header("x-request-id")),
            authorization: header("authorization"),
            body,
        };
        self.requests.lock().expect("receiver lock").push(received.clone());
        received
    }

    fn requests_to(&self, path: &str) -> Vec<Received> {
        self.requests
            .lock()
            .expect("receiver lock")
            .iter()
            .filter(|request| request.path == path)
            .cloned()
            .collect()
    }

    fn requests_keyed(&self, key: &str) -> Vec<Received> {
        self.requests
            .lock()
            .expect("receiver lock")
            .iter()
            .filter(|request| request.key.as_deref() == Some(key))
            .cloned()
            .collect()
    }

    /// Perform an effect: a fresh execution record kept under `key`.
    fn perform(&self, hook: &str, key: Option<&str>, body: &Value) -> Value {
        let execution = self.performed.fetch_add(1, Ordering::SeqCst) + 1;
        let response =
            json!({ "executionId": format!("exec-{execution}"), "hook": hook, "received": body });
        if let Some(key) = key {
            self.effects
                .lock()
                .expect("receiver lock")
                .insert(key.to_string(), response.clone());
        }
        response
    }
}

/// `POST /n8n/webhook/{hook}` — an n8n-style webhook. `notify` deduplicates on
/// `Idempotency-Key` (a re-sent request returns the first execution);
/// `ledger` records its effect under `X-Request-Id` for the status lookup;
/// `slow` answers after 3 s; `fail` answers 500; `big` answers 4 KiB.
async fn n8n_webhook(
    AxumState(state): AxumState<Arc<ReceiverState>>,
    AxumPath(hook): AxumPath<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let received = state.record(
        &format!("/n8n/webhook/{hook}"),
        "POST",
        &headers,
        body.clone(),
    );
    match hook.as_str() {
        "notify" => {
            if let Some(key) = received.key.as_deref() {
                let existing = state.effects.lock().expect("receiver lock").get(key).cloned();
                if let Some(existing) = existing {
                    return Json(existing).into_response();
                }
            }
            Json(state.perform("notify", received.key.as_deref(), &body)).into_response()
        }
        "slow" => {
            state.perform("slow", received.key.as_deref(), &body);
            tokio::time::sleep(Duration::from_secs(3)).await;
            Json(json!({ "late": true })).into_response()
        }
        "fail" => {
            state.perform("fail", received.key.as_deref(), &body);
            (
                AxumStatus::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "workflow crashed" })),
            )
                .into_response()
        }
        "big" => {
            state.perform("big", received.key.as_deref(), &body);
            Json(json!({ "blob": "x".repeat(4096) })).into_response()
        }
        other => Json(state.perform(other, received.key.as_deref(), &body)).into_response(),
    }
}

/// `GET /n8n/status/{key}` — the reconciliation lookup: the effect kept under
/// `key`, or 404.
async fn n8n_status(
    AxumState(state): AxumState<Arc<ReceiverState>>,
    AxumPath(key): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    state.record(&format!("/n8n/status/{key}"), "GET", &headers, Value::Null);
    match state.effects.lock().expect("receiver lock").get(&key).cloned() {
        Some(effect) => Json(effect).into_response(),
        None => AxumStatus::NOT_FOUND.into_response(),
    }
}

/// `POST /ifttt/trigger/{event}/with/key/{key}` — the IFTTT Maker Webhooks
/// shape: no idempotency, no lookup, a plain-text answer.
async fn ifttt_trigger(
    AxumState(state): AxumState<Arc<ReceiverState>>,
    AxumPath((event, _maker_key)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    state.record(
        &format!("/ifttt/trigger/{event}"),
        "POST",
        &headers,
        body.clone(),
    );
    state.perform("ifttt", None, &body);
    format!("Congratulations! You've fired the {event} event").into_response()
}

async fn start_receiver() -> anyhow::Result<(String, Arc<ReceiverState>, JoinHandle<()>)> {
    let state = Arc::new(ReceiverState::default());
    let router = Router::new()
        .route("/n8n/webhook/:hook", post(n8n_webhook))
        .route("/n8n/status/:key", get(n8n_status))
        .route("/ifttt/trigger/:event/with/key/:key", post(ifttt_trigger))
        .with_state(Arc::clone(&state));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let handle = tokio::spawn(async move {
        axum::serve(listener, router).await.expect("receiver serves");
    });
    Ok((base, state, handle))
}

// ---------------------------------------------------------------------------
// Replicas
// ---------------------------------------------------------------------------

/// The dispatch lease of every replica: long enough for a dispatch, short
/// enough to wait out an abandoned one.
const DISPATCH_LEASE: Duration = Duration::from_secs(4);

/// The dispatch lease of the request-path scenario's GATED replica, whose
/// abandoned claims the scenario checks are honoured while live before it
/// waits them out (until their stored deadlines). Long enough that the setup
/// between a claim and that check — several requests on a loaded machine —
/// cannot outlast it.
const LIVE_CLAIM_LEASE: Duration = Duration::from_secs(20);

/// Sleep until just past `deadline` (a stored claim's), if there is one.
async fn sleep_past(deadline: Option<chrono::DateTime<chrono::Utc>>) {
    if let Some(deadline) = deadline {
        let remaining = (deadline - chrono::Utc::now()).to_std().unwrap_or_default();
        tokio::time::sleep(remaining + Duration::from_millis(500)).await;
    }
}

/// What every replica of the scenario shares: one database, one registry.
#[derive(Clone)]
struct Fleet {
    temp: PathBuf,
    config: ServerConfig,
    /// How often each replica's operation progress driver passes
    /// (`ServerConfig::operation_progress_interval`). The request-path
    /// scenario turns the driver down to one pass an hour, so each recovery it
    /// checks is the one the read under test performs; the no-polling
    /// scenario turns it up, and reads nothing.
    progress: Duration,
    /// The dispatch lease of a gated replica (one built with a probe); every
    /// other replica holds [`DISPATCH_LEASE`].
    gated_lease: Duration,
}

impl Fleet {
    fn config(&self, probe: Option<Arc<AbandonGate>>) -> ServerConfig {
        // A gated replica stands for one whose request died at a probe
        // point: it never drives, so the only dispatch its probe can abandon
        // is the request's own.
        let progress = if probe.is_some() {
            Duration::from_secs(3600)
        } else {
            self.progress
        };
        ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            database_path: self.temp.join("rest.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(self.temp.join("recordings")),
            api_key: None,
            enable_cors: true,
            operation_dispatch_lease: if probe.is_some() {
                self.gated_lease
            } else {
                DISPATCH_LEASE
            },
            operation_orphan_sweep_interval: Duration::from_secs(3600),
            operation_progress_interval: progress,
            operation_dispatch_probe: probe.map(|gate| gate as Arc<dyn OperationDispatchProbe>),
            ..self.config.clone()
        }
    }
}

/// A replica's address and token issuer.
#[derive(Clone)]
struct Replica {
    base_url: String,
    sdk_issuer: Arc<SdkTokenIssuer>,
}

impl Replica {
    fn api_url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.base_url)
    }

    fn manager(&self, task_id: &str) -> String {
        self.sdk_issuer.mint_manager_token(task_id).expect("mint manager token")
    }

    fn role(&self, task_id: &str, role: &str) -> String {
        self.sdk_issuer
            .mint_token_for_role(task_id, role, None, None)
            .expect("mint role token")
    }
}

async fn wait_healthy(base_url: &str) -> anyhow::Result<()> {
    let http = Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(response) = http.get(format!("{base_url}/api/v1/healthz")).send().await {
            if response.status().is_success() {
                return Ok(());
            }
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "server {base_url} did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A read-only (replay) replica in the scenario's runtime: it serves the API
/// but runs no executor.
async fn start_read_only(
    fleet: &Fleet,
    probe: Option<Arc<AbandonGate>>,
) -> anyhow::Result<(Replica, JoinHandle<()>)> {
    start_read_only_with(fleet.config(probe)).await
}

/// [`start_read_only`] with a configuration of the caller's own.
async fn start_read_only_with(config: ServerConfig) -> anyhow::Result<(Replica, JoinHandle<()>)> {
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await?;
    let (state, _abort_handles) = deps.into_state_with_abort_handles();
    let sdk_issuer = Arc::clone(&state.sdk_tokens);
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    wait_healthy(&base_url).await?;
    Ok((
        Replica {
            base_url,
            sdk_issuer,
        },
        handle,
    ))
}

/// An executor replica — server plus task executor — in a runtime of its own,
/// so it can crash: [`ExecutorReplica::crash`] shuts the runtime down without
/// letting anything finish, as a killed process would.
struct ExecutorReplica {
    replica: Replica,
    crash: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ExecutorReplica {
    fn start(fleet: &Fleet) -> anyhow::Result<Self> {
        let config = fleet.config(None);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<anyhow::Result<Replica>>();
        let (crash_tx, crash_rx) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("gw2-executor-replica".to_string())
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build()
                {
                    Ok(runtime) => runtime,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err.into()));
                        return;
                    }
                };
                let started = runtime.block_on(async move {
                    let deps = DefaultServerDependencies::new(config.clone()).await?;
                    let (state, _abort_handles) = deps.into_state_with_abort_handles();
                    let sdk_issuer = Arc::clone(&state.sdk_tokens);
                    let server = Server::with_state(config, state).await?;
                    let bound = server.bind().await?;
                    let base_url = format!("http://{}", bound.local_addr());
                    tokio::spawn(async move {
                        let _ = bound.serve().await;
                    });
                    wait_healthy(&base_url).await?;
                    anyhow::Ok(Replica {
                        base_url,
                        sdk_issuer,
                    })
                });
                let ok = started.is_ok();
                let _ = ready_tx.send(started);
                if ok {
                    // Run until told to crash.
                    let _ = crash_rx.recv();
                }
                // A crash: nothing gets to finish. Every task — the server,
                // the executor loop, the lease heartbeat, the owner of the
                // running program (whose process group is killed as its
                // owner is dropped) — is dropped where it stands.
                runtime.shutdown_background();
            })?;
        let replica = ready_rx
            .recv_timeout(Duration::from_secs(60))
            .map_err(|err| anyhow::anyhow!("executor replica did not start: {err}"))??;
        Ok(Self {
            replica,
            crash: Some(crash_tx),
            thread: Some(thread),
        })
    }

    fn crash(mut self) {
        if let Some(crash) = self.crash.take() {
            let _ = crash.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for ExecutorReplica {
    fn drop(&mut self) {
        if let Some(crash) = self.crash.take() {
            let _ = crash.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The scenario's probe: abandons chosen dispatches at chosen in-doubt
/// points, as a server that stopped there would.
#[derive(Debug, Default)]
struct AbandonGate {
    armed: Mutex<HashSet<(String, DispatchPoint)>>,
    reached: Mutex<Vec<(String, DispatchPoint)>>,
}

impl AbandonGate {
    fn arm(&self, operation_id: &str, point: DispatchPoint) {
        self.armed.lock().expect("gate lock").insert((operation_id.to_string(), point));
    }

    fn was_reached(&self, operation_id: &str, point: DispatchPoint) -> bool {
        self.reached
            .lock()
            .expect("gate lock")
            .iter()
            .any(|(id, at)| id == operation_id && *at == point)
    }
}

#[async_trait::async_trait]
impl OperationDispatchProbe for AbandonGate {
    async fn reached(
        &self,
        point: DispatchPoint,
        operation_id: &str,
        _attempt: u32,
    ) -> DispatchProbeAction {
        let armed =
            self.armed.lock().expect("gate lock").remove(&(operation_id.to_string(), point));
        if armed {
            self.reached.lock().expect("gate lock").push((operation_id.to_string(), point));
            DispatchProbeAction::Abandon
        } else {
            DispatchProbeAction::Continue
        }
    }
}

// ---------------------------------------------------------------------------
// API helpers
// ---------------------------------------------------------------------------

async fn advertise(fleet: &Fleet) -> anyhow::Result<()> {
    let db = ah_local_db::Database::open(
        &format!("sqlite:{}", fleet.temp.join("rest.sqlite").display()),
        &Default::default(),
    )
    .await?;
    ExecutorFeaturesStore::new(db.pool())
        .replace_features(
            "linux-executor",
            &[FeatureDescriptor {
                name: FeatureName::new("os.linux").expect("feature"),
                version: "1.0.0".to_string(),
                attributes: Default::default(),
                scope: FeatureScope::SystemWide,
                health: FeatureHealth::Available,
            }],
        )
        .await?;
    Ok(())
}

async fn advertise_feature(fleet: &Fleet, executor: &str, name: &str) -> anyhow::Result<()> {
    let db = ah_local_db::Database::open(
        &format!("sqlite:{}", fleet.temp.join("rest.sqlite").display()),
        &Default::default(),
    )
    .await?;
    ExecutorFeaturesStore::new(db.pool())
        .replace_features(
            executor,
            &[FeatureDescriptor {
                name: FeatureName::new(name).expect("feature"),
                version: "1.0.0".to_string(),
                attributes: Default::default(),
                scope: FeatureScope::SystemWide,
                health: FeatureHealth::Available,
            }],
        )
        .await?;
    Ok(())
}

/// A task opened the way `ah exec` opens one for a program: no agent of its
/// own (so no root session runs), a workspace, and the channel it came from.
async fn create_task(replica: &Replica, workspace: &Path) -> anyhow::Result<String> {
    fs::create_dir_all(workspace)?;
    let request = CreateTaskRequest {
        priority: None,
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "a program that runs scripts, integrations and waits".to_string(),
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
        agents: Vec::new(),
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extras: None,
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
        origin: Some(ah_rest_api_contract::channels::ChannelOrigin::surface(
            "webui",
        )),
        sub_session_launch: None,
    };
    let client = RestClient::from_url(&replica.base_url, AuthConfig::default())?;
    let created: CreateTaskResponse = client.create_task(&request).await?;
    Ok(created.task_id)
}

async fn call(
    replica: &Replica,
    method: reqwest::Method,
    path: &str,
    token: &str,
    if_match: Option<&str>,
    body: Option<Value>,
) -> anyhow::Result<(StatusCode, HeaderMap, Value)> {
    let mut request = Client::new()
        .request(method, replica.api_url(path))
        .header("Authorization", format!("AhSdkToken {token}"));
    if let Some(if_match) = if_match {
        request = request.header("If-Match", if_match);
    }
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await?;
    let status = response.status();
    let headers = response.headers().clone();
    let text = response.text().await?;
    Ok((
        status,
        headers,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    ))
}

async fn start(replica: &Replica, task: &str, body: Value) -> anyhow::Result<(StatusCode, Value)> {
    let token = replica.manager(task);
    let (status, _, body) = call(
        replica,
        reqwest::Method::POST,
        &format!("/tasks/{task}/operations"),
        &token,
        None,
        Some(body),
    )
    .await?;
    Ok((status, body))
}

/// Start an operation that must be recorded; return its record.
async fn started(replica: &Replica, task: &str, body: Value) -> anyhow::Result<Value> {
    let (status, response) = start(replica, task, body.clone()).await?;
    anyhow::ensure!(
        status == StatusCode::CREATED,
        "startOperation {body} -> {status}: {response}"
    );
    Ok(response["operation"].clone())
}

async fn read(replica: &Replica, task: &str, id: &str) -> anyhow::Result<(Value, String)> {
    let token = replica.manager(task);
    let (status, headers, body) = call(
        replica,
        reqwest::Method::GET,
        &format!("/tasks/{task}/operations/{id}"),
        &token,
        None,
        None,
    )
    .await?;
    anyhow::ensure!(
        status == StatusCode::OK,
        "readOperation {id} -> {status}: {body}"
    );
    let etag = headers
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    Ok((body, etag))
}

async fn events_of(replica: &Replica, task: &str, id: &str) -> anyhow::Result<Vec<String>> {
    let token = replica.manager(task);
    let (_, _, body) = call(
        replica,
        reqwest::Method::GET,
        &format!("/tasks/{task}/operations/{id}/events"),
        &token,
        None,
        None,
    )
    .await?;
    Ok(body["events"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|event| event["kind"].as_str().map(str::to_string))
        .collect())
}

/// Read until `done` holds, or fail after `timeout` with the last record.
async fn until(
    replica: &Replica,
    task: &str,
    id: &str,
    timeout: Duration,
    what: &str,
    done: impl Fn(&Value) -> bool,
) -> anyhow::Result<Value> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let (record, _) = read(replica, task, id).await?;
        if done(&record) {
            return Ok(record);
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "{what}: operation {id} never got there; last record {record}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn settled(replica: &Replica, task: &str, id: &str, what: &str) -> anyhow::Result<Value> {
    until(replica, task, id, Duration::from_secs(90), what, |record| {
        matches!(
            record["status"].as_str(),
            Some("succeeded" | "failed" | "cancelled" | "blocked" | "deferred")
        )
    })
    .await
}

async fn lifecycle(
    replica: &Replica,
    task: &str,
    id: &str,
    action: &str,
    body: Option<Value>,
) -> anyhow::Result<(StatusCode, Value)> {
    let (_, etag) = read(replica, task, id).await?;
    let token = replica.manager(task);
    let (status, _, body) = call(
        replica,
        reqwest::Method::POST,
        &format!("/tasks/{task}/operations/{id}/{action}"),
        &token,
        Some(&etag),
        body,
    )
    .await?;
    Ok((status, body))
}

async fn deliver(
    replica: &Replica,
    task: &str,
    event: &str,
    event_id: &str,
    correlation: Option<&str>,
    payload: Value,
) -> anyhow::Result<(StatusCode, HeaderMap, Value)> {
    let token = replica.manager(task);
    let mut body = json!({
        "contractVersion": 1, "event": event, "eventId": event_id, "payload": payload
    });
    if let Some(correlation) = correlation {
        body["correlation"] = json!(correlation);
    }
    call(
        replica,
        reqwest::Method::POST,
        &format!("/tasks/{task}/wait-events"),
        &token,
        None,
        Some(body),
    )
    .await
}

/// The sessions of the task labelled with `operation_id`, through the
/// ordinary REST surface.
async fn sessions_of(
    replica: &Replica,
    task: &str,
    operation_id: &str,
) -> anyhow::Result<Vec<Value>> {
    let body: Value = Client::new()
        .get(replica.api_url(&format!("/tasks/{task}/sessions")))
        .send()
        .await?
        .json()
        .await?;
    Ok(body["sessions"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|session| session["labels"]["sdk.operation"] == json!(operation_id))
        .collect())
}

async fn session_logs(replica: &Replica, session_id: &str) -> anyhow::Result<String> {
    Ok(Client::new()
        .get(replica.api_url(&format!("/sessions/{session_id}/logs")))
        .send()
        .await?
        .text()
        .await?)
}

async fn feedback_requests(replica: &Replica, task: &str) -> anyhow::Result<Vec<Value>> {
    let body: Value = Client::new()
        .get(replica.api_url(&format!("/tasks/{task}/feedback")))
        .send()
        .await?
        .json()
        .await?;
    Ok(body["items"].as_array().cloned().unwrap_or_default())
}

fn feedback_of<'a>(requests: &'a [Value], operation_id: &str) -> Vec<&'a Value> {
    requests
        .iter()
        .filter(|request| request["context"]["sdk.operation"] == json!(operation_id))
        .collect()
}

fn receipts(record: &Value) -> Vec<(String, String)> {
    record["receipts"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|receipt| {
            (
                receipt["kind"].as_str().unwrap_or_default().to_string(),
                receipt["reference"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

fn script(key: &str, path: &str, content: &str, interpreter: &str) -> Value {
    json!({
        "contractVersion": 1,
        "kind": "script",
        "key": key,
        "asset": {
            "path": path,
            "digest": bytes_digest(content.as_bytes()),
            "interpreter": interpreter,
            "content": content,
        }
    })
}

fn with(mut body: Value, extra: Value) -> Value {
    if let (Some(body), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            body.insert(key.clone(), value.clone());
        }
    }
    body
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate lives under crates/")
        .to_path_buf()
}

async fn wait_for_file(path: &Path, timeout: Duration) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    while !path.exists() {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

/// Whether a file stopped changing: its size is the same after `quiet`.
async fn stopped_growing(path: &Path, quiet: Duration) -> bool {
    let before = fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    tokio::time::sleep(quiet).await;
    let after = fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    before == after
}

// ---------------------------------------------------------------------------
// Programs
// ---------------------------------------------------------------------------

/// Prints engine directives on stdout and returns one in its result. Neither
/// may run anything: stdout is log data, and the result is data.
const DIRECTIVE_SCRIPT: &str = r#"import json, os, sys
with open(os.environ["AH_OPERATION_INPUT"]) as handle:
    data = json.load(handle)
markers = data["markerDir"]
print("@run-script touch " + os.path.join(markers, "run-script-marker"))
print("@launch-supervisor " + os.path.join(markers, "supervisor.json"))
print("@exec-script touch " + os.path.join(markers, "exec-script-marker"))
print("@spawn-script touch " + os.path.join(markers, "spawn-script-marker"))
sys.stdout.flush()
result = {
    "verdict": "clean",
    "revision": data["revision"],
    "note": "@run-script touch " + os.path.join(markers, "result-marker"),
    "cwd": os.getcwd(),
    "home": os.environ.get("HOME"),
    "envNames": sorted(os.environ.keys()),
}
with open(os.environ["AH_OPERATION_OUTPUT"], "w") as handle:
    json.dump(result, handle)
"#;

const EXIT_THREE: &str = "echo failing on purpose >&2\nexit 3\n";
const WRITES_MAYBE: &str = "printf '{\"verdict\":\"maybe\"}' > \"$AH_OPERATION_OUTPUT\"\n";
const WRITES_NOTHING: &str = "echo did the work but reported nothing\n";
const WRITES_DIRECTIVE_TEXT: &str = "printf '@run-script rm -rf /' > \"$AH_OPERATION_OUTPUT\"\n";
const SLEEPS: &str = "sleep 30\n";

/// Writes a heartbeat until killed (the cancel test watches it stop).
const HEARTBEAT: &str = r#"import os, time, json
with open(os.environ["AH_OPERATION_INPUT"]) as handle:
    data = json.load(handle)
path = data["heartbeat"]
for _ in range(600):
    with open(path, "a") as handle:
        handle.write(".")
    time.sleep(0.1)
"#;

/// Marks that it started (and, given a `runs` log, appends its attempt there
/// once per run), beats, and finishes once released — so a crash can land
/// mid-run, and the second attempt can finish.
const LONG_RUN: &str = r#"import json, os, time
with open(os.environ["AH_OPERATION_INPUT"]) as handle:
    data = json.load(handle)
attempt = os.environ["AH_OPERATION_ATTEMPT"]
if "runs" in data:
    # One line per run, whatever its attempt: a duplicate run of one attempt
    # shows as a repeated line.
    with open(data["runs"], "a") as handle:
        handle.write(attempt + "\n")
with open(data["started"] + "." + attempt, "w") as handle:
    handle.write(attempt)
for _ in range(1200):
    with open(data["heartbeat"], "a") as handle:
        handle.write(attempt)
    if os.path.exists(data["release"]):
        break
    time.sleep(0.1)
with open(os.environ["AH_OPERATION_OUTPUT"], "w") as handle:
    json.dump({"finishedOnAttempt": int(attempt)}, handle)
"#;

/// Appends its operation key to a shared log: each execution's runs, counted.
const COUNTS_RUNS: &str = r#"import json, os
with open(os.environ["AH_OPERATION_INPUT"]) as handle:
    data = json.load(handle)
with open(data["runs"], "a") as handle:
    handle.write(os.environ["AH_OPERATION_KEY"] + "\n")
with open(os.environ["AH_OPERATION_OUTPUT"], "w") as handle:
    json.dump({"ran": os.environ["AH_OPERATION_KEY"]}, handle)
"#;

/// A registered workflow command: reports its arguments and input.
const REPORT_COMMAND: &str = r#"#!/usr/bin/env bash
set -euo pipefail
input=$(cat "$AH_OPERATION_INPUT")
printf '{"report":{"args":"%s","input":%s}}' "$*" "$input" > "$AH_OPERATION_OUTPUT"
"#;

const VERDICT_SCHEMA: &str = r#"{"type":"object","required":["verdict"],"properties":{"verdict":{"enum":["clean","dirty"]}}}"#;

fn verdict_schema() -> Value {
    serde_json::from_str(VERDICT_SCHEMA).expect("schema")
}

/// The server configuration file of the scenario: its registered workflow
/// command and integration actions, and its limits — loaded through the
/// server's own TOML loader, as an operator's file is.
fn write_config(temp: &Path, receiver: &str, closed_port: u16) -> anyhow::Result<ServerConfig> {
    let tools = temp.join("tools");
    fs::create_dir_all(&tools)?;
    let program = tools.join("json-report.sh");
    fs::write(&program, REPORT_COMMAND)?;
    let toml_text = format!(
        r#"
[operations]
wait-event-buffer = 8
wait-event-retention-seconds = 3600
execution-lease-seconds = 3

[operations.workflow-commands.json-report]
program = "{program}"
interpreter = "bash"
args = ["--mode", "full"]
description = "Report the arguments and input"
input-schema = {{ type = "object", required = ["paths"] }}
output-schema = {{ type = "object", required = ["report"] }}

[operations.workflow-commands.gated-report]
program = "{program}"
interpreter = "bash"

[operations.integration-actions.n8n-notify]
url = "{receiver}/n8n/webhook/notify"
bearer-token-env = "GW2_N8N_TOKEN"
idempotency-key-header = "Idempotency-Key"
idempotent = true
timeout-seconds = 5
description = "n8n notification webhook; deduplicates on Idempotency-Key"

[operations.integration-actions.n8n-ledger]
url = "{receiver}/n8n/webhook/ledger"
idempotency-key-header = "X-Request-Id"
reconcile-url = "{receiver}/n8n/status/{{idempotencyKey}}"

[operations.integration-actions.ifttt-maker]
url = "{receiver}/ifttt/trigger/gw2_done/with/key/maker-key"

[operations.integration-actions.slow-hook]
url = "{receiver}/n8n/webhook/slow"
timeout-seconds = 1

[operations.integration-actions.fail-hook]
url = "{receiver}/n8n/webhook/fail"

[operations.integration-actions.big-hook]
url = "{receiver}/n8n/webhook/big"
max-response-bytes = 256

[operations.integration-actions.down-hook]
url = "http://127.0.0.1:{closed_port}/hook"
"#,
        program = program.display(),
    );
    let path = temp.join("server.toml");
    fs::write(&path, toml_text)?;
    Ok(ServerConfig::default().load_toml_file(&path.to_string_lossy())?)
}

// ---------------------------------------------------------------------------
// SDK drivers (real wrappers, separate processes)
// ---------------------------------------------------------------------------

fn write_ts_driver(path: &Path) -> anyhow::Result<()> {
    let module = url::Url::from_file_path(repo_root().join("js-libs/sdk/src/index.ts"))
        .map_err(|_| anyhow::anyhow!("SDK module URL"))?;
    fs::write(
        path,
        format!(
            r#"
import fs from 'node:fs';
import {{ TaskOrchestrationSDK }} from '{module}';

const Verdict = {VERDICT_SCHEMA} as const;

async function main() {{
  const sdk = new TaskOrchestrationSDK({{
    baseUrl: process.env.AH_SDK_BASE_URL,
    token: process.env.AH_SDK_TOKEN,
  }});
  const contracts = await sdk.negotiateContracts();
  const started = await sdk.startOperation(
    {{ kind: 'script', key: 'ts/verify', asset: 'scripts/verify.mjs', input: {{ revision: 'abc' }}, outputSchema: Verdict }},
    {{ assetRoot: process.env.GW2_ASSET_ROOT }},
  );
  const result = await sdk.waitOperation(started.operation, {{ timeoutMs: 120000 }});
  const verdict: 'clean' | 'dirty' = result.verdict;
  const delivered = await sdk.deliverWaitEvent({{ event: 'ts.ready', eventId: 'ts-evt-1', payload: {{ ready: true }} }});
  const waiting = await sdk.startOperation({{ kind: 'wait', key: 'ts/wait', until: {{ on: 'event', event: 'ts.ready' }} }});
  const event = await sdk.waitOperation(waiting.operation, {{ timeoutMs: 60000 }});
  fs.writeFileSync(process.env.GW2_RESULT!, JSON.stringify({{ contracts, started, verdict, result, delivered, event }}));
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
from agent_harbor import TaskOrchestrationSDK

sdk = TaskOrchestrationSDK(timeout=30)
contracts = sdk.negotiate_contracts()
started = sdk.start_operation(
    {{"kind": "script", "key": "py/verify", "asset": "scripts/verify.py",
      "input": {{"revision": "def"}}, "outputSchema": json.loads({VERDICT_SCHEMA:?})}},
    asset_root=os.environ["GW2_ASSET_ROOT"],
)
result = sdk.wait_operation(started["operation"]["id"], timeout=120)
delivered = sdk.deliver_wait_event("py.ready", "py-evt-1", {{"ready": True}})
waiting = sdk.start_operation({{"kind": "wait", "key": "py/wait", "until": {{"on": "event", "event": "py.ready"}}}})
event = sdk.wait_operation(waiting["operation"]["id"], timeout=60)
with open(os.environ["GW2_RESULT"], "w", encoding="utf-8") as handle:
    json.dump({{"contracts": contracts, "started": started, "result": result, "delivered": delivered, "event": event}}, handle)
"#
        ),
    )?;
    Ok(())
}

/// The verdict scripts the SDK drivers pin from files.
const VERIFY_MJS: &str = r#"import fs from 'node:fs';
const input = JSON.parse(fs.readFileSync(process.env.AH_OPERATION_INPUT, 'utf8'));
fs.writeFileSync(process.env.AH_OPERATION_OUTPUT, JSON.stringify({ verdict: 'clean', revision: input.revision }));
"#;
const VERIFY_PY: &str = r#"import json, os
with open(os.environ["AH_OPERATION_INPUT"]) as handle:
    data = json.load(handle)
with open(os.environ["AH_OPERATION_OUTPUT"], "w") as handle:
    json.dump({"verdict": "clean", "revision": data["revision"]}, handle)
"#;

async fn run_driver(
    replica: &Replica,
    task: &str,
    mut command: Command,
    assets: &Path,
    result: &Path,
    name: &str,
    log: &mut TestLog,
) -> anyhow::Result<Value> {
    let output = command
        .env("AH_SDK_BASE_URL", format!("{}/api/v1", replica.base_url))
        .env("AH_SDK_TOKEN", replica.manager(task))
        .env("GW2_ASSET_ROOT", assets)
        .env("GW2_RESULT", result)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .await?;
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
    Ok(serde_json::from_slice(&fs::read(result)?)?)
}

// ---------------------------------------------------------------------------
// The milestone verification
// ---------------------------------------------------------------------------

/// The scenario is one long async body whose future is larger than a test
/// thread's default stack in an unoptimized build, so it runs on a dedicated
/// thread with an explicit stack and its own runtime.
#[test]
fn e2e_gw_script_action_and_wait_recovery() -> anyhow::Result<()> {
    // The n8n action's credential lives in the server's environment and is
    // named by the registration, never by a request. Set before any runtime
    // or server thread exists: this test binary holds this one test.
    // SAFETY-equivalent note (edition 2021): no other thread reads the
    // environment yet.
    std::env::set_var("GW2_N8N_TOKEN", "n8n-test-token");
    std::thread::Builder::new()
        .name("gw2-e2e".to_string())
        .stack_size(64 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(Box::pin(scenario()))
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("the scenario thread panicked"))?
}

async fn scenario() -> anyhow::Result<()> {
    let mut log = TestLog::new("script-action-and-wait-recovery");
    let temp = tempfile::tempdir()?;
    let (receiver_url, receiver, _receiver_handle) = start_receiver().await?;
    let closed_port = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let config = write_config(temp.path(), &receiver_url, closed_port)?;
    assert_eq!(config.operation_execution_lease, Duration::from_secs(3));
    assert_eq!(config.operations.wait_event_buffer, 8);
    let fleet = Fleet {
        temp: temp.path().to_path_buf(),
        config,
        progress: Duration::from_secs(3600),
        gated_lease: LIVE_CLAIM_LEASE,
    };

    let executor = ExecutorReplica::start(&fleet)?;
    let exec = executor.replica.clone();
    advertise(&fleet).await?;
    let (reader, _reader_handle) = start_read_only(&fleet, None).await?;
    let (reader2, _reader2_handle) = start_read_only(&fleet, None).await?;
    let gate = Arc::new(AbandonGate::default());
    let (gated, _gated_handle) = start_read_only(&fleet, Some(Arc::clone(&gate))).await?;

    let workspace = temp.path().join("workspace");
    let task = create_task(&exec, &workspace).await?;
    let markers = temp.path().join("markers");
    fs::create_dir_all(&markers)?;
    log.record(format!("task={task} receiver={receiver_url}"));

    discovery(&exec, &reader, &task, &mut log).await?;
    scripts(&exec, &task, &workspace, &markers, &mut log).await?;
    workflows(&fleet, &exec, &task, &mut log).await?;
    // The scenario's own view of the stored rows: the claim deadlines its
    // crash windows wait out.
    let stored = StoredView::open(&fleet).await?;
    integrations(
        &exec, &reader, &reader2, &gated, &gate, &receiver, &stored, &task, &mut log,
    )
    .await?;
    waits(
        &fleet, &exec, &reader, &reader2, &gated, &gate, &stored, &task, &mut log,
    )
    .await?;
    let executor = sdk_clients(executor, &task, temp.path(), &mut log).await?;
    executor_crash(&fleet, executor, &reader, &task, temp.path(), &mut log).await?;
    Ok(())
}

// --- 1. Discovery -------------------------------------------------------------

async fn discovery(
    exec: &Replica,
    reader: &Replica,
    task: &str,
    log: &mut TestLog,
) -> anyhow::Result<()> {
    let (status, _, discovered) = call(
        exec,
        reqwest::Method::GET,
        "/sdk",
        &exec.manager(task),
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{discovered}");
    log.record(format!("discovery: {discovered}"));
    assert_eq!(
        discovered["contracts"]["operations"]["kinds"],
        json!(["session", "script", "workflow", "integration", "wait"]),
        "an executor replica executes every GW2 kind"
    );
    assert_eq!(
        discovered["contracts"]["operations"]["lifecycle"],
        json!(["cancel", "resume", "reconcile"])
    );
    let capabilities: Vec<&str> = discovered["capabilities"]
        .as_array()
        .expect("capabilities")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for capability in ["reconcileOperation", "deliverWaitEvent", "listWaitEvents"] {
        assert!(
            capabilities.contains(&capability),
            "{capability}: {capabilities:?}"
        );
    }
    assert_eq!(discovered["limits"]["waitEventBuffer"], 8);
    assert_eq!(discovered["limits"]["scriptAssetBytes"], 128 * 1024);

    // A replay replica runs no executor: it does not offer executions.
    let (_, _, replay) = call(
        reader,
        reqwest::Method::GET,
        "/sdk",
        &reader.manager(task),
        None,
        None,
    )
    .await?;
    assert_eq!(
        replay["contracts"]["operations"]["kinds"],
        json!(["session", "integration", "wait"])
    );
    let (status, refused) = start(
        reader,
        task,
        script("refused/no-executor", "a.sh", "true", "sh"),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(refused["error"], "unsupported_operation_kind");

    // Reviewers read wait events but deliver none, and reconcile nothing.
    let reviewer = exec.role(task, "reviewer");
    let (_, _, reviewer_view) =
        call(exec, reqwest::Method::GET, "/sdk", &reviewer, None, None).await?;
    let reviewer_capabilities: Vec<&str> = reviewer_view["capabilities"]
        .as_array()
        .expect("capabilities")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(reviewer_capabilities.contains(&"listWaitEvents"));
    assert!(!reviewer_capabilities.contains(&"deliverWaitEvent"));
    assert!(!reviewer_capabilities.contains(&"reconcileOperation"));
    let (status, _, denied) = call(
        exec,
        reqwest::Method::POST,
        &format!("/tasks/{task}/wait-events"),
        &reviewer,
        None,
        Some(json!({"contractVersion": 1, "event": "x", "eventId": "x-1", "payload": {}})),
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(denied["error"], "role_forbidden");
    let (status, _, listed) = call(
        exec,
        reqwest::Method::GET,
        &format!("/tasks/{task}/wait-events"),
        &reviewer,
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{listed}");
    Ok(())
}

// --- 2. Scripts ---------------------------------------------------------------

async fn scripts(
    exec: &Replica,
    task: &str,
    workspace: &Path,
    markers: &Path,
    log: &mut TestLog,
) -> anyhow::Result<()> {
    // (a) A typed result, and output that LOOKS like engine directives.
    let request = with(
        script(
            "verify/round-1",
            "scripts/verify.py",
            DIRECTIVE_SCRIPT,
            "python",
        ),
        json!({
            "input": { "revision": "abc123", "markerDir": markers },
            "outputSchema": verdict_schema(),
            "description": "Verify the revision"
        }),
    );
    let created = started(exec, task, request.clone()).await?;
    let id = created["id"].as_str().expect("id").to_string();
    assert_eq!(created["kind"], "script");
    assert_eq!(
        created["pinned"]["digest"],
        bytes_digest(DIRECTIVE_SCRIPT.as_bytes()),
        "the operation pins the bytes it was created with"
    );
    let record = settled(exec, task, &id, "verify script").await?;
    log.record(format!("verify: {record}"));
    assert_eq!(record["status"], "succeeded", "{record}");
    let result = &record["result"];
    assert_eq!(result["verdict"], "clean");
    assert_eq!(result["revision"], "abc123");
    // The directive in the result is returned as data, verbatim.
    assert_eq!(
        result["note"],
        format!(
            "@run-script touch {}",
            markers.join("result-marker").display()
        )
    );
    for marker in [
        "run-script-marker",
        "exec-script-marker",
        "spawn-script-marker",
        "supervisor.json",
        "result-marker",
    ] {
        assert!(
            !markers.join(marker).exists(),
            "directive-shaped output must never run: {marker} exists"
        );
    }
    // The program ran in the task's workspace with a private home and an
    // environment built from nothing: none of the server's variables, no
    // SDK token, no provider key, and not the credential an integration
    // action is registered with.
    assert_eq!(
        Path::new(result["cwd"].as_str().unwrap_or_default()).canonicalize()?,
        workspace.canonicalize()?
    );
    assert_ne!(
        result["home"],
        json!(std::env::var("HOME").unwrap_or_default())
    );
    let names: HashSet<&str> = result["envNames"]
        .as_array()
        .expect("env names")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let allowed: HashSet<&str> = [
        "PATH",
        "HOME",
        "TMPDIR",
        "LANG",
        "AH_OPERATION_INPUT",
        "AH_OPERATION_OUTPUT",
        "AH_OPERATION_ID",
        "AH_OPERATION_KEY",
        "AH_OPERATION_ATTEMPT",
        "AH_TASK_ID",
        // Set by the Python interpreter itself.
        "LC_CTYPE",
    ]
    .into_iter()
    .collect();
    let leaked: Vec<&&str> = names.difference(&allowed).collect();
    assert!(
        leaked.is_empty(),
        "the script saw variables it was never given: {leaked:?}"
    );
    assert!(!names.contains("GW2_N8N_TOKEN"));
    // Its stdout is in the session's logs, as text.
    let sessions = sessions_of(exec, task, &id).await?;
    assert_eq!(sessions.len(), 1, "one execution session: {sessions:?}");
    let session_id = sessions[0]["id"].as_str().expect("session id").to_string();
    assert_eq!(record["sessionId"], session_id.as_str());
    assert_eq!(
        sessions[0]["labels"]["sdk.execution"], "script",
        "an execution session, not an agent session"
    );
    let logs = session_logs(exec, &session_id).await?;
    assert!(
        logs.contains("@run-script touch") && logs.contains("@launch-supervisor"),
        "stdout is recorded as log data: {logs}"
    );
    assert_eq!(
        receipts(&record),
        vec![
            ("session_dispatched".to_string(), session_id.clone()),
            ("execution_reported".to_string(), session_id.clone()),
        ]
    );

    // Replaying the key returns the same operation and runs nothing again.
    let (status, replay) = start(exec, task, request.clone()).await?;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["disposition"], "existing");
    assert_eq!(replay["operation"]["sessionId"], session_id.as_str());
    assert_eq!(sessions_of(exec, task, &id).await?.len(), 1);
    // Other bytes under the same key are other work.
    let other = with(
        script(
            "verify/round-1",
            "scripts/verify.py",
            "print(1)\n",
            "python",
        ),
        json!({ "input": { "revision": "abc123", "markerDir": markers }, "outputSchema": verdict_schema(), "description": "Verify the revision" }),
    );
    let (status, conflict) = start(exec, task, other).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["error"], "operation_key_conflict");

    // (b) Bytes that do not match their digest are refused before anything
    // is recorded; an oversized asset is refused too.
    let mut tampered = script("refused/tampered", "scripts/t.sh", "echo honest\n", "sh");
    tampered["asset"]["content"] = json!("echo tampered\n");
    let (status, refusal) = start(exec, task, tampered).await?;
    assert_eq!(status.as_u16(), 424, "{refusal}");
    assert_eq!(refusal["error"], "asset_unavailable");
    assert_eq!(refusal["field"], "asset.digest");
    let huge = "#".repeat(128 * 1024 + 1);
    let (status, refusal) = start(
        exec,
        task,
        script("refused/huge", "scripts/h.sh", &huge, "sh"),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refusal}");
    assert_eq!(refusal["field"], "asset.content");
    let (status, refusal) = start(
        exec,
        task,
        with(
            script("refused/executor", "a.sh", "true", "sh"),
            json!({"executor": "box"}),
        ),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refusal}");
    assert_eq!(refusal["error"], "policy_violation");
    let token = exec.manager(task);
    let (_, _, listed) = call(
        exec,
        reqwest::Method::GET,
        &format!("/tasks/{task}/operations"),
        &token,
        None,
        None,
    )
    .await?;
    assert!(
        listed["operations"]
            .as_array()
            .expect("operations")
            .iter()
            .all(|op| !op["key"].as_str().unwrap_or_default().starts_with("refused/")),
        "a refused request leaves no operation: {listed}"
    );

    // (c)-(h) Each way a run can fall short is typed, and supplies no result.
    let cases = [
        (
            "fail/exit-3",
            EXIT_THREE,
            None,
            "execution_failed",
            "exit status 3",
        ),
        (
            "fail/schema",
            WRITES_MAYBE,
            Some(verdict_schema()),
            "output_schema_violation",
            "does not satisfy the operation's outputSchema",
        ),
        (
            "fail/missing",
            WRITES_NOTHING,
            Some(verdict_schema()),
            "output_missing",
            "without producing the result its outputSchema requires",
        ),
        (
            "fail/not-json",
            WRITES_DIRECTIVE_TEXT,
            None,
            "output_schema_violation",
            "not JSON",
        ),
    ];
    let mut ids = Vec::new();
    for (key, content, schema, _, _) in &cases {
        let mut body = script(key, "scripts/case.sh", content, "sh");
        if let Some(schema) = schema {
            body["outputSchema"] = schema.clone();
        }
        ids.push(started(exec, task, body).await?["id"].as_str().expect("id").to_string());
    }
    let timed = started(
        exec,
        task,
        with(
            script("fail/timeout", "scripts/slow.sh", SLEEPS, "sh"),
            json!({"timeoutSeconds": 2}),
        ),
    )
    .await?;
    let started_at = std::time::Instant::now();
    for ((key, _, _, code, detail), id) in cases.iter().zip(&ids) {
        let record = settled(exec, task, id, key).await?;
        log.record(format!("{key}: {record}"));
        assert_eq!(record["status"], "failed", "{key}: {record}");
        assert_eq!(record["error"]["error"], *code, "{key}: {record}");
        assert!(
            record["error"]["detail"].as_str().unwrap_or_default().contains(detail),
            "{key}: {record}"
        );
        if *key == "fail/schema" {
            // The violation names what the result got wrong: `maybe` is not
            // one of the verdict enum's values.
            let violations = record["error"]["violations"].as_array().cloned().unwrap_or_default();
            assert!(
                !violations.is_empty(),
                "{key}: the violations are listed: {record}"
            );
        }
        assert!(record.get("result").is_none(), "{key}: no result");
    }
    let timed_id = timed["id"].as_str().expect("id");
    let record = settled(exec, task, timed_id, "timeout").await?;
    assert_eq!(record["status"], "failed", "{record}");
    assert!(
        record["error"]["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("execution_timed_out"),
        "{record}"
    );
    assert!(
        started_at.elapsed() < Duration::from_secs(25),
        "the 2 s timeout stopped the 30 s script"
    );

    // (i) A cancel stops the running program.
    let heartbeat = markers.join("heartbeat");
    let running = started(
        exec,
        task,
        with(
            script("cancel/heartbeat", "scripts/beat.py", HEARTBEAT, "python"),
            json!({ "input": { "heartbeat": heartbeat } }),
        ),
    )
    .await?;
    let running_id = running["id"].as_str().expect("id").to_string();
    wait_for_file(&heartbeat, Duration::from_secs(30)).await?;
    let (status, cancelled) = lifecycle(exec, task, &running_id, "cancel", None).await?;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(cancelled["status"], "cancelled");
    assert!(
        stopped_growing(&heartbeat, Duration::from_secs(2)).await,
        "the cancelled program must stop"
    );
    let session = sessions_of(exec, task, &running_id).await?;
    assert_eq!(session.len(), 1);
    Ok(())
}

// --- 3. Registered workflow commands ----------------------------------------

async fn workflows(
    fleet: &Fleet,
    exec: &Replica,
    task: &str,
    log: &mut TestLog,
) -> anyhow::Result<()> {
    let request = json!({
        "contractVersion": 1, "kind": "workflow", "key": "report/1",
        "command": "json-report", "args": ["--strict"], "input": { "paths": ["src"] }
    });
    let created = started(exec, task, request).await?;
    let id = created["id"].as_str().expect("id").to_string();
    let program = fleet.temp.join("tools/json-report.sh");
    assert_eq!(
        created["pinned"]["digest"],
        bytes_digest(&fs::read(&program)?),
        "the registered program is pinned at creation"
    );
    assert_eq!(
        created["pinned"]["outputSchema"]["required"],
        json!(["report"])
    );
    let record = settled(exec, task, &id, "workflow").await?;
    log.record(format!("workflow: {record}"));
    assert_eq!(record["status"], "succeeded", "{record}");
    assert_eq!(record["result"]["report"]["args"], "--mode full --strict");
    assert_eq!(
        record["result"]["report"]["input"],
        json!({ "paths": ["src"] })
    );

    // The registration's own contracts hold.
    let (status, refusal) = start(
        exec,
        task,
        json!({"contractVersion": 1, "kind": "workflow", "key": "report/bad-input", "command": "json-report", "input": {}}),
    )
    .await?;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refusal}");
    assert_eq!(refusal["error"], "input_schema_violation");
    let (status, refusal) = start(
        exec,
        task,
        json!({"contractVersion": 1, "kind": "workflow", "key": "report/unregistered", "command": "rm-rf"}),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refusal}");
    assert_eq!(refusal["error"], "not_registered");
    assert!(
        refusal["supported"]
            .as_array()
            .expect("supported")
            .contains(&json!("json-report"))
    );

    // A program changed after the operation pinned it is refused at
    // execution. The operation waits on placement (no executor offers the
    // feature yet) while the program changes, then runs once it is placeable.
    let gated = started(
        exec,
        task,
        json!({
            "contractVersion": 1, "kind": "workflow", "key": "report/pinned",
            "command": "gated-report", "requires": [{ "feature": "gpu.cuda" }]
        }),
    )
    .await?;
    let gated_id = gated["id"].as_str().expect("id").to_string();
    assert_eq!(gated["status"], "blocked", "{gated}");
    fs::write(
        &program,
        format!("{REPORT_COMMAND}\necho changed after pinning\n"),
    )?;
    advertise_feature(fleet, "gpu-executor", "gpu.cuda").await?;
    let (status, resumed) = lifecycle(exec, task, &gated_id, "resume", None).await?;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    let record = settled(exec, task, &gated_id, "pinned workflow").await?;
    log.record(format!("pinned workflow: {record}"));
    assert_eq!(record["status"], "failed", "{record}");
    assert_eq!(record["error"]["error"], "asset_unavailable", "{record}");
    // The first operation keeps the digest it ran with.
    let (first, _) = read(exec, task, &id).await?;
    assert_ne!(
        first["pinned"]["digest"],
        json!(bytes_digest(&fs::read(&program)?))
    );
    // Restore the program for the operations that follow.
    fs::write(&program, REPORT_COMMAND)?;
    Ok(())
}

// --- 4. Integrations ----------------------------------------------------------

fn integration(key: &str, action: &str, input: Value) -> Value {
    json!({ "contractVersion": 1, "kind": "integration", "key": key, "action": action, "input": input })
}

#[allow(clippy::too_many_arguments)]
async fn integrations(
    exec: &Replica,
    reader: &Replica,
    reader2: &Replica,
    gated: &Replica,
    gate: &AbandonGate,
    receiver: &ReceiverState,
    stored: &StoredView,
    task: &str,
    log: &mut TestLog,
) -> anyhow::Result<()> {
    let effect_schema = json!({
        "type": "object", "required": ["status", "body"],
        "properties": { "status": { "const": 200 } }
    });
    // (a) Performed once, with the registered credential and the operation's
    // idempotency key; a replay sends nothing.
    let notify = started(
        reader,
        task,
        with(
            integration(
                "notify/done",
                "n8n-notify",
                json!({"text": "campaign done"}),
            ),
            json!({ "outputSchema": effect_schema }),
        ),
    )
    .await?;
    let notify_id = notify["id"].as_str().expect("id").to_string();
    log.record(format!("notify: {notify}"));
    assert_eq!(notify["status"], "succeeded", "{notify}");
    assert_eq!(notify["result"]["status"], 200);
    assert_eq!(
        notify["result"]["body"]["received"],
        json!({"text": "campaign done"})
    );
    let seen = receiver.requests_keyed(&notify_id);
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(
        seen[0].authorization.as_deref(),
        Some("Bearer n8n-test-token")
    );
    assert_eq!(
        seen[0].body,
        json!({"text": "campaign done"}),
        "the payload is the input"
    );
    assert_eq!(
        receipts(&notify)[0],
        ("effect_performed".to_string(), "HTTP 200".to_string())
    );
    let (status, _) = start(
        reader2,
        task,
        with(
            integration(
                "notify/done",
                "n8n-notify",
                json!({"text": "campaign done"}),
            ),
            json!({ "outputSchema": effect_schema }),
        ),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        receiver.requests_keyed(&notify_id).len(),
        1,
        "a replay sends nothing"
    );

    // (b)-(g) Outcomes that are not success, each typed, none retried.
    let failed = started(
        reader,
        task,
        integration("hook/fail", "fail-hook", json!({})),
    )
    .await?;
    assert_eq!(failed["status"], "failed", "{failed}");
    assert_eq!(failed["error"]["error"], "execution_failed");
    assert!(failed["error"]["detail"].as_str().unwrap_or_default().contains("HTTP 500"));
    assert_eq!(
        receiver.requests_to("/n8n/webhook/fail").len(),
        1,
        "never retried"
    );
    assert_eq!(receipts(&failed)[0].0, "effect_performed");
    let big = started(reader, task, integration("hook/big", "big-hook", json!({}))).await?;
    assert_eq!(big["status"], "failed", "{big}");
    assert!(big["error"]["detail"].as_str().unwrap_or_default().contains("256-byte limit"));
    let down = started(
        reader,
        task,
        integration("hook/down", "down-hook", json!({})),
    )
    .await?;
    assert_eq!(down["status"], "failed", "{down}");
    assert_eq!(down["error"]["error"], "dispatch_failed");
    let (status, refusal) = start(
        reader,
        task,
        integration("hook/unregistered", "evil-hook", json!({})),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refusal}");
    assert_eq!(refusal["error"], "not_registered");
    // An answer that never comes is ambiguous at once: blocked, not retried.
    let slow = started(
        reader,
        task,
        integration("hook/slow", "slow-hook", json!({})),
    )
    .await?;
    log.record(format!("slow: {slow}"));
    assert_eq!(slow["status"], "blocked", "{slow}");
    assert_eq!(slow["error"]["error"], "effect_ambiguous");
    assert_eq!(receiver.requests_to("/n8n/webhook/slow").len(), 1);

    // Crash windows, all at once, on the gated replica.
    let in_doubt = |key: &str| operation_id(task, &OperationScope::default(), key);
    let idempotent_id = in_doubt("crash/notify");
    gate.arm(&idempotent_id, DispatchPoint::EffectPerformed);
    let ledger_performed = in_doubt("crash/ledger-performed");
    gate.arm(&ledger_performed, DispatchPoint::EffectPerformed);
    let ledger_unsent = in_doubt("crash/ledger-unsent");
    gate.arm(&ledger_unsent, DispatchPoint::Claimed);
    let ifttt_performed = in_doubt("crash/ifttt-performed");
    gate.arm(&ifttt_performed, DispatchPoint::EffectPerformed);
    let ifttt_unsent = in_doubt("crash/ifttt-unsent");
    gate.arm(&ifttt_unsent, DispatchPoint::Claimed);
    for (key, action) in [
        ("crash/notify", "n8n-notify"),
        ("crash/ledger-performed", "n8n-ledger"),
        ("crash/ledger-unsent", "n8n-ledger"),
        ("crash/ifttt-performed", "ifttt-maker"),
        ("crash/ifttt-unsent", "ifttt-maker"),
    ] {
        let (status, body) =
            start(gated, task, integration(key, action, json!({"key": key}))).await?;
        assert_eq!(
            status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "the gated replica stops mid-dispatch: {body}"
        );
    }
    for (id, point) in [
        (&idempotent_id, DispatchPoint::EffectPerformed),
        (&ledger_performed, DispatchPoint::EffectPerformed),
        (&ledger_unsent, DispatchPoint::Claimed),
        (&ifttt_performed, DispatchPoint::EffectPerformed),
        (&ifttt_unsent, DispatchPoint::Claimed),
    ] {
        assert!(gate.was_reached(id, point), "{id} stopped at {point:?}");
    }
    // While the claims are live nobody acts on them.
    let mut claim_deadlines = Vec::new();
    for id in [
        &idempotent_id,
        &ledger_performed,
        &ledger_unsent,
        &ifttt_performed,
        &ifttt_unsent,
    ] {
        claim_deadlines.push(stored.claim_deadline(task, id).await?);
    }
    let (held, _) = read(reader, task, &idempotent_id).await?;
    assert!(
        chrono::Utc::now() < claim_deadlines[0],
        "the claim was still live when it was read"
    );
    assert_eq!(held["status"], "pending", "{held}");
    assert_eq!(
        receiver.requests_keyed(&idempotent_id).len(),
        1,
        "performed once"
    );
    sleep_past(claim_deadlines.iter().max().copied()).await;

    // (h) The idempotent receiver: re-sent under the same key — by exactly
    // one of two replicas taking the lapsed claim over at once — and the
    // receiver deduplicates it.
    let (left, right) = tokio::join!(
        read(reader, task, &idempotent_id),
        read(reader2, task, &idempotent_id)
    );
    log.record(format!("idempotent takeover: {left:?} / {right:?}"));
    let record = settled(reader, task, &idempotent_id, "idempotent takeover").await?;
    assert_eq!(record["status"], "succeeded", "{record}");
    let keyed = receiver.requests_keyed(&idempotent_id);
    assert_eq!(
        keyed.len(),
        2,
        "the original and exactly ONE re-send: {keyed:?}"
    );
    assert_eq!(
        receiver
            .effects
            .lock()
            .expect("receiver lock")
            .get(&idempotent_id)
            .map(|effect| effect["executionId"].clone()),
        Some(record["result"]["body"]["executionId"].clone()),
        "the re-send returned the first execution: one effect"
    );
    assert!(receipts(&record).contains(&(
        "effect_reconciled".to_string(),
        "idempotency-key".to_string()
    )));

    // (i) The lookup finds the effect performed: nothing is sent again.
    let record = settled(reader, task, &ledger_performed, "ledger lookup").await?;
    log.record(format!("ledger performed: {record}"));
    assert_eq!(record["status"], "succeeded", "{record}");
    assert!(receipts(&record).contains(&("effect_reconciled".to_string(), "lookup".to_string())));
    let ledger_requests = receiver.requests_keyed(&ledger_performed);
    assert_eq!(
        ledger_requests.iter().filter(|request| request.method == "POST").count(),
        1,
        "{ledger_requests:?}"
    );
    // (j) The lookup finds nothing: the effect is sent, once.
    let record = settled(reader, task, &ledger_unsent, "ledger unsent").await?;
    assert_eq!(record["status"], "succeeded", "{record}");
    assert!(
        events_of(reader, task, &ledger_unsent)
            .await?
            .contains(&"retry_scheduled".to_string())
    );
    let unsent_requests = receiver.requests_to("/n8n/webhook/ledger");
    assert_eq!(
        unsent_requests
            .iter()
            .filter(|request| request.key.as_deref() == Some(ledger_unsent.as_str()))
            .count(),
        1
    );

    // (k) Neither declared: an ambiguous effect, resolved only by a person.
    for id in [&ifttt_performed, &ifttt_unsent] {
        let record = settled(reader, task, id, "ifttt takeover").await?;
        assert_eq!(record["status"], "blocked", "{record}");
        assert_eq!(record["error"]["error"], "effect_ambiguous", "{record}");
        // Resuming would repeat an effect that may have happened.
        let (status, refusal) = lifecycle(reader, task, id, "resume", None).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{refusal}");
        assert_eq!(refusal["error"], "invalid_lifecycle_transition");
    }
    assert_eq!(
        receiver.requests_to("/ifttt/trigger/gw2_done").len(),
        1,
        "one IFTTT request so far"
    );
    let manual =
        json!({ "status": 200, "body": "Congratulations! You've fired the gw2_done event" });
    let (status, reconciled) = lifecycle(
        reader,
        task,
        &ifttt_performed,
        "reconcile",
        Some(json!({ "outcome": "performed", "result": manual })),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{reconciled}");
    assert_eq!(reconciled["status"], "succeeded");
    assert_eq!(reconciled["result"], manual);
    assert!(receipts(&reconciled).contains(&(
        "effect_reconciled".to_string(),
        "manual:manager".to_string()
    )));
    let (status, reconciled) = lifecycle(
        reader,
        task,
        &ifttt_unsent,
        "reconcile",
        Some(json!({ "outcome": "notPerformed" })),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{reconciled}");
    let record = settled(reader, task, &ifttt_unsent, "ifttt re-sent").await?;
    assert_eq!(record["status"], "succeeded", "{record}");
    assert_eq!(
        record["result"]["body"],
        "Congratulations! You've fired the gw2_done event"
    );
    assert_eq!(receiver.requests_to("/ifttt/trigger/gw2_done").len(), 2);
    // A reconcile of anything but an ambiguous effect is refused.
    let (status, refusal) = lifecycle(
        reader,
        task,
        &notify_id,
        "reconcile",
        Some(json!({ "outcome": "notPerformed" })),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{refusal}");
    let _ = exec;
    Ok(())
}

// --- 5. Waits -----------------------------------------------------------------

fn wait(key: &str, until: Value) -> Value {
    json!({ "contractVersion": 1, "kind": "wait", "key": key, "until": until })
}

#[allow(clippy::too_many_arguments)]
async fn waits(
    fleet: &Fleet,
    exec: &Replica,
    reader: &Replica,
    reader2: &Replica,
    gated: &Replica,
    gate: &AbandonGate,
    stored: &StoredView,
    task: &str,
    log: &mut TestLog,
) -> anyhow::Result<()> {
    // (a) A deadline.
    let at = (chrono::Utc::now() + chrono::Duration::seconds(2)).to_rfc3339();
    let deadline = started(
        reader,
        task,
        wait("wait/deadline", json!({"on": "deadline", "at": at})),
    )
    .await?;
    assert_eq!(deadline["status"], "running", "{deadline}");
    let deadline_id = deadline["id"].as_str().expect("id").to_string();
    let token = reader.manager(task);
    let (_, _, waited) = call(
        reader,
        reqwest::Method::GET,
        &format!("/tasks/{task}/operations/{deadline_id}/wait?timeoutMs=10000"),
        &token,
        None,
        None,
    )
    .await?;
    assert_eq!(waited["status"], "succeeded", "{waited}");
    assert_eq!(waited["result"]["at"], at.as_str());

    // (b) An event delivered BEFORE its wait is buffered and consumed by it.
    let (status, _, accepted) = deliver(
        reader,
        task,
        "approval",
        "evt-1",
        Some("pr-7"),
        json!({"approved": true, "by": "ops"}),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{accepted}");
    assert_eq!(accepted["disposition"], "created");
    let (status, _, again) = deliver(
        reader2,
        task,
        "approval",
        "evt-1",
        Some("pr-7"),
        json!({"approved": true, "by": "ops"}),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["disposition"], "existing");
    let (status, _, conflict) = deliver(
        reader,
        task,
        "approval",
        "evt-1",
        Some("pr-7"),
        json!({"approved": false}),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["field"], "eventId");
    let approval_schema = json!({"type": "object", "required": ["approved"], "properties": {"approved": {"type": "boolean"}}});
    let buffered = started(
        reader,
        task,
        with(
            wait(
                "wait/approval-7",
                json!({"on": "event", "event": "approval", "correlation": "pr-7"}),
            ),
            json!({"outputSchema": approval_schema}),
        ),
    )
    .await?;
    log.record(format!("buffered: {buffered}"));
    assert_eq!(buffered["status"], "succeeded", "{buffered}");
    assert_eq!(buffered["result"], json!({"approved": true, "by": "ops"}));
    assert_eq!(
        receipts(&buffered),
        vec![("event_consumed".to_string(), "evt-1".to_string())]
    );

    // (c) An event delivered AFTER its wait.
    let later = started(
        reader,
        task,
        wait(
            "wait/approval-8",
            json!({"on": "event", "event": "approval", "correlation": "pr-8"}),
        ),
    )
    .await?;
    assert_eq!(later["status"], "running", "{later}");
    let later_id = later["id"].as_str().expect("id").to_string();
    deliver(
        reader2,
        task,
        "approval",
        "evt-2",
        Some("pr-8"),
        json!({"approved": true}),
    )
    .await?;
    let record = settled(reader, task, &later_id, "late event").await?;
    assert_eq!(record["status"], "succeeded", "{record}");
    assert_eq!(receipts(&record)[0].1, "evt-2");

    // (d) Concurrent redeliveries of one event id across replicas: buffered once.
    let deliveries = (0..8).map(|attempt| {
        let replica = if attempt % 2 == 0 { reader } else { reader2 };
        deliver(
            replica,
            task,
            "deploy",
            "evt-deploy",
            None,
            json!({"build": 41}),
        )
    });
    let outcomes = futures::future::join_all(deliveries).await;
    let created = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, Ok((status, _, _)) if *status == StatusCode::CREATED))
        .count();
    let existing = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, Ok((status, _, _)) if *status == StatusCode::OK))
        .count();
    assert_eq!((created, existing), (1, 7), "{outcomes:?}");

    // (e) Concurrent waits across replicas each consume a DISTINCT event.
    let builds = (0..4).map(|n| {
        let replica = if n % 2 == 0 { reader } else { reader2 };
        started(
            replica,
            task,
            wait(
                &format!("wait/build-{n}"),
                json!({"on": "event", "event": "build"}),
            ),
        )
    });
    let build_waits = futures::future::try_join_all(builds).await?;
    let build_ids: Vec<String> = build_waits
        .iter()
        .map(|record| record["id"].as_str().expect("id").to_string())
        .collect();
    let event_ids: Vec<String> = (0..2).map(|n| format!("build-evt-{n}")).collect();
    let first_two = event_ids.iter().enumerate().map(|(n, event_id)| {
        let replica = if n % 2 == 0 { reader } else { reader2 };
        deliver(replica, task, "build", event_id, None, json!({"build": n}))
    });
    futures::future::try_join_all(first_two).await?;
    let reads = build_ids.iter().enumerate().map(|(n, id)| {
        let replica = if n % 2 == 0 { reader2 } else { reader };
        read(replica, task, id)
    });
    futures::future::try_join_all(reads).await?;
    let mut consumed = Vec::new();
    let mut waiting = 0;
    for id in &build_ids {
        let (record, _) = read(reader, task, id).await?;
        match record["status"].as_str() {
            Some("succeeded") => consumed.push(receipts(&record)[0].1.clone()),
            Some("running") => waiting += 1,
            other => anyhow::bail!("build wait {id} is {other:?}: {record}"),
        }
    }
    consumed.sort();
    assert_eq!(
        consumed,
        ["build-evt-0", "build-evt-1"],
        "two events, two waits"
    );
    assert_eq!(waiting, 2);
    for n in 2..4 {
        deliver(
            reader,
            task,
            "build",
            &format!("build-evt-{n}"),
            None,
            json!({"build": n}),
        )
        .await?;
    }
    let mut all = HashSet::new();
    for id in &build_ids {
        let record = settled(reader, task, id, "build wait").await?;
        assert_eq!(record["status"], "succeeded", "{record}");
        all.insert(receipts(&record)[0].1.clone());
    }
    assert_eq!(
        all.len(),
        4,
        "every build event consumed exactly once: {all:?}"
    );

    // (f) Consumed but never recorded: the next read records THAT event.
    let crash_wait = operation_id(task, &OperationScope::default(), "wait/crash");
    deliver(
        reader,
        task,
        "release",
        "release-1",
        None,
        json!({"tag": "v1"}),
    )
    .await?;
    deliver(
        reader,
        task,
        "release",
        "release-2",
        None,
        json!({"tag": "v2"}),
    )
    .await?;
    gate.arm(&crash_wait, DispatchPoint::EventConsumed);
    let (status, body) = start(
        gated,
        task,
        wait("wait/crash", json!({"on": "event", "event": "release"})),
    )
    .await?;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(gate.was_reached(&crash_wait, DispatchPoint::EventConsumed));
    let record = settled(reader2, task, &crash_wait, "consumed event recovery").await?;
    assert_eq!(record["status"], "succeeded", "{record}");
    assert_eq!(record["result"], json!({"tag": "v1"}));
    let (_, _, events) = call(
        reader,
        reqwest::Method::GET,
        &format!("/tasks/{task}/wait-events"),
        &token,
        None,
        None,
    )
    .await?;
    let release_two = events["events"]
        .as_array()
        .expect("events")
        .iter()
        .find(|event| event["eventId"] == "release-2")
        .cloned()
        .expect("release-2 is held");
    assert!(
        release_two.get("consumedBy").is_none(),
        "recovery consumed no second event: {release_two}"
    );

    // (g) A payload the wait's schema refuses fails the wait.
    deliver(
        reader,
        task,
        "approval",
        "evt-bad",
        Some("pr-9"),
        json!({"approved": "yes"}),
    )
    .await?;
    let refused = started(
        reader,
        task,
        with(
            wait(
                "wait/approval-9",
                json!({"on": "event", "event": "approval", "correlation": "pr-9"}),
            ),
            json!({"outputSchema": approval_schema}),
        ),
    )
    .await?;
    assert_eq!(refused["status"], "failed", "{refused}");
    assert_eq!(refused["error"]["error"], "output_schema_violation");

    // (h) A timeout, and an event arriving after it stays buffered.
    let timing = started(
        reader,
        task,
        with(
            wait("wait/timeout", json!({"on": "event", "event": "never"})),
            json!({"timeoutSeconds": 1}),
        ),
    )
    .await?;
    let timing_id = timing["id"].as_str().expect("id").to_string();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    deliver(reader, task, "never", "never-1", None, json!({})).await?;
    let record = settled(reader, task, &timing_id, "timeout").await?;
    assert_eq!(record["status"], "failed", "{record}");
    assert_eq!(record["error"]["error"], "wait_timed_out");

    // (i) The buffer limit: a retryable refusal that accepted nothing.
    let bounded = create_task(exec, &fleet.temp.join("bounded-workspace")).await?;
    for n in 0..8 {
        let (status, _, body) = deliver(
            reader,
            &bounded,
            "fill",
            &format!("fill-{n}"),
            None,
            json!({"n": n}),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }
    let (status, headers, full) =
        deliver(reader, &bounded, "fill", "fill-8", None, json!({"n": 8})).await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{full}");
    assert_eq!(full["error"], "event_buffer_full");
    assert!(
        headers.get("retry-after").is_some(),
        "a retryable refusal says when"
    );
    let drained = started(
        reader,
        &bounded,
        wait("wait/drain", json!({"on": "event", "event": "fill"})),
    )
    .await?;
    assert_eq!(drained["status"], "succeeded", "{drained}");
    let (status, _, accepted) =
        deliver(reader, &bounded, "fill", "fill-8", None, json!({"n": 8})).await?;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "consuming one freed a slot: {accepted}"
    );
    let (status, _, oversized) = deliver(
        reader,
        &bounded,
        "big",
        "big-1",
        None,
        json!({"blob": "x".repeat(70 * 1024)}),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{oversized}");
    assert_eq!(oversized["field"], "payload");

    // (j) Waits on other operations.
    let scripted = started(
        exec,
        task,
        script(
            "wait/target",
            "scripts/target.sh",
            "sleep 1\nprintf '{\"answer\":42}' > \"$AH_OPERATION_OUTPUT\"\n",
            "sh",
        ),
    )
    .await?;
    let scripted_id = scripted["id"].as_str().expect("id").to_string();
    let follower = started(
        reader,
        task,
        wait(
            "wait/follow",
            json!({"on": "operation", "operationId": scripted_id}),
        ),
    )
    .await?;
    let follower_id = follower["id"].as_str().expect("id").to_string();
    let record = settled(reader, task, &follower_id, "operation wait").await?;
    assert_eq!(record["status"], "succeeded", "{record}");
    assert_eq!(record["result"], json!({"answer": 42}));
    let failed_target = operation_id(task, &OperationScope::default(), "fail/exit-3");
    let on_failure = started(
        reader,
        task,
        wait(
            "wait/follow-failed",
            json!({"on": "operation", "operationId": failed_target}),
        ),
    )
    .await?;
    assert_eq!(on_failure["status"], "failed", "{on_failure}");
    let missing = operation_id(task, &OperationScope::default(), "no/such/operation");
    let (status, refusal) = start(
        reader,
        task,
        wait(
            "wait/follow-missing",
            json!({"on": "operation", "operationId": missing}),
        ),
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{refusal}");
    assert_eq!(refusal["error"], "operation_not_found");

    // (k) A person's answer, through the real feedback API.
    let answer_schema = json!({"type": "object", "required": ["selectedOptions"]});
    let human = started(
        reader,
        task,
        with(
            wait("wait/ship", json!({"on": "humanResponse", "question": "Ship the release?", "options": ["ship", "hold"]})),
            json!({"outputSchema": answer_schema}),
        ),
    )
    .await?;
    let human_id = human["id"].as_str().expect("id").to_string();
    assert_eq!(human["status"], "running", "{human}");
    let requests = feedback_requests(reader, task).await?;
    let raised = feedback_of(&requests, &human_id);
    assert_eq!(raised.len(), 1, "{requests:?}");
    assert_eq!(raised[0]["question"], "Ship the release?");
    let feedback_id = raised[0]["id"].as_str().expect("feedback id").to_string();
    assert_eq!(
        receipts(&human),
        vec![("feedback_requested".to_string(), feedback_id.clone())]
    );
    let responded = Client::new()
        .post(reader.api_url(&format!("/tasks/{task}/feedback/{feedback_id}/respond")))
        .json(&json!({"response": {"selectedOptions": ["ship"]}}))
        .send()
        .await?;
    assert!(
        responded.status().is_success(),
        "{}",
        responded.text().await?
    );
    let record = settled(reader2, task, &human_id, "human answer").await?;
    assert_eq!(record["status"], "succeeded", "{record}");
    assert_eq!(record["result"], json!({"selectedOptions": ["ship"]}));

    // The crash window between raising the request and recording it: the
    // next read finds the request by the dispatch's stamp and binds it,
    // claim or no claim, instead of raising another.
    let crash_human = operation_id(task, &OperationScope::default(), "wait/crash-human");
    gate.arm(&crash_human, DispatchPoint::EffectPerformed);
    let (status, body) = start(
        gated,
        task,
        wait(
            "wait/crash-human",
            json!({"on": "humanResponse", "question": "Roll back?"}),
        ),
    )
    .await?;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(gate.was_reached(&crash_human, DispatchPoint::EffectPerformed));
    let record = until(
        reader2,
        task,
        &crash_human,
        Duration::from_secs(30),
        "bind raised request",
        |record| record["status"] == "running",
    )
    .await?;
    let requests = feedback_requests(reader, task).await?;
    let raised = feedback_of(&requests, &crash_human);
    assert_eq!(
        raised.len(),
        1,
        "one request, recovered, not two: {raised:?}"
    );
    let crash_feedback = raised[0]["id"].as_str().expect("id").to_string();
    assert_eq!(
        receipts(&record),
        vec![("feedback_requested".to_string(), crash_feedback.clone())]
    );
    assert!(
        events_of(reader, task, &crash_human)
            .await?
            .contains(&"feedback_requested".to_string())
    );
    let responded = Client::new()
        .post(reader.api_url(&format!("/tasks/{task}/feedback/{crash_feedback}/respond")))
        .json(&json!({"response": {"text": "no"}}))
        .send()
        .await?;
    assert!(
        responded.status().is_success(),
        "{}",
        responded.text().await?
    );
    let record = settled(reader, task, &crash_human, "recovered human answer").await?;
    assert_eq!(record["result"], json!({"text": "no"}));

    // The crash window between claiming and raising: while the claim is live
    // nobody raises the request; once it lapses exactly one is raised.
    let claimed_human = operation_id(task, &OperationScope::default(), "wait/claimed-human");
    gate.arm(&claimed_human, DispatchPoint::Claimed);
    let (status, body) = start(
        gated,
        task,
        wait(
            "wait/claimed-human",
            json!({"on": "humanResponse", "question": "Proceed?"}),
        ),
    )
    .await?;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    let claim_deadline = stored.claim_deadline(task, &claimed_human).await?;
    let (held, _) = read(reader, task, &claimed_human).await?;
    assert!(
        chrono::Utc::now() < claim_deadline,
        "the claim was still live when it was read"
    );
    assert_eq!(held["status"], "pending", "{held}");
    assert!(feedback_of(&feedback_requests(reader, task).await?, &claimed_human).is_empty());
    sleep_past(Some(claim_deadline)).await;
    let (left, right) = tokio::join!(
        read(reader, task, &claimed_human),
        read(reader2, task, &claimed_human)
    );
    log.record(format!("claimed human takeover: {left:?} / {right:?}"));
    let record = until(
        reader,
        task,
        &claimed_human,
        Duration::from_secs(30),
        "raise after lapse",
        |record| record["status"] == "running",
    )
    .await?;
    let raised = feedback_requests(reader, task).await?;
    assert_eq!(
        feedback_of(&raised, &claimed_human).len(),
        1,
        "two replicas taking the lapsed claim over raise ONE request: {raised:?}"
    );
    assert_eq!(receipts(&record)[0].0, "feedback_requested");

    // A cancel, and a timeout, each withdraw the request they raised.
    let cancelled = started(
        reader,
        task,
        wait(
            "wait/cancel-human",
            json!({"on": "humanResponse", "question": "Cancel me?"}),
        ),
    )
    .await?;
    let cancelled_id = cancelled["id"].as_str().expect("id").to_string();
    let (status, body) = lifecycle(reader, task, &cancelled_id, "cancel", None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let timed = started(
        reader,
        task,
        with(
            wait(
                "wait/timeout-human",
                json!({"on": "humanResponse", "question": "Too slow?"}),
            ),
            json!({"timeoutSeconds": 1}),
        ),
    )
    .await?;
    let timed_id = timed["id"].as_str().expect("id").to_string();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let record = settled(reader, task, &timed_id, "human timeout").await?;
    assert_eq!(record["error"]["error"], "wait_timed_out", "{record}");
    let requests = feedback_requests(reader, task).await?;
    for id in [&cancelled_id, &timed_id] {
        let raised = feedback_of(&requests, id);
        assert_eq!(raised.len(), 1, "{id}: {raised:?}");
        assert_eq!(raised[0]["status"], "withdrawn", "{id}: {:?}", raised[0]);
    }
    Ok(())
}

// --- 7. Both SDKs, as separate processes --------------------------------------

async fn sdk_clients(
    executor: ExecutorReplica,
    task: &str,
    temp: &Path,
    log: &mut TestLog,
) -> anyhow::Result<ExecutorReplica> {
    let replica = executor.replica.clone();
    let assets = temp.join("sdk-assets");
    fs::create_dir_all(assets.join("scripts"))?;
    fs::write(assets.join("scripts/verify.mjs"), VERIFY_MJS)?;
    fs::write(assets.join("scripts/verify.py"), VERIFY_PY)?;
    let drivers = temp.join("drivers");
    fs::create_dir_all(&drivers)?;

    let ts_driver = drivers.join("gw2-driver.ts");
    write_ts_driver(&ts_driver)?;
    let mut ts = Command::new(if cfg!(windows) { "yarn.cmd" } else { "yarn" });
    ts.arg("tsx").arg(&ts_driver).current_dir(repo_root());
    let ts_result = run_driver(
        &replica,
        task,
        ts,
        &assets,
        &drivers.join("ts.json"),
        "ts",
        log,
    )
    .await?;
    assert_eq!(ts_result["verdict"], "clean", "{ts_result}");
    assert_eq!(ts_result["result"]["revision"], "abc");
    assert_eq!(
        ts_result["started"]["operation"]["pinned"]["digest"],
        bytes_digest(VERIFY_MJS.as_bytes()),
        "the TypeScript SDK pins exactly the file's bytes"
    );
    assert_eq!(
        ts_result["started"]["operation"]["request"]["asset"]["path"],
        "scripts/verify.mjs"
    );
    assert_eq!(
        ts_result["started"]["operation"]["request"]["asset"]["interpreter"],
        "node"
    );
    assert_eq!(ts_result["delivered"]["disposition"], "created");
    assert_eq!(ts_result["event"], json!({"ready": true}));

    let py_driver = drivers.join("gw2_driver.py");
    write_python_driver(&py_driver)?;
    let mut py = Command::new(if cfg!(windows) { "python" } else { "python3" });
    py.arg(&py_driver).env(
        "PYTHONPATH",
        repo_root().join("python-libs/agent-harbor-sdk"),
    );
    let py_result = run_driver(
        &replica,
        task,
        py,
        &assets,
        &drivers.join("py.json"),
        "py",
        log,
    )
    .await?;
    assert_eq!(
        py_result["result"],
        json!({"verdict": "clean", "revision": "def"}),
        "{py_result}"
    );
    assert_eq!(
        py_result["started"]["operation"]["pinned"]["digest"],
        bytes_digest(VERIFY_PY.as_bytes()),
        "the Python SDK pins exactly the file's bytes"
    );
    assert_eq!(
        py_result["started"]["operation"]["request"]["asset"]["interpreter"],
        "python"
    );
    assert_eq!(py_result["event"], json!({"ready": true}));
    Ok(executor)
}

// --- 6. Executor crash --------------------------------------------------------

async fn executor_crash(
    fleet: &Fleet,
    executor: ExecutorReplica,
    reader: &Replica,
    task: &str,
    temp: &Path,
    log: &mut TestLog,
) -> anyhow::Result<()> {
    let exec = executor.replica.clone();
    let runs = temp.join("runs");
    fs::create_dir_all(&runs)?;
    let release = runs.join("release");
    let body = |key: &str, idempotent: bool| {
        with(
            script(key, "scripts/long.py", LONG_RUN, "python"),
            json!({
                "idempotent": idempotent,
                "input": {
                    "started": runs.join(format!("{}.started", key.replace('/', "_"))),
                    "heartbeat": runs.join(format!("{}.beat", key.replace('/', "_"))),
                    "release": release,
                }
            }),
        )
    };
    let ambiguous = started(&exec, task, body("crash/ambiguous", false)).await?;
    let retried = started(&exec, task, body("crash/idempotent", true)).await?;
    let ambiguous_id = ambiguous["id"].as_str().expect("id").to_string();
    let retried_id = retried["id"].as_str().expect("id").to_string();
    for key in ["crash_ambiguous", "crash_idempotent"] {
        wait_for_file(
            &runs.join(format!("{key}.started.1")),
            Duration::from_secs(60),
        )
        .await?;
    }
    // Both runs are mid-way. The executor's whole runtime goes.
    executor.crash();
    // Nothing settles them while the lease could still be renewed: it was
    // renewed at most a third of its length before the crash, so a read
    // straight after the crash still finds it held...
    let (held, _) = read(reader, task, &ambiguous_id).await?;
    assert_eq!(held["status"], "running", "{held}");
    for key in ["crash_ambiguous", "crash_idempotent"] {
        assert!(
            stopped_growing(&runs.join(format!("{key}.beat")), Duration::from_secs(2)).await,
            "{key}: the crash took the program with it"
        );
    }
    // ... and every replica sees the interruption once it lapses.
    tokio::time::sleep(Duration::from_secs(4)).await;
    let record = settled(reader, task, &ambiguous_id, "interrupted ambiguous").await?;
    log.record(format!("interrupted: {record}"));
    assert_eq!(record["status"], "blocked", "{record}");
    assert_eq!(record["error"]["error"], "effect_ambiguous");
    assert!(
        events_of(reader, task, &ambiguous_id)
            .await?
            .contains(&"execution_interrupted".to_string())
    );
    let record = until(
        reader,
        task,
        &retried_id,
        Duration::from_secs(30),
        "idempotent retry scheduled",
        |record| record["status"] == "pending" || record["status"] == "running",
    )
    .await?;
    log.record(format!("idempotent after crash: {record}"));
    let retried_events = events_of(reader, task, &retried_id).await?;
    assert!(
        retried_events.contains(&"execution_interrupted".to_string()),
        "{retried_events:?}"
    );
    assert!(
        retried_events.contains(&"retry_scheduled".to_string()),
        "{retried_events:?}"
    );

    // A person reconciles the ambiguous one as not performed: it runs again.
    let (status, reconciled) = lifecycle(
        reader,
        task,
        &ambiguous_id,
        "reconcile",
        Some(json!({"outcome": "notPerformed"})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{reconciled}");
    fs::write(&release, "go")?;
    // A new executor (and a second one beside it) picks the attempts up.
    let second = ExecutorReplica::start(fleet)?;
    let third = ExecutorReplica::start(fleet)?;
    for id in [&ambiguous_id, &retried_id] {
        let record = settled(reader, task, id, "attempt after crash").await?;
        log.record(format!("after crash: {record}"));
        assert_eq!(record["status"], "succeeded", "{record}");
        assert_eq!(record["attempts"], 2, "{record}");
        assert_eq!(record["result"], json!({"finishedOnAttempt": 2}));
        let sessions = sessions_of(reader, task, id).await?;
        assert_eq!(
            sessions.len(),
            2,
            "two attempts, two sessions: {sessions:?}"
        );
    }
    let (record, _) = read(reader, task, &ambiguous_id).await?;
    assert!(receipts(&record).contains(&(
        "effect_reconciled".to_string(),
        "manual:manager:not-performed".to_string()
    )));

    // Two executors over one database run each execution exactly once.
    let counter = runs.join("runs.log");
    let mut ids = Vec::new();
    for n in 0..6 {
        let created = started(
            &second.replica,
            task,
            with(
                script(
                    &format!("count/{n}"),
                    "scripts/count.py",
                    COUNTS_RUNS,
                    "python",
                ),
                json!({ "input": { "runs": counter } }),
            ),
        )
        .await?;
        ids.push(created["id"].as_str().expect("id").to_string());
    }
    for id in &ids {
        let record = settled(reader, task, id, "counted run").await?;
        assert_eq!(record["status"], "succeeded", "{record}");
    }
    let ran = fs::read_to_string(&counter)?;
    let mut lines: Vec<&str> = ran.lines().collect();
    lines.sort_unstable();
    let expected: Vec<String> = (0..6).map(|n| format!("count/{n}")).collect();
    assert_eq!(lines, expected, "each execution ran exactly once: {ran}");
    second.crash();
    third.crash();
    Ok(())
}

// ---------------------------------------------------------------------------
// Progress without polling
// ---------------------------------------------------------------------------

/// The scenario's database, read directly: what an operation's row says
/// without asking the API, whose every read would advance the operation
/// itself and so hide whether anything else did.
struct StoredView {
    db: ah_local_db::Database,
}

impl StoredView {
    async fn open(fleet: &Fleet) -> anyhow::Result<Self> {
        Ok(Self {
            db: ah_local_db::Database::open(
                &format!("sqlite:{}", fleet.temp.join("rest.sqlite").display()),
                &Default::default(),
            )
            .await?,
        })
    }

    /// The operation's record and the kinds of its event log, as stored.
    async fn record(&self, task: &str, id: &str) -> anyhow::Result<(Value, Vec<String>)> {
        let tenant = ah_local_db::TenantContext::default();
        let row = ah_local_db::TaskOperationStore::new(&self.db, &tenant)
            .get(task, id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("operation {id} is not stored"))?;
        let stored = ah_rest_server::task_operations::StoredOperation::from_row(row)
            .map_err(anyhow::Error::msg)?;
        let events = stored
            .events
            .iter()
            .filter_map(|event| serde_json::to_value(event.kind).ok())
            .filter_map(|kind| kind.as_str().map(str::to_string))
            .collect();
        Ok((serde_json::to_value(&stored.record)?, events))
    }

    /// The deadline of the dispatch claim the operation holds now.
    async fn claim_deadline(
        &self,
        task: &str,
        id: &str,
    ) -> anyhow::Result<chrono::DateTime<chrono::Utc>> {
        let tenant = ah_local_db::TenantContext::default();
        let row = ah_local_db::TaskOperationStore::new(&self.db, &tenant)
            .get(task, id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("operation {id} is not stored"))?;
        let stored = ah_rest_server::task_operations::StoredOperation::from_row(row)
            .map_err(anyhow::Error::msg)?;
        let claim = stored
            .dispatch_claim
            .ok_or_else(|| anyhow::anyhow!("operation {id} holds no dispatch claim"))?;
        Ok(chrono::DateTime::parse_from_rfc3339(&claim.deadline)?.with_timezone(&chrono::Utc))
    }

    /// Re-read the stored record until `done` holds, or fail after `timeout`.
    async fn until(
        &self,
        task: &str,
        id: &str,
        timeout: Duration,
        what: &str,
        done: impl Fn(&Value) -> bool,
    ) -> anyhow::Result<(Value, Vec<String>)> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let (record, events) = self.record(task, id).await?;
            if done(&record) {
                return Ok((record, events));
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "{what}: operation {id} never got there unread; last stored record {record}"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// The wait operation that consumed `event_id`, if one did.
    /// The stored feedback request `feedback_id` (its `answered_at` included,
    /// which the API does not show).
    async fn feedback(
        &self,
        feedback_id: &str,
    ) -> anyhow::Result<ah_local_db::FeedbackRequestRecord> {
        let tenant = ah_local_db::TenantContext::default();
        ah_local_db::FeedbackRequestStore::new(self.db.pool(), &tenant)
            .get(ah_local_db::FeedbackRequestId(feedback_id.parse()?))
            .await?
            .ok_or_else(|| anyhow::anyhow!("feedback request {feedback_id} is not stored"))
    }

    async fn consumer_of(&self, task: &str, event_id: &str) -> anyhow::Result<Option<String>> {
        let tenant = ah_local_db::TenantContext::default();
        Ok(ah_local_db::TaskWaitEventStore::new(&self.db, &tenant)
            .get(task, event_id)
            .await?
            .and_then(|event| event.consumed_by))
    }
}

/// Settled, by the stored status.
fn is_settled(record: &Value) -> bool {
    matches!(
        record["status"].as_str(),
        Some("succeeded" | "failed" | "cancelled" | "blocked" | "deferred")
    )
}

/// Operations progress with NOBODY reading them — `specs/Graph-Workflows.md`
/// §"Shared operation API", the operation progress driver every replica runs.
///
/// Every check below observes the database directly ([`StoredView`]); the
/// API is used only to start operations, deliver events and answer
/// questions — inputs, never reads of the operations under test, except the
/// one read of step 2, which is that step's point. With the driver every
/// replica runs, and otherwise no client reading:
///
/// 1. a deadline wait fires at its deadline;
/// 2. an event goes to the wait REGISTERED first, even when a client reads
///    the later wait first and the later wait asks first — and the next event
///    to the later wait. This step deliberately reads the later wait once:
///    that read must bring the earlier wait, which holds the event, forward
///    first, so the earlier wait is settled by the time the read answers;
/// 3. effects a replica left in doubt (it stopped right after sending) are
///    reconciled once the claim lapses, each as its registration allows: re-sent
///    under the idempotency key to the deduplicating receiver, looked up and
///    found performed (and not sent again), and — with neither declared —
///    blocked as an ambiguous effect;
/// 4. a human-response wait that times out withdraws its question — which
///    carried the wait's expiry — and a late answer is refused as an answer
///    to an expired request; one answered in time succeeds;
/// 5. an executor crash mid-run: the idempotent script is retried on another
///    executor and succeeds on attempt 2, the non-idempotent one is blocked as
///    an ambiguous effect.
///
/// The gated replica stops at the probe points as in the main scenario and
/// runs no driver (see [`Fleet::config`]); the executor and read-only
/// replicas drive every 500 ms.
#[test]
fn e2e_gw_operation_progress_without_polling() -> anyhow::Result<()> {
    // As in the main scenario: the n8n action's credential, set before any
    // runtime or server thread exists (each nextest test is its own process).
    std::env::set_var("GW2_N8N_TOKEN", "n8n-test-token");
    std::thread::Builder::new()
        .name("gw2-progress".to_string())
        .stack_size(64 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(Box::pin(progress_scenario()))
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("the scenario thread panicked"))?
}

async fn progress_scenario() -> anyhow::Result<()> {
    let mut log = TestLog::new("operation-progress-without-polling");
    let temp = tempfile::tempdir()?;
    let (receiver_url, receiver, _receiver_handle) = start_receiver().await?;
    let closed_port = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let config = write_config(temp.path(), &receiver_url, closed_port)?;
    let fleet = Fleet {
        temp: temp.path().to_path_buf(),
        config,
        progress: Duration::from_millis(500),
        gated_lease: DISPATCH_LEASE,
    };
    let executor = ExecutorReplica::start(&fleet)?;
    advertise(&fleet).await?;
    let (reader, _reader_handle) = start_read_only(&fleet, None).await?;
    let gate = Arc::new(AbandonGate::default());
    let (gated, _gated_handle) = start_read_only(&fleet, Some(Arc::clone(&gate))).await?;
    let workspace = temp.path().join("workspace");
    let task = create_task(&executor.replica, &workspace).await?;
    let stored = StoredView::open(&fleet).await?;
    log.record(format!("task={task} receiver={receiver_url}"));
    let id_of = |record: &Value| record["id"].as_str().expect("id").to_string();

    // --- 1. A deadline fires unread. ----------------------------------------
    let at = (chrono::Utc::now() + chrono::Duration::seconds(2)).to_rfc3339();
    let deadline = started(
        &reader,
        &task,
        wait("unread/deadline", json!({"on": "deadline", "at": at})),
    )
    .await?;
    assert_eq!(deadline["status"], "running", "{deadline}");
    let (record, _) = stored
        .until(
            &task,
            &id_of(&deadline),
            Duration::from_secs(30),
            "deadline",
            is_settled,
        )
        .await?;
    log.record(format!("deadline: {record}"));
    assert_eq!(record["status"], "succeeded", "{record}");
    assert_eq!(record["result"]["at"], at.as_str());

    // --- 2. First registered, first served. ---------------------------------
    let first = started(
        &reader,
        &task,
        wait(
            "unread/fifo-1",
            json!({"on": "event", "event": "unread.approval"}),
        ),
    )
    .await?;
    let second = started(
        &reader,
        &task,
        wait(
            "unread/fifo-2",
            json!({"on": "event", "event": "unread.approval"}),
        ),
    )
    .await?;
    let (first_id, second_id) = (id_of(&first), id_of(&second));
    let (status, _, accepted) = deliver(
        &reader,
        &task,
        "unread.approval",
        "unread-e1",
        None,
        json!({"n": 1}),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{accepted}");
    // A client reads the LATER wait at once, which makes it ask for the
    // event first (a read advances the wait it reads). The event is the
    // earlier wait's all the same — and the read, finding it held for the
    // earlier wait, brings that wait forward before answering.
    let (read_second, _) = read(&reader, &task, &second_id).await?;
    assert_eq!(read_second["status"], "running", "{read_second}");
    assert!(
        receipts(&read_second).is_empty(),
        "the later wait took nothing: {read_second}"
    );
    let (record, _) = stored.record(&task, &first_id).await?;
    assert_eq!(
        record["status"], "succeeded",
        "reading the later wait served the earlier one first: {record}"
    );
    let (record, _) = stored
        .until(
            &task,
            &first_id,
            Duration::from_secs(30),
            "first wait",
            is_settled,
        )
        .await?;
    assert_eq!(record["status"], "succeeded", "{record}");
    assert_eq!(record["result"], json!({"n": 1}));
    assert_eq!(
        stored.consumer_of(&task, "unread-e1").await?.as_deref(),
        Some(first_id.as_str())
    );
    let (record, _) = stored.record(&task, &second_id).await?;
    assert_eq!(record["status"], "running", "{record}");
    deliver(
        &reader,
        &task,
        "unread.approval",
        "unread-e2",
        None,
        json!({"n": 2}),
    )
    .await?;
    let (record, _) = stored
        .until(
            &task,
            &second_id,
            Duration::from_secs(30),
            "second wait",
            is_settled,
        )
        .await?;
    log.record(format!("fifo: {record}"));
    assert_eq!(record["status"], "succeeded", "{record}");
    assert_eq!(record["result"], json!({"n": 2}));

    // --- 3. Effects left in doubt, reconciled unread. -----------------------
    let notify_id = operation_id(&task, &OperationScope::default(), "unread/notify");
    let ledger_id = operation_id(&task, &OperationScope::default(), "unread/ledger");
    let ifttt_id = operation_id(&task, &OperationScope::default(), "unread/ifttt");
    for (id, key, action) in [
        (&notify_id, "unread/notify", "n8n-notify"),
        (&ledger_id, "unread/ledger", "n8n-ledger"),
        (&ifttt_id, "unread/ifttt", "ifttt-maker"),
    ] {
        gate.arm(id, DispatchPoint::EffectPerformed);
        let (status, body) = start(
            &gated,
            &task,
            integration(key, action, json!({"case": key})),
        )
        .await?;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{key}: {body}");
        assert!(
            gate.was_reached(id, DispatchPoint::EffectPerformed),
            "{key}"
        );
    }
    assert_eq!(receiver.requests_keyed(&notify_id).len(), 1);
    assert_eq!(receiver.requests_keyed(&ledger_id).len(), 1);
    assert_eq!(receiver.requests_to("/ifttt/trigger/gw2_done").len(), 1);
    // Idempotent receiver: re-sent under the same key, deduplicated.
    let (record, events) = stored
        .until(
            &task,
            &notify_id,
            Duration::from_secs(60),
            "idempotent re-send",
            is_settled,
        )
        .await?;
    log.record(format!("notify: {record} {events:?}"));
    assert_eq!(record["status"], "succeeded", "{record}");
    assert!(
        receipts(&record).contains(&(
            "effect_reconciled".to_string(),
            "idempotency-key".to_string()
        )),
        "{record}"
    );
    let notified = receiver.requests_keyed(&notify_id);
    assert_eq!(
        notified.len(),
        2,
        "sent, then re-sent once under the same key: {notified:?}"
    );
    assert_eq!(
        receiver.effects.lock().expect("receiver lock").get(&notify_id).cloned(),
        Some(record["result"]["body"].clone()),
        "the receiver performed the effect once and answered the re-send with it"
    );
    // Lookup: found performed, not sent again.
    let (record, _) = stored
        .until(
            &task,
            &ledger_id,
            Duration::from_secs(60),
            "lookup",
            is_settled,
        )
        .await?;
    log.record(format!("ledger: {record}"));
    assert_eq!(record["status"], "succeeded", "{record}");
    assert!(
        receipts(&record).contains(&("effect_reconciled".to_string(), "lookup".to_string())),
        "{record}"
    );
    assert_eq!(
        receiver.requests_to("/n8n/webhook/ledger").len(),
        1,
        "a performed effect is never sent twice"
    );
    assert!(!receiver.requests_to(&format!("/n8n/status/{ledger_id}")).is_empty());
    // Neither declared: blocked for a person to reconcile, never re-sent.
    let (record, events) = stored
        .until(
            &task,
            &ifttt_id,
            Duration::from_secs(60),
            "ambiguous",
            is_settled,
        )
        .await?;
    log.record(format!("ifttt: {record} {events:?}"));
    assert_eq!(record["status"], "blocked", "{record}");
    assert_eq!(record["error"]["error"], "effect_ambiguous", "{record}");
    assert_eq!(receiver.requests_to("/ifttt/trigger/gw2_done").len(), 1);

    // --- 4. A question that times out is withdrawn, unread. -----------------
    let timed = started(
        &reader,
        &task,
        with(
            wait(
                "unread/human-timeout",
                json!({"on": "humanResponse", "question": "Approve the hotfix?"}),
            ),
            json!({"timeoutSeconds": 3}),
        ),
    )
    .await?;
    let timed_id = id_of(&timed);
    assert_eq!(timed["status"], "running", "{timed}");
    let requests = feedback_requests(&reader, &task).await?;
    let raised = feedback_of(&requests, &timed_id);
    assert_eq!(raised.len(), 1, "{requests:?}");
    let timed_feedback = raised[0]["id"].as_str().expect("feedback id").to_string();
    // The question carries the wait's expiry: the person sees how long it is
    // open.
    let expires = raised[0]["expiresAt"]
        .as_str()
        .unwrap_or_else(|| panic!("the question carries the wait's expiry: {:?}", raised[0]));
    let expires = chrono::DateTime::parse_from_rfc3339(expires)?.with_timezone(&chrono::Utc);
    let created = chrono::DateTime::parse_from_rfc3339(timed["createdAt"].as_str().expect("at"))?
        .with_timezone(&chrono::Utc);
    // Written at millisecond precision, rounded down: the question closes no
    // later than the wait gives up.
    let open_for = (expires - created).num_milliseconds();
    assert!(
        (2_999..=3_000).contains(&open_for),
        "{open_for} ms: {:?}",
        raised[0]
    );
    assert_eq!(raised[0]["timeout"], "3s", "{:?}", raised[0]);
    let (record, events) = stored
        .until(
            &task,
            &timed_id,
            Duration::from_secs(30),
            "human timeout",
            is_settled,
        )
        .await?;
    log.record(format!("human timeout: {record} {events:?}"));
    assert_eq!(record["status"], "failed", "{record}");
    assert_eq!(record["error"]["error"], "wait_timed_out", "{record}");
    assert!(
        events.contains(&"feedback_withdrawn".to_string()),
        "{events:?}"
    );
    let requests = feedback_requests(&reader, &task).await?;
    let raised = feedback_of(&requests, &timed_id);
    assert_eq!(raised[0]["status"], "withdrawn", "{:?}", raised[0]);
    // The late answer is refused, and changes nothing.
    let late = Client::new()
        .post(reader.api_url(&format!("/tasks/{task}/feedback/{timed_feedback}/respond")))
        .json(&json!({"response": {"text": "approve"}}))
        .send()
        .await?;
    let late_status = late.status();
    let late_body = late.text().await?;
    log.record(format!("late answer: {late_status} {late_body}"));
    assert_eq!(late_status, StatusCode::CONFLICT, "{late_body}");
    let (record, _) = stored.record(&task, &timed_id).await?;
    assert_eq!(record["error"]["error"], "wait_timed_out", "{record}");
    // One answered in time succeeds, unread.
    let answered = started(
        &reader,
        &task,
        with(
            wait(
                "unread/human-answered",
                json!({"on": "humanResponse", "question": "Tag the release?"}),
            ),
            json!({"timeoutSeconds": 120}),
        ),
    )
    .await?;
    let answered_id = id_of(&answered);
    let requests = feedback_requests(&reader, &task).await?;
    let answered_feedback = feedback_of(&requests, &answered_id)[0]["id"]
        .as_str()
        .expect("feedback id")
        .to_string();
    let responded = Client::new()
        .post(reader.api_url(&format!(
            "/tasks/{task}/feedback/{answered_feedback}/respond"
        )))
        .json(&json!({"response": {"text": "tag it"}}))
        .send()
        .await?;
    assert!(
        responded.status().is_success(),
        "{}",
        responded.text().await?
    );
    let (record, _) = stored
        .until(
            &task,
            &answered_id,
            Duration::from_secs(30),
            "human answer",
            is_settled,
        )
        .await?;
    assert_eq!(record["status"], "succeeded", "{record}");
    assert_eq!(record["result"], json!({"text": "tag it"}));

    // --- 5. An executor crash, recovered unread. ----------------------------
    let runs = temp.path().join("runs");
    fs::create_dir_all(&runs)?;
    let release = runs.join("release");
    let body = |key: &str, idempotent: bool| {
        with(
            script(key, "scripts/long.py", LONG_RUN, "python"),
            json!({
                "idempotent": idempotent,
                "input": {
                    "started": runs.join(format!("{}.started", key.replace('/', "_"))),
                    "heartbeat": runs.join(format!("{}.beat", key.replace('/', "_"))),
                    "release": release,
                }
            }),
        )
    };
    let exec = executor.replica.clone();
    let ambiguous_id = id_of(&started(&exec, &task, body("unread/crash-ambiguous", false)).await?);
    let retried_id = id_of(&started(&exec, &task, body("unread/crash-idempotent", true)).await?);
    for key in ["unread_crash-ambiguous", "unread_crash-idempotent"] {
        wait_for_file(
            &runs.join(format!("{key}.started.1")),
            Duration::from_secs(60),
        )
        .await?;
    }
    executor.crash();
    fs::write(&release, "go")?;
    let replacement = ExecutorReplica::start(&fleet)?;
    let (record, events) = stored
        .until(
            &task,
            &ambiguous_id,
            Duration::from_secs(60),
            "interrupted ambiguous",
            is_settled,
        )
        .await?;
    log.record(format!("crash ambiguous: {record} {events:?}"));
    assert_eq!(record["status"], "blocked", "{record}");
    assert_eq!(record["error"]["error"], "effect_ambiguous", "{record}");
    assert!(
        events.contains(&"execution_interrupted".to_string()),
        "{events:?}"
    );
    let (record, events) = stored
        .until(
            &task,
            &retried_id,
            Duration::from_secs(90),
            "idempotent retry",
            is_settled,
        )
        .await?;
    log.record(format!("crash idempotent: {record} {events:?}"));
    assert_eq!(record["status"], "succeeded", "{record}");
    assert_eq!(record["attempts"], 2, "{record}");
    assert_eq!(record["result"], json!({"finishedOnAttempt": 2}));
    assert!(
        events.contains(&"execution_interrupted".to_string())
            && events.contains(&"retry_scheduled".to_string()),
        "{events:?}"
    );
    replacement.crash();
    Ok(())
}

// ---------------------------------------------------------------------------
// The progress driver racing client reads during recovery
// ---------------------------------------------------------------------------

/// What one hammering request saw of one operation.
#[derive(Debug, Clone)]
struct Seen {
    operation: String,
    /// `read` or `wait`, and the replica's address.
    via: String,
    status: StatusCode,
    record: Value,
}

/// Clients reading (`GET /operations/{id}`) and holding (`GET .../wait`) the
/// same operations over and over, on several replicas at once, until
/// stopped — racing each other and every replica's progress driver.
struct Hammer {
    stop: Arc<std::sync::atomic::AtomicBool>,
    handles: Vec<JoinHandle<anyhow::Result<Vec<Seen>>>>,
}

impl Hammer {
    fn start(replicas: &[&Replica], task: &str, operations: &[String]) -> Self {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut handles = Vec::new();
        for replica in replicas {
            for waits in [false, true] {
                let (replica, task, operations, stop) = (
                    (*replica).clone(),
                    task.to_string(),
                    operations.to_vec(),
                    Arc::clone(&stop),
                );
                handles.push(tokio::spawn(async move {
                    let token = replica.manager(&task);
                    let mut seen = Vec::new();
                    while !stop.load(Ordering::SeqCst) {
                        for operation in &operations {
                            let path = if waits {
                                format!("/tasks/{task}/operations/{operation}/wait?timeoutMs=300")
                            } else {
                                format!("/tasks/{task}/operations/{operation}")
                            };
                            let (status, _, record) =
                                call(&replica, reqwest::Method::GET, &path, &token, None, None)
                                    .await?;
                            seen.push(Seen {
                                operation: operation.clone(),
                                via: format!(
                                    "{} {}",
                                    if waits { "wait" } else { "read" },
                                    replica.base_url
                                ),
                                status,
                                record,
                            });
                        }
                    }
                    anyhow::Ok(seen)
                }));
            }
        }
        Self { stop, handles }
    }

    /// Stop hammering and return everything every client saw.
    async fn stop(self) -> anyhow::Result<Vec<Seen>> {
        self.stop.store(true, Ordering::SeqCst);
        let mut seen = Vec::new();
        for handle in self.handles {
            seen.extend(handle.await??);
        }
        Ok(seen)
    }
}

/// Every hammering request was answered `200`, and every client saw ONE
/// outcome per operation: once a client saw it settled, it never saw it
/// unsettled again, and every settled answer anyone got — on any replica,
/// read or wait — agrees with the stored outcome on status, error code,
/// result and attempts.
fn assert_one_outcome(seen: &[Seen], operation: &str, stored: &Value) -> anyhow::Result<usize> {
    let outcome = |record: &Value| {
        json!({
            "status": record["status"],
            "error": record["error"]["error"],
            "result": record["result"],
            "attempts": record["attempts"],
        })
    };
    let expected = outcome(stored);
    let mut answered = 0;
    let mut settled_by_client: HashMap<String, bool> = HashMap::new();
    for seen in seen.iter().filter(|seen| seen.operation == operation) {
        anyhow::ensure!(
            seen.status == StatusCode::OK,
            "{} of {operation} answered {}: {}",
            seen.via,
            seen.status,
            seen.record
        );
        answered += 1;
        let was_settled = settled_by_client.entry(seen.via.clone()).or_insert(false);
        if is_settled(&seen.record) {
            *was_settled = true;
            anyhow::ensure!(
                outcome(&seen.record) == expected,
                "{} saw {operation} settle as {} but it is stored as {expected}",
                seen.via,
                outcome(&seen.record)
            );
        } else {
            anyhow::ensure!(
                !*was_settled,
                "{} saw {operation} unsettled again after it had settled: {}",
                seen.via,
                seen.record
            );
        }
    }
    anyhow::ensure!(answered > 0, "nobody read {operation} during the race");
    Ok(answered)
}

fn count(items: &[String], kind: &str) -> usize {
    items.iter().filter(|item| item.as_str() == kind).count()
}

/// The progress driver RACING client reads during recovery —
/// `specs/Graph-Workflows.md` §"Shared operation API": passes and requests
/// make the same compare-and-swaps and leased claims, so they converge and
/// never act twice.
///
/// Every replica drives every 100 ms, and throughout each recovery clients on
/// two replicas read and `GET /wait` the operation being recovered without
/// pause ([`Hammer`]). Each recovery must happen exactly once, and every
/// answer any client got must agree with the one stored outcome
/// ([`assert_one_outcome`]):
///
/// 1. a lapsed integration effect (its replica stopped right after sending)
///    is taken over and re-sent exactly once, under its idempotency key;
/// 2. a consumed-but-unrecorded event is recorded, and no second event is
///    consumed;
/// 3. an idempotent execution interrupted by an executor crash is retried
///    exactly once, on the replacement executor;
/// 4. human-response waits whose timeouts race a person's answer — answers
///    sent before, at and after each wait's expiry — each settle one way: the
///    answer accepted and the wait succeeded with it, or the answer refused
///    and the wait timed out with its question withdrawn. A control wait whose
///    expiry is minutes away is answered under the same reads and must be
///    accepted; the answer sent after its expiry must be refused.
///
/// The doubles are those of the main scenario (see the module docs).
#[test]
fn e2e_gw_progress_driver_races_reads_during_recovery() -> anyhow::Result<()> {
    // As in the main scenario: the n8n action's credential, set before any
    // runtime or server thread exists (each nextest test is its own process).
    std::env::set_var("GW2_N8N_TOKEN", "n8n-test-token");
    std::thread::Builder::new()
        .name("gw2-race".to_string())
        .stack_size(64 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(Box::pin(race_scenario()))
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("the scenario thread panicked"))?
}

async fn race_scenario() -> anyhow::Result<()> {
    let mut log = TestLog::new("progress-driver-races-reads");
    // Every replica runs in this process: their tracing goes to a log file of
    // this test's own, named in the test log, so a lost race can be read
    // after the fact.
    let trace_path = log.path.with_extension("server.log");
    let trace_file = File::create(&trace_path)?;
    let _ = tracing_subscriber::fmt()
        .with_writer(Mutex::new(trace_file))
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .try_init();
    log.record(format!("server log: {}", trace_path.display()));
    let temp = tempfile::tempdir()?;
    let (receiver_url, receiver, _receiver_handle) = start_receiver().await?;
    let closed_port = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let config = write_config(temp.path(), &receiver_url, closed_port)?;
    let fleet = Fleet {
        temp: temp.path().to_path_buf(),
        config,
        progress: Duration::from_millis(100),
        gated_lease: DISPATCH_LEASE,
    };
    let executor = ExecutorReplica::start(&fleet)?;
    advertise(&fleet).await?;
    let (reader, _reader_handle) = start_read_only(&fleet, None).await?;
    let (reader2, _reader2_handle) = start_read_only(&fleet, None).await?;
    let gate = Arc::new(AbandonGate::default());
    let (gated, _gated_handle) = start_read_only(&fleet, Some(Arc::clone(&gate))).await?;
    let workspace = temp.path().join("workspace");
    let task = create_task(&executor.replica, &workspace).await?;
    let stored = StoredView::open(&fleet).await?;
    log.record(format!("task={task} receiver={receiver_url}"));
    let id_of = |record: &Value| record["id"].as_str().expect("id").to_string();
    let readers = [&reader, &reader2];

    // --- 1. A lapsed integration effect, taken over under reads. ------------
    let notify_id = operation_id(&task, &OperationScope::default(), "race/notify");
    gate.arm(&notify_id, DispatchPoint::EffectPerformed);
    let (status, body) = start(
        &gated,
        &task,
        integration("race/notify", "n8n-notify", json!({"case": "race"})),
    )
    .await?;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(gate.was_reached(&notify_id, DispatchPoint::EffectPerformed));
    assert_eq!(receiver.requests_keyed(&notify_id).len(), 1);
    let hammer = Hammer::start(&readers, &task, std::slice::from_ref(&notify_id));
    let settled_effect = stored
        .until(
            &task,
            &notify_id,
            Duration::from_secs(60),
            "raced takeover",
            is_settled,
        )
        .await;
    // Keep racing a little past the settlement: late readers must see it too.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let seen = hammer.stop().await?;
    let (record, events) = settled_effect?;
    log.record(format!(
        "notify: {record} {events:?} sent={}",
        receiver.requests_keyed(&notify_id).len()
    ));
    assert_eq!(record["status"], "succeeded", "{record}");
    let answered = assert_one_outcome(&seen, &notify_id, &record)?;
    log.record(format!("notify answered {answered} raced requests"));
    assert_eq!(
        receiver.requests_keyed(&notify_id).len(),
        2,
        "sent, then re-sent exactly once by whichever pass or request took the lapsed claim"
    );
    let reconciled =
        receipts(&record).iter().filter(|(kind, _)| kind == "effect_reconciled").count();
    assert_eq!(reconciled, 1, "one takeover recorded: {record}");

    // --- 2. A consumed-but-unrecorded event, recorded under reads. ----------
    for (event_id, tag) in [("race-release-1", "v1"), ("race-release-2", "v2")] {
        let (status, _, accepted) = deliver(
            &reader,
            &task,
            "race.release",
            event_id,
            None,
            json!({"tag": tag}),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{accepted}");
    }
    let consumed_id = operation_id(&task, &OperationScope::default(), "race/consumed");
    gate.arm(&consumed_id, DispatchPoint::EventConsumed);
    let (status, body) = start(
        &gated,
        &task,
        wait(
            "race/consumed",
            json!({"on": "event", "event": "race.release"}),
        ),
    )
    .await?;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(gate.was_reached(&consumed_id, DispatchPoint::EventConsumed));
    let hammer = Hammer::start(&readers, &task, std::slice::from_ref(&consumed_id));
    let settled_wait = stored
        .until(
            &task,
            &consumed_id,
            Duration::from_secs(30),
            "raced consumption",
            is_settled,
        )
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let seen = hammer.stop().await?;
    let (record, events) = settled_wait?;
    log.record(format!("consumed: {record} {events:?}"));
    assert_eq!(record["status"], "succeeded", "{record}");
    assert_eq!(record["result"], json!({"tag": "v1"}));
    assert_one_outcome(&seen, &consumed_id, &record)?;
    assert_eq!(
        receipts(&record),
        vec![("event_consumed".to_string(), "race-release-1".to_string())],
        "one consumption recorded"
    );
    assert_eq!(
        stored.consumer_of(&task, "race-release-1").await?.as_deref(),
        Some(consumed_id.as_str())
    );
    assert_eq!(
        stored.consumer_of(&task, "race-release-2").await?,
        None,
        "recovery consumed no second event"
    );

    // --- 3. An interrupted execution, retried under reads. ------------------
    let runs = temp.path().join("runs");
    fs::create_dir_all(&runs)?;
    let release = runs.join("release");
    let retried_id = id_of(
        &started(
            &executor.replica,
            &task,
            with(
                script("race/crash", "scripts/long.py", LONG_RUN, "python"),
                json!({
                    "idempotent": true,
                    "input": {
                        "started": runs.join("race.started"),
                        "heartbeat": runs.join("race.beat"),
                        "release": release,
                        "runs": runs.join("race.runs"),
                    }
                }),
            ),
        )
        .await?,
    );
    wait_for_file(&runs.join("race.started.1"), Duration::from_secs(60)).await?;
    let hammer = Hammer::start(&readers, &task, std::slice::from_ref(&retried_id));
    executor.crash();
    fs::write(&release, "go")?;
    let replacement = ExecutorReplica::start(&fleet)?;
    let settled_run = stored
        .until(
            &task,
            &retried_id,
            Duration::from_secs(90),
            "raced retry",
            is_settled,
        )
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let seen = hammer.stop().await?;
    let (record, events) = settled_run?;
    log.record(format!("retried: {record} {events:?}"));
    assert_eq!(record["status"], "succeeded", "{record}");
    assert_eq!(record["attempts"], 2, "{record}");
    assert_eq!(record["result"], json!({"finishedOnAttempt": 2}));
    assert_one_outcome(&seen, &retried_id, &record)?;
    assert_eq!(count(&events, "execution_interrupted"), 1, "{events:?}");
    assert_eq!(count(&events, "retry_scheduled"), 1, "{events:?}");
    // Every run the program started, in order: the interrupted attempt once
    // and exactly one retry — a second run of either attempt (two executors
    // both starting it, or a takeover re-running it) would repeat a line.
    let race_runs = fs::read_to_string(runs.join("race.runs"))?;
    assert_eq!(
        race_runs.lines().collect::<Vec<_>>(),
        vec!["1", "2"],
        "the interrupted run, then exactly one retry run"
    );

    // --- 4. Human-response timeouts racing answers, under reads. ------------
    // Asks 1-4 time out after 2 s, and each answer is sent at an offset from
    // its question's own expiry, so some land before it, one at it and one
    // after it; under load any of the first three may land either side, and
    // whichever way it lands its outcome must be consistent. Ask 0 is the
    // control whose outcome is certain: its question expires in ten minutes —
    // a margin no setup or load can consume — and it is answered at once,
    // under the same reads, so it must be accepted.
    const CONTROL_TIMEOUT_SECONDS: i64 = 600;
    let plan: [(i64, i64); 5] = [
        (CONTROL_TIMEOUT_SECONDS, -CONTROL_TIMEOUT_SECONDS * 1000),
        (2, -300),
        (2, -40),
        (2, 0),
        (2, 150),
    ];
    let offsets_ms: Vec<i64> = plan.iter().map(|(_, offset)| *offset).collect();
    let mut asks = Vec::new();
    for (n, (timeout_seconds, offset)) in plan.iter().enumerate() {
        let asked = started(
            &reader,
            &task,
            with(
                wait(
                    &format!("race/ask-{n}"),
                    json!({"on": "humanResponse", "question": format!("Approve change {n}?")}),
                ),
                json!({"timeoutSeconds": timeout_seconds}),
            ),
        )
        .await?;
        assert_eq!(asked["status"], "running", "{asked}");
        asks.push((id_of(&asked), *offset));
    }
    let ask_ids: Vec<String> = asks.iter().map(|(id, _)| id.clone()).collect();
    let requests = feedback_requests(&reader, &task).await?;
    let mut questions = Vec::new();
    for (id, offset) in &asks {
        let raised = feedback_of(&requests, id);
        assert_eq!(raised.len(), 1, "{requests:?}");
        let feedback = raised[0]["id"].as_str().expect("feedback id").to_string();
        let expires = raised[0]["expiresAt"].as_str().expect("the question expires");
        let expires = chrono::DateTime::parse_from_rfc3339(expires)?.with_timezone(&chrono::Utc);
        questions.push((
            id.clone(),
            feedback,
            expires + chrono::Duration::milliseconds(*offset),
        ));
    }
    let hammer = Hammer::start(&readers, &task, &ask_ids);
    let answers = questions.iter().enumerate().map(|(n, (_, feedback, at))| {
        let url = reader.api_url(&format!("/tasks/{task}/feedback/{feedback}/respond"));
        let at = *at;
        async move {
            let delay = (at - chrono::Utc::now()).to_std().unwrap_or_default();
            tokio::time::sleep(delay).await;
            let response = Client::new()
                .post(url)
                .json(&json!({"response": {"text": format!("approve {n}")}}))
                .send()
                .await?;
            let status = response.status();
            let body = response.text().await?;
            anyhow::Ok((status, body))
        }
    });
    let answers = futures::future::try_join_all(answers).await?;
    let mut outcomes = Vec::new();
    for (id, _, _) in &questions {
        outcomes.push(
            stored
                .until(
                    &task,
                    id,
                    Duration::from_secs(30),
                    "raced timeout",
                    is_settled,
                )
                .await,
        );
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let seen = hammer.stop().await?;
    let requests = feedback_requests(&reader, &task).await?;
    let mut accepted = 0;
    for (n, ((id, feedback, _), outcome)) in questions.iter().zip(outcomes).enumerate() {
        let (record, events) = outcome?;
        let (answer_status, answer_body) = &answers[n];
        let question = feedback_of(&requests, id);
        log.record(format!(
            "ask {n} (offset {} ms): answer={answer_status} {answer_body} record={record} \
             events={events:?} question={:?}",
            offsets_ms[n], question
        ));
        assert_eq!(question.len(), 1, "one question per wait: {question:?}");
        assert_eq!(question[0]["id"].as_str(), Some(feedback.as_str()));
        assert_one_outcome(&seen, id, &record)?;
        if answer_status.is_success() {
            accepted += 1;
            assert_eq!(record["status"], "succeeded", "ask {n}: {record}");
            assert_eq!(
                record["result"],
                json!({"text": format!("approve {n}")}),
                "ask {n}"
            );
            assert_eq!(question[0]["status"], "answered", "ask {n}");
            assert_eq!(
                count(&events, "feedback_withdrawn"),
                0,
                "ask {n}: {events:?}"
            );
        } else {
            assert_eq!(
                *answer_status,
                StatusCode::CONFLICT,
                "ask {n}: {answer_body}"
            );
            assert_eq!(record["status"], "failed", "ask {n}: {record}");
            assert_eq!(
                record["error"]["error"], "wait_timed_out",
                "ask {n}: {record}"
            );
            assert_eq!(question[0]["status"], "withdrawn", "ask {n}");
            assert_eq!(
                count(&events, "feedback_withdrawn"),
                1,
                "ask {n}: {events:?}"
            );
        }
    }
    // The control, answered minutes before its expiry, is accepted, and the
    // answer sent after its question expired is refused: both outcomes were
    // exercised.
    assert!(answers[0].0.is_success(), "{:?}", answers[0]);
    assert_eq!(answers[4].0, StatusCode::CONFLICT, "{:?}", answers[4]);
    log.record(format!(
        "accepted {accepted} of {} raced answers",
        answers.len()
    ));
    replacement.crash();
    Ok(())
}

// ---------------------------------------------------------------------------
// Deterministic windows: a held-back event, and an answer racing its request
// ---------------------------------------------------------------------------

/// Runs `scenario` on a multi-threaded runtime of its own, as the scenarios
/// above do.
fn run_scenario<F>(name: &str, scenario: F) -> anyhow::Result<()>
where
    F: std::future::Future<Output = anyhow::Result<()>> + Send + 'static,
{
    std::thread::Builder::new()
        .name(name.to_string())
        .stack_size(64 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(Box::pin(scenario))
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("the scenario thread panicked"))?
}

/// A fleet whose replicas never drive (one pass an hour, the first at boot
/// before anything exists): every step below is taken by the request under
/// test, never by a background pass that might take it first.
fn undriven_fleet(temp: &Path) -> anyhow::Result<Fleet> {
    let closed_port = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    // No integration is performed here; the receiver address is never dialled.
    let config = write_config(
        temp,
        &format!("http://127.0.0.1:{closed_port}"),
        closed_port,
    )?;
    Ok(Fleet {
        temp: temp.to_path_buf(),
        config,
        progress: Duration::from_secs(3600),
        gated_lease: DISPATCH_LEASE,
    })
}

/// `specs/Graph-Workflows.md` §"Shared operation API": an event goes to the
/// earliest-registered wait that can take it, and a READ of a later wait
/// whose event is held for an earlier one brings that earlier wait forward
/// first (`OperationContext::serve_holders`).
///
/// With the progress driver off and delivery advancing nothing, only the read
/// of the later wait can serve the earlier one — so this proves the read path
/// itself, where the no-polling scenario's driver could have settled the
/// earlier wait first. It proves it in both windows: the event still
/// unclaimed, and the event claimed by the earlier wait on another replica
/// that stopped before recording it (`TaskWaitEventStore::unrecorded_consumer`;
/// the server's test-support `OperationDispatchProbe` abandons that read
/// exactly between the two writes, which no sleep could place).
#[test]
fn a_read_of_the_later_wait_serves_the_earlier_holder_with_the_driver_off() -> anyhow::Result<()> {
    run_scenario("gw2-serve-holders", async {
        let mut log = TestLog::new("read-serves-earlier-holder");
        let temp = tempfile::tempdir()?;
        let fleet = undriven_fleet(temp.path())?;
        let executor = ExecutorReplica::start(&fleet)?;
        let (reader, _reader_handle) = start_read_only(&fleet, None).await?;
        let task = create_task(&executor.replica, &temp.path().join("workspace")).await?;
        let stored = StoredView::open(&fleet).await?;
        let id_of = |record: &Value| record["id"].as_str().expect("id").to_string();
        let event_wait = |key: &str| wait(key, json!({"on": "event", "event": "held.approval"}));

        let first = id_of(&started(&reader, &task, event_wait("held/first")).await?);
        let second = id_of(&started(&reader, &task, event_wait("held/second")).await?);
        let (status, _, accepted) = deliver(
            &reader,
            &task,
            "held.approval",
            "held-e1",
            None,
            json!({"n": 1}),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{accepted}");

        // Delivered and buffered, and nothing has taken it: delivery advances
        // no wait, and no driver runs.
        let (before, _) = stored.record(&task, &first).await?;
        log.record(format!("before the read: first={before}"));
        assert_eq!(before["status"], "running", "{before}");
        assert_eq!(stored.consumer_of(&task, "held-e1").await?, None);

        // Read the LATER wait. The event is the earlier wait's; the read
        // finds it held and serves that wait before answering.
        let (read_second, _) = read(&reader, &task, &second).await?;
        log.record(format!("read of the later wait: {read_second}"));
        assert_eq!(read_second["status"], "running", "{read_second}");
        assert!(
            receipts(&read_second).is_empty(),
            "the later wait took nothing"
        );
        let (served, events) = stored.record(&task, &first).await?;
        log.record(format!("after the read: first={served} {events:?}"));
        assert_eq!(
            served["status"], "succeeded",
            "the read served the earlier wait: {served}"
        );
        assert_eq!(served["result"], json!({"n": 1}));
        assert_eq!(
            stored.consumer_of(&task, "held-e1").await?.as_deref(),
            Some(first.as_str()),
            "the earlier wait consumed the event"
        );
        let (later, _) = stored.record(&task, &second).await?;
        assert_eq!(later["status"], "running", "{later}");

        // The same window one write later: the earlier wait has CLAIMED its
        // event but not recorded it — a replica consumed it and stopped
        // right there (the gate abandons its read at that point). Nothing
        // holds the event back any more, but the earlier wait's record does
        // not show it; reading the later wait brings it forward all the
        // same, by reading back its own claim.
        let gate = Arc::new(AbandonGate::default());
        let (gated, _gated_handle) = start_read_only(&fleet, Some(Arc::clone(&gate))).await?;
        let claimed_wait =
            |key: &str| wait(key, json!({"on": "event", "event": "claimed.approval"}));
        let third = id_of(&started(&reader, &task, claimed_wait("claimed/first")).await?);
        let fourth = id_of(&started(&reader, &task, claimed_wait("claimed/second")).await?);
        let (status, _, accepted) = deliver(
            &reader,
            &task,
            "claimed.approval",
            "claimed-e1",
            None,
            json!({"n": 3}),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{accepted}");
        gate.arm(&third, DispatchPoint::EventConsumed);
        let abandoned = read(&gated, &task, &third).await;
        log.record(format!("the gated read of the earlier wait: {abandoned:?}"));
        assert!(abandoned.is_err(), "the gated read stops after the claim");
        assert!(gate.was_reached(&third, DispatchPoint::EventConsumed));
        assert_eq!(
            stored.consumer_of(&task, "claimed-e1").await?.as_deref(),
            Some(third.as_str()),
            "the earlier wait claimed the event"
        );
        let (unrecorded, _) = stored.record(&task, &third).await?;
        assert_eq!(unrecorded["status"], "running", "{unrecorded}");
        assert!(receipts(&unrecorded).is_empty(), "{unrecorded}");

        let (read_fourth, _) = read(&reader, &task, &fourth).await?;
        log.record(format!("read of the later wait: {read_fourth}"));
        assert_eq!(read_fourth["status"], "running", "{read_fourth}");
        assert!(
            receipts(&read_fourth).is_empty(),
            "the later wait took nothing"
        );
        let (recorded, events) = stored.record(&task, &third).await?;
        log.record(format!("after the read: earlier={recorded} {events:?}"));
        assert_eq!(
            recorded["status"], "succeeded",
            "the read recorded the earlier wait's claim: {recorded}"
        );
        assert_eq!(recorded["result"], json!({"n": 3}));
        assert_eq!(
            receipts(&recorded),
            vec![("event_consumed".to_string(), "claimed-e1".to_string())],
            "one consumption, the claimed one"
        );
        executor.crash();
        Ok(())
    })
}

/// Holds each armed answer at the respond handler's window — its checks
/// passed, the store's write not made — until the test releases it.
#[derive(Debug, Default)]
struct HeldAnswers {
    armed: Mutex<HashMap<String, Arc<HeldAnswer>>>,
}

#[derive(Debug, Default)]
struct HeldAnswer {
    reached: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl HeldAnswers {
    fn arm(&self, feedback_id: &str) -> Arc<HeldAnswer> {
        let held = Arc::new(HeldAnswer::default());
        self.armed
            .lock()
            .expect("held answers")
            .insert(feedback_id.to_string(), Arc::clone(&held));
        held
    }
}

#[async_trait::async_trait]
impl FeedbackRespondProbe for HeldAnswers {
    async fn checked(&self, feedback_id: &str) {
        // Disarmed on first use: only the first answer to an armed request
        // is held, so a second, concurrent answer goes straight through.
        let held = self.armed.lock().expect("held answers").remove(feedback_id);
        if let Some(held) = held {
            held.reached.notify_one();
            held.release.notified().await;
        }
    }
}

/// `specs/Graph-Workflows.md` §"Shared operation API" (human-response
/// waits) and `specs/REST-Service/API.md`: an answer to a request that stops
/// being answerable between the handler's checks and the store's write — it
/// expires, it is withdrawn, or someone else answers it — is decided by the
/// feedback store's own write: `409`, or `200` for the identical answer
/// already recorded. Never a `500`.
///
/// A test-support `FeedbackRespondProbe` holds each answer exactly in that
/// window while the request changes; the replicas never drive, so nothing but
/// the test moves the request.
#[test]
fn a_late_answer_racing_its_requests_expiry_or_withdrawal_is_a_conflict() -> anyhow::Result<()> {
    run_scenario("gw2-answer-race", async {
        let mut log = TestLog::new("answer-races-expiry");
        let temp = tempfile::tempdir()?;
        let fleet = undriven_fleet(temp.path())?;
        let executor = ExecutorReplica::start(&fleet)?;
        let held = Arc::new(HeldAnswers::default());
        let (reader, _reader_handle) = start_read_only_with(ServerConfig {
            feedback_respond_probe: Some(Arc::clone(&held) as Arc<dyn FeedbackRespondProbe>),
            ..fleet.config(None)
        })
        .await?;
        let task = create_task(&executor.replica, &temp.path().join("workspace")).await?;
        let stored = StoredView::open(&fleet).await?;
        let id_of = |record: &Value| record["id"].as_str().expect("id").to_string();

        // One human-response wait per race; its question is the request.
        let mut questions = HashMap::new();
        // The expiring one is asked last and given a margin no setup or load
        // can consume: its answer must pass the handler's checks BEFORE the
        // expiry to reach the probe, which then holds it past the expiry.
        for (key, timeout) in [
            ("answer/withdrawn", None),
            ("answer/replayed", None),
            ("answer/overtaken", None),
            ("answer/expires", Some(15)),
        ] {
            let mut body = wait(
                key,
                json!({"on": "humanResponse", "question": format!("Approve {key}?")}),
            );
            if let Some(timeout) = timeout {
                body = with(body, json!({"timeoutSeconds": timeout}));
            }
            let asked = started(&reader, &task, body).await?;
            assert_eq!(asked["status"], "running", "{asked}");
            let requests = feedback_requests(&reader, &task).await?;
            let raised = feedback_of(&requests, &id_of(&asked));
            assert_eq!(raised.len(), 1, "{requests:?}");
            questions.insert(key, (id_of(&asked), raised[0].clone()));
        }
        let respond = |feedback: String, text: &'static str| {
            let url = reader.api_url(&format!("/tasks/{task}/feedback/{feedback}/respond"));
            async move {
                let response = Client::new()
                    .post(url)
                    .json(&json!({"response": {"text": text}}))
                    .send()
                    .await?;
                let status = response.status();
                let body = response.text().await?;
                anyhow::Ok((status, body))
            }
        };
        let feedback_id = |key: &str| -> String {
            questions[key].1["id"].as_str().expect("feedback id").to_string()
        };
        let request_row = |key: &str| {
            let feedback = feedback_id(key);
            let reader = reader.clone();
            let task = task.clone();
            async move {
                let requests = feedback_requests(&reader, &task).await?;
                requests
                    .into_iter()
                    .find(|request| request["id"].as_str() == Some(feedback.as_str()))
                    .ok_or_else(|| anyhow::anyhow!("feedback request {feedback} is gone"))
            }
        };
        let hold = |key: &str, text: &'static str| {
            let feedback = feedback_id(key);
            let gate = held.arm(&feedback);
            let answer = tokio::spawn(respond(feedback, text));
            (gate, answer)
        };
        let reached = |gate: &Arc<HeldAnswer>| {
            let gate = Arc::clone(gate);
            async move {
                tokio::time::timeout(Duration::from_secs(30), gate.reached.notified())
                    .await
                    .map_err(|_| anyhow::anyhow!("the answer never reached the probe"))
            }
        };

        // 1. EXPIRY: the answer passes the checks before `expiresAt`, and is
        //    held until that instant has passed; the store's write refuses it.
        let (gate, answer) = hold("answer/expires", "approve expires");
        reached(&gate).await?;
        let expires = questions["answer/expires"].1["expiresAt"]
            .as_str()
            .expect("the question carries the wait's expiry")
            .to_string();
        let expires = chrono::DateTime::parse_from_rfc3339(&expires)?.with_timezone(&chrono::Utc);
        while chrono::Utc::now() <= expires + chrono::Duration::milliseconds(50) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        gate.release.notify_one();
        let (status, body) = answer.await??;
        log.record(format!("expired: {status} {body}"));
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "an answer past expiry: {body}"
        );
        assert!(body.contains("expired"), "{body}");
        let row = stored.feedback(&feedback_id("answer/expires")).await?;
        assert_ne!(row.status, ah_local_db::FeedbackStatus::Answered, "{row:?}");
        assert_eq!(row.answered_at, None, "{row:?}");

        // 2. WITHDRAWAL: the request is withdrawn while the answer is held.
        let (gate, answer) = hold("answer/withdrawn", "approve withdrawn");
        reached(&gate).await?;
        let withdrawn = Client::new()
            .delete(reader.api_url(&format!(
                "/tasks/{task}/feedback/{}",
                feedback_id("answer/withdrawn")
            )))
            .send()
            .await?;
        assert!(
            withdrawn.status().is_success(),
            "withdraw: {}",
            withdrawn.status()
        );
        gate.release.notify_one();
        let (status, body) = answer.await??;
        log.record(format!("withdrawn: {status} {body}"));
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "an answer to a withdrawn request: {body}"
        );
        assert!(body.contains("withdrawn"), "{body}");
        assert_eq!(
            request_row("answer/withdrawn").await?["status"],
            "withdrawn"
        );

        // 3. IDENTICAL REPLAY: the same answer lands first; the held one is
        //    its replay and succeeds without recording anything twice.
        let (gate, answer) = hold("answer/replayed", "approve replayed");
        reached(&gate).await?;
        let (status, body) = respond(feedback_id("answer/replayed"), "approve replayed").await?;
        assert_eq!(status, StatusCode::OK, "the first identical answer: {body}");
        let first_answer = stored.feedback(&feedback_id("answer/replayed")).await?;
        assert!(first_answer.answered_at.is_some(), "{first_answer:?}");
        gate.release.notify_one();
        let (status, body) = answer.await??;
        log.record(format!("replayed: {status} {body}"));
        assert_eq!(status, StatusCode::OK, "an identical replay: {body}");
        let row = stored.feedback(&feedback_id("answer/replayed")).await?;
        assert_eq!(row.status, ah_local_db::FeedbackStatus::Answered, "{row:?}");
        assert_eq!(
            (row.answered_at, row.updated_at),
            (first_answer.answered_at, first_answer.updated_at),
            "the replay recorded nothing new"
        );

        // 4. OVERTAKEN: a different answer lands first; the held one conflicts
        //    and the first answer stands.
        let (gate, answer) = hold("answer/overtaken", "approve held");
        reached(&gate).await?;
        let (status, body) = respond(feedback_id("answer/overtaken"), "reject first").await?;
        assert_eq!(status, StatusCode::OK, "the overtaking answer: {body}");
        gate.release.notify_one();
        let (status, body) = answer.await??;
        log.record(format!("overtaken: {status} {body}"));
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "a different late answer: {body}"
        );
        let row = request_row("answer/overtaken").await?;
        assert_eq!(row["status"], "answered", "{row}");
        assert_eq!(row["response"], json!({"text": "reject first"}), "{row}");

        // The waits agree with their requests: the answered ones succeed with
        // the recorded answer, the refused ones never succeed.
        for (key, outcome) in [
            ("answer/replayed", Some(json!({"text": "approve replayed"}))),
            ("answer/overtaken", Some(json!({"text": "reject first"}))),
            ("answer/withdrawn", None),
            ("answer/expires", None),
        ] {
            let (record, _) = read(&reader, &task, &questions[key].0).await?;
            log.record(format!("{key}: {record}"));
            match outcome {
                Some(result) => {
                    assert_eq!(record["status"], "succeeded", "{key}: {record}");
                    assert_eq!(record["result"], result, "{key}");
                }
                None => assert_ne!(record["status"], "succeeded", "{key}: {record}"),
            }
        }
        executor.crash();
        Ok(())
    })
}
