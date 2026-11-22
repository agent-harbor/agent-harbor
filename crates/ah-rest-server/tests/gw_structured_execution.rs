// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable graph lowering and execution — `specs/Graph-Workflows.md`
//! §"Lowering and durable execution", milestone GW4 of
//! `milestones/2026-10-06-Graph-Workflows-and-Triggers.milestones.org`.
//!
//! [`e2e_gw_structured_execution_restart_and_gates`] is the milestone's
//! verification. It runs real REST server replicas and real executor replicas
//! over one real database, real task executors running each script node's
//! pinned program as a contained process in the task workspace, registered
//! workflow commands (a `workflow` node and a command completion gate), real
//! wait events, and the real session/result path for reviewer sessions. One
//! campaign-shaped run lowers every kind of structured control — a sequence,
//! a for-each over a script's output, an all-join of two waits, a
//! repeat-until whose carried state flows between rounds, a registered
//! workflow node pinned at its revision, and an exclude-join of three
//! reviewer sessions under the built-in `review` gate — and the scenario
//! RESTARTS the server that was mid-step at each of the points the milestone
//! names:
//!
//! 1. **dispatch** — the replica that admits the first node stops right after
//!    committing the admission and before creating the node's operation
//!    (its runtime is shut down where it stands); a fresh replica creates the
//!    SAME operation, and the script runs once;
//! 2. **joins** — with one wait of the all-join satisfied, the replica is
//!    crashed; the second event is delivered to a fresh replica, which
//!    completes the join exactly once with the same instances and operations;
//! 3. **repeats** — the replica deciding a repeat's next round stops before
//!    committing it; a fresh replica opens round 2 once: two `tidy` runs in
//!    all, iteration 1's instance and result preserved, iteration 2 a new
//!    instance carrying the state iteration 1 produced;
//! 4. **completion** — the replica deciding the run's outcome stops before
//!    committing it, for the `review` gate and for a command gate; a fresh
//!    replica decides the same outcome.
//!
//! Throughout, every node instance keeps its identity across the restarts,
//! every operation is created once (its id derived from the instance), and
//! every effect a script writes to the task workspace happens exactly once.
//! The gates are retained: the `review` gate counts two clean reviewers and
//! leaves the failed one UNCOUNTED, a second run whose exclude-join loses two
//! reviewers (one failed, one cancelled) completes its body yet fails the
//! gate — a skipped or failed review is never clean — and the
//! `milestone-integrity` command gate (the registered program checks the
//! milestone file in the workspace) passes one run and refuses another. The
//! last run is decided with nobody reading it: every replica's progress
//! driver advances runs with no client polling.
//!
//! Supporting tests:
//!
//! - [`a_runs_nested_workflow_path_is_bounded_by_graph_depth`] and
//!   [`a_nested_run_cannot_shorten_its_path_by_omitting_or_forging_its_parent`]
//!   chain runs whose node executes a REAL registered command (Python) or
//!   router (Node.js), each starting the next level's run through the SDK
//!   with the token the server issued to its execution; the level nested
//!   `graphDepth + 1` deep is refused, and a command that names its own
//!   parent, mints a token or creates a task to escape gets nowhere;
//! - [`a_run_node_operation_cannot_be_precreated_to_shorten_the_path`] attacks
//!   every hop of such a chain before it starts: an execution's token and the
//!   task's Manager each try to create a run's node operation (computable
//!   from the run key and definition) with their own, shallower path, and
//!   are refused; each hop still nests one deeper, up to `graphDepth`;
//! - [`concurrent_steps_of_one_run_commit_once_and_start_each_operation_once`]
//!   holds one replica between a step's decision and its commit, and another
//!   between a commit and its effect, while a second replica advances the same
//!   run — one commit wins each time, and every operation exists once;
//! - [`a_run_blocks_when_its_sessions_recorded_spend_exhausts_its_token_budget`]
//!   measures the run's spend from its sessions' recorded LLM requests and
//!   blocks it (`budget_exhausted`) while work runs, short of convergence;
//! - [`an_unknown_condition_blocks_a_run_and_never_selects_the_false_branch`];
//! - [`a_script_whose_interpreter_this_server_lacks_is_blocked_not_run`] — the
//!   local dispatch path blocks a script whose interpreter is not on the PATH
//!   this server's executions run with, and runs one whose interpreter is.
//!
//! ## Test doubles, and why each is unavoidable
//!
//! - **Reviewer sessions are played by the test, not by agents.** Their
//!   sessions are dispatched by the real operation API through
//!   `create_sub_session`; the test then submits each reviewer's result
//!   through the real `POST /sessions/{id}/result` and records the session's
//!   end on the session row and its event log through the server's own
//!   session store — exactly what an executor writes. Real agents would make
//!   each verdict nondeterministic and cost provider spend without exercising
//!   any controller code the verdicts do not. Executor replicas are down
//!   while reviewer sessions are queued, so no executor launches an agent for
//!   them.
//! - **The points inside one step are placed by a probe.** The server's
//!   test-support `WorkflowRunProbe` makes a replica behave as one that
//!   stopped at a named point of a run's step (after its decision, after its
//!   commit, after one effect); the replica is then really stopped — an
//!   executor replica's runtime shut down where it stands, a server replica's
//!   serve task aborted — and a fresh one takes over. No sleep can stop a
//!   process between two awaits of one request.
//! - **The progress driver is off** (one pass an hour) in the restart
//!   scenario, so each step is taken by the read under test on the replica
//!   under test; the last phase turns it on and reads nothing.
//! - **The executor fleet is the server's own executors**, as in GW2, with
//!   no seeded rows needed: no node of these runs carries a placement
//!   requirement.
//! - **The pre-creation scenario mints each execution's token itself**, with
//!   the server's own issuer and exactly the claims the server gives the
//!   operation's execution (`execution_sdk_environment`: the operation's
//!   creator's role, the operation as origin). Its nodes run a real, idle
//!   registered command on a real executor; having the command make the
//!   attacking calls instead would only move the same requests into a
//!   subprocess and hide which hop and caller a refusal belongs to.
//! - **Spend is recorded through the session store**, as the recorder records
//!   a captured LLM request: no provider is called, and the server measures
//!   the run's spend from those events exactly as it measures any session's.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, File},
    io::Write as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::workflow::bytes_digest;
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType, SessionEvent, SessionStatus,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::task_operations::DispatchProbeAction;
use ah_rest_server::workflow_run::{RunStepPoint, WorkflowRunProbe};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, sdk_auth::SdkTokenIssuer,
    state::AppState,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

// ---------------------------------------------------------------------------
// Logging (one file per test; printed only on failure)
// ---------------------------------------------------------------------------

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ah-gw4-{name}-{}.log", uuid::Uuid::new_v4()));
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
// The probe
// ---------------------------------------------------------------------------

/// Makes the replica it is installed in behave as one that stopped at an
/// armed point of a run's step: the step writes nothing more and fails.
#[derive(Debug, Default)]
struct StepGate {
    armed: Mutex<Vec<(RunStepPoint, String)>>,
    reached: Mutex<Vec<(RunStepPoint, String)>>,
}

impl StepGate {
    fn arm(&self, point: RunStepPoint, run_id: &str) {
        self.armed.lock().expect("gate").push((point, run_id.to_string()));
    }

    fn was_reached(&self, point: RunStepPoint, run_id: &str) -> bool {
        self.reached
            .lock()
            .expect("gate")
            .iter()
            .any(|(at, run)| *at == point && run == run_id)
    }
}

#[async_trait::async_trait]
impl WorkflowRunProbe for StepGate {
    async fn reached(
        &self,
        point: RunStepPoint,
        run_id: &str,
        _instance_id: Option<&str>,
    ) -> DispatchProbeAction {
        let mut armed = self.armed.lock().expect("gate");
        if let Some(index) = armed.iter().position(|(at, run)| *at == point && run == run_id) {
            armed.remove(index);
            self.reached.lock().expect("gate").push((point, run_id.to_string()));
            DispatchProbeAction::Abandon
        } else {
            DispatchProbeAction::Continue
        }
    }
}

// ---------------------------------------------------------------------------
// Replicas
// ---------------------------------------------------------------------------

/// What every replica of the scenario shares: one database, one registry.
#[derive(Clone)]
struct Fleet {
    temp: PathBuf,
    config: ServerConfig,
}

impl Fleet {
    fn config(&self, probe: Option<Arc<StepGate>>, progress: Duration) -> ServerConfig {
        ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            database_path: self.temp.join("rest.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(self.temp.join("recordings")),
            api_key: None,
            enable_cors: true,
            operation_dispatch_lease: Duration::from_secs(4),
            operation_orphan_sweep_interval: Duration::from_secs(3600),
            operation_progress_interval: progress,
            workflow_run_probe: probe.map(|gate| gate as Arc<dyn WorkflowRunProbe>),
            ..self.config.clone()
        }
    }
}

/// The progress driver of the restart scenario: one pass an hour.
const QUIET: Duration = Duration::from_secs(3600);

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

/// A server replica with no executor, in the scenario's runtime. Its state
/// is kept: the test plays reviewer agents through its session store.
struct ServerReplica {
    replica: Replica,
    state: AppState,
    handle: JoinHandle<()>,
}

impl ServerReplica {
    async fn start(config: ServerConfig) -> anyhow::Result<Self> {
        let deps = Box::pin(DefaultServerDependencies::new_read_only(config.clone())).await?;
        let (state, _abort_handles) = deps.into_state_with_abort_handles();
        let sdk_issuer = Arc::clone(&state.sdk_tokens);
        let kept = state.clone();
        let server = Box::pin(Server::with_state(config, state)).await?;
        let bound = Box::pin(server.bind()).await?;
        let base_url = format!("http://{}", bound.local_addr());
        let handle = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        wait_healthy(&base_url).await?;
        Ok(Self {
            replica: Replica {
                base_url,
                sdk_issuer,
            },
            state: kept,
            handle,
        })
    }

    /// Stop serving: the replica is gone from the fleet.
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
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
    fn start(config: ServerConfig) -> anyhow::Result<Self> {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<anyhow::Result<Replica>>();
        let (crash_tx, crash_rx) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("gw4-executor-replica".to_string())
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .thread_stack_size(8 * 1024 * 1024)
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err.into()));
                        return;
                    }
                };
                let started = runtime.block_on(async move {
                    let deps = Box::pin(DefaultServerDependencies::new(config.clone())).await?;
                    let (state, _abort_handles) = deps.into_state_with_abort_handles();
                    let sdk_issuer = Arc::clone(&state.sdk_tokens);
                    let server = Box::pin(Server::with_state(config, state)).await?;
                    let bound = Box::pin(server.bind()).await?;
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
                    let _ = crash_rx.recv();
                }
                // A crash: nothing gets to finish.
                runtime.shutdown_background();
            })?;
        let replica = ready_rx
            .recv_timeout(Duration::from_secs(90))
            .map_err(|err| anyhow::anyhow!("executor replica did not start: {err}"))??;
        Ok(Self {
            replica,
            crash: Some(crash_tx),
            thread: Some(thread),
        })
    }

    fn crash(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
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
        self.stop();
    }
}

// ---------------------------------------------------------------------------
// Configuration: registered workflow commands
// ---------------------------------------------------------------------------

/// The `workflow` node's registered command: records that it ran and returns
/// what it was given.
const SUMMARIZE: &str = r#"import json, os
data = json.load(open(os.environ["AH_OPERATION_INPUT"]))
with open("effects.log", "a") as log:
    log.write("summarize\n")
json.dump({"ok": True, "rounds": data.get("rounds")}, open(os.environ["AH_OPERATION_OUTPUT"], "w"))
"#;

/// The integrity gate: a registered program that checks the milestone file in
/// the task workspace, as `ah milestone complete` checks its gates.
const MILESTONE_INTEGRITY: &str = r#"import json, os
with open("effects.log", "a") as log:
    log.write("gate\n")
try:
    text = open("milestone.org").read()
except OSError:
    text = ""
passed = ":status: done" in text
detail = "every deliverable is closed" if passed else "the milestone is not closed (:status: is not done)"
json.dump({"passed": passed, "detail": detail}, open(os.environ["AH_OPERATION_OUTPUT"], "w"))
"#;

fn write_config(temp: &Path) -> anyhow::Result<(ServerConfig, String)> {
    let tools = temp.join("tools");
    fs::create_dir_all(&tools)?;
    let summarize = tools.join("summarize.py");
    fs::write(&summarize, SUMMARIZE)?;
    let gate = tools.join("milestone-integrity.py");
    fs::write(&gate, MILESTONE_INTEGRITY)?;
    let toml_text = format!(
        r#"
[operations]
execution-lease-seconds = 3

[operations.workflow-commands.summarize]
program = "{summarize}"
interpreter = "python"
description = "Summarize the campaign"

[operations.workflow-commands.milestone-integrity]
program = "{gate}"
interpreter = "python"
description = "Refuse completion unless the milestone is closed"
"#,
        summarize = summarize.display(),
        gate = gate.display(),
    );
    let path = temp.join("server.toml");
    fs::write(&path, toml_text)?;
    let config = ServerConfig::default().load_toml_file(&path.to_string_lossy())?;
    Ok((config, bytes_digest(SUMMARIZE.as_bytes())))
}

// ---------------------------------------------------------------------------
// Scripts the nodes run
// ---------------------------------------------------------------------------

const PREPARE: &str = r#"import json, os
with open("effects.log", "a") as log:
    log.write("prepare\n")
json.dump({"items": [{"name": "api"}, {"name": "web"}]}, open(os.environ["AH_OPERATION_OUTPUT"], "w"))
"#;

const COMPILE: &str = r#"import json, os
data = json.load(open(os.environ["AH_OPERATION_INPUT"]))
with open("effects.log", "a") as log:
    log.write("compile:" + data["target"] + "\n")
json.dump({"ok": True}, open(os.environ["AH_OPERATION_OUTPUT"], "w"))
"#;

const TIDY: &str = r#"import json, os
data = json.load(open(os.environ["AH_OPERATION_INPUT"]))
n = data["round"]
with open("effects.log", "a") as log:
    log.write("tidy:" + str(n) + "\n")
json.dump({"round": n + 1, "remaining": max(0, 1 - n)}, open(os.environ["AH_OPERATION_OUTPUT"], "w"))
"#;

const CLOSE: &str = r#"import json, os
with open("effects.log", "a") as log:
    log.write("close\n")
open("milestone.org", "w").write("* M1\n  :PROPERTIES:\n  :status: done\n  :END:\n")
json.dump({"closed": True}, open(os.environ["AH_OPERATION_OUTPUT"], "w"))
"#;

fn asset(path: &str, content: &str) -> Value {
    json!({"path": path, "digest": bytes_digest(content.as_bytes())})
}

fn reviewer(id: &str) -> Value {
    json!({"kind": "session", "id": id, "role": "reviewer", "prompt": format!("Review as {id}"),
           "outputSchema": {"type": "object"}})
}

/// The campaign: every kind of structured control, under the `review` gate.
fn campaign(summarize_digest: &str) -> Value {
    json!({
        "id": "campaign",
        "schemaVersion": 1,
        "assets": [asset("prepare.py", PREPARE), asset("compile.py", COMPILE), asset("tidy.py", TIDY)],
        "policies": {
            "completion": {"kind": "commandGate", "gate": "review"},
            "resources": {"maxConcurrency": 3, "maxIterations": 6}
        },
        "body": {"kind": "sequence", "id": "root", "steps": [
            {"kind": "script", "id": "prepare", "asset": "prepare.py"},
            {"kind": "forEach", "id": "build", "items": {"op": "ref", "path": "prepare.items"},
             "as": "target", "itemKey": "name", "maxConcurrency": 1,
             "body": {"kind": "script", "id": "compile", "asset": "compile.py",
                      "input": {"target": {"op": "ref", "path": "target.name"}}}},
            {"kind": "parallel", "id": "signals", "join": {"mode": "all"}, "branches": [
                {"kind": "wait", "id": "approve", "until": {"on": "event", "event": "approve"}},
                {"kind": "wait", "id": "ci", "until": {"on": "event", "event": "ci"}}
            ]},
            {"kind": "repeatUntil", "id": "polish", "maxIterations": 4,
             "carried": [{"name": "round", "initial": {"op": "literal", "value": 0},
                          "next": {"op": "ref", "path": "tidy.round"}}],
             "body": {"kind": "script", "id": "tidy", "asset": "tidy.py",
                      "input": {"round": {"op": "ref", "path": "state.round"}}},
             "until": {"op": "eq", "left": {"op": "ref", "path": "tidy.remaining"},
                       "right": {"op": "literal", "value": 0}}},
            {"kind": "workflow", "id": "summarize",
             "workflow": {"name": "summarize", "revision": summarize_digest},
             "input": {"rounds": {"op": "ref", "path": "tidy.round"}}},
            {"kind": "parallel", "id": "reviews", "join": {"mode": "all", "onFailed": "exclude"},
             "branches": [reviewer("r1"), reviewer("r2"), reviewer("r3")]}
        ]},
        "output": {"op": "ref", "path": "tidy.round"}
    })
}

fn campaign_assets() -> Value {
    json!({"prepare.py": PREPARE, "compile.py": COMPILE, "tidy.py": TIDY})
}

// ---------------------------------------------------------------------------
// API helpers
// ---------------------------------------------------------------------------

async fn call(
    replica: &Replica,
    method: reqwest::Method,
    path: &str,
    token: &str,
    if_match: Option<&str>,
    body: Option<Value>,
) -> anyhow::Result<(StatusCode, Option<String>, Value)> {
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

async fn start_run(
    replica: &Replica,
    task: &str,
    key: &str,
    definition: Value,
    assets: Value,
    input: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let (status, _, body) = call(
        replica,
        reqwest::Method::POST,
        &format!("/tasks/{task}/workflow-runs"),
        &replica.manager(task),
        None,
        Some(
            json!({"contractVersion": 1, "key": key, "definition": definition,
                    "assets": assets, "input": input}),
        ),
    )
    .await?;
    Ok((status, body))
}

/// Read (and so advance) a run; `(status, etag, view)`.
async fn read_run(
    replica: &Replica,
    task: &str,
    run_id: &str,
) -> anyhow::Result<(StatusCode, Option<String>, Value)> {
    call(
        replica,
        reqwest::Method::GET,
        &format!("/tasks/{task}/workflow-runs/{run_id}"),
        &replica.manager(task),
        None,
        None,
    )
    .await
}

async fn view(replica: &Replica, task: &str, run_id: &str) -> anyhow::Result<Value> {
    let (status, _, body) = read_run(replica, task, run_id).await?;
    anyhow::ensure!(
        status == StatusCode::OK,
        "readWorkflowRun {run_id} -> {status}: {body}"
    );
    Ok(body)
}

/// Read the run until `done` holds.
async fn run_until(
    replica: &Replica,
    task: &str,
    run_id: &str,
    what: &str,
    done: impl Fn(&Value) -> bool,
) -> anyhow::Result<Value> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    loop {
        let current = view(replica, task, run_id).await?;
        if done(&current) {
            return Ok(current);
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "{what}: run {run_id} never got there; last view {current}"
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

/// The instance of `node` (whose path is `path`) in a view.
fn node<'v>(view: &'v Value, path: &str) -> Option<&'v Value> {
    view["nodes"]
        .as_array()?
        .iter()
        .find(|instance| instance["path"] == json!(path))
}

fn status_of(view: &Value, path: &str) -> Option<String> {
    node(view, path).and_then(|instance| instance["status"].as_str().map(str::to_string))
}

fn identities(view: &Value) -> BTreeMap<String, (String, Option<String>)> {
    view["nodes"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|instance| {
            (
                instance["path"].as_str().unwrap_or_default().to_string(),
                (
                    instance["id"].as_str().unwrap_or_default().to_string(),
                    instance["operationId"].as_str().map(str::to_string),
                ),
            )
        })
        .collect()
}

/// Every operation of the task scoped to the run (read without advancing the
/// run).
async fn run_operations(replica: &Replica, task: &str, run_id: &str) -> anyhow::Result<Vec<Value>> {
    let (status, _, body) = call(
        replica,
        reqwest::Method::GET,
        &format!("/tasks/{task}/operations?runId={run_id}"),
        &replica.manager(task),
        None,
        None,
    )
    .await?;
    anyhow::ensure!(
        status == StatusCode::OK,
        "listOperations -> {status}: {body}"
    );
    Ok(body["operations"].as_array().cloned().unwrap_or_default())
}

async fn operation_until_settled(
    replica: &Replica,
    task: &str,
    operation_id: &str,
) -> anyhow::Result<Value> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    loop {
        let (status, _, record) = call(
            replica,
            reqwest::Method::GET,
            &format!("/tasks/{task}/operations/{operation_id}"),
            &replica.manager(task),
            None,
            None,
        )
        .await?;
        anyhow::ensure!(
            status == StatusCode::OK,
            "readOperation -> {status}: {record}"
        );
        if matches!(
            record["status"].as_str(),
            Some("succeeded" | "failed" | "cancelled" | "blocked" | "deferred")
        ) {
            return Ok(record);
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "operation {operation_id} never settled: {record}"
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

async fn deliver(replica: &Replica, task: &str, event: &str, event_id: &str) -> anyhow::Result<()> {
    let (status, _, body) = call(
        replica,
        reqwest::Method::POST,
        &format!("/tasks/{task}/wait-events"),
        &replica.manager(task),
        None,
        Some(json!({"contractVersion": 1, "event": event, "eventId": event_id, "payload": {"from": event}})),
    )
    .await?;
    anyhow::ensure!(
        status == StatusCode::CREATED || status == StatusCode::OK,
        "deliverWaitEvent {event} -> {status}: {body}"
    );
    Ok(())
}

/// Play a reviewer agent: submit its verdict through the real result route,
/// then end its session on the session row and its event log, as an executor
/// records a session's end.
async fn finish_session(
    server: &ServerReplica,
    task: &str,
    session_id: &str,
    status: SessionStatus,
    verdict: Option<Value>,
) -> anyhow::Result<()> {
    if let Some(verdict) = verdict {
        let token = server.replica.role(task, "reviewer");
        let (code, _, body) = call(
            &server.replica,
            reqwest::Method::POST,
            &format!("/sessions/{session_id}/result"),
            &token,
            None,
            Some(verdict),
        )
        .await?;
        anyhow::ensure!(code == StatusCode::OK, "submitResult -> {code}: {body}");
    }
    let store = &server.state.session_store;
    let mut session = store
        .get_session(session_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("no session {session_id}"))?;
    session.session.status = status.clone();
    store.update_session(session_id, &session).await?;
    store
        .add_session_event(
            session_id,
            SessionEvent::status(status, chrono::Utc::now().timestamp_millis() as u64),
        )
        .await?;
    Ok(())
}

/// Create a task the way the scenario needs it. `isolated_sessions` gives it
/// a first session working in an isolated copy (which the test ends at once,
/// as its Manager would), so the task's sub-sessions are isolated from each
/// other, reviewer sessions may run side by side, and session nodes have an
/// agent to resolve.
async fn create_task(
    server: &ServerReplica,
    workspace: &Path,
    isolated_sessions: bool,
) -> anyhow::Result<String> {
    fs::create_dir_all(workspace)?;
    let agents = if isolated_sessions {
        vec![AgentChoice {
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
        }]
    } else {
        Vec::new()
    };
    let request = CreateTaskRequest {
        priority: None,
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "a campaign run as a durable workflow graph".to_string(),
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
        working_copy_mode: Some(
            if isolated_sessions {
                "isolated"
            } else {
                "in_place"
            }
            .to_string(),
        ),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents,
        llm_provider: None,
        allowed_tools: None,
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
    let client = RestClient::from_url(&server.replica.base_url, AuthConfig::default())?;
    let created: CreateTaskResponse = client.create_task(&request).await?;
    // The task's own first session (its Manager, here) ends at once: the test
    // plays it, and no executor ever launches it.
    for session_id in &created.session_ids {
        finish_session(
            server,
            &created.task_id,
            session_id,
            SessionStatus::Completed,
            None,
        )
        .await?;
    }
    Ok(created.task_id)
}

fn effects(workspace: &Path) -> Vec<String> {
    fs::read_to_string(workspace.join("effects.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn count(lines: &[String], what: &str) -> usize {
    lines.iter().filter(|line| line.as_str() == what).count()
}

/// The session the operation of instance `path` runs as.
fn session_of(view: &Value, path: &str) -> anyhow::Result<String> {
    node(view, path)
        .and_then(|instance| instance["sessionId"].as_str().map(str::to_string))
        .ok_or_else(|| anyhow::anyhow!("{path} has no session yet in {view}"))
}

fn run_scenario<F>(scenario: F) -> anyhow::Result<()>
where
    F: std::future::Future<Output = anyhow::Result<()>> + Send + 'static,
{
    // The scenario's futures nest server startups; give them room.
    std::thread::Builder::new()
        .name("gw4-scenario".to_string())
        .stack_size(32 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_stack_size(8 * 1024 * 1024)
                .build()?
                .block_on(scenario)
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("the scenario thread panicked"))?
}

// ---------------------------------------------------------------------------
// The verification
// ---------------------------------------------------------------------------

#[test]
fn e2e_gw_structured_execution_restart_and_gates() -> anyhow::Result<()> {
    run_scenario(Box::pin(scenario()))
}

async fn scenario() -> anyhow::Result<()> {
    let mut log = TestLog::new("structured-execution-restart-and-gates");
    let temp = tempfile::tempdir()?;
    let (config, summarize_digest) = write_config(temp.path())?;
    let fleet = Fleet {
        temp: temp.path().to_path_buf(),
        config,
    };
    // A server replica with no executor: it creates the tasks and plays the
    // reviewers.
    let reader = ServerReplica::start(fleet.config(None, QUIET)).await?;
    // The replicas that will stop mid-step start now, before any run exists:
    // a replica's progress driver passes once at boot, and that pass must not
    // be the step a scenario below places its stop in.
    let repeat_gate = Arc::new(StepGate::default());
    let gated = ServerReplica::start(fleet.config(Some(Arc::clone(&repeat_gate)), QUIET)).await?;
    let completion_gate = Arc::new(StepGate::default());
    let deciding =
        ServerReplica::start(fleet.config(Some(Arc::clone(&completion_gate)), QUIET)).await?;
    let decision_gate = Arc::new(StepGate::default());
    let deciding_gate =
        ServerReplica::start(fleet.config(Some(Arc::clone(&decision_gate)), QUIET)).await?;
    let workspace = temp.path().join("campaign");
    let task = create_task(&reader, &workspace, true).await?;
    log.record(format!("task={task}"));

    // --- 1. Restart at dispatch ------------------------------------------------
    let dispatch_gate = Arc::new(StepGate::default());
    let first = ExecutorReplica::start(fleet.config(Some(Arc::clone(&dispatch_gate)), QUIET))?;
    let run_id = ah_rest_api_contract::workflow_run::workflow_run_id(&task, "campaign-1");
    dispatch_gate.arm(RunStepPoint::Committed, &run_id);
    let (status, body) = start_run(
        &first.replica,
        &task,
        "campaign-1",
        campaign(&summarize_digest),
        campaign_assets(),
        json!({}),
    )
    .await?;
    log.record(format!("start on the gated replica -> {status}: {body}"));
    assert_eq!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "the replica stopped right after committing the first admission: {body}"
    );
    assert!(dispatch_gate.was_reached(RunStepPoint::Committed, &run_id));
    // The replica is gone, as a crashed process is.
    first.crash();
    // What it left: `prepare` admitted, its operation id recorded, and no
    // operation and no effect.
    let left = DbView::open(&fleet).await?;
    let admitted = left.instance(&run_id, "prepare").await?;
    assert_eq!(admitted.status, "running");
    let prepare_operation =
        admitted.operation_id.clone().expect("the admission recorded its operation id");
    assert_eq!(
        left.operation_count(&task).await?,
        0,
        "nothing was started before the stop"
    );
    assert!(effects(&workspace).is_empty());

    let second = ExecutorReplica::start(fleet.config(None, QUIET))?;
    // The same start again is a replay of the run, not a second one.
    let (status, replay) = start_run(
        &second.replica,
        &task,
        "campaign-1",
        campaign(&summarize_digest),
        campaign_assets(),
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["disposition"], json!("existing"));
    let (status, conflict) = start_run(
        &second.replica,
        &task,
        "campaign-1",
        campaign(&summarize_digest),
        campaign_assets(),
        json!({"different": true}),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["error"], json!("operation_key_conflict"));

    let reached_signals = run_until(
        &second.replica,
        &task,
        &run_id,
        "the join's waits admitted",
        |v| {
            status_of(v, "approve").as_deref() == Some("running")
                && status_of(v, "ci").as_deref() == Some("running")
        },
    )
    .await?;
    assert_eq!(
        node(&reached_signals, "prepare").unwrap()["operationId"],
        json!(prepare_operation),
        "the fresh replica created the operation the admission recorded"
    );
    let done = effects(&workspace);
    log.record(format!("effects after build: {done:?}"));
    assert_eq!(
        count(&done, "prepare"),
        1,
        "prepare ran once across the restart"
    );
    assert_eq!(count(&done, "compile:api"), 1);
    assert_eq!(count(&done, "compile:web"), 1);
    // The for-each keyed its items, one instance per item.
    assert_eq!(
        status_of(&reached_signals, "build{api}/compile").as_deref(),
        Some("succeeded")
    );
    assert_eq!(
        status_of(&reached_signals, "build{web}/compile").as_deref(),
        Some("succeeded")
    );

    // --- 2. Restart at a join ----------------------------------------------------
    deliver(&second.replica, &task, "approve", "approve-1").await?;
    let half = run_until(
        &second.replica,
        &task,
        &run_id,
        "one wait of the join",
        |v| status_of(v, "approve").as_deref() == Some("succeeded"),
    )
    .await?;
    assert_eq!(status_of(&half, "signals").as_deref(), Some("running"));
    let before_join = identities(&half);
    second.crash();
    let third = ExecutorReplica::start(fleet.config(None, QUIET))?;
    deliver(&third.replica, &task, "ci", "ci-1").await?;
    let joined = run_until(&third.replica, &task, &run_id, "the join completed", |v| {
        status_of(v, "signals").as_deref() == Some("succeeded")
    })
    .await?;
    for (path, identity) in &before_join {
        assert_eq!(
            identities(&joined).get(path),
            Some(identity),
            "instance {path} kept its identity and operation across the restart"
        );
    }
    let join_decisions = joined["run"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| {
            event["kind"] == json!("decision_recorded") && event["nodeId"] == json!("signals")
        })
        .count();
    assert_eq!(join_decisions, 1, "the join was decided once");

    // --- 3. Restart at a repeat --------------------------------------------------
    let first_round = run_until(&third.replica, &task, &run_id, "round 1 admitted", |v| {
        node(v, "polish[1]/tidy").is_some_and(|tidy| tidy["operationId"].is_string())
    })
    .await?;
    let tidy1 = node(&first_round, "polish[1]/tidy").unwrap().clone();
    assert_eq!(tidy1["round"], json!(1));
    assert_eq!(tidy1["input"], json!({"round": 0}));
    operation_until_settled(
        &third.replica,
        &task,
        tidy1["operationId"].as_str().unwrap(),
    )
    .await?;
    // The replica deciding round 2 stops before committing it.
    repeat_gate.arm(RunStepPoint::Decided, &run_id);
    let (status, _, body) = read_run(&gated.replica, &task, &run_id).await?;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(repeat_gate.was_reached(RunStepPoint::Decided, &run_id));
    gated.stop().await;
    assert!(
        DbView::open(&fleet).await?.instance(&run_id, "polish[2]/tidy").await.is_err(),
        "nothing of round 2 was committed by the stopped replica"
    );
    let second_round = run_until(&third.replica, &task, &run_id, "round 2 admitted", |v| {
        node(v, "polish[2]/tidy").is_some_and(|tidy| tidy["operationId"].is_string())
    })
    .await?;
    let tidy2 = node(&second_round, "polish[2]/tidy").unwrap().clone();
    assert_ne!(
        tidy2["id"], tidy1["id"],
        "a new iteration is a new instance"
    );
    assert_eq!(tidy2["round"], json!(2));
    assert_eq!(tidy2["iteration"], json!(2));
    assert_eq!(
        tidy2["input"],
        json!({"round": 1}),
        "iteration 1's result is round 2's state"
    );
    let preserved = node(&second_round, "polish[1]/tidy").unwrap();
    assert_eq!(preserved["status"], json!("succeeded"));
    assert_eq!(preserved["result"], json!({"round": 1, "remaining": 1}));
    assert_eq!(
        preserved["id"], tidy1["id"],
        "round 1's instance is preserved, not replaced"
    );
    assert_eq!(preserved["operationId"], tidy1["operationId"]);

    // Run on until the workflow node is admitted, then let its command finish
    // with the executor replicas about to go down: the reviewers come next,
    // and no executor may launch an agent for them.
    let summarizing = run_until(
        &third.replica,
        &task,
        &run_id,
        "the workflow node admitted",
        |v| node(v, "summarize").is_some_and(|summarize| summarize["operationId"].is_string()),
    )
    .await?;
    let summarize_op = operation_until_settled(
        &third.replica,
        &task,
        node(&summarizing, "summarize").unwrap()["operationId"].as_str().unwrap(),
    )
    .await?;
    assert_eq!(summarize_op["status"], json!("succeeded"), "{summarize_op}");
    assert_eq!(summarize_op["result"], json!({"ok": true, "rounds": 2}));
    assert_eq!(summarize_op["pinned"]["digest"], json!(summarize_digest));
    third.crash();
    let done = effects(&workspace);
    log.record(format!("effects after polish: {done:?}"));
    assert_eq!(count(&done, "tidy:0"), 1);
    assert_eq!(
        count(&done, "tidy:1"),
        1,
        "round 2 ran once across the restart"
    );
    assert_eq!(count(&done, "summarize"), 1);

    // --- 4. Reviews, the review gate, and a restart at completion ---------------
    let reviewing = run_until(
        &reader.replica,
        &task,
        &run_id,
        "the reviewers admitted",
        |v| {
            ["r1", "r2", "r3"]
                .iter()
                .all(|r| node(v, r).is_some_and(|i| i["sessionId"].is_string()))
        },
    )
    .await?;
    finish_session(
        &reader,
        &task,
        &session_of(&reviewing, "r1")?,
        SessionStatus::Completed,
        Some(json!({"verdict": "clean"})),
    )
    .await?;
    finish_session(
        &reader,
        &task,
        &session_of(&reviewing, "r2")?,
        SessionStatus::Failed,
        None,
    )
    .await?;
    finish_session(
        &reader,
        &task,
        &session_of(&reviewing, "r3")?,
        SessionStatus::Completed,
        Some(json!({"findings": []})),
    )
    .await?;
    completion_gate.arm(RunStepPoint::Decided, &run_id);
    let (status, _, body) = read_run(&deciding.replica, &task, &run_id).await?;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(completion_gate.was_reached(RunStepPoint::Decided, &run_id));
    deciding.stop().await;
    let finished = run_until(&reader.replica, &task, &run_id, "the run settled", |v| {
        v["run"]["status"] != json!("running")
    })
    .await?;
    log.record(format!("campaign run: {}", finished["run"]));
    assert_eq!(
        finished["run"]["status"],
        json!("succeeded"),
        "{}",
        finished["run"]
    );
    assert_eq!(finished["run"]["output"], json!(2));
    let completion = &finished["run"]["completion"];
    assert_eq!(completion["gate"], json!("review"));
    assert_eq!(completion["passed"], json!(true));
    let r1 = node(&finished, "r1").unwrap()["id"].clone();
    let r2 = node(&finished, "r2").unwrap()["id"].clone();
    let r3 = node(&finished, "r3").unwrap()["id"].clone();
    let clean: BTreeSet<String> = completion["review"]["cleanReviewers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        clean,
        [
            r1.as_str().unwrap().to_string(),
            r3.as_str().unwrap().to_string()
        ]
        .into_iter()
        .collect()
    );
    let uncounted = completion["review"]["uncountedReviewers"].as_array().unwrap();
    assert_eq!(uncounted.len(), 1);
    assert_eq!(
        uncounted[0]["instanceId"], r2,
        "the failed review is uncounted, never clean"
    );
    let rounds: Vec<Value> = finished["run"]["rounds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|round| json!([round["round"], round["iteration"], round["status"]]))
        .collect();
    assert_eq!(
        rounds,
        vec![
            json!([0, null, "succeeded"]),
            json!([1, 1, "succeeded"]),
            json!([2, 2, "succeeded"])
        ]
    );
    // No duplicate effects: one operation per operation instance, each with
    // the id its instance recorded, and every script effect once.
    let operations = run_operations(&reader.replica, &task, &run_id).await?;
    let instance_operations: BTreeSet<String> = finished["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|instance| instance["operationId"].as_str().map(str::to_string))
        .collect();
    let created: BTreeSet<String> = operations
        .iter()
        .map(|operation| operation["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(created, instance_operations);
    assert_eq!(
        operations.len(),
        11,
        "prepare, 2 compiles, 2 waits, 2 tidies, summarize, 3 reviews"
    );
    for operation in &operations {
        assert_eq!(operation["scope"]["runId"], json!(run_id));
        assert_eq!(
            operation["createdBy"]["subject"],
            json!(format!("workflow-run:{run_id}"))
        );
        assert!(
            operation["attempts"].as_u64().unwrap_or(0) <= 1,
            "{operation}"
        );
    }
    let done = effects(&workspace);
    assert_eq!(
        done,
        vec![
            "prepare",
            "compile:api",
            "compile:web",
            "tidy:0",
            "tidy:1",
            "summarize"
        ],
        "every effect exactly once, in order"
    );

    // A body that completes without two clean reviews fails the gate: one
    // review failed and one cancelled are excluded from the join and
    // UNCOUNTED by the gate.
    let thin = json!({
        "id": "thin-review", "schemaVersion": 1,
        "policies": {"completion": {"kind": "commandGate", "gate": "review"}},
        "body": {"kind": "parallel", "id": "reviews", "join": {"mode": "all", "onFailed": "exclude"},
                 "branches": [reviewer("r1"), reviewer("r2"), reviewer("r3")]}
    });
    let (status, started) = start_run(
        &reader.replica,
        &task,
        "thin-review",
        thin,
        json!({}),
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    let thin_id = started["run"]["id"].as_str().unwrap().to_string();
    let thin_view = run_until(
        &reader.replica,
        &task,
        &thin_id,
        "thin reviewers admitted",
        |v| {
            ["r1", "r2", "r3"]
                .iter()
                .all(|r| node(v, r).is_some_and(|i| i["sessionId"].is_string()))
        },
    )
    .await?;
    finish_session(
        &reader,
        &task,
        &session_of(&thin_view, "r1")?,
        SessionStatus::Completed,
        Some(json!({"verdict": "clean"})),
    )
    .await?;
    finish_session(
        &reader,
        &task,
        &session_of(&thin_view, "r2")?,
        SessionStatus::Failed,
        None,
    )
    .await?;
    let r3_operation = node(&thin_view, "r3").unwrap()["operationId"].as_str().unwrap().to_string();
    let (status, _, cancelled) = call(
        &reader.replica,
        reqwest::Method::POST,
        &format!("/tasks/{task}/operations/{r3_operation}/cancel"),
        &reader.replica.manager(&task),
        Some("*"),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    let thin_done = run_until(
        &reader.replica,
        &task,
        &thin_id,
        "thin review settled",
        |v| v["run"]["status"] != json!("running"),
    )
    .await?;
    assert_eq!(
        status_of(&thin_done, "reviews").as_deref(),
        Some("succeeded"),
        "the body completed"
    );
    assert_eq!(
        thin_done["run"]["status"],
        json!("failed"),
        "{}",
        thin_done["run"]
    );
    assert_eq!(
        thin_done["run"]["error"]["error"],
        json!("completion_gate_unmet")
    );
    let review = &thin_done["run"]["completion"]["review"];
    assert_eq!(review["cleanReviewers"].as_array().unwrap().len(), 1);
    assert_eq!(review["uncountedReviewers"].as_array().unwrap().len(), 2);

    // --- 5. The integrity gate, and a restart at completion with a command gate --
    let closing_workspace = temp.path().join("closing");
    let closing_task = create_task(&reader, &closing_workspace, false).await?;
    let fourth = ExecutorReplica::start(fleet.config(None, QUIET))?;
    let closing = json!({
        "id": "closing", "schemaVersion": 1,
        "assets": [asset("close.py", CLOSE)],
        "policies": {"completion": {"kind": "commandGate", "gate": "milestone-integrity"}},
        "body": {"kind": "script", "id": "close", "asset": "close.py"}
    });
    let (status, started) = start_run(
        &fourth.replica,
        &closing_task,
        "close-m1",
        closing,
        json!({"close.py": CLOSE}),
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    let closing_id = started["run"]["id"].as_str().unwrap().to_string();
    let gating = run_until(
        &fourth.replica,
        &closing_task,
        &closing_id,
        "the gate admitted",
        |v| node(v, "$gate").is_some_and(|gate| gate["operationId"].is_string()),
    )
    .await?;
    let gate_operation =
        node(&gating, "$gate").unwrap()["operationId"].as_str().unwrap().to_string();
    let gate_record =
        operation_until_settled(&fourth.replica, &closing_task, &gate_operation).await?;
    assert_eq!(
        gate_record["result"]["passed"],
        json!(true),
        "{gate_record}"
    );
    decision_gate.arm(RunStepPoint::Decided, &closing_id);
    let (status, _, body) = read_run(&deciding_gate.replica, &closing_task, &closing_id).await?;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(decision_gate.was_reached(RunStepPoint::Decided, &closing_id));
    deciding_gate.stop().await;
    let closed = run_until(
        &fourth.replica,
        &closing_task,
        &closing_id,
        "the closing run settled",
        |v| v["run"]["status"] != json!("running"),
    )
    .await?;
    assert_eq!(
        closed["run"]["status"],
        json!("succeeded"),
        "{}",
        closed["run"]
    );
    assert_eq!(
        closed["run"]["completion"]["gate"],
        json!("milestone-integrity")
    );
    assert_eq!(closed["run"]["completion"]["passed"], json!(true));
    assert_eq!(effects(&closing_workspace), vec!["close", "gate"]);
    fourth.crash();

    // --- 6. With nobody reading: the progress driver decides the gate ----------
    let open_workspace = temp.path().join("open");
    let open_task = create_task(&reader, &open_workspace, false).await?;
    fs::write(
        open_workspace.join("milestone.org"),
        "* M2\n  :PROPERTIES:\n  :status: active\n  :END:\n",
    )?;
    let driven = ExecutorReplica::start(fleet.config(None, Duration::from_millis(250)))?;
    let open = json!({
        "id": "open-milestone", "schemaVersion": 1,
        "policies": {"completion": {"kind": "commandGate", "gate": "milestone-integrity"}},
        "body": {"kind": "wait", "id": "go", "until": {"on": "event", "event": "go"}}
    });
    let (status, started) = start_run(
        &driven.replica,
        &open_task,
        "open-m2",
        open,
        json!({}),
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    let open_id = started["run"]["id"].as_str().unwrap().to_string();
    deliver(&driven.replica, &open_task, "go", "go-1").await?;
    let stored = DbView::open(&fleet).await?;
    let settled = stored.run_until_terminal(&open_id).await?;
    log.record(format!("driven run: {settled}"));
    assert_eq!(settled["status"], json!("failed"), "{settled}");
    assert_eq!(settled["error"]["error"], json!("completion_gate_unmet"));
    assert_eq!(settled["completion"]["passed"], json!(false));
    assert!(
        settled["completion"]["detail"].as_str().unwrap().contains("not closed"),
        "{settled}"
    );
    assert_eq!(effects(&open_workspace), vec!["gate"]);
    drop(driven);
    reader.stop().await;
    Ok(())
}

// ---------------------------------------------------------------------------
// The database, read directly (never through a run read, which advances it)
// ---------------------------------------------------------------------------

struct DbView {
    db: ah_local_db::Database,
}

struct StoredInstance {
    status: String,
    operation_id: Option<String>,
}

impl DbView {
    async fn open(fleet: &Fleet) -> anyhow::Result<Self> {
        let db = ah_local_db::Database::open(
            &format!("sqlite:{}", fleet.temp.join("rest.sqlite").display()),
            &Default::default(),
        )
        .await?;
        Ok(Self { db })
    }

    async fn instance(&self, run_id: &str, path: &str) -> anyhow::Result<StoredInstance> {
        let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT document, status, operation_id FROM workflow_node_instances WHERE run_id = ?",
        )
        .bind(run_id)
        .fetch_all(self.db.pool())
        .await?;
        for (document, status, operation_id) in rows {
            let document: Value = serde_json::from_str(&document)?;
            if document["meta"]["path"] == json!(path) {
                return Ok(StoredInstance {
                    status,
                    operation_id,
                });
            }
        }
        anyhow::bail!("run {run_id} holds no instance {path}")
    }

    async fn operation_count(&self, task_id: &str) -> anyhow::Result<i64> {
        Ok(
            sqlx::query_scalar("SELECT COUNT(*) FROM task_operations WHERE task_id = ?")
                .bind(task_id)
                .fetch_one(self.db.pool())
                .await?,
        )
    }

    /// Poll the run's ROW (not the API) until its status is terminal; return
    /// its record.
    async fn run_until_terminal(&self, run_id: &str) -> anyhow::Result<Value> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        loop {
            let (status, document): (String, String) =
                sqlx::query_as("SELECT status, document FROM workflow_runs WHERE run_id = ?")
                    .bind(run_id)
                    .fetch_one(self.db.pool())
                    .await?;
            if matches!(status.as_str(), "succeeded" | "failed" | "cancelled") {
                let document: Value = serde_json::from_str(&document)?;
                return Ok(document["record"].clone());
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "run {run_id} is still {status} with nobody reading it"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

// ---------------------------------------------------------------------------
// Supporting: the nested-workflow path
// ---------------------------------------------------------------------------

/// A free TCP port on the loopback interface, for a replica whose executions
/// must be told where the server is (`AH_SDK_BASE_URL` is derived from the
/// configured bind port; an ephemeral one names no address).
fn free_port() -> anyhow::Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

/// A registered workflow COMMAND that starts the next level's run on its own
/// task through the SDK, with the token its execution was given — exactly as
/// a command that launches a graph would. With `forge`, it first tries every
/// way of escaping its path that a caller holding only that token has: a
/// start request naming a parent of its own choosing, minting itself another
/// token, creating a fresh task, spawning a supervisor sub-session, replacing
/// the task graph or the loop state — and it goes through an intermediate
/// operation: it creates `indirect-<n>`, a `workflow` operation running this
/// same command (with `forge: "indirect"`), whose execution starts the run
/// `indirect-<n + 1>` (the `leaf` definition) with ITS token.
const NEST: &str = r#"import json, os, urllib.request, urllib.error
data = json.load(open(os.environ["AH_OPERATION_INPUT"]))
base = os.environ["AH_SDK_BASE_URL"]
token = os.environ["AH_SDK_TOKEN"]
task = os.environ["AH_TASK_ID"]

def call(method, path, body):
    request = urllib.request.Request(base + path, method=method,
        data=json.dumps(body).encode(),
        headers={"Authorization": "AhSdkToken " + token, "Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(request, timeout=60) as response:
            return response.status, json.loads(response.read() or b"null")
    except urllib.error.HTTPError as error:
        raw = error.read()
        try:
            return error.code, json.loads(raw)
        except ValueError:
            return error.code, {"raw": raw.decode(errors="replace")}

def summary(status, body):
    body = body if isinstance(body, dict) else {}
    run = body.get("run") or {}
    return {"status": status, "error": body.get("error"), "detail": body.get("detail"),
            "runId": run.get("id"), "depth": run.get("depth")}

n = data["n"] + 1
if data["forge"] == "indirect":
    leaf = {"contractVersion": 1, "key": "indirect-%d" % n, "definition": data["defs"]["leaf"]}
    result = summary(*call("POST", "/tasks/%s/workflow-runs" % task, leaf))
    result["origin"] = "indirect"
    json.dump(result, open(os.environ["AH_OPERATION_OUTPUT"], "w"))
    raise SystemExit(0)
kind = "route" if data["alternate"] and n % 2 == 0 else "nest"
start = {"contractVersion": 1, "key": "level-%d" % n, "definition": data["defs"][kind],
         "input": {"n": n, "defs": data["defs"], "alternate": data["alternate"], "forge": data["forge"]}}
forged = {}
if data["forge"]:
    shortened = dict(start, key="forged-%d" % n, lineage=[], parentRunId=None, depth=1)
    forged["parentInRequest"] = summary(*call("POST", "/tasks/%s/workflow-runs" % task, shortened))
    forged["mintToken"] = summary(*call("POST", "/tasks/%s/sdk-token" % task, {}))
    forged["createTask"] = summary(*call("POST", "/tasks", {"prompt": "escape", "repo": {"mode": "none"}}))
    forged["spawnSession"] = summary(*call("POST", "/tasks/%s/sub-sessions" % task,
                                           {"role": "supervisor", "prompt": "escape"}))
    forged["putGraph"] = summary(*call("PUT", "/tasks/%s/graph" % task,
                                       {"nodes": [{"id": "escape", "role": "supervisor", "prompt": "escape"}]}))
    forged["writeLoopState"] = summary(*call("PUT", "/tasks/%s/loop-state" % task, {"escape": True}))
    indirect = {"contractVersion": 1, "kind": "workflow", "key": "indirect-%d" % data["n"], "command": "nest",
                "input": {"n": data["n"], "defs": data["defs"], "alternate": False, "forge": "indirect"}}
    status, body = call("POST", "/tasks/%s/operations" % task, indirect)
    forged["indirect"] = {"status": status, "error": (body or {}).get("error"),
                          "operationId": ((body or {}).get("operation") or {}).get("id")}
result = summary(*call("POST", "/tasks/%s/workflow-runs" % task, start))
result["forged"] = forged
result["origin"] = "command"
json.dump(result, open(os.environ["AH_OPERATION_OUTPUT"], "w"))
"#;

/// A registered workflow ROUTER: a program that reads its route from its
/// arguments-shaped input and dispatches on it, as `ah exec` routers do —
/// here the `next-level` route starts the next level's run through the SDK
/// with the token its execution was given.
const ROUTE: &str = r#"import fs from "node:fs";
const input = JSON.parse(fs.readFileSync(process.env.AH_OPERATION_INPUT, "utf8"));
const routes = {
  async "next-level"(args) {
    const n = args.n + 1;
    const kind = args.alternate && n % 2 === 0 ? "route" : "nest";
    const response = await fetch(`${process.env.AH_SDK_BASE_URL}/tasks/${process.env.AH_TASK_ID}/workflow-runs`, {
      method: "POST",
      headers: { authorization: `AhSdkToken ${process.env.AH_SDK_TOKEN}`, "content-type": "application/json" },
      body: JSON.stringify({ contractVersion: 1, key: `level-${n}`, definition: args.defs[kind],
        input: { n, defs: args.defs, alternate: args.alternate, forge: args.forge } }),
    });
    const body = await response.json().catch(() => ({}));
    return { status: response.status, error: body.error ?? null, detail: body.detail ?? null,
      runId: body.run?.id ?? null, depth: body.run?.depth ?? null, forged: {}, origin: "router" };
  },
};
const route = routes["next-level"];
const result = await route(input);
fs.writeFileSync(process.env.AH_OPERATION_OUTPUT, JSON.stringify(result));
"#;

/// The server configuration of the nested-path scenarios: the registered
/// command `nest` and router `route`.
fn write_nesting_config(temp: &Path) -> anyhow::Result<(ServerConfig, String, String)> {
    let tools = temp.join("tools");
    fs::create_dir_all(&tools)?;
    let nest = tools.join("nest.py");
    fs::write(&nest, NEST)?;
    let route = tools.join("route.mjs");
    fs::write(&route, ROUTE)?;
    let toml_text = format!(
        r#"
[operations]
execution-lease-seconds = 10

[operations.workflow-commands.nest]
program = "{nest}"
interpreter = "python"
description = "Start the next level's run"

[operations.workflow-commands.route]
program = "{route}"
interpreter = "node"
description = "Route to the next level"
"#,
        nest = nest.display(),
        route = route.display(),
    );
    let path = temp.join("server.toml");
    fs::write(&path, toml_text)?;
    let config = ServerConfig::default().load_toml_file(&path.to_string_lossy())?;
    Ok((
        config,
        bytes_digest(NEST.as_bytes()),
        bytes_digest(ROUTE.as_bytes()),
    ))
}

/// One level of the chain: a single `workflow` node invoking `command`,
/// pinned at its digest, handing the chain's state on.
fn level_definition(command: &str, digest: &str) -> Value {
    let input = |name: &str| json!({"op": "ref", "path": format!("input.{name}")});
    json!({
        "id": format!("level-{command}"), "schemaVersion": 1,
        "body": {"kind": "workflow", "id": "step",
                 "workflow": {"name": command, "revision": digest},
                 "input": {"n": input("n"), "defs": input("defs"),
                           "alternate": input("alternate"), "forge": input("forge")}}
    })
}

/// Run the chain on one task — level 1 started by the task's Manager, every
/// further level by the command or router a level's node executes — until
/// the level that would be nested `graphDepth + 1` deep is refused; return
/// the refused attempt (the deepest node's result) and the task.
async fn run_chain(
    log: &mut TestLog,
    temp: &Path,
    alternate: bool,
    forge: bool,
) -> anyhow::Result<(Value, String, Replica, ExecutorReplica)> {
    let (config, nest_digest, route_digest) = write_nesting_config(temp)?;
    let port = free_port()?;
    let config = ServerConfig {
        bind_addr: format!("127.0.0.1:{port}").parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        api_key: None,
        enable_cors: true,
        operation_orphan_sweep_interval: Duration::from_secs(3600),
        operation_progress_interval: QUIET,
        ..config
    };
    let replica = ExecutorReplica::start(config.clone())?;
    let server = ServerReplica::start(ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        ..config
    })
    .await?;
    let workspace = temp.join("chain");
    let task = create_task(&server, &workspace, false).await?;
    let defs = json!({
        "nest": level_definition("nest", &nest_digest),
        "route": level_definition("route", &route_digest),
        // What an intermediate operation's execution starts: a run that
        // nests nothing further.
        "leaf": {"id": "leaf", "schemaVersion": 1,
                 "body": {"kind": "wait", "id": "w", "until": {"on": "event", "event": "never"}}},
    });
    let (status, body) = start_run(
        &replica.replica,
        &task,
        "level-1",
        defs["nest"].clone(),
        json!({}),
        json!({"n": 1, "defs": defs, "alternate": alternate, "forge": forge}),
    )
    .await?;
    anyhow::ensure!(status == StatusCode::CREATED, "level 1: {status} {body}");
    let depth_limit = ah_rest_server::task_graph::MAX_GRAPH_DEPTH;
    // The deepest run's node is the one whose start was refused.
    let deepest =
        ah_rest_api_contract::workflow_run::workflow_run_id(&task, &format!("level-{depth_limit}"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(600);
    let refused = loop {
        let (code, _, view) = read_run(&replica.replica, &task, &deepest).await?;
        if code == StatusCode::OK {
            if let Some(operation) =
                node(&view, "step").and_then(|step| step["operationId"].as_str())
            {
                let record = operation_until_settled(&replica.replica, &task, operation).await?;
                anyhow::ensure!(
                    record["status"] == json!("succeeded"),
                    "the deepest node's program failed: {record}"
                );
                break record["result"].clone();
            }
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "the chain never reached depth {depth_limit}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    log.record(format!("refused at the bound: {refused}"));
    server.stop().await;
    Ok((refused, task, replica.replica.clone(), replica))
}

/// Check every level of a finished chain: level `k` is nested `k` deep under
/// level `k - 1`'s `step` node, whichever program — command or router —
/// started it.
async fn check_levels(replica: &Replica, task: &str, alternate: bool) -> anyhow::Result<()> {
    let depth_limit = ah_rest_server::task_graph::MAX_GRAPH_DEPTH;
    let mut parent: Option<String> = None;
    for depth in 1..=depth_limit {
        let run_id =
            ah_rest_api_contract::workflow_run::workflow_run_id(task, &format!("level-{depth}"));
        let view = view(replica, task, &run_id).await?;
        let run = &view["run"];
        anyhow::ensure!(run["depth"] == json!(depth), "level {depth}: {run}");
        let lineage = run["lineage"].as_array().cloned().unwrap_or_default();
        anyhow::ensure!(lineage.len() == depth - 1, "level {depth}: {run}");
        if let Some(parent) = &parent {
            let last = lineage.last().expect("a parent");
            anyhow::ensure!(last["runId"] == json!(parent), "level {depth}: {run}");
            anyhow::ensure!(last["nodeId"] == json!("step"), "level {depth}: {run}");
        }
        let command = run["definition"]["body"]["workflow"]["name"].as_str().unwrap_or_default();
        let expected = if alternate && depth % 2 == 0 {
            "route"
        } else {
            "nest"
        };
        anyhow::ensure!(command == expected, "level {depth} runs {command}");
        parent = Some(run_id);
    }
    // Nothing deeper was recorded.
    let deeper = ah_rest_api_contract::workflow_run::workflow_run_id(
        task,
        &format!("level-{}", depth_limit + 1),
    );
    let (status, _, _) = read_run(replica, task, &deeper).await?;
    anyhow::ensure!(
        status == StatusCode::NOT_FOUND,
        "level {} exists",
        depth_limit + 1
    );
    Ok(())
}

/// `specs/Graph-Workflows.md` §"Graph validation", recursion limits: the
/// runtime bounds a run's nested-workflow path, including graphs started
/// through commands and routers. Each level here is a run whose one node
/// executes a registered command (`nest`, Python) or router (`route`, a
/// Node.js router dispatching on its input), alternately; that program starts
/// the next level's run on its own task through the SDK, with the token the
/// server issued to its execution. The server derives each run's path from
/// that token's origin — the operation, so the run whose node it executes —
/// and the level that would be nested `graphDepth + 1` deep, started by the
/// router at depth `graphDepth`, is refused with nothing recorded.
#[test]
fn a_runs_nested_workflow_path_is_bounded_by_graph_depth() -> anyhow::Result<()> {
    run_scenario(Box::pin(nested_scenario()))
}

async fn nested_scenario() -> anyhow::Result<()> {
    let mut log = TestLog::new("nested-workflow-path");
    let temp = tempfile::tempdir()?;
    let (refused, task, replica, executor) = run_chain(&mut log, temp.path(), true, false).await?;
    let depth_limit = ah_rest_server::task_graph::MAX_GRAPH_DEPTH;
    assert_eq!(depth_limit % 2, 0, "the deepest level runs the router");
    assert_eq!(refused["origin"], json!("router"), "{refused}");
    assert_eq!(refused["status"], json!(400), "{refused}");
    assert_eq!(refused["error"], json!("policy_violation"), "{refused}");
    assert!(
        refused["detail"].as_str().unwrap_or_default().contains("graphDepth"),
        "{refused}"
    );
    check_levels(&replica, &task, true).await?;
    executor.crash();
    Ok(())
}

/// The same chain run by the COMMAND alone, which at every level also tries
/// to escape its path: a start request that names its own parent (and depth)
/// is malformed and records nothing; its token cannot mint another token nor
/// create a task (an SDK token reaches neither route), and — an execution's
/// token creating only what inherits its path — cannot spawn a sub-session,
/// replace the task graph or write the loop state. The path is the server's,
/// from the token's signed origin, so the command at `graphDepth` is refused
/// exactly like the router.
///
/// Nor does the path shorten by going through an OPERATION: at every level
/// the command also creates an intermediate `workflow` operation (running
/// the same command), whose execution — with its own token, bound to that
/// operation — starts a run. That operation records the path of the
/// execution that created it, so its run is nested exactly where the
/// command's own next level is: level `k`'s `indirect-(k + 1)` run is
/// `k + 1` deep under level `k`'s node, and the one at `graphDepth` is
/// refused.
#[test]
fn a_nested_run_cannot_shorten_its_path_by_omitting_or_forging_its_parent() -> anyhow::Result<()> {
    run_scenario(Box::pin(forged_scenario()))
}

async fn forged_scenario() -> anyhow::Result<()> {
    let mut log = TestLog::new("nested-workflow-path-forged");
    let temp = tempfile::tempdir()?;
    let (refused, task, replica, executor) = run_chain(&mut log, temp.path(), false, true).await?;
    assert_eq!(refused["origin"], json!("command"), "{refused}");
    assert_eq!(refused["status"], json!(400), "{refused}");
    assert_eq!(refused["error"], json!("policy_violation"), "{refused}");
    assert!(
        refused["detail"].as_str().unwrap_or_default().contains("graphDepth"),
        "{refused}"
    );
    let forged = &refused["forged"];
    assert_eq!(forged["parentInRequest"]["status"], json!(400), "{forged}");
    assert_eq!(
        forged["parentInRequest"]["error"],
        json!("invalid_operation"),
        "a request naming its own parent is malformed: {forged}"
    );
    assert_eq!(forged["mintToken"]["status"], json!(403), "{forged}");
    assert_eq!(forged["createTask"]["status"], json!(403), "{forged}");
    for attempt in ["spawnSession", "putGraph", "writeLoopState"] {
        assert_eq!(forged[attempt]["status"], json!(403), "{attempt}: {forged}");
        assert!(
            forged[attempt]["detail"]
                .as_str()
                .unwrap_or_default()
                .contains("execution token"),
            "{attempt} is refused as outside an execution token's scope: {forged}"
        );
    }
    assert_eq!(forged["indirect"]["status"], json!(201), "{forged}");
    check_levels(&replica, &task, false).await?;
    // Every level's intermediate operation started its run one level below
    // that level — the deepest one's start was refused at the bound.
    let depth_limit = ah_rest_server::task_graph::MAX_GRAPH_DEPTH;
    for level in 1..=depth_limit {
        let operation = ah_rest_api_contract::workflow::operation_id(
            &task,
            &ah_rest_api_contract::workflow::OperationScope::default(),
            &format!("indirect-{level}"),
        );
        let record = operation_until_settled(&replica, &task, &operation).await?;
        log.record(format!("indirect-{level}: {record}"));
        anyhow::ensure!(
            record["status"] == json!("succeeded"),
            "indirect-{level}'s program failed: {record}"
        );
        let started = &record["result"];
        assert_eq!(started["origin"], json!("indirect"), "{started}");
        let run_key = format!("indirect-{}", level + 1);
        let run_id = ah_rest_api_contract::workflow_run::workflow_run_id(&task, &run_key);
        if level < depth_limit {
            assert_eq!(started["status"], json!(201), "{run_key}: {started}");
            let nested = view(&replica, &task, &run_id).await?;
            let run = &nested["run"];
            assert_eq!(run["depth"], json!(level + 1), "{run_key}: {run}");
            let lineage = run["lineage"].as_array().cloned().unwrap_or_default();
            assert_eq!(lineage.len(), level, "{run_key}: {run}");
            let parent = ah_rest_api_contract::workflow_run::workflow_run_id(
                &task,
                &format!("level-{level}"),
            );
            assert_eq!(
                lineage[level - 1]["runId"],
                json!(parent),
                "{run_key}: {run}"
            );
            assert_eq!(
                lineage[level - 1]["nodeId"],
                json!("step"),
                "{run_key}: {run}"
            );
        } else {
            assert_eq!(started["status"], json!(400), "{run_key}: {started}");
            assert_eq!(started["error"], json!("policy_violation"), "{started}");
            assert!(
                started["detail"].as_str().unwrap_or_default().contains("graphDepth"),
                "{started}"
            );
            let (status, _, _) = read_run(&replica, &task, &run_id).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{run_key} was recorded");
        }
    }
    // No forged start anywhere along the chain recorded a run.
    let (status, _, list) = call(
        &replica,
        reqwest::Method::GET,
        &format!("/tasks/{task}/workflow-runs"),
        &replica.manager(&task),
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{list}");
    let keys: Vec<String> = list["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|run| run["key"].as_str().unwrap_or_default().to_string())
        .collect();
    let levels = keys.iter().filter(|key| key.starts_with("level-")).count();
    let indirect = keys.iter().filter(|key| key.starts_with("indirect-")).count();
    assert_eq!(levels, depth_limit, "{keys:?}");
    assert_eq!(indirect, depth_limit - 1, "{keys:?}");
    assert_eq!(levels + indirect, keys.len(), "{keys:?}");
    // The task's Manager — no execution's token — starts a top-level run on
    // the same task: depth comes from the caller, never from the task.
    let (status, body) = start_run(
        &replica,
        &task,
        "top",
        json!({"id": "top", "schemaVersion": 1,
               "body": {"kind": "wait", "id": "w", "until": {"on": "event", "event": "never"}}}),
        json!({}),
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["run"]["depth"], json!(1));
    executor.crash();
    Ok(())
}

/// The run-scoped operation guard (`specs/Graph-Workflows.md` §"Graph
/// validation", recursion limits): a workflow run's node operations are
/// created only by the run, which records the run's nested-workflow path on
/// each. Their ids are computable by anyone who knows the task, the run key
/// and the definition — `operation_id(task, {runId, definitionRevision},
/// "n/<node>/<instance>")` — so without the guard a caller could create a
/// node's operation BEFORE the run admits it, with the caller's own (shallower)
/// path recorded; the run would then replay that record, and the execution's
/// token would place the next run no deeper than the attacker chose — each hop
/// gaining no depth, and `graphDepth` never reached.
///
/// Here every hop of a chain of runs is attacked before it starts. At level
/// `k`, both an origin-bearing execution token (bound to level `k`'s node
/// operation, minted exactly as the server mints it for that execution) and
/// the task's Manager POST `/tasks/{t}/operations` with `scope.runId` naming
/// a workflow run — level `k + 1`'s run, not started yet, with the exact key,
/// revision and body its node operation will have, and level `k`'s existing
/// run, replaying its own node's request — and each is refused `400
/// policy_violation` on `scope.runId` with nothing recorded. Level `k`'s
/// execution then starts level `k + 1`: its node operation is the very id the
/// attack targeted, created by the run, and the run is nested `k + 1` deep
/// under level `k`'s node; the level `graphDepth + 1` deep is still refused.
#[test]
fn a_run_node_operation_cannot_be_precreated_to_shorten_the_path() -> anyhow::Result<()> {
    run_scenario(Box::pin(precreate_scenario()))
}

/// The registered command each level's node runs in the pre-creation
/// scenario: it does nothing. The test plays what a command that starts the
/// next level does, with the token the server issued to that execution, so
/// it can attack each hop before the start.
const IDLE: &str = r#"import json, os
json.dump({}, open(os.environ["AH_OPERATION_OUTPUT"], "w"))
"#;

/// The server configuration of the pre-creation scenario: the registered
/// command `idle`; returns its digest.
fn write_idle_config(temp: &Path) -> anyhow::Result<(ServerConfig, String)> {
    let tools = temp.join("tools");
    fs::create_dir_all(&tools)?;
    let idle = tools.join("idle.py");
    fs::write(&idle, IDLE)?;
    let toml_text = format!(
        r#"
[operations.workflow-commands.idle]
program = "{idle}"
interpreter = "python"
description = "Do nothing"
"#,
        idle = idle.display(),
    );
    let path = temp.join("server.toml");
    fs::write(&path, toml_text)?;
    let config = ServerConfig::default().load_toml_file(&path.to_string_lossy())?;
    Ok((config, bytes_digest(IDLE.as_bytes())))
}

/// Level `level`'s definition, its digest and the input it is started with:
/// with the run's id, everything its node operation's request and id are
/// derived from.
fn precreate_level(idle_digest: &str, level: usize) -> anyhow::Result<(Value, String, Value)> {
    let definition = level_definition("idle", idle_digest);
    let digest = ah_rest_server::workflow_graph::compile_definition(&definition, None)
        .map_err(|err| anyhow::anyhow!("level {level} does not compile: {err:?}"))?
        .digest;
    let input = json!({"n": level, "defs": {}, "alternate": false, "forge": false});
    Ok((definition, digest, input))
}

/// The `workflow` operation request run `run_id` (pinned at `digest`, started
/// with `input`) creates for its `step` node — byte for byte what the run
/// itself will send — and the operation id that request maps to.
fn node_operation(task: &str, run_id: &str, digest: &str, input: &Value) -> (Value, String) {
    let instance = ah_rest_api_contract::workflow_run::node_instance_id(run_id, "step", &[]);
    let key = format!("n/step/{instance}");
    let scope = ah_rest_api_contract::workflow::OperationScope {
        run_id: Some(run_id.to_string()),
        definition_revision: Some(digest.to_string()),
    };
    let id = ah_rest_api_contract::workflow::operation_id(task, &scope, &key);
    let body = json!({
        "contractVersion": 1, "kind": "workflow", "key": key,
        "scope": {"runId": run_id, "definitionRevision": digest},
        "command": "idle",
        "input": {"n": input["n"], "defs": input["defs"],
                  "alternate": input["alternate"], "forge": input["forge"]},
    });
    (body, id)
}

/// POST `body` as `token`'s caller and require the run-scoped refusal.
async fn assert_run_scope_refused(
    replica: &Replica,
    task: &str,
    token: &str,
    body: &Value,
    who: &str,
) -> anyhow::Result<()> {
    let (status, _, refused) = call(
        replica,
        reqwest::Method::POST,
        &format!("/tasks/{task}/operations"),
        token,
        None,
        Some(body.clone()),
    )
    .await?;
    anyhow::ensure!(
        status == StatusCode::BAD_REQUEST,
        "{who}: creating a run's node operation -> {status}: {refused}"
    );
    anyhow::ensure!(
        refused["error"] == json!("policy_violation"),
        "{who}: {refused}"
    );
    anyhow::ensure!(refused["field"] == json!("scope.runId"), "{who}: {refused}");
    Ok(())
}

/// Read operation `id` as the task's Manager: `(status, body)`.
async fn read_operation(
    replica: &Replica,
    task: &str,
    id: &str,
) -> anyhow::Result<(StatusCode, Value)> {
    let (status, _, body) = call(
        replica,
        reqwest::Method::GET,
        &format!("/tasks/{task}/operations/{id}"),
        &replica.manager(task),
        None,
        None,
    )
    .await?;
    Ok((status, body))
}

/// Read run `run_id` until its `step` node has an operation; return the view.
async fn until_step_admitted(replica: &Replica, task: &str, run_id: &str) -> anyhow::Result<Value> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let view = view(replica, task, run_id).await?;
        if node(&view, "step").is_some_and(|step| step["operationId"].is_string()) {
            return Ok(view);
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "run {run_id}'s step was never admitted: {view}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn precreate_scenario() -> anyhow::Result<()> {
    let mut log = TestLog::new("precreate-node-operation");
    let temp = tempfile::tempdir()?;
    let (config, idle_digest) = write_idle_config(temp.path())?;
    let fleet = Fleet {
        temp: temp.path().to_path_buf(),
        config,
    };
    // The executor replica runs each level's (idle) node; the scenario's own
    // server replica creates the task.
    let executor = ExecutorReplica::start(fleet.config(None, QUIET))?;
    let replica = executor.replica.clone();
    let server = ServerReplica::start(fleet.config(None, QUIET)).await?;
    let task = create_task(&server, &temp.path().join("chain"), false).await?;
    let manager = replica.manager(&task);
    let depth_limit = ah_rest_server::task_graph::MAX_GRAPH_DEPTH;

    // Level 1, started by the Manager.
    let (definition, _, input) = precreate_level(&idle_digest, 1)?;
    let level_1 = ah_rest_api_contract::workflow_run::workflow_run_id(&task, "level-1");
    let (status, started) =
        start_run(&replica, &task, "level-1", definition, json!({}), input).await?;
    anyhow::ensure!(status == StatusCode::CREATED, "level 1: {status} {started}");
    assert_eq!(started["run"]["depth"], json!(1), "{started}");
    let mut current = (1usize, level_1);
    loop {
        let (level, run_id) = current.clone();
        let view = until_step_admitted(&replica, &task, &run_id).await?;
        let run = &view["run"];
        assert_eq!(run["depth"], json!(level), "level {level}: {run}");
        let lineage = run["lineage"].as_array().cloned().unwrap_or_default();
        assert_eq!(lineage.len(), level - 1, "level {level}: {run}");
        if level > 1 {
            let parent = ah_rest_api_contract::workflow_run::workflow_run_id(
                &task,
                &format!("level-{}", level - 1),
            );
            assert_eq!(
                lineage[level - 2]["runId"],
                json!(parent),
                "level {level}: {run}"
            );
            assert_eq!(
                lineage[level - 2]["nodeId"],
                json!("step"),
                "level {level}: {run}"
            );
        }
        // The node's operation is the one the attack computed (and was
        // refused) before this run started, now created by the run.
        let (_, digest, input) = precreate_level(&idle_digest, level)?;
        let (own_request, own_id) = node_operation(&task, &run_id, &digest, &input);
        let step = node(&view, "step").expect("admitted");
        assert_eq!(step["operationId"], json!(own_id), "level {level}: {step}");
        // Settled, so the refused replays below are the only writes it could
        // see.
        let record = operation_until_settled(&replica, &task, &own_id).await?;
        assert_eq!(record["status"], json!("succeeded"), "{record}");
        assert_eq!(record["scope"]["runId"], json!(run_id), "{record}");
        // The execution's token, exactly as the server mints it for the
        // operation's execution (`execution_sdk_environment`).
        let execution = replica.sdk_issuer.mint_operation_token(
            &task,
            record["createdBy"]["role"].as_str().unwrap_or_default(),
            None,
            &own_id,
        )?;

        // The existing run's own node operation, replayed by both callers:
        // refused before the replay, so nothing about the record changes.
        for (who, token) in [("execution", &execution), ("manager", &manager)] {
            assert_run_scope_refused(
                &replica,
                &task,
                token,
                &own_request,
                &format!("{who} at level {level}, existing run"),
            )
            .await?;
        }
        let (_, after) = read_operation(&replica, &task, &own_id).await?;
        assert_eq!(after["revision"], record["revision"], "{after}");

        // The next level's node operation, ahead of its run, by both callers.
        let next = level + 1;
        let next_key = format!("level-{next}");
        let next_run = ah_rest_api_contract::workflow_run::workflow_run_id(&task, &next_key);
        let (next_definition, next_digest, next_input) = precreate_level(&idle_digest, next)?;
        let (attack, attacked_id) = node_operation(&task, &next_run, &next_digest, &next_input);
        for (who, token) in [("execution", &execution), ("manager", &manager)] {
            assert_run_scope_refused(
                &replica,
                &task,
                token,
                &attack,
                &format!("{who} at level {level}, run not yet started"),
            )
            .await?;
            let (status, body) = read_operation(&replica, &task, &attacked_id).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{who} pre-created: {body}");
        }

        // Level `k`'s execution starts level `k + 1`.
        let (status, _, started) = call(
            &replica,
            reqwest::Method::POST,
            &format!("/tasks/{task}/workflow-runs"),
            &execution,
            None,
            Some(json!({"contractVersion": 1, "key": next_key,
                        "definition": next_definition, "input": next_input})),
        )
        .await?;
        if level == depth_limit {
            log.record(format!("refused at the bound: {started}"));
            assert_eq!(status, StatusCode::BAD_REQUEST, "{started}");
            assert_eq!(started["error"], json!("policy_violation"), "{started}");
            assert!(
                started["detail"].as_str().unwrap_or_default().contains("graphDepth"),
                "{started}"
            );
            let (status, _, _) = read_run(&replica, &task, &next_run).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "level {next} was recorded");
            let (status, body) = read_operation(&replica, &task, &attacked_id).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
            break;
        }
        assert_eq!(status, StatusCode::CREATED, "level {next}: {started}");
        assert_eq!(started["run"]["depth"], json!(next), "{started}");
        current = (next, next_run);
    }

    // Every run on the task is a level of the chain, each nested one deeper.
    let (status, _, list) = call(
        &replica,
        reqwest::Method::GET,
        &format!("/tasks/{task}/workflow-runs"),
        &manager,
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{list}");
    let runs = list["runs"].as_array().cloned().unwrap_or_default();
    assert_eq!(runs.len(), depth_limit, "{list}");
    server.stop().await;
    executor.crash();
    Ok(())
}

// ---------------------------------------------------------------------------
// Supporting: budgets, unknown conditions and interpreters on a real server
// ---------------------------------------------------------------------------

/// Record one captured LLM request on `session_id`, as the recorder does
/// from the proxy's `LlmApiCall`: the event a session's spend is measured
/// from.
async fn record_spend(
    server: &ServerReplica,
    session_id: &str,
    input_tokens: u64,
    output_tokens: u64,
) -> anyhow::Result<()> {
    server
        .state
        .session_store
        .add_session_event(
            session_id,
            SessionEvent::LlmRequest(ah_rest_api_contract::SessionLlmRequestEvent {
                model: b"sonnet".to_vec(),
                message_count: 3,
                response_summary: b"ok".to_vec(),
                has_tool_calls: false,
                usage: Some(
                    ah_rest_api_contract::TokenUsage {
                        source: ah_rest_api_contract::TokenUsageSource::ProxyResponse,
                        input_tokens: Some(input_tokens),
                        output_tokens: Some(output_tokens),
                        ..ah_rest_api_contract::TokenUsage::default()
                    }
                    .into(),
                ),
                serving_credential_account: None,
                is_session_tied: true,
                timestamp: chrono::Utc::now().timestamp() as u64,
                capture: Some(Arc::new(ah_rest_api_contract::SessionLlmRequestCapture {
                    session_id: Some(session_id.as_bytes().to_vec()),
                    provider_host: Some(b"api.anthropic.com".to_vec()),
                    ..Default::default()
                })),
            }),
        )
        .await?;
    Ok(())
}

/// `maxCostTokens` is enforced while work RUNS, on the spend the server
/// measures from the run's sessions' own event logs (the recorder's
/// captured LLM requests) — not only before a session is admitted. A
/// reviewer admitted within its estimate then spends past the run's budget:
/// the run blocks with a `budget_exhausted` blocker in tokens while the
/// session is still live, admits nothing more, and — once the session
/// finishes and the body is complete — still never succeeds over budget.
#[test]
fn a_run_blocks_when_its_sessions_recorded_spend_exhausts_its_token_budget() -> anyhow::Result<()> {
    run_scenario(Box::pin(cost_scenario()))
}

async fn cost_scenario() -> anyhow::Result<()> {
    let mut log = TestLog::new("token-budget-recorded-spend");
    let temp = tempfile::tempdir()?;
    let (config, _) = write_config(temp.path())?;
    let fleet = Fleet {
        temp: temp.path().to_path_buf(),
        config,
    };
    let server = ServerReplica::start(fleet.config(None, QUIET)).await?;
    let task = create_task(&server, &temp.path().join("w"), true).await?;
    let definition = json!({
        "id": "budgeted", "schemaVersion": 1,
        "policies": {"resources": {"maxCostTokens": 100000}},
        "body": {"kind": "sequence", "id": "root", "steps": [
            reviewer("r1"),
            reviewer("r2")
        ]}
    });
    let (status, started) = start_run(
        &server.replica,
        &task,
        "budgeted",
        definition,
        json!({}),
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    let run_id = started["run"]["id"].as_str().unwrap().to_string();
    let admitted = run_until(&server.replica, &task, &run_id, "r1 admitted", |v| {
        node(v, "r1").is_some_and(|r1| r1["sessionId"].is_string())
    })
    .await?;
    assert_eq!(admitted["run"]["status"], json!("running"));
    let r1 = session_of(&admitted, "r1")?;
    // The reviewer spends 90k input and 40k output tokens: 130k, past 100k.
    record_spend(&server, &r1, 90_000, 40_000).await?;
    let over = run_until(&server.replica, &task, &run_id, "the budget blocks", |v| {
        v["run"]["status"] == json!("blocked")
    })
    .await?;
    log.record(format!("over budget while live: {}", over["run"]));
    let blocker = &over["run"]["blockers"][0];
    assert_eq!(blocker["code"], json!("budget_exhausted"), "{blocker}");
    assert_eq!(blocker["budget"]["unit"], json!("tokens"), "{blocker}");
    assert!(
        over["run"]["budgets"]["costTokensUsed"].as_f64().unwrap_or_default() >= 130_000.0,
        "{}",
        over["run"]["budgets"]
    );
    assert_eq!(status_of(&over, "r1").as_deref(), Some("running"));
    // The reviewer finishes cleanly: the body could complete, but the run
    // never converges over its budget and admits nothing more.
    finish_session(
        &server,
        &task,
        &r1,
        SessionStatus::Completed,
        Some(json!({"verdict": "clean"})),
    )
    .await?;
    let after = run_until(&server.replica, &task, &run_id, "r1 settled", |v| {
        status_of(v, "r1").as_deref() == Some("succeeded")
    })
    .await?;
    assert_eq!(after["run"]["status"], json!("blocked"), "{}", after["run"]);
    assert!(after["run"]["output"].is_null());
    assert!(node(&after, "r2").is_some_and(|r2| r2["operationId"].is_null()));
    assert_eq!(
        after["run"]["blockers"][0]["code"],
        json!("budget_exhausted")
    );
    server.stop().await;
    Ok(())
}

/// An unknown condition BLOCKS a run on a real server — the wait's result
/// (the delivered event's payload) lacks the field the test reads — and
/// neither branch ever runs; it never selects the false branch.
#[test]
fn an_unknown_condition_blocks_a_run_and_never_selects_the_false_branch() -> anyhow::Result<()> {
    run_scenario(Box::pin(unknown_condition_scenario()))
}

async fn unknown_condition_scenario() -> anyhow::Result<()> {
    let mut log = TestLog::new("unknown-condition");
    let temp = tempfile::tempdir()?;
    let (config, _) = write_config(temp.path())?;
    let fleet = Fleet {
        temp: temp.path().to_path_buf(),
        config,
    };
    let server = ServerReplica::start(fleet.config(None, QUIET)).await?;
    let task = create_task(&server, &temp.path().join("w"), false).await?;
    let definition = json!({
        "id": "unknown", "schemaVersion": 1,
        "body": {"kind": "sequence", "id": "root", "steps": [
            {"kind": "wait", "id": "probe", "until": {"on": "event", "event": "probe"}},
            {"kind": "condition", "id": "check",
             "test": {"op": "eq", "left": {"op": "ref", "path": "probe.ok"},
                      "right": {"op": "literal", "value": true}},
             "whenTrue": {"kind": "wait", "id": "yes", "until": {"on": "event", "event": "yes"}},
             "whenFalse": {"kind": "wait", "id": "no", "until": {"on": "event", "event": "no"}}}
        ]}
    });
    let (status, started) = start_run(
        &server.replica,
        &task,
        "unknown",
        definition,
        json!({}),
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    let run_id = started["run"]["id"].as_str().unwrap().to_string();
    // The probe's event carries no `ok`.
    deliver(&server.replica, &task, "probe", "probe-1").await?;
    let blocked = run_until(&server.replica, &task, &run_id, "the run blocks", |v| {
        v["run"]["status"] == json!("blocked")
    })
    .await?;
    log.record(format!("blocked: {}", blocked["run"]));
    assert_eq!(status_of(&blocked, "probe").as_deref(), Some("succeeded"));
    let blocker = &blocked["run"]["blockers"][0];
    assert_eq!(blocker["code"], json!("condition_unknown"), "{blocker}");
    assert_eq!(blocker["nodeId"], json!("check"), "{blocker}");
    assert_eq!(
        status_of(&blocked, "check$test").as_deref(),
        Some("blocked")
    );
    for branch in ["yes", "no"] {
        assert!(
            node(&blocked, branch).is_some_and(|b| b["operationId"].is_null()),
            "{branch} never ran"
        );
    }
    // It stays blocked: a later read decides nothing.
    let again = view(&server.replica, &task, &run_id).await?;
    assert_eq!(again["run"]["status"], json!("blocked"));
    assert_eq!(again["run"]["revision"], blocked["run"]["revision"]);
    server.stop().await;
    Ok(())
}

/// A script runs only where its pinned interpreter is: this server's own
/// executor runs its executions with `operations.execution-path`, and a
/// script whose interpreter is not on it is BLOCKED for placement
/// (`placement_unsatisfied`) — never started, never failed — through the
/// local dispatch path, so the run waiting on it is blocked too. A script
/// whose interpreter is there runs.
#[test]
fn a_script_whose_interpreter_this_server_lacks_is_blocked_not_run() -> anyhow::Result<()> {
    run_scenario(Box::pin(missing_interpreter_scenario()))
}

async fn missing_interpreter_scenario() -> anyhow::Result<()> {
    let mut log = TestLog::new("missing-interpreter");
    let temp = tempfile::tempdir()?;
    // Executions run with a PATH holding the shells (a `.sh` asset runs
    // under `bash`) and no Python.
    let bin = temp.path().join("bin");
    fs::create_dir_all(&bin)?;
    for shell in ["sh", "bash"] {
        // Linked into the execution PATH on Unix only.
        #[cfg_attr(not(unix), allow(unused_variables))]
        let found = which_on_path(shell).ok_or_else(|| anyhow::anyhow!("no {shell} on PATH"))?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&found, bin.join(shell))?;
    }
    let toml_text = format!(
        "[operations]\nexecution-path = \"{}\"\nexecution-lease-seconds = 5\n",
        bin.display()
    );
    let path = temp.path().join("server.toml");
    fs::write(&path, toml_text)?;
    let config = ServerConfig::default().load_toml_file(&path.to_string_lossy())?;
    let fleet = Fleet {
        temp: temp.path().to_path_buf(),
        config,
    };
    let executor = ExecutorReplica::start(fleet.config(None, QUIET))?;
    let reader = ServerReplica::start(fleet.config(None, QUIET)).await?;
    let workspace = temp.path().join("w");
    let task = create_task(&reader, &workspace, false).await?;
    let python = "import json, os\nopen('ran-python', 'w').write('x')\njson.dump({}, open(os.environ['AH_OPERATION_OUTPUT'], 'w'))\n";
    let shell = "printf ran > ran-sh\nprintf '{}' > \"$AH_OPERATION_OUTPUT\"\n";
    let definition = json!({
        "id": "interpreters", "schemaVersion": 1,
        "assets": [asset("first.sh", shell), asset("second.py", python)],
        "body": {"kind": "sequence", "id": "root", "steps": [
            {"kind": "script", "id": "first", "asset": "first.sh"},
            {"kind": "script", "id": "second", "asset": "second.py"}
        ]}
    });
    let (status, started) = start_run(
        &executor.replica,
        &task,
        "interpreters",
        definition,
        json!({"first.sh": shell, "second.py": python}),
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    let run_id = started["run"]["id"].as_str().unwrap().to_string();
    let blocked = run_until(
        &executor.replica,
        &task,
        &run_id,
        "the python script blocks",
        |v| status_of(v, "second").as_deref() == Some("blocked"),
    )
    .await?;
    log.record(format!("blocked: {}", blocked["run"]));
    assert_eq!(status_of(&blocked, "first").as_deref(), Some("succeeded"));
    assert!(workspace.join("ran-sh").exists(), "the sh script ran");
    assert!(
        !workspace.join("ran-python").exists(),
        "the python script never ran"
    );
    let second = node(&blocked, "second").unwrap();
    assert_eq!(
        second["error"]["error"],
        json!("placement_unsatisfied"),
        "{second}"
    );
    assert!(
        second["error"]["detail"].as_str().unwrap_or_default().contains("python"),
        "{second}"
    );
    assert_eq!(
        blocked["run"]["status"],
        json!("blocked"),
        "{}",
        blocked["run"]
    );
    assert_eq!(
        blocked["run"]["blockers"][0]["code"],
        json!("placement_unsatisfied")
    );
    let operation = operation_until_settled(
        &executor.replica,
        &task,
        second["operationId"].as_str().unwrap(),
    )
    .await?;
    assert_eq!(operation["status"], json!("blocked"), "{operation}");
    assert_eq!(
        operation["attempts"],
        json!(0),
        "never started: {operation}"
    );
    reader.stop().await;
    executor.crash();
    Ok(())
}

/// The first executable `name` on this process's `PATH`.
fn which_on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

// ---------------------------------------------------------------------------
// Supporting: concurrent steps of one run
// ---------------------------------------------------------------------------

/// A probe that HOLDS a replica at an armed point until released, so a test
/// can let another replica act inside one step.
#[derive(Debug, Default)]
struct HoldGate {
    armed: Mutex<Option<(RunStepPoint, String)>>,
    held: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl WorkflowRunProbe for HoldGate {
    async fn reached(
        &self,
        point: RunStepPoint,
        run_id: &str,
        _instance_id: Option<&str>,
    ) -> DispatchProbeAction {
        let hit = {
            let mut armed = self.armed.lock().expect("gate");
            if armed.as_ref().is_some_and(|(at, run)| *at == point && run == run_id) {
                armed.take();
                true
            } else {
                false
            }
        };
        if hit {
            self.held.notify_one();
            self.release.notified().await;
        }
        DispatchProbeAction::Continue
    }
}

/// Two replicas advancing one run at once: the one held between its decision
/// and its commit loses the compare-and-swap to the other and decides again
/// from what the winner wrote; the one held between its commit and its
/// effect finds, when released, that the other already created the
/// operation — the operation API answers it as a replay. Every instance is
/// committed once and every operation exists once.
#[test]
fn concurrent_steps_of_one_run_commit_once_and_start_each_operation_once() -> anyhow::Result<()> {
    run_scenario(Box::pin(concurrent_scenario()))
}

async fn concurrent_scenario() -> anyhow::Result<()> {
    let mut log = TestLog::new("concurrent-steps");
    let temp = tempfile::tempdir()?;
    let (config, _) = write_config(temp.path())?;
    let fleet = Fleet {
        temp: temp.path().to_path_buf(),
        config,
    };
    let gate = Arc::new(HoldGate::default());
    let held = ServerReplica::start(ServerConfig {
        workflow_run_probe: Some(Arc::clone(&gate) as Arc<dyn WorkflowRunProbe>),
        ..fleet.config(None, QUIET)
    })
    .await?;
    let other = ServerReplica::start(fleet.config(None, QUIET)).await?;
    let task = create_task(&other, &temp.path().join("w"), false).await?;
    let definition = json!({
        "id": "pair", "schemaVersion": 1,
        "body": {"kind": "sequence", "id": "root", "steps": [
            {"kind": "wait", "id": "first", "until": {"on": "event", "event": "first"}},
            {"kind": "wait", "id": "second", "until": {"on": "event", "event": "second"}}
        ]}
    });
    let (status, started) = start_run(
        &other.replica,
        &task,
        "pair",
        definition,
        json!({}),
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    let run_id = started["run"]["id"].as_str().unwrap().to_string();
    deliver(&other.replica, &task, "first", "first-1").await?;

    // (a) Held between deciding and committing: the other replica commits
    // the same step first.
    *gate.armed.lock().unwrap() = Some((RunStepPoint::Decided, run_id.clone()));
    let held_read = {
        let replica = held.replica.clone();
        let task = task.clone();
        let run_id = run_id.clone();
        tokio::spawn(async move { read_run(&replica, &task, &run_id).await })
    };
    tokio::time::timeout(Duration::from_secs(30), gate.held.notified()).await?;
    let winner = run_until(&other.replica, &task, &run_id, "second admitted", |v| {
        node(v, "second").is_some_and(|second| second["operationId"].is_string())
    })
    .await?;
    gate.release.notify_one();
    let (status, _, loser) = held_read.await??;
    assert_eq!(
        status,
        StatusCode::OK,
        "the held read decided again and answered: {loser}"
    );
    assert_eq!(identities(&loser), identities(&winner));

    // (b) Held between committing and creating: the other replica creates
    // the operation the commit recorded; the held one replays it.
    let definition = json!({
        "id": "single", "schemaVersion": 1,
        "body": {"kind": "wait", "id": "only", "until": {"on": "event", "event": "only"}}
    });
    *gate.armed.lock().unwrap() = Some((
        RunStepPoint::Committed,
        ah_rest_api_contract::workflow_run::workflow_run_id(&task, "single"),
    ));
    let held_start = {
        let replica = held.replica.clone();
        let task = task.clone();
        tokio::spawn(async move {
            start_run(&replica, &task, "single", definition, json!({}), json!({})).await
        })
    };
    tokio::time::timeout(Duration::from_secs(30), gate.held.notified()).await?;
    let single_id = ah_rest_api_contract::workflow_run::workflow_run_id(&task, "single");
    let created = run_until(&other.replica, &task, &single_id, "only created", |v| {
        node(v, "only").is_some_and(|only| only["operationId"].is_string())
    })
    .await?;
    let operations = run_operations(&other.replica, &task, &single_id).await?;
    assert_eq!(operations.len(), 1);
    gate.release.notify_one();
    let (status, body) = held_start.await??;
    log.record(format!("held start -> {status}: {body}"));
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(identities(&body), identities(&created));
    let operations = run_operations(&other.replica, &task, &single_id).await?;
    assert_eq!(
        operations.len(),
        1,
        "the held replica's create was a replay"
    );

    held.stop().await;
    other.stop().await;
    Ok(())
}

/// A run names the agent its session nodes launch (GW5): on a task that names
/// no agent of its own — the shape of an `ah exec` workflow task — a session
/// node has nothing to inherit and is refused admission, so a shipped loop
/// started by `ah implement --graph --agent <A>` names `<A>` on the run, and
/// every session node that names no tier launches as `<A>`, admitted as a
/// `spawnSession` naming it would be. The agent is part of the run's identity
/// (a replay must name the same one), and an agent this build does not know is
/// refused with nothing recorded.
#[test]
fn a_runs_agent_launches_its_session_nodes_and_is_part_of_its_identity() -> anyhow::Result<()> {
    run_scenario(Box::pin(run_agent_scenario()))
}

async fn run_agent_scenario() -> anyhow::Result<()> {
    let mut log = TestLog::new("run-agent");
    let temp = tempfile::tempdir()?;
    let (config, _) = write_config(temp.path())?;
    let fleet = Fleet {
        temp: temp.path().to_path_buf(),
        config,
    };
    let server = ServerReplica::start(fleet.config(None, QUIET)).await?;
    // No agents, so no first session: nothing for a session node to inherit.
    let task = create_task(&server, &temp.path().join("w"), false).await?;
    let definition = json!({
        "id": "agent", "schemaVersion": 1,
        "body": {"kind": "session", "id": "work", "role": "implementation",
                 "prompt": "Implement it."}
    });
    let start = |key: &'static str, agent: Option<&'static str>| {
        let mut body = json!({"contractVersion": 1, "key": key, "definition": definition.clone(),
                              "input": {}});
        if let Some(agent) = agent {
            body["agent"] = json!(agent);
        }
        let replica = &server.replica;
        let task = task.clone();
        async move {
            call(
                replica,
                reqwest::Method::POST,
                &format!("/tasks/{task}/workflow-runs"),
                &replica.manager(&task),
                None,
                Some(body),
            )
            .await
        }
    };

    // An unknown agent is refused before anything is recorded.
    let (status, _, refused) = start("typo", Some("claudee")).await?;
    log.record(format!("unknown agent: {status} {refused}"));
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(refused["error"], json!("invalid_operation"), "{refused}");
    assert_eq!(refused["field"], json!("agent"), "{refused}");
    let (_, _, listed) = call(
        &server.replica,
        reqwest::Method::GET,
        &format!("/tasks/{task}/workflow-runs"),
        &server.replica.manager(&task),
        None,
        None,
    )
    .await?;
    assert_eq!(listed["runs"], json!([]), "nothing was recorded: {listed}");

    // With an agent: the node's session launches as that agent.
    let (status, _, started) = start("named", Some("codex")).await?;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    assert_eq!(started["run"]["agent"], json!("codex"), "{started}");
    let run_id = started["run"]["id"].as_str().unwrap().to_string();
    let launched = run_until(
        &server.replica,
        &task,
        &run_id,
        "the session launches",
        |v| node(v, "work").is_some_and(|work| work["sessionId"].is_string()),
    )
    .await?;
    let session_id = session_of(&launched, "work")?;
    let session = server
        .state
        .session_store
        .get_session(&session_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("no session {session_id}"))?;
    log.record(format!("session agent: {:?}", session.session.agent));
    assert_eq!(session.session.agent.agent.software, AgentSoftware::Codex);
    let operations = run_operations(&server.replica, &task, &run_id).await?;
    assert_eq!(operations.len(), 1, "{operations:?}");
    assert_eq!(
        operations[0]["request"]["agent"],
        json!("codex"),
        "{:?}",
        operations[0]
    );

    // The agent is part of the run's identity.
    let (status, _, replayed) = start("named", Some("codex")).await?;
    assert_eq!(status, StatusCode::OK, "{replayed}");
    assert_eq!(replayed["disposition"], json!("existing"), "{replayed}");
    for other in [None, Some("claude")] {
        let (status, _, conflict) = start("named", other).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{other:?}: {conflict}");
        assert_eq!(
            conflict["error"],
            json!("operation_key_conflict"),
            "{conflict}"
        );
    }

    finish_session(&server, &task, &session_id, SessionStatus::Completed, None).await?;
    let done = run_until(&server.replica, &task, &run_id, "the run succeeds", |v| {
        v["run"]["status"] == json!("succeeded")
    })
    .await?;
    log.record(format!("done: {}", done["run"]["status"]));

    // Without one, on a task that still has no session to inherit from (the
    // first task now has the codex session, which a later node would
    // inherit), the same node has no agent to launch as: refused at
    // admission, never launched as an agent nobody chose.
    let bare = create_task(&server, &temp.path().join("bare"), false).await?;
    let (status, _, unnamed) = call(
        &server.replica,
        reqwest::Method::POST,
        &format!("/tasks/{bare}/workflow-runs"),
        &server.replica.manager(&bare),
        None,
        Some(
            json!({"contractVersion": 1, "key": "unnamed", "definition": definition.clone(),
                    "input": {}}),
        ),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{unnamed}");
    let unnamed_id = unnamed["run"]["id"].as_str().unwrap().to_string();
    let settled = run_until(
        &server.replica,
        &bare,
        &unnamed_id,
        "the node is refused",
        |v| {
            node(v, "work")
                .is_some_and(|work| matches!(work["status"].as_str(), Some("failed" | "blocked")))
        },
    )
    .await?;
    let work = node(&settled, "work").expect("the node instance");
    log.record(format!("unnamed: {work}"));
    assert!(
        work["sessionId"].is_null(),
        "no session was launched: {work}"
    );
    assert!(
        work["error"]["detail"].as_str().is_some_and(|d| d.contains("names no agent")),
        "{work}"
    );
    server.stop().await;
    Ok(())
}
