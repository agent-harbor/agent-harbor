// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A real `ah-rest-server` for scheduler end-to-end tests, with an injected
//! scheduled-task clock: the harness of
//! `tests/scheduler_defects_e2e.rs` (EP5 part A) and
//! `tests/practice_schedules_e2e.rs` (EP5 part B), shared so both stand the
//! server up the same way.
//!
//! The server runs in process on its production dependencies
//! (`DefaultServerDependencies`, its task executor, scheduled-task runner and
//! practice-owned resource reconciler) over a SQLite file, or over the
//! database a test names (the ephemeral PostgreSQL of
//! `scripts/with-ephemeral-postgres.sh`). Its scheduled-task clock is the
//! runtime's `StubClock`, which advances with real time and jumps when the
//! test sets it; nothing else in the server reads it.

use ah_process_output::ReliableOutput;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::state::AppState;
use ah_scheduled_tasks_runtime::Clock as _;
use ah_scheduled_tasks_runtime::stubs::StubClock;
use chrono::{DateTime, TimeZone, Utc};
use reqwest::StatusCode;
use serde_json::{Value, json};

/// The organization of a local, single-user server.
pub const ORG: &str = "00000000-0000-0000-0000-000000000000";

/// The injected clock's start: Sunday 2026-10-04 12:20 UTC (minute 20, so an
/// hourly fire jittered by up to five minutes stays within its hour).
pub fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 4, 12, 20, 0).unwrap()
}

// ---------------------------------------------------------------------------
// Logging, processes
// ---------------------------------------------------------------------------

/// The per-test log, reported on failure.
pub struct TestLog {
    pub path: PathBuf,
    pub file: std::fs::File,
}

impl TestLog {
    pub fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/scheduler");
        std::fs::create_dir_all(&dir).expect("log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log");
        Self { path, file }
    }

    pub fn line(&mut self, text: impl AsRef<str>) {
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

pub fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
}

pub fn ah_binary() -> PathBuf {
    PathBuf::from(ah_core::agent_executor::ah_full_path().expect("locate the ah binary"))
}

/// Whether `pid` names a live process (present and neither a zombie nor
/// dead).
pub fn process_running(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit_once(") ")
            .and_then(|(_, fields)| fields.chars().next())
            .is_some_and(|state| state != 'Z' && state != 'X')
    })
}

// ---------------------------------------------------------------------------
// The environment and the server
// ---------------------------------------------------------------------------

/// What every test runs against: its directory, the `ah` binary and the
/// injected clock.
pub struct Environment {
    pub log: TestLog,
    pub temp: tempfile::TempDir,
    pub ah: PathBuf,
    pub clock: StubClock,
}

impl Environment {
    /// Set the process environment (before any thread exists: nextest runs
    /// each test in its own process).
    pub fn new(name: &str) -> Self {
        let log = TestLog::new(name);
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new("warn"))
            .with_writer(std::io::stderr)
            .try_init();
        let temp = tempfile::tempdir().expect("temp dir");
        let ah = ah_binary();
        let home = temp.path().join("home");
        for dir in [".config", ".local/share", ".local/state", ".cache", "ah"] {
            std::fs::create_dir_all(home.join(dir)).expect("isolated home");
        }
        std::fs::write(
            home.join(".gitconfig"),
            "[user]\n\temail = scheduler@test.local\n\tname = Scheduler Test\n",
        )
        .expect("gitconfig");
        std::env::set_var("GIT_CONFIG_GLOBAL", home.join(".gitconfig"));
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
        std::env::set_var("GIT_TERMINAL_PROMPT", "0");
        std::env::set_var("AH_BIN", &ah);
        let cache = temp.path().join("cache");
        std::fs::create_dir_all(&cache).expect("cache directory");
        std::env::set_var("AH_CACHE_HOME", &cache);
        std::env::set_var("XDG_CACHE_HOME", &cache);
        std::env::set_var("HOME", &home);
        std::env::set_var("_AH_TEST_HOME", &home);
        // This test's own Agent Harbor home, the one `run_ah` gives the CLI:
        // the in-process server's Extension store and configuration live
        // there. The test-run wrapper exports one `AH_HOME` for every test
        // process of a run, so without this, concurrent tests would install,
        // update and remove Extensions in one shared store.
        std::env::set_var("AH_HOME", home.join("ah"));
        std::env::set_var("XDG_CONFIG_HOME", home.join(".config"));
        std::env::set_var("XDG_DATA_HOME", home.join(".local/share"));
        std::env::set_var("XDG_STATE_HOME", home.join(".local/state"));
        Self {
            log,
            temp,
            ah,
            clock: StubClock::new(t0()),
        }
    }

    pub fn dir(&self) -> &Path {
        self.temp.path()
    }

    pub fn home(&self) -> PathBuf {
        self.dir().join("home")
    }

    /// A one-reply scenario `mock-agent` plays to completion (see
    /// `wa5_admission_e2e.rs` for why it declares no `sessionStart`).
    pub fn reply_scenario(&self) -> PathBuf {
        let path = self.dir().join("reply.yaml");
        if !path.exists() {
            std::fs::write(
                &path,
                "name: reply\ntimeline:\n  - baseTimeDelta: 50\n  - llmResponse:\n      - \
                 assistant:\n          - relativeTime: 0\n            content: 'done'\n",
            )
            .expect("scenario");
        }
        path
    }

    /// The agents of a task that runs and completes: `mock-agent` playing
    /// [`Self::reply_scenario`]. No model is named (`mock-agent` implements
    /// no `session/set_model`).
    pub fn quick_agents(&self) -> Value {
        json!([{
            "agent": { "software": "acp", "version": "test" },
            "model": "",
            "acp_stdio_launch_command": {
                "binary": "mock-agent",
                "args": ["--disable-follower", "--scenario", self.reply_scenario().display().to_string()],
            },
        }])
    }

    /// The agents of a task whose agent crashes: `mock-agent` is executed
    /// and exits non-zero because its scenario file does not exist. That is
    /// a crash after the agent started, not an agent that never started, so
    /// its session ends `interrupted` (`specs/Session-Activity-States.md` §
    /// How an execution ends, decision 2).
    pub fn crashing_agents(&self) -> Value {
        let missing = self.dir().join("no-such-scenario.yaml");
        json!([{
            "agent": { "software": "acp", "version": "test" },
            "model": "",
            "acp_stdio_launch_command": {
                "binary": "mock-agent",
                "args": ["--disable-follower", "--scenario", missing.display().to_string()],
            },
        }])
    }

    /// The agents of a task that is still running when the next fire comes:
    /// a script that sleeps for up to ten minutes, appending its pid to
    /// `<name>.pids` ([`Self::pids`]) and giving up as soon as the test
    /// directory is gone.
    pub fn slow_agents(&self, name: &str) -> Value {
        use std::os::unix::fs::PermissionsExt as _;
        let script = self.dir().join(format!("{name}-agent"));
        let dir = self.dir().display().to_string();
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n# An ACP agent that is still starting ten minutes later.\necho $$ >> \
                 '{dir}/{name}.pids'\ni=0\nwhile [ $i -lt 600 ] && [ -d '{dir}' ]; do sleep 1; \
                 i=$((i + 1)); done\nexit 1\n"
            ),
        )
        .expect("slow agent");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        json!([{
            "agent": { "software": "acp", "version": "test" },
            "model": "",
            "acp_stdio_launch_command": { "binary": script.display().to_string(), "args": [] },
        }])
    }

    /// The pids the slow agents of `name` recorded.
    pub fn pids(&self, name: &str) -> Vec<i32> {
        std::fs::read_to_string(self.dir().join(format!("{name}.pids")))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .collect()
    }

    /// The directory the REST-created tasks run in, in place.
    pub fn launch_dir(&self) -> PathBuf {
        let dir = self.dir().join("launch");
        if !dir.exists() {
            std::fs::create_dir_all(&dir).expect("launch dir");
            git(&dir, &["init", "--quiet", "--initial-branch=main"]);
            std::fs::write(dir.join("README.md"), "launch\n").expect("readme");
            git(&dir, &["add", "."]);
            git(&dir, &["commit", "--quiet", "-m", "init"]);
        }
        dir
    }

    /// A `POST /api/v1/tasks` body running `agents` in place in
    /// [`Self::launch_dir`].
    pub fn task_request(&self, prompt: &str, agents: Value) -> Value {
        json!({
            "prompt": prompt,
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "output": { "format": "text", "flavor": "native" },
            "workspace_path": self.launch_dir().display().to_string(),
            "working_copy_mode": "in_place",
            "agents": agents,
        })
    }

    /// Run the real `ah` with the test's isolated home in `cwd`; its stdout.
    pub fn run_ah(&mut self, cwd: &Path, args: &[&str]) -> String {
        let (success, stdout, text) = self.run_ah_output(cwd, args);
        assert!(success, "{text}");
        stdout
    }

    /// Run the real `ah` with the test's isolated home in `cwd`, whatever its
    /// outcome: whether it succeeded, its stdout, and a description of the
    /// whole run (also logged).
    pub fn run_ah_output(&mut self, cwd: &Path, args: &[&str]) -> (bool, String, String) {
        let home = self.home();
        let output = Command::new(&self.ah)
            .args(args)
            .current_dir(cwd)
            .env("HOME", &home)
            .env("AH_HOME", home.join("ah"))
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("GIT_CONFIG_GLOBAL", home.join(".gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("AH_LOG_LEVEL", "error")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_API_BASE_URL")
            .reliable_output()
            .expect("run ah");
        let text = format!(
            "ah {args:?} in {}: {}\nstdout:\n{}\nstderr:\n{}",
            cwd.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        self.log.line(&text);
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            text,
        )
    }

    /// Move the injected clock to `at` (never backwards).
    pub fn set_clock(&mut self, at: DateTime<Utc>) {
        let now = self.clock.now();
        assert!(
            at >= now,
            "the test moves its clock backwards: {now} -> {at}"
        );
        self.log.line(format!("clock -> {at}"));
        self.clock.set(at);
    }
}

pub struct RunningServer {
    pub url: String,
    pub state: AppState,
    pub abort_handles: Vec<tokio::task::AbortHandle>,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        for handle in &self.abort_handles {
            handle.abort();
        }
    }
}

impl RunningServer {
    pub fn api(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.url)
    }
}

/// An adjustment of a server's state before it starts its background
/// services ([`ServerOptions::prepare`]).
pub type Prepare = Box<dyn FnOnce(&mut AppState) + Send>;

/// How [`start_server_with`] builds a server beyond the defaults.
#[derive(Default)]
pub struct ServerOptions {
    /// Enable placement on enrolled executors (the single-user path that
    /// refuses a task whose `requires` no executor satisfies).
    pub byo_executors: bool,
    /// The database: a SQLite file in the test directory when `None`, else
    /// this path or URL (several servers of one test may share it).
    pub database_path: Option<String>,
    /// Adjust the state before the server starts its background services
    /// (the Runner, the practice-owned resource reconciler) on it.
    pub prepare: Option<Prepare>,
}

/// A real server whose scheduled-task clock is `clock`. `byo_executors`
/// enables placement on enrolled executors (the single-user path that
/// refuses a task whose `requires` no executor satisfies).
pub async fn start_server(env: &Environment, byo_executors: bool) -> RunningServer {
    start_server_with(
        env,
        ServerOptions {
            byo_executors,
            ..ServerOptions::default()
        },
    )
    .await
}

/// [`start_server`] with `options`.
pub async fn start_server_with(env: &Environment, options: ServerOptions) -> RunningServer {
    let dir = env.dir();
    let recordings_dir = dir.join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("recordings");
    let token_key = dir.join("token-encryption.key");
    std::fs::write(&token_key, "5a".repeat(32)).expect("token key");
    // A fixed port, as a deployed server has: the tasks `ah task` posts run
    // the Agent Harbor task executor, whose manager SDK token names the
    // server's URL, which a server bound to an ephemeral port cannot state.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a free port")
        .port();
    let mut config = ServerConfig {
        token_encryption_key_path: Some(token_key),
        bind_addr: format!("127.0.0.1:{port}").parse().expect("bind address"),
        database_path: options
            .database_path
            .unwrap_or_else(|| dir.join("server.sqlite").display().to_string()),
        recordings_dir: Some(recordings_dir),
        ..ServerConfig::default()
    };
    config.platform.byo_executor_enabled = options.byo_executors;
    // The server's futures are large; boxing keeps them off the test
    // thread's stack.
    let deps = Box::pin(DefaultServerDependencies::new(config.clone()))
        .await
        .expect("server dependencies");
    let (mut state, mut abort_handles) = deps.into_state_with_abort_handles();
    // The injected clock, before `with_state` spawns the Runner on it.
    state.scheduled_tasks_clock = Arc::new(env.clock.clone());
    if let Some(prepare) = options.prepare {
        prepare(&mut state);
    }
    let server = Box::pin(Server::with_state(config, state.clone())).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let url = format!("http://{}", bound.local_addr());
    let serving = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    abort_handles.push(serving.abort_handle());
    RunningServer {
        url,
        state,
        abort_handles,
    }
}

pub async fn send(method: reqwest::Method, url: &str, body: Option<&Value>) -> (StatusCode, Value) {
    let mut request = reqwest::Client::new().request(method, url);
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

pub async fn wait_until<F, Fut>(timeout: Duration, what: &str, mut done: F)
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

pub fn instant(value: &Value, what: &str) -> DateTime<Utc> {
    let text = value.as_str().unwrap_or_else(|| panic!("{what} is not a timestamp: {value}"));
    DateTime::parse_from_rfc3339(text)
        .unwrap_or_else(|e| panic!("{what} {text:?}: {e}"))
        .with_timezone(&Utc)
}

pub fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

/// The scheduled-task API of one server.
pub struct Schedules<'a> {
    pub server: &'a RunningServer,
}

impl Schedules<'_> {
    pub async fn create(&self, body: &Value) -> Value {
        let (status, created) = send(
            reqwest::Method::POST,
            &self.server.api("/scheduled-tasks"),
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "create {body}: {created}");
        created
    }

    pub async fn get(&self, id: &str) -> Value {
        let (status, task) = send(
            reqwest::Method::GET,
            &self.server.api(&format!("/scheduled-tasks/{id}")),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{task}");
        task
    }

    pub async fn patch(&self, id: &str, body: &Value) -> Value {
        let (status, task) = send(
            reqwest::Method::PATCH,
            &self.server.api(&format!("/scheduled-tasks/{id}")),
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "PATCH {body}: {task}");
        task
    }

    pub async fn post(&self, id: &str, action: &str, body: &Value) -> (StatusCode, Value) {
        send(
            reqwest::Method::POST,
            &self.server.api(&format!("/scheduled-tasks/{id}/{action}")),
            Some(body),
        )
        .await
    }

    pub async fn delete(&self, id: &str) {
        let (status, body) = send(
            reqwest::Method::DELETE,
            &self.server.api(&format!("/scheduled-tasks/{id}")),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }

    pub async fn runs(&self, id: &str) -> Vec<Value> {
        let (status, runs) = send(
            reqwest::Method::GET,
            &self.server.api(&format!("/scheduled-tasks/{id}/runs?limit=500")),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{runs}");
        runs["items"].as_array().cloned().unwrap_or_default()
    }

    pub async fn run(&self, id: &str, run_id: &str) -> Value {
        self.runs(id)
            .await
            .into_iter()
            .find(|run| run["id"] == json!(run_id))
            .unwrap_or_else(|| panic!("run {run_id} of {id} is gone"))
    }

    /// Wait (up to `secs`) for a run of `id` matching `pred`; that run.
    pub async fn wait_run(
        &self,
        id: &str,
        secs: u64,
        what: &str,
        pred: impl Fn(&Value) -> bool,
    ) -> Value {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let runs = self.runs(id).await;
            if let Some(run) = runs.iter().find(|run| pred(run)) {
                return run.clone();
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; runs: {runs:#?}"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// The task a fired run created, over REST.
    pub async fn task(&self, task_id: &str) -> Value {
        let (status, task) = send(
            reqwest::Method::GET,
            &self.server.api(&format!("/tasks/{task_id}")),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "the run's task {task_id}: {task}");
        task
    }

    /// The statuses of `task_id`'s sessions.
    pub async fn session_statuses(&self, task_id: &str) -> Vec<String> {
        let (_, sessions) = send(
            reqwest::Method::GET,
            &self.server.api(&format!("/sessions?task_id={task_id}")),
            None,
        )
        .await;
        sessions["items"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|s| s["status"].as_str().unwrap_or_default().to_string())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// The statuses `task_id`'s sessions durably record.
pub async fn durable_session_statuses(server: &RunningServer, task_id: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT status FROM sessions WHERE task_id = ?")
        .bind(task_id)
        .fetch_all(server.state.db.pool())
        .await
        .expect("the task's session rows")
}

pub fn every_minute() -> Value {
    json!({ "trigger": { "kind": "interval", "every_secs": 60 }, "timezone": "UTC" })
}

/// A fired run: it names the task it created and when its dispatch began,
/// between its due time and (once over) its end.
pub fn assert_fired_run(run: &Value, clause: &str) -> String {
    let task_id = run["target_task_id"].as_str().unwrap_or_else(|| {
        panic!("{clause}: the fired run records no downstream task ID: {run:#}")
    });
    let fire_at = instant(&run["fire_at"], "fire_at");
    let started_at = instant(
        &run["started_at"],
        &format!("{clause}: the run's started_at"),
    );
    assert!(
        started_at >= fire_at,
        "{clause}: started_at before fire_at: {run:#}"
    );
    if !run["ended_at"].is_null() {
        let ended_at = instant(&run["ended_at"], "ended_at");
        assert!(
            started_at <= ended_at,
            "{clause}: started_at after ended_at: {run:#}"
        );
    }
    task_id.to_string()
}
