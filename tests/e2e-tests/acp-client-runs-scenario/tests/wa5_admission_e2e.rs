// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA5 end to end: one admission path for every existing caller
//! (`specs/Execution-Profiles.md` § "Admission", "Caller adapters"; campaign
//! `milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org`).
//!
//! A real `ah-rest-server` (in process, its production dependencies, its task
//! executor and its scheduled-task runner, a SQLite database file) serves
//! execution profiles from its database configuration (the
//! `execution-profiles` fragment) for a workspace enrolled in its catalog. The
//! workspace is the shared multi-repository fixture with local bare `file://`
//! remotes (`ah_repo::test_helpers::multi_repo`); its source was resolved
//! beforehand by the project materializer (the plain Git adapter `ah`
//! serves), so admission plans the dependency closure purely from the
//! recorded snapshot. Every caller — `POST /api/v1/tasks`, a schedule
//! occurrence, an SDK sub-session, a GW1 session operation — persists the
//! contract it was admitted under, which these tests read back over REST
//! (`GET /api/v1/{tasks,sessions}/{id}/execution-contract`).
//!
//! The test driver ([`Driver`]) launches the same settings through every
//! adapted caller and compares what each persisted.
//!
//! # Mocks
//!
//! None. Agents are `mock-agent` (the repository's scripted ACP agent) with a
//! scenario file; no LLM provider is configured or reached. The crash window
//! of the retry test is produced by running the production admission and
//! persist (`ah_rest_server::admission`) and stopping before the task row,
//! exactly the writes a server that stopped there leaves.

#![cfg(target_os = "linux")]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use acp_client_runs_scenario::test_daemon::ScopedTestDaemonEnvironment;
use ah_local_db::{ConfigFragmentsStore, FragmentScope, NewConfigFragment};
use ah_project_materializer::protocol::{PROTOCOL_VERSION, SourceSpec};
use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};
use ah_project_materializer::{
    PreparerDirs, PreparerOptions, ProjectMaterializerClient, ProjectMaterializerPreparer,
    capability,
};
use ah_repo::test_helpers::multi_repo::{GitLayout, WorkspaceFixture};
use ah_rest_api_contract::{
    CreateWorkspaceRequest, DiagnosticCode, EnrollWorkspaceRequest, ExecutionContractRecord,
    LaunchCallerKind, WorkspaceSourceRef,
};
use ah_rest_client::RestClient;
use ah_rest_client::auth::AuthConfig;
use ah_rest_server::Server;
use ah_rest_server::config::{ExecutionConfig, ServerConfig};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::side_effects::SideEffectCounters;
use ah_rest_server::state::AppState;
use reqwest::StatusCode;
use serde_json::{Value, json};

const MEMBERSHIP: &str = ".agents/projects.toml";
/// The organization of a local, single-user server.
const ORG: &str = "00000000-0000-0000-0000-000000000000";

// ---------------------------------------------------------------------------
// Logging, Git and the `ah` binary
// ---------------------------------------------------------------------------

/// The per-test log, reported on failure.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/wa5");
        std::fs::create_dir_all(&dir).expect("log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log");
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

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git").args(args).current_dir(dir).output().expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A plain Git checkout the sessions run in.
fn launch_repository(dir: &Path) {
    std::fs::create_dir_all(dir).expect("launch repository");
    git(dir, &["init", "--quiet", "--initial-branch=main"]);
    git(dir, &["config", "user.email", "wa5@test.local"]);
    git(dir, &["config", "user.name", "WA5"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    std::fs::write(dir.join("README.md"), "launch target\n").expect("readme");
    git(dir, &["add", "README.md"]);
    git(dir, &["commit", "--quiet", "-m", "init"]);
}

fn ah_binary() -> PathBuf {
    PathBuf::from(ah_core::agent_executor::ah_full_path().expect("locate the ah binary"))
}

fn plain_git(ah: &Path) -> ProjectMaterializerDescriptor {
    ProjectMaterializerDescriptor {
        id: "plain-git".to_string(),
        argv: vec![
            ah.display().to_string(),
            "__project-materializer".to_string(),
            "plain-git".to_string(),
        ],
        protocol_version: PROTOCOL_VERSION,
        config: None,
        required_capabilities: vec![
            capability::NETWORK_FETCH.to_string(),
            capability::CREDENTIALS_REPOSITORY.to_string(),
        ],
        origin: DescriptorOrigin::Builtin,
    }
}

// ---------------------------------------------------------------------------
// The server
// ---------------------------------------------------------------------------

struct RunningServer {
    url: String,
    state: AppState,
    side_effects: Arc<SideEffectCounters>,
    abort_handles: Vec<tokio::task::AbortHandle>,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        for handle in &self.abort_handles {
            handle.abort();
        }
    }
}

impl RunningServer {
    fn api(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.url)
    }

    fn db(&self) -> &ah_local_db::Database {
        self.state.db.as_ref()
    }
}

async fn start_server(
    dir: &Path,
    materializer_dir: &Path,
    max_concurrent_sessions: Option<usize>,
) -> RunningServer {
    let recordings_dir = dir.join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("recordings");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        database_path: dir.join("server.sqlite").display().to_string(),
        recordings_dir: Some(recordings_dir),
        execution: ExecutionConfig {
            project_materializer_dir: Some(materializer_dir.to_path_buf()),
            max_concurrent_sessions,
            ..ExecutionConfig::default()
        },
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new(config.clone())
        .await
        .expect("server dependencies");
    let (state, mut abort_handles) = deps.into_state_with_abort_handles();
    let side_effects = Arc::clone(&state.side_effects);
    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let url = format!("http://{}", bound.local_addr());
    let serving = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    abort_handles.push(serving.abort_handle());
    RunningServer {
        url,
        state,
        side_effects,
        abort_handles,
    }
}

async fn set_profiles(server: &RunningServer, profiles: Value) {
    ConfigFragmentsStore::for_database(server.db())
        .upsert_fragment(
            ORG,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "execution-profiles".to_string(),
                document: json!({ "execution-profiles": profiles }),
                enforced: Vec::new(),
                updated_by: Some("wa5-test".to_string()),
            },
        )
        .await
        .expect("profile fragment");
}

async fn send(
    method: reqwest::Method,
    url: &str,
    body: Option<&Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut request = reqwest::Client::new().request(method, url);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    if let Some(body) = body {
        request = request.json(body);
    }
    let response = request.send().await.expect("request");
    let status = response.status();
    let text = response.text().await.expect("body");
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

async fn post(url: &str, body: &Value) -> (StatusCode, Value) {
    send(reqwest::Method::POST, url, Some(body), &[]).await
}

async fn task_contract(server: &RunningServer, task_id: &str) -> ExecutionContractRecord {
    let (status, body) = send(
        reqwest::Method::GET,
        &server.api(&format!("/tasks/{task_id}/execution-contract")),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "task {task_id}'s contract: {body}");
    serde_json::from_value(body).expect("a contract record")
}

async fn session_contract(server: &RunningServer, session_id: &str) -> ExecutionContractRecord {
    let (status, body) = send(
        reqwest::Method::GET,
        &server.api(&format!("/sessions/{session_id}/execution-contract")),
        None,
        &[],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "session {session_id}'s contract: {body}"
    );
    serde_json::from_value(body).expect("a contract record")
}

async fn session_status(server: &RunningServer, session_id: &str) -> String {
    let (_, body) = send(
        reqwest::Method::GET,
        &server.api(&format!("/sessions/{session_id}")),
        None,
        &[],
    )
    .await;
    body["status"].as_str().unwrap_or_default().to_string()
}

async fn wait_until<F, Fut>(timeout: Duration, what: &str, mut done: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + timeout;
    loop {
        if done().await {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn count_rows(server: &RunningServer, sql: &str) -> i64 {
    let row: (i64,) = sqlx::query_as(sql).fetch_one(server.db().pool()).await.expect(sql);
    row.0
}

// ---------------------------------------------------------------------------
// The environment: workspace fixture, resolved snapshot, enrolled workspace
// ---------------------------------------------------------------------------

/// What every test runs against.
struct Environment {
    log: TestLog,
    temp: tempfile::TempDir,
    fixture: WorkspaceFixture,
    commit: String,
    ah: PathBuf,
}

impl Environment {
    /// Set the process environment (before any thread exists: nextest runs
    /// each test in its own process) and build the workspace fixture.
    fn new(name: &str) -> Self {
        let mut log = TestLog::new(name);
        let temp = tempfile::tempdir().expect("temp dir");
        // The workspace: project `web` holds `app`, which depends on `lib`.
        let fixture = WorkspaceFixture::builder()
            .member("app")
            .member("lib")
            .member("tool")
            .project("web", &["app"])
            .project("tools", &["tool"])
            .depends_on("app", "lib")
            .git_layout(GitLayout::ClonesCache)
            .build()
            .expect("fixture");
        let commit = fixture.commit_membership(MEMBERSHIP).expect("membership");
        log.line(format!("workspace source commit {commit}"));
        let ah = ah_binary();
        std::env::set_var("GIT_CONFIG_GLOBAL", fixture.git_config());
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
        std::env::set_var("GIT_TERMINAL_PROMPT", "0");
        std::env::set_var("AH_BIN", &ah);
        // Worktrees and caches of the launches stay under the test directory.
        let cache = temp.path().join("cache");
        std::fs::create_dir_all(&cache).expect("cache directory");
        std::env::set_var("AH_CACHE_HOME", &cache);
        std::env::set_var("XDG_CACHE_HOME", &cache);
        Self {
            log,
            temp,
            fixture,
            commit,
            ah,
        }
    }

    fn dir(&self) -> &Path {
        self.temp.path()
    }

    fn materializer_dir(&self) -> PathBuf {
        self.dir().join("project-materializers")
    }

    fn launch_dir(&self) -> PathBuf {
        self.dir().join("launch")
    }

    /// A scenario file `mock-agent` plays: one reply after `delay_ms`.
    fn scenario(&self, name: &str, delay_ms: u64) -> PathBuf {
        let path = self.dir().join(format!("{name}.yaml"));
        std::fs::write(
            &path,
            format!(
                "name: {name}\ntimeline:\n  - userInputs:\n      - relativeTime: 0\n        \
                 input: 'go'\n        expectedResponse:\n          sessionId: '{name}'\n          \
                 stopReason: end_turn\n  - sessionStart:\n      sessionId: '{name}'\n  - \
                 llmResponse:\n      - assistant:\n          - relativeTime: {delay_ms}\n            \
                 content: 'done'\nexpect:\n  stopReason: end_turn\n"
            ),
        )
        .expect("scenario");
        path
    }

    /// The agents a launch runs: `mock-agent` playing `scenario`.
    fn agents(scenario: &Path) -> Value {
        json!([{
            "agent": { "software": "acp", "version": "test" },
            "model": "test-model",
            "acp_stdio_launch_command": {
                "binary": "mock-agent",
                "args": ["--disable-follower", "--scenario", scenario.display().to_string()],
            },
        }])
    }

    /// Resolve the workspace source (as a launch or `ah workspace
    /// materialize` would have), so admission plans the closure purely.
    async fn resolve_source(&self) {
        let preparer = ProjectMaterializerPreparer::new(
            ProjectMaterializerClient::new(plain_git(&self.ah)).expect("client"),
            PreparerDirs {
                cache_dir: self.materializer_dir().join("cache"),
                state_dir: self.materializer_dir().join("state"),
            },
            PreparerOptions::default(),
        );
        let root = dunce::canonicalize(&self.fixture.root).expect("root");
        let snapshot = preparer
            .resolve(&SourceSpec {
                repository: root.display().to_string(),
                revision: "HEAD".to_string(),
            })
            .await
            .expect("resolve the workspace source");
        assert_eq!(snapshot.source.commit, self.commit);
    }

    /// Enroll the workspace `product` at the fixture's commit; its identity.
    async fn enroll(&self, server: &RunningServer) -> String {
        let client = RestClient::from_url(&server.url, AuthConfig::default()).expect("client");
        let workspace = client
            .create_workspace(&CreateWorkspaceRequest {
                name: "product".to_string(),
            })
            .await
            .expect("create the workspace");
        client
            .enroll_workspace(
                &workspace.id,
                &EnrollWorkspaceRequest {
                    name: "product".to_string(),
                    source: WorkspaceSourceRef {
                        kind: "root".to_string(),
                        repository: Some(".".to_string()),
                        path: Some(".agents/workspace.toml".to_string()),
                    },
                    revision: Some(self.commit.clone()),
                },
            )
            .await
            .expect("enroll the workspace");
        workspace.id
    }
}

/// Launches the same settings through every adapted caller.
struct Driver<'a> {
    server: &'a RunningServer,
}

impl Driver<'_> {
    /// `POST /api/v1/tasks` with `request` (and an `Idempotency-Key`).
    async fn manual(&self, request: &Value, key: Option<&str>) -> (StatusCode, Value) {
        let headers: Vec<(&str, &str)> =
            key.map(|k| vec![("Idempotency-Key", k)]).unwrap_or_default();
        send(
            reqwest::Method::POST,
            &self.server.api("/tasks"),
            Some(request),
            &headers,
        )
        .await
    }

    /// A schedule whose task target is `request`, fired once through the
    /// server's scheduled-task runner; the occurrence's run row.
    async fn schedule(&self, name: &str, request: &Value, timeout_secs: Option<u32>) -> Value {
        let (status, created) = post(
            &self.server.api("/scheduled-tasks"),
            &json!({
                "name": name,
                "schedule": {
                    "trigger": { "kind": "cron", "expression": "0 0 1 1 *" },
                    "timezone": "UTC",
                    "jitter_secs": 0,
                },
                "target": { "kind": "task", "task_payload_json": request },
                "concurrency_policy": "Allow",
                "timeout_secs": timeout_secs,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let id = created["id"].as_str().expect("schedule id").to_string();
        // Make the schedule due now. The runner fires due rows by their
        // `next_fire_at` (a REST-triggered run row is not dispatched by it),
        // which is how a real occurrence reaches the dispatcher; it polls
        // every few seconds.
        let store = ah_local_db::ScheduledTasksStore::new(self.server.db().pool());
        let mut task = store.get_task(ORG, &id).await.expect("read").expect("the schedule");
        task.next_fire_at = Some(chrono::Utc::now());
        store.update_task(&task).await.expect("make the schedule due");
        let url = self.server.api(&format!("/scheduled-tasks/{id}/runs"));
        let deadline = Instant::now() + Duration::from_secs(90);
        let run = loop {
            let (_, body) = send(reqwest::Method::GET, &url, None, &[]).await;
            let fired = body["items"]
                .as_array()
                .and_then(|items| {
                    items.iter().find(|run| {
                        run["target_task_id"].is_string() || run["state"] == json!("Failed")
                    })
                })
                .cloned();
            if let Some(run) = fired {
                break run;
            }
            assert!(
                Instant::now() < deadline,
                "the occurrence never dispatched: {body}"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        };
        assert!(
            run["target_task_id"].is_string(),
            "the occurrence created no task: {run}"
        );
        run
    }

    /// An SDK sub-session of `task_id`.
    async fn sub_session(&self, task_id: &str, token: &str, body: &Value) -> (StatusCode, Value) {
        send(
            reqwest::Method::POST,
            &self.server.api(&format!("/tasks/{task_id}/sub-sessions")),
            Some(body),
            &[("Authorization", &format!("AhSdkToken {token}"))],
        )
        .await
    }

    /// A GW1 session operation of `task_id`.
    async fn operation(&self, task_id: &str, token: &str, body: &Value) -> (StatusCode, Value) {
        send(
            reqwest::Method::POST,
            &self.server.api(&format!("/tasks/{task_id}/operations")),
            Some(body),
            &[("Authorization", &format!("AhSdkToken {token}"))],
        )
        .await
    }
}

/// The profile every parity test launches: workspace `product`, project
/// `web` (whose closure adds `lib` as a dependency of `app`), a repository,
/// capability and credential grant, `mock-agent`, in place in `launch_dir`.
fn triage_profile(env: &Environment, scenario: &Path) -> Value {
    json!({
        "workspace": "product",
        "projects": ["web"],
        "repositories": ["app", "lib"],
        "capabilities": ["issues.read", "issues.comment"],
        "credential-refs": ["tracker-bot"],
        "agents": Environment::agents(scenario),
        "workspace-path": env.launch_dir().display().to_string(),
        "working-copy-mode": "in_place",
    })
}

fn launch_of(profile: &str, extra: Value) -> Value {
    let mut request = json!({
        "prompt": "go",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "text", "flavor": "native" },
        "agents": [],
        "executionProfile": { "profile": profile },
    });
    if let (Some(base), Some(extra)) = (request.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            base.insert(key.clone(), value.clone());
        }
    }
    request
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Real server/executor. A manual launch and a schedule occurrence with
/// equivalent settings persist identical resolved contracts, apart from
/// caller-owned fields, and keep occurrence IDs.
#[test]
fn e2e_wa5_manual_and_scheduled_admission_parity() {
    let mut env = Environment::new("e2e_wa5_manual_and_scheduled_admission_parity");
    runtime().block_on(async {
        let mut daemon =
            ScopedTestDaemonEnvironment::install(env.dir(), env.ah.clone()).expect("daemon scope");
        launch_repository(&env.launch_dir());
        env.resolve_source().await;
        let server = start_server(env.dir(), &env.materializer_dir(), None).await;
        let workspace = env.enroll(&server).await;
        let scenario = env.scenario("parity", 100);
        let mut nightly = triage_profile(&env, &scenario);
        nightly.as_object_mut().expect("object").remove("max-runtime");
        set_profiles(
            &server,
            json!({ "triage": triage_profile(&env, &scenario), "nightly": nightly }),
        )
        .await;
        let driver = Driver { server: &server };

        // --- Same settings, no timeout. ---
        let request = launch_of("triage", json!({}));
        let (status, manual) = driver.manual(&request, None).await;
        env.log.line(format!("manual: {status} {manual}"));
        assert_eq!(status, StatusCode::CREATED, "{manual}");
        let manual = task_contract(&server, manual["task_id"].as_str().expect("task")).await;
        env.log.line(format!(
            "manual contract: {}",
            serde_json::to_string_pretty(&manual).unwrap()
        ));
        // Vacuity: the contract is the profile's, with its closure pinned.
        assert_eq!(manual.caller.kind, LaunchCallerKind::Manual);
        assert_eq!(manual.contract.profile.as_deref(), Some("triage"));
        assert_eq!(
            manual.contract.workspace.as_ref().map(|w| w.id.as_str()),
            Some(workspace.as_str())
        );
        let closure = manual.contract.closure.as_ref().expect("the closure is pinned");
        assert_eq!(
            closure.repositories.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec!["app", "lib"]
        );
        assert!(closure.repositories.iter().all(|r| r.commit.len() == 40));
        assert_eq!(closure.source_commit, env.commit);

        let run = driver.schedule("triage-nightly", &request, None).await;
        env.log.line(format!("occurrence: {run}"));
        let task_id = run["target_task_id"].as_str().expect("task");
        let scheduled = task_contract(&server, task_id).await;
        env.log.line(format!(
            "scheduled contract: {}",
            serde_json::to_string_pretty(&scheduled).unwrap()
        ));
        assert_eq!(
            scheduled.digest, manual.digest,
            "the occurrence and the manual launch admit the same contract"
        );
        assert_eq!(scheduled.contract, manual.contract);
        // Caller-owned: who launched, and the occurrence identity.
        assert_eq!(scheduled.caller.kind, LaunchCallerKind::Schedule);
        let run_id = run["id"].as_str().expect("run id");
        let schedule_id = run["scheduled_task_id"].as_str().expect("schedule id");
        assert_eq!(
            scheduled.caller.reference.as_deref(),
            Some(format!("{schedule_id}/{run_id}").as_str()),
            "the contract keeps the occurrence ID"
        );
        assert_eq!(
            scheduled.idempotency_key.as_deref(),
            Some(format!("scheduled-task-run:{run_id}").as_str())
        );
        assert_eq!(
            scheduled.task_id.as_deref(),
            Some(task_id),
            "the run row names the task"
        );

        // --- With a timeout: the schedule's `timeout_secs` is the contract's
        // `max-runtime`, as an explicit override is for a manual launch. ---
        let request = launch_of("nightly", json!({}));
        let run = driver.schedule("nightly-timeout", &request, Some(1_200)).await;
        let scheduled = task_contract(&server, run["target_task_id"].as_str().expect("task")).await;
        assert_eq!(
            scheduled.contract.fields.max_runtime.as_deref(),
            Some("20m")
        );
        assert_eq!(
            scheduled.origins["max-runtime"],
            vec![ah_rest_api_contract::FieldOrigin::Inline {
                field: "ScheduledTask.timeout_secs".to_string()
            }]
        );
        let mut overridden = request.clone();
        overridden["executionProfile"]["overrides"] = json!({ "max-runtime": "20m" });
        let (status, manual) = driver.manual(&overridden, None).await;
        assert_eq!(status, StatusCode::CREATED, "{manual}");
        let manual = task_contract(&server, manual["task_id"].as_str().expect("task")).await;
        assert_eq!(manual.digest, scheduled.digest);

        // Negative control: different settings are a different contract.
        let mut other = overridden.clone();
        other["executionProfile"]["overrides"] = json!({ "max-runtime": "25m" });
        let (status, created) = driver.manual(&other, None).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let other = task_contract(&server, created["task_id"].as_str().expect("task")).await;
        assert_ne!(other.digest, manual.digest);

        drop(server);
        daemon.cleanup().expect("daemon cleanup");
    });
}

/// Real server/executor. An SDK sub-session and a GW1 session operation with
/// settings equivalent to a manual launch persist the same resolved
/// contract, apart from caller-owned fields. The operation's
/// `task_operations` row references it, and a spawn naming a `launchSlot`
/// carries the slot's settings from the task's envelope.
#[test]
fn e2e_wa5_sdk_sub_session_and_gw1_operation_parity() {
    let mut env = Environment::new("e2e_wa5_sdk_sub_session_and_gw1_operation_parity");
    runtime().block_on(async {
        let mut daemon =
            ScopedTestDaemonEnvironment::install(env.dir(), env.ah.clone()).expect("daemon scope");
        launch_repository(&env.launch_dir());
        env.resolve_source().await;
        let server = start_server(env.dir(), &env.materializer_dir(), None).await;
        env.enroll(&server).await;
        let scenario = env.scenario("sdk", 100);
        set_profiles(
            &server,
            json!({ "triage": triage_profile(&env, &scenario) }),
        )
        .await;
        let driver = Driver { server: &server };

        // The task (the manual launch the children are compared with): the
        // profile, with a sub-session envelope declaring a `review` slot.
        let request = launch_of(
            "triage",
            json!({ "sub_session_launch": { "slots": { "review": { "account": "work" } } } }),
        );
        let (status, created) = driver.manual(&request, None).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let task_id = created["task_id"].as_str().expect("task").to_string();
        let manual = task_contract(&server, &task_id).await;
        env.log.line(format!(
            "manual: {}",
            serde_json::to_string_pretty(&manual).unwrap()
        ));
        assert!(
            manual.contract.fields.sub_sessions.is_some(),
            "the envelope is in the contract"
        );
        let token = server.state.sdk_tokens.mint_manager_token(&task_id).expect("token");

        // --- An SDK sub-session. ---
        let (status, spawned) = driver
            .sub_session(
                &task_id,
                &token,
                &json!({ "role": "implementation", "prompt": "implement it" }),
            )
            .await;
        env.log.line(format!("spawned: {status} {spawned}"));
        assert_eq!(status, StatusCode::CREATED, "{spawned}");
        let child = session_contract(&server, spawned["id"].as_str().expect("session")).await;
        env.log.line(format!(
            "sub-session: {}",
            serde_json::to_string_pretty(&child).unwrap()
        ));
        assert_eq!(
            child.digest, manual.digest,
            "the sub-session admits the task's contract"
        );
        assert_eq!(child.caller.kind, LaunchCallerKind::SubSession);
        assert_eq!(
            child.parent_contract_id.as_deref(),
            Some(manual.id.as_str())
        );
        assert_ne!(
            child.id, manual.id,
            "the child's admission is its own record"
        );

        // --- A GW1 session operation. ---
        let (status, started) = driver
            .operation(
                &task_id,
                &token,
                &json!({
                    "contractVersion": 1,
                    "kind": "session",
                    "key": "wa5/implement",
                    "role": "implementation",
                    "prompt": "implement it",
                }),
            )
            .await;
        env.log.line(format!("operation: {status} {started}"));
        assert_eq!(status, StatusCode::CREATED, "{started}");
        let operation = &started["operation"];
        let operation_contract = operation["executionContract"]
            .as_str()
            .expect("the operation records its contract");
        let session_id = operation["sessionId"].as_str().expect("bound session");
        let op_contract = session_contract(&server, session_id).await;
        assert_eq!(op_contract.id, operation_contract);
        assert_eq!(
            op_contract.digest, manual.digest,
            "the operation admits the task's contract"
        );
        assert_eq!(op_contract.caller.kind, LaunchCallerKind::Operation);
        assert_eq!(
            op_contract.caller.reference.as_deref(),
            operation["id"].as_str(),
            "the contract names the operation"
        );
        // The `task_operations` row itself records it.
        let stored: (String,) =
            sqlx::query_as("SELECT document FROM task_operations WHERE operation_id = ?")
                .bind(operation["id"].as_str().expect("operation id"))
                .fetch_one(server.db().pool())
                .await
                .expect("the task_operations row");
        let document: Value = serde_json::from_str(&stored.0).expect("row document");
        assert_eq!(
            document["record"]["executionContract"],
            json!(operation_contract),
            "the task_operations row references the contract"
        );

        // --- A spawn naming a launch slot carries the slot's settings. ---
        let (status, slotted) = driver
            .sub_session(
                &task_id,
                &token,
                &json!({
                    "role": "reviewer",
                    "prompt": "review it",
                    "launchSlot": "review",
                }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{slotted}");
        let slotted = session_contract(&server, slotted["id"].as_str().expect("session")).await;
        let slot = slotted.contract.launch_slot.as_ref().expect("the slot is in the contract");
        assert_eq!(slot.name, "review");
        assert_eq!(slot.settings, json!({ "account": "work" }));
        assert_eq!(slotted.contract.fields, manual.contract.fields);
        assert_ne!(
            slotted.digest, manual.digest,
            "the slot is part of the child's contract"
        );
        // An undeclared slot is refused, as before.
        let (status, refused) = driver
            .sub_session(
                &task_id,
                &token,
                &json!({ "role": "reviewer", "prompt": "x", "launchSlot": "undeclared" }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");

        drop(server);
        daemon.cleanup().expect("daemon cleanup");
    });
}

/// A grant revoked while a launch waits for placement causes refusal at
/// dispatch; the persisted historical contract does not revive it.
#[test]
fn e2e_wa5_revocation_during_wait_blocks_dispatch() {
    let mut env = Environment::new("e2e_wa5_revocation_during_wait_blocks_dispatch");
    runtime().block_on(async {
        let mut daemon =
            ScopedTestDaemonEnvironment::install(env.dir(), env.ah.clone()).expect("daemon scope");
        launch_repository(&env.launch_dir());
        env.resolve_source().await;
        // One session at a time: a second launch waits for the slot.
        let server = start_server(env.dir(), &env.materializer_dir(), Some(1)).await;
        env.enroll(&server).await;
        let quick = env.scenario("quick", 100);
        let guarded = |capabilities: Value| {
            let mut profile = triage_profile(&env, &quick);
            profile["capabilities"] = capabilities;
            profile
        };
        set_profiles(
            &server,
            json!({ "guarded": guarded(json!(["issues.read", "issues.comment"])) }),
        )
        .await;
        let driver = Driver { server: &server };

        // The blocker holds the only slot: its reply comes after ten minutes.
        let slow = env.scenario("slow", 600_000);
        let (status, blocker) = driver
            .manual(
                &json!({
                            "prompt": "hold the slot",
                            "repo": { "mode": "none" },
                            "runtime": { "type": "local" },
                "output": { "format": "text", "flavor": "native" },
                            "workspace_path": env.launch_dir().display().to_string(),
                            "working_copy_mode": "in_place",
                            "agents": Environment::agents(&slow),
                        }),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{blocker}");
        let blocker_task = blocker["task_id"].as_str().expect("task").to_string();
        let blocker_session = blocker["session_ids"][0].as_str().expect("session").to_string();
        wait_until(Duration::from_secs(90), "the blocker to start", || async {
            server.side_effects.snapshot().script_executions >= 1
        })
        .await;

        // The launch admitted while the grant held; it waits for the slot.
        let (status, waiting) = driver.manual(&launch_of("guarded", json!({})), None).await;
        assert_eq!(status, StatusCode::CREATED, "{waiting}");
        let waiting_task = waiting["task_id"].as_str().expect("task").to_string();
        let waiting_session = waiting["session_ids"][0].as_str().expect("session").to_string();
        let admitted = task_contract(&server, &waiting_task).await;
        assert!(
            admitted
                .contract
                .grants
                .capabilities
                .as_ref()
                .is_some_and(|c| c.contains(&"issues.comment".to_string())),
            "{admitted:?}"
        );
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(
            session_status(&server, &waiting_session).await,
            "queued",
            "vacuity: the launch is waiting for placement"
        );
        let started_before = server.side_effects.snapshot().script_executions;

        // Revoke `issues.comment` from the profile's grant, then free the slot.
        set_profiles(
            &server,
            json!({ "guarded": guarded(json!(["issues.read"])) }),
        )
        .await;
        let (status, cancelled) = send(
            reqwest::Method::DELETE,
            &server.api(&format!("/tasks/{blocker_task}")),
            None,
            &[],
        )
        .await;
        env.log.line(format!("cancel the blocker: {status} {cancelled}"));
        assert!(status.is_success(), "{cancelled}");

        wait_until(
            Duration::from_secs(90),
            "the waiting launch to be dispatched",
            || async { session_status(&server, &waiting_session).await == "failed" },
        )
        .await;
        let events = server
            .state
            .session_store
            .get_session_events(&waiting_session)
            .await
            .expect("events");
        let events = serde_json::to_string(&events).expect("events JSON");
        env.log.line(format!("waiting session events: {events}"));
        assert!(
            events.contains("grant-revoked") && events.contains("issues.comment"),
            "the refusal names the revoked grant: {events}"
        );
        assert_eq!(
            server.side_effects.snapshot().script_executions,
            started_before,
            "the refused launch started no process"
        );
        // The persisted contract still records what was admitted: history, not
        // a grant.
        let historical = task_contract(&server, &waiting_task).await;
        assert_eq!(historical.digest, admitted.digest);
        let _ = blocker_session;

        // Negative control: a launch admitted under the narrowed grant runs.
        let (status, fresh) = driver.manual(&launch_of("guarded", json!({})), None).await;
        assert_eq!(status, StatusCode::CREATED, "{fresh}");
        let fresh_session = fresh["session_ids"][0].as_str().expect("session").to_string();
        wait_until(
            Duration::from_secs(90),
            "the fresh launch to start",
            || async { server.side_effects.snapshot().script_executions > started_before },
        )
        .await;
        assert_ne!(session_status(&server, &fresh_session).await, "queued");

        drop(server);
        daemon.cleanup().expect("daemon cleanup");
    });
}

/// A launch retried with the same idempotency key after a server restart
/// recovers its persisted contract; configuration defaults changed in
/// between do not apply. Negative control: a new launch without the key uses
/// the changed defaults.
#[test]
fn e2e_wa5_retry_recovers_persisted_contract() {
    let mut env = Environment::new("e2e_wa5_retry_recovers_persisted_contract");
    runtime().block_on(async {
        env.resolve_source().await;
        let first = start_server(env.dir(), &env.materializer_dir(), None).await;
        env.enroll(&first).await;
        let profile = |max_runtime: &str| {
            json!({ "retry": {
                "workspace": "product",
                "projects": ["web"],
                "repositories": ["app", "lib"],
                "capabilities": ["issues.read"],
                "max-runtime": max_runtime,
            } })
        };
        set_profiles(&first, profile("30m")).await;
        let request = launch_of("retry", json!({}));
        let driver = Driver { server: &first };
        let (status, created) = driver.manual(&request, Some("wa5-retry-1")).await;
        env.log.line(format!("first launch: {status} {created}"));
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let task_id = created["task_id"].as_str().expect("task").to_string();
        let original = task_contract(&first, &task_id).await;
        assert_eq!(original.contract.fields.max_runtime.as_deref(), Some("30m"));
        assert_eq!(original.idempotency_key.as_deref(), Some("wa5-retry-1"));

        // A launch that stopped after its contract was persisted and before
        // its task existed: the production admission and persist, and nothing
        // after them.
        let stopped_task = uuid::Uuid::new_v4().to_string();
        let parsed: ah_rest_api_contract::CreateTaskRequest =
            serde_json::from_value(request.clone()).expect("request");
        let scope = ah_rest_server::admission::AdmissionScope {
            org_id: ORG.to_string(),
            team_id: None,
            principal: None,
        };
        match ah_rest_server::admission::admit_task_request(
            &first.state,
            &scope,
            &parsed,
            &ah_rest_server::admission::TaskLaunchOrigin::manual(Some("wa5-retry-2".to_string())),
        )
        .await
        .expect("admitted")
        {
            ah_rest_server::admission::TaskAdmission::Fresh { prepared, .. } => {
                let (stored, here) =
                    prepared.persist(first.db(), Some(&stopped_task), None).await.expect("persist");
                assert!(here && stored.stored.task_id.as_deref() == Some(stopped_task.as_str()));
            }
            other => panic!("expected a fresh admission: {other:?}"),
        }
        let tasks_before = count_rows(&first, "SELECT COUNT(*) FROM tasks").await;
        drop(first);

        // A restarted server, and changed defaults.
        let server = start_server(env.dir(), &env.materializer_dir(), None).await;
        set_profiles(&server, profile("45m")).await;
        let driver = Driver { server: &server };

        // The retry of a launch that completed returns the original task.
        let (status, retried) = driver.manual(&request, Some("wa5-retry-1")).await;
        env.log.line(format!("retry: {status} {retried}"));
        assert_eq!(status, StatusCode::OK, "{retried}");
        assert_eq!(retried["task_id"].as_str(), Some(task_id.as_str()));
        let recovered = task_contract(&server, &task_id).await;
        assert_eq!(recovered.digest, original.digest);

        // The retry of the stopped launch finishes it under its persisted
        // contract, not the changed defaults.
        let (status, finished) = driver.manual(&request, Some("wa5-retry-2")).await;
        env.log.line(format!("finish the stopped launch: {status} {finished}"));
        assert_eq!(status, StatusCode::CREATED, "{finished}");
        assert_eq!(finished["task_id"].as_str(), Some(stopped_task.as_str()));
        let finished = task_contract(&server, &stopped_task).await;
        assert_eq!(finished.contract.fields.max_runtime.as_deref(), Some("30m"));
        assert_eq!(finished.digest, original.digest);
        assert_eq!(
            count_rows(&server, "SELECT COUNT(*) FROM tasks").await,
            tasks_before + 1,
            "exactly the stopped launch's task was created"
        );
        assert_eq!(
            count_rows(
                &server,
                "SELECT COUNT(*) FROM execution_contracts WHERE idempotency_key IS NOT NULL"
            )
            .await,
            2,
            "a retry admits no new contract"
        );

        // A key reused for another request is a conflict.
        let mut other = request.clone();
        other["prompt"] = json!("something else");
        let (status, conflict) = driver.manual(&other, Some("wa5-retry-1")).await;
        assert_eq!(status, StatusCode::CONFLICT, "{conflict}");

        // Negative control: a new launch without the key uses the changed
        // defaults.
        let (status, created) = driver.manual(&request, None).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let changed = task_contract(&server, created["task_id"].as_str().expect("task")).await;
        assert_eq!(changed.contract.fields.max_runtime.as_deref(), Some("45m"));
        assert_ne!(changed.digest, original.digest);
    });
}

/// A launch whose dependency closure adds a repository outside the
/// repository grant is refused at admission, naming the repository and the
/// reason it was added. Nothing is cloned and no task is created. Negative
/// control: granting the repository explicitly admits the same launch.
#[test]
fn e2e_wa5_closure_outside_grant_refused_at_admission() {
    let mut env = Environment::new("e2e_wa5_closure_outside_grant_refused_at_admission");
    runtime().block_on(async {
        env.resolve_source().await;
        let server = start_server(env.dir(), &env.materializer_dir(), None).await;
        env.enroll(&server).await;
        let profile = |repositories: Value| {
            json!({ "web": {
                "workspace": "product",
                "projects": ["web"],
                "repositories": repositories,
            } })
        };
        set_profiles(&server, profile(json!(["app"]))).await;
        let driver = Driver { server: &server };
        assert!(server.side_effects.snapshot().is_zero());

        let request = launch_of("web", json!({}));
        let (status, refused) = driver.manual(&request, None).await;
        env.log.line(format!("refused: {status} {refused}"));
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
        let diagnostics: Vec<ah_rest_api_contract::FieldDiagnostic> =
            serde_json::from_value(refused["diagnostics"].clone()).expect("diagnostics");
        let outside: Vec<_> = diagnostics
            .iter()
            .filter(|d| d.code == DiagnosticCode::ClosureOutsideGrant)
            .collect();
        assert_eq!(outside.len(), 1, "{diagnostics:?}");
        assert!(
            outside[0].message.contains("lib") && outside[0].message.contains("dependency of app"),
            "{}",
            outside[0].message
        );
        assert_eq!(outside[0].field, "repositories");
        // Nothing was cloned, no task, no contract.
        let effects = server.side_effects.snapshot();
        assert_eq!(
            (effects.clones, effects.task_creations),
            (0, 0),
            "{effects:?}"
        );
        assert_eq!(count_rows(&server, "SELECT COUNT(*) FROM tasks").await, 0);
        assert_eq!(
            count_rows(&server, "SELECT COUNT(*) FROM execution_contracts").await,
            0
        );

        // Negative control: granting `lib` explicitly admits the launch.
        set_profiles(&server, profile(json!(["app", "lib"]))).await;
        let (status, created) = driver.manual(&request, None).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let admitted = task_contract(&server, created["task_id"].as_str().expect("task")).await;
        let pinned: Vec<&str> = admitted
            .contract
            .closure
            .as_ref()
            .expect("closure")
            .repositories
            .iter()
            .map(|r| r.id.as_str())
            .collect();
        assert_eq!(pinned, vec!["app", "lib"]);
    });
}

// ---------------------------------------------------------------------------
// CLI callers name the enrolled workspace
// ---------------------------------------------------------------------------

/// Run this test's `ah` in `cwd` with an isolated home. The daemon endpoints
/// (`AH_DAEMON_*`, `AH_SOCKET_DIR`) come from the scoped test-daemon
/// environment this process installed, so an auto-started daemon is owned by
/// the test and uses the same database the CLI's enrollment records live in.
fn run_ah(ah: &Path, home: &Path, cwd: &Path, args: &[&str], extra: &[(&str, &Path)]) -> String {
    let mut command = Command::new(ah);
    command
        .args(args)
        .current_dir(cwd)
        .env("HOME", home)
        .env("AH_HOME", home.join("ah"))
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("GIT_CONFIG_GLOBAL", home.join(".gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_API_BASE_URL");
    for (key, value) in extra {
        command.env(key, value);
    }
    let output = command.output().expect("run ah");
    let text = format!(
        "ah {args:?} in {}: {}\nstdout:\n{}\nstderr:\n{}",
        cwd.display(),
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{text}");
    text
}

/// The `workspace` the task's persisted contract names, read from the local
/// daemon's database.
async fn contract_workspace_of_task(database: &Path, task_id: &str) -> Option<String> {
    let db = ah_local_db::Database::open_sqlite_path(database, &Default::default())
        .await
        .expect("open the daemon's database");
    let mut tx = db.begin_tenant_tx(ORG).await.expect("tx");
    let stored = ah_local_db::ExecutionContracts::for_task(tx.as_mut(), ORG, task_id)
        .await
        .expect("read the task's contract")
        .unwrap_or_else(|| panic!("task {task_id} has no execution contract"));
    tx.commit().await.expect("commit");
    let document: Value = serde_json::from_str(&stored.document).expect("contract JSON");
    document["workspace"]["id"].as_str().map(str::to_string)
}

/// `ah exec` (its workflow task), run in an enrolled workspace against the
/// local daemon, names the workspace (`CreateTaskRequest.workspace.id`), so
/// the task's admitted contract carries it — the same
/// `workspace_enrollment::launch_workspace` `ah task` uses.
///
/// Vacuity guard: the workspace is enrolled on this machine (its `ws_`
/// identity is in `.ah-workspace` and in the local catalog) and the workflow
/// task's contract is read from the daemon's database.
///
/// Negative control: the same run from an unenrolled checkout admits a
/// contract that names no workspace.
#[test]
fn e2e_wa5_cli_workflow_task_names_the_enrolled_workspace() {
    let mut log = TestLog::new("e2e_wa5_cli_workflow_task_names_the_enrolled_workspace");
    let temp = tempfile::tempdir().expect("temp dir");
    let ah = ah_binary();
    let home = temp.path().join("home");
    for dir in [".config", ".local/share", ".local/state", ".cache", "ah"] {
        std::fs::create_dir_all(home.join(dir)).expect("isolated home");
    }
    std::fs::write(home.join(".gitconfig"), "").expect("git config");
    runtime().block_on(async {
        let mut daemon =
            ScopedTestDaemonEnvironment::install(temp.path(), ah.clone()).expect("daemon scope");
        let database = PathBuf::from(std::env::var_os("AH_DAEMON_DB_PATH").expect("daemon db"));

        let enrolled = WorkspaceFixture::builder().build().expect("fixture");
        ah_core::workspace::write_workspace_config(
            &enrolled.root,
            &ah_core::workspace::WorkspaceConfig {
                source: Some(ah_core::workspace::WorkspaceSourceDecl::DbOnly),
                ..ah_core::workspace::WorkspaceConfig::default()
            },
        )
        .expect("declare a db-only source");
        log.line(run_ah(&ah, &home, &enrolled.root, &["workspace", "enroll", "--name", "wa5-cli"], &[]));
        let marker =
            std::fs::read_to_string(enrolled.root.join(".ah-workspace")).expect("marker");
        let table: toml::Table = marker.parse().expect("marker parses");
        let uid = table.get("id").and_then(toml::Value::as_str).expect("identity").to_string();
        assert!(uid.starts_with("ws_"), "vacuity: enrolled identity {uid}");
        let unenrolled = WorkspaceFixture::builder().build().expect("fixture");

        // The workflow: record the task it was booked against, nothing else.
        let script = temp.path().join("record-task.js");
        std::fs::write(
            &script,
            "require('fs').writeFileSync(process.env.WA5_TASK_FILE, process.env.AH_TASK_ID || '');\n",
        )
        .expect("workflow script");
        let mut task_of = |root: &Path, name: &str| -> String {
            let file = temp.path().join(format!("{name}.task"));
            let script_arg = script.display().to_string();
            log.line(run_ah(
                &ah,
                &home,
                root,
                &["exec", &script_arg],
                &[("WA5_TASK_FILE", &file)],
            ));
            let task = std::fs::read_to_string(&file).expect("the workflow recorded its task");
            assert!(!task.is_empty(), "the workflow ran without a task");
            task
        };
        let enrolled_task = task_of(&enrolled.root, "enrolled");
        let unenrolled_task = task_of(&unenrolled.root, "unenrolled");

        let named = contract_workspace_of_task(&database, &enrolled_task).await;
        let unnamed = contract_workspace_of_task(&database, &unenrolled_task).await;
        log.line(format!("enrolled -> {named:?}; unenrolled -> {unnamed:?}"));
        daemon.cleanup().expect("stop the test daemon");

        assert_eq!(
            named.as_deref(),
            Some(uid.as_str()),
            "the workflow task of an enrolled workspace must name it"
        );
        assert_eq!(
            unnamed, None,
            "negative control: an unenrolled checkout names no workspace"
        );
    });
}
