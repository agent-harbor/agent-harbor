// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The scheduler defects Enabled-Practices EP5 builds on, fixed
//! (`milestones/2026-10-06-Enabled-Practices.milestones.org`, EP5, the last
//! deliverable; `specs/Scheduled-Tasks.md`).
//!
//! A real `ah-rest-server` (in process, its production dependencies, task
//! executor and scheduled-task runner, a SQLite database file) is driven over
//! REST and through the real `ah` CLI binary. Each clause of
//! `e2e_scheduler_defects_fixed` is one issue's regression, named in its
//! assertion messages:
//!
//! - `2026-10-11-rest-created-scheduled-tasks-never-fire` (a REST-created
//!   every-minute task fires; a `PATCH` moves `next_fire_at`);
//! - `2026-10-11-a-manual-scheduled-task-trigger-is-never-dispatched` and
//!   `2026-10-11-a-scheduled-trigger-ignores-its-override-prompt-and-labels`
//!   (a trigger is dispatched, with its override prompt);
//! - `2026-10-11-ah-task-schedule-stores-a-payload-the-task-endpoint-rejects`
//!   (`ah task --schedule` fires and creates a task in the repository);
//! - `2026-10-11-the-cli-sends-rrule-schedules-under-a-tag-the-server-rejects`;
//! - `2026-10-11-a-scheduled-runs-started-at-is-never-saved` and the
//!   downstream task ID (every fired run records both);
//! - `2026-10-11-a-scheduled-run-leaves-the-in-flight-states-at-dispatch`
//!   (`Forbid` skips while the run's task still runs; `timeout_secs` and
//!   `Replace` stop that task);
//! - `2026-10-11-scheduled-task-jitter-is-never-applied`;
//! - `2026-10-11-scheduled-task-run-history-is-never-reaped`;
//! - `2026-10-11-a-paused-scheduled-task-never-resumes-at-paused-until`;
//! - `2026-10-11-cron-and-rrule-schedules-fire-on-different-days-than-specified`
//!   (`0 9 1 * MON` fires on a Monday that is not the 1st).
//!
//! `scheduled_run_that_cannot_be_placed_is_classified_and_notified` covers
//! `2026-10-11-scheduled-run-failures-are-neither-classified-nor-notified`,
//! and `rest_fire_dispatcher_records_the_created_task` the out-of-process
//! dispatcher's half of `2026-10-11-a-scheduled-runs-downstream-task-id-is-never-recorded`.
//!
//! # Mocks and stand-ins
//!
//! - **The clock.** The server's scheduled-task clock
//!   (`AppState::scheduled_tasks_clock`, read by the REST handlers and the
//!   Runner alike) is the runtime's `StubClock`: it advances with real time
//!   and jumps forward when the test sets it, so fires a minute, an hour or a
//!   day apart happen in seconds. Nothing else in the server reads it; task
//!   execution, sessions and the database run on real time.
//! - **The agents.** `mock-agent` (the repository's scripted ACP agent) plays
//!   a one-reply scenario, so a fired task really runs and completes; no LLM
//!   provider is configured or reached. A shell script that sleeps (and gives
//!   up once the test directory is gone) stands in for an agent whose task is
//!   still running when the next fire comes; it records its pid so the test
//!   can see the cancel stop it.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use acp_client_runs_scenario::test_daemon::ScopedTestDaemonEnvironment;
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::state::AppState;
use ah_scheduled_tasks_runtime::Clock as _;
use ah_scheduled_tasks_runtime::stubs::StubClock;
use chrono::{DateTime, Datelike, Duration as ChronoDuration, TimeZone, Timelike, Utc};
use reqwest::StatusCode;
use serde_json::{Value, json};

/// The organization of a local, single-user server.
const ORG: &str = "00000000-0000-0000-0000-000000000000";

/// The injected clock's start: Sunday 2026-10-04 12:20 UTC (minute 20, so an
/// hourly fire jittered by up to five minutes stays within its hour).
fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 4, 12, 20, 0).unwrap()
}

// ---------------------------------------------------------------------------
// Logging, processes
// ---------------------------------------------------------------------------

/// The per-test log, reported on failure.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/scheduler");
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

fn git(dir: &Path, args: &[&str]) {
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

fn ah_binary() -> PathBuf {
    PathBuf::from(ah_core::agent_executor::ah_full_path().expect("locate the ah binary"))
}

/// Whether `pid` names a live process (present and neither a zombie nor
/// dead).
fn process_running(pid: i32) -> bool {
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
struct Environment {
    log: TestLog,
    temp: tempfile::TempDir,
    ah: PathBuf,
    clock: StubClock,
}

impl Environment {
    /// Set the process environment (before any thread exists: nextest runs
    /// each test in its own process).
    fn new(name: &str) -> Self {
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

    fn dir(&self) -> &Path {
        self.temp.path()
    }

    fn home(&self) -> PathBuf {
        self.dir().join("home")
    }

    /// A one-reply scenario `mock-agent` plays to completion (see
    /// `wa5_admission_e2e.rs` for why it declares no `sessionStart`).
    fn reply_scenario(&self) -> PathBuf {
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
    fn quick_agents(&self) -> Value {
        json!([{
            "agent": { "software": "acp", "version": "test" },
            "model": "",
            "acp_stdio_launch_command": {
                "binary": "mock-agent",
                "args": ["--disable-follower", "--scenario", self.reply_scenario().display().to_string()],
            },
        }])
    }

    /// The agents of a task that is still running when the next fire comes:
    /// a script that sleeps for up to ten minutes, appending its pid to
    /// `<name>.pids` ([`Self::pids`]) and giving up as soon as the test
    /// directory is gone.
    fn slow_agents(&self, name: &str) -> Value {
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
    fn pids(&self, name: &str) -> Vec<i32> {
        std::fs::read_to_string(self.dir().join(format!("{name}.pids")))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .collect()
    }

    /// The directory the REST-created tasks run in, in place.
    fn launch_dir(&self) -> PathBuf {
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
    fn task_request(&self, prompt: &str, agents: Value) -> Value {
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
    fn run_ah(&mut self, cwd: &Path, args: &[&str]) -> String {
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
        assert!(output.status.success(), "{text}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Move the injected clock to `at` (never backwards).
    fn set_clock(&mut self, at: DateTime<Utc>) {
        let now = self.clock.now();
        assert!(
            at >= now,
            "the test moves its clock backwards: {now} -> {at}"
        );
        self.log.line(format!("clock -> {at}"));
        self.clock.set(at);
    }
}

struct RunningServer {
    url: String,
    state: AppState,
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
}

/// A real server whose scheduled-task clock is `clock`. `byo_executors`
/// enables placement on enrolled executors (the single-user path that
/// refuses a task whose `requires` no executor satisfies).
async fn start_server(env: &Environment, byo_executors: bool) -> RunningServer {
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
        database_path: dir.join("server.sqlite").display().to_string(),
        recordings_dir: Some(recordings_dir),
        ..ServerConfig::default()
    };
    config.platform.byo_executor_enabled = byo_executors;
    let deps = DefaultServerDependencies::new(config.clone())
        .await
        .expect("server dependencies");
    let (mut state, mut abort_handles) = deps.into_state_with_abort_handles();
    // The injected clock, before `with_state` spawns the Runner on it.
    state.scheduled_tasks_clock = Arc::new(env.clock.clone());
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
        abort_handles,
    }
}

async fn send(method: reqwest::Method, url: &str, body: Option<&Value>) -> (StatusCode, Value) {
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

fn instant(value: &Value, what: &str) -> DateTime<Utc> {
    let text = value.as_str().unwrap_or_else(|| panic!("{what} is not a timestamp: {value}"));
    DateTime::parse_from_rfc3339(text)
        .unwrap_or_else(|e| panic!("{what} {text:?}: {e}"))
        .with_timezone(&Utc)
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

/// The scheduled-task API of one server.
struct Schedules<'a> {
    server: &'a RunningServer,
}

impl Schedules<'_> {
    async fn create(&self, body: &Value) -> Value {
        let (status, created) = send(
            reqwest::Method::POST,
            &self.server.api("/scheduled-tasks"),
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "create {body}: {created}");
        created
    }

    async fn get(&self, id: &str) -> Value {
        let (status, task) = send(
            reqwest::Method::GET,
            &self.server.api(&format!("/scheduled-tasks/{id}")),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{task}");
        task
    }

    async fn patch(&self, id: &str, body: &Value) -> Value {
        let (status, task) = send(
            reqwest::Method::PATCH,
            &self.server.api(&format!("/scheduled-tasks/{id}")),
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "PATCH {body}: {task}");
        task
    }

    async fn post(&self, id: &str, action: &str, body: &Value) -> (StatusCode, Value) {
        send(
            reqwest::Method::POST,
            &self.server.api(&format!("/scheduled-tasks/{id}/{action}")),
            Some(body),
        )
        .await
    }

    async fn delete(&self, id: &str) {
        let (status, body) = send(
            reqwest::Method::DELETE,
            &self.server.api(&format!("/scheduled-tasks/{id}")),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }

    async fn runs(&self, id: &str) -> Vec<Value> {
        let (status, runs) = send(
            reqwest::Method::GET,
            &self.server.api(&format!("/scheduled-tasks/{id}/runs?limit=500")),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{runs}");
        runs["items"].as_array().cloned().unwrap_or_default()
    }

    async fn run(&self, id: &str, run_id: &str) -> Value {
        self.runs(id)
            .await
            .into_iter()
            .find(|run| run["id"] == json!(run_id))
            .unwrap_or_else(|| panic!("run {run_id} of {id} is gone"))
    }

    /// Wait (up to `secs`) for a run of `id` matching `pred`; that run.
    async fn wait_run(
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
    async fn task(&self, task_id: &str) -> Value {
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
    async fn session_statuses(&self, task_id: &str) -> Vec<String> {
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
async fn durable_session_statuses(server: &RunningServer, task_id: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT status FROM sessions WHERE task_id = ?")
        .bind(task_id)
        .fetch_all(server.state.db.pool())
        .await
        .expect("the task's session rows")
}

fn every_minute() -> Value {
    json!({ "trigger": { "kind": "interval", "every_secs": 60 }, "timezone": "UTC" })
}

/// A fired run: it names the task it created and when its dispatch began,
/// between its due time and (once over) its end.
fn assert_fired_run(run: &Value, clause: &str) -> String {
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

// ---------------------------------------------------------------------------
// The clauses of `e2e_scheduler_defects_fixed`
// ---------------------------------------------------------------------------

/// An every-minute task created over REST fires and records its task and
/// `started_at`; the run stays in flight until the task completes; a `PATCH`
/// moves `next_fire_at`; a trigger with an override prompt is dispatched and
/// creates a task with that prompt.
async fn rest_task_fires_patch_and_trigger(env: &mut Environment, server: &RunningServer) {
    let schedules = Schedules { server };
    let created = schedules
        .create(&json!({
            "name": "rest-every-minute",
            "schedule": every_minute(),
            "target": { "kind": "task", "task_payload_json": env.task_request("stored prompt", env.quick_agents()) },
        }))
        .await;
    let id = created["id"].as_str().expect("id").to_string();
    env.log.line(format!("REST task: {created:#}"));
    assert!(
        created["next_fire_at"].is_string(),
        "REST-created tasks never fire: the created task has no next_fire_at: {created:#}"
    );
    let first = instant(&created["next_fire_at"], "next_fire_at");
    assert_eq!(
        first.timestamp() % 60,
        0,
        "an every-minute fire is on the minute"
    );
    assert!(first > t0() && first <= env.clock.now() + ChronoDuration::seconds(60));

    env.set_clock(first);
    let run = schedules
        .wait_run(&id, 90, "the REST-created task to fire", |run| {
            run["target_task_id"].is_string()
        })
        .await;
    assert_eq!(instant(&run["fire_at"], "fire_at"), first);
    let task_id = assert_fired_run(&run, "REST-created task");
    assert_eq!(
        schedules.task(&task_id).await["prompt"],
        json!("stored prompt")
    );
    let done = schedules
        .wait_run(
            &id,
            120,
            "the run to take its completed task's outcome",
            |r| r["id"] == run["id"] && r["state"] == json!("Succeeded"),
        )
        .await;
    assert_fired_run(&done, "REST-created task");
    // The run took the outcome its task's sessions durably record (the REST
    // listing may still show a session `running` while its recorder process
    // winds down).
    let statuses = durable_session_statuses(server, &task_id).await;
    assert!(
        !statuses.is_empty()
            && statuses
                .iter()
                .all(|s| matches!(s.as_str(), "completed" | "finished" | "reclaimed")),
        "the run succeeded before its task completed: sessions {statuses:?}"
    );

    // A PATCH of the schedule moves `next_fire_at` to the new schedule's
    // next instant.
    let before = schedules.get(&id).await["next_fire_at"].clone();
    let patched = schedules
        .patch(
            &id,
            &json!({ "schedule": { "trigger": { "kind": "interval", "every_secs": 3600 }, "timezone": "UTC" } }),
        )
        .await;
    let now = env.clock.now();
    let moved = instant(&patched["next_fire_at"], "the PATCHed next_fire_at");
    assert_ne!(
        patched["next_fire_at"], before,
        "a PATCH did not move next_fire_at"
    );
    assert_eq!(
        moved.timestamp() % 3600,
        0,
        "the PATCHed next fire is hourly: {moved}"
    );
    assert!(
        moved > now && moved <= now + ChronoDuration::hours(1),
        "{moved} vs {now}"
    );
    assert_eq!(
        schedules.get(&id).await["next_fire_at"],
        patched["next_fire_at"]
    );

    // A trigger with an override prompt is dispatched now, with that prompt;
    // the stored target keeps its own.
    let (status, triggered) = schedules
        .post(
            &id,
            "trigger",
            &json!({ "override_prompt": "one-off override prompt" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{triggered}");
    let trigger_run = triggered["run"]["id"].as_str().expect("trigger run").to_string();
    let run = schedules
        .wait_run(&id, 90, "the triggered run to be dispatched", |r| {
            r["id"] == json!(trigger_run) && r["target_task_id"].is_string()
        })
        .await;
    let task_id = assert_fired_run(&run, "trigger");
    assert_eq!(
        schedules.task(&task_id).await["prompt"],
        json!("one-off override prompt"),
        "the trigger's override prompt did not reach its task"
    );
    assert_eq!(
        schedules.get(&id).await["target"]["task_payload_json"]["prompt"],
        json!("stored prompt")
    );
    schedules
        .wait_run(&id, 120, "the triggered run to end", |r| {
            r["id"] == json!(trigger_run) && r["state"] == json!("Succeeded")
        })
        .await;
    schedules.delete(&id).await;
}

/// `ah task --schedule` stores a payload a fire can launch: its every-minute
/// fire creates a task in the given repository and completes; an RRULE
/// schedule from the CLI is accepted, as is `validate-schedule --rrule`.
async fn cli_schedules_fire_and_rrule_is_accepted(env: &mut Environment, server: &RunningServer) {
    let schedules = Schedules { server };
    // The repository the CLI runs in, with `mock-agent` as its default agent.
    let repo = env.dir().join("cli-repo");
    std::fs::create_dir_all(repo.join(".agents")).expect("repo");
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(
        repo.join(".agents/config.toml"),
        format!(
            "[[default-agents]]\nmodel = \"\"\ncount = 1\n\n[default-agents.agent]\nsoftware = \
             \"Acp\"\nversion = \"test\"\n\n[default-agents.acp_stdio_launch_command]\nbinary = \
             \"mock-agent\"\nargs = [\"--disable-follower\", \"--scenario\", {:?}]\n",
            env.reply_scenario().display().to_string()
        ),
    )
    .expect("repo config");
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "agents"]);
    let url = server.url.clone();

    let out = env.run_ah(
        &repo,
        &[
            "task",
            "create",
            "--schedule",
            "every:60",
            "--prompt",
            "cli scheduled fire",
            "--working-copy",
            "in-place",
            "--remote-server",
            &url,
        ],
    );
    let created: Value = serde_json::from_str(&out).expect("ah task --schedule prints the task");
    let id = created["id"].as_str().expect("id").to_string();
    let payload = &created["target"]["task_payload_json"];
    assert!(
        payload["repo"].is_object() && payload["runtime"].is_object(),
        "ah task --schedule stores a payload the task endpoint rejects: {payload:#}"
    );
    let first = instant(&created["next_fire_at"], "the CLI task's next_fire_at");
    env.set_clock(first);
    let run = schedules
        .wait_run(&id, 90, "the `ah task --schedule` task to fire", |run| {
            run["target_task_id"].is_string() || run["state"] == json!("Failed")
        })
        .await;
    // A payload the task endpoint refuses fails at dispatch, with no task.
    assert!(
        run["target_task_id"].is_string(),
        "ah task --schedule stores a payload the task endpoint rejects: {run:#}"
    );
    let task_id = assert_fired_run(&run, "ah task --schedule");
    let task = schedules.task(&task_id).await;
    assert_eq!(task["prompt"], json!("cli scheduled fire"));
    let workspace = task["workspace_path"].as_str().expect("the task's workspace");
    assert_eq!(
        std::fs::canonicalize(workspace).expect("workspace"),
        std::fs::canonicalize(&repo).expect("repo"),
        "the scheduled task does not run in the given repository"
    );
    // `ah task` launches run the Agent Harbor task executor, whose manager
    // has no LLM here: it works until it is stopped, or its session fails.
    // While its task runs the run is in flight, and `ah scheduled-task
    // cancel-run` cancels it; a run whose task already failed is terminal.
    let run_id = run["id"].as_str().expect("run id").to_string();
    env.run_ah(
        &repo,
        &["scheduled-task", "delete", &id, "--remote-server", &url],
    );
    let out = env.run_ah(
        &repo,
        &[
            "scheduled-task",
            "cancel-run",
            &id,
            &run_id,
            "--remote-server",
            &url,
        ],
    );
    let cancelled: Value = serde_json::from_str(&out).expect("the cancelled run");
    assert!(
        cancelled["state"] == json!("Cancelled") || cancelled["state"] == json!("Failed"),
        "{cancelled:#}"
    );

    // An RRULE schedule from the CLI is accepted and scheduled.
    let out = env.run_ah(
        &repo,
        &[
            "task",
            "create",
            "--schedule",
            "rrule:FREQ=DAILY;BYHOUR=9;BYMINUTE=0",
            "--schedule-name",
            "cli-rrule",
            "--prompt",
            "cli rrule",
            "--working-copy",
            "in-place",
            "--remote-server",
            &url,
        ],
    );
    let rrule: Value = serde_json::from_str(&out).expect("the RRULE task");
    assert_eq!(rrule["schedule"]["trigger"]["kind"], json!("r_rule"));
    let next = instant(&rrule["next_fire_at"], "the RRULE task's next_fire_at");
    assert_eq!(
        (next.hour(), next.minute(), next.second()),
        (9, 0, 0),
        "{next}"
    );
    assert!(next > env.clock.now() && next <= env.clock.now() + ChronoDuration::days(1));
    let out = env.run_ah(
        &repo,
        &[
            "scheduled-task",
            "validate-schedule",
            "--rrule",
            "FREQ=DAILY;BYHOUR=9;BYMINUTE=0",
            "--remote-server",
            &url,
        ],
    );
    let preview: Value = serde_json::from_str(&out).expect("the preview");
    assert_eq!(
        preview["next_fires"].as_array().map(Vec::len),
        Some(5),
        "{preview:#}"
    );
    schedules.delete(rrule["id"].as_str().expect("id")).await;
}

/// Two tasks with the same cron and `jitter_secs = 600` get distinct,
/// in-range, reproducible fire times, and fire at them; a jitter above the
/// cap is refused.
async fn jitter_spreads_equal_schedules(env: &mut Environment, server: &RunningServer) {
    let schedules = Schedules { server };
    // Minute 20 of the next hour: the base fire is the following top of the
    // hour, which a five-minute offset cannot leave.
    let now = env.clock.now();
    let at = now
        .with_minute(20)
        .and_then(|t| t.with_second(0))
        .and_then(|t| t.with_nanosecond(0))
        .expect("minute 20")
        + ChronoDuration::hours(1);
    env.set_clock(at);
    let base = at.with_minute(0).expect("hour") + ChronoDuration::hours(1);
    let hourly = json!({ "trigger": { "kind": "cron", "expression": "0 * * * *" }, "timezone": "UTC", "jitter_secs": 600 });
    let mut fires = Vec::new();
    for name in ["jitter-a", "jitter-b"] {
        let created = schedules
            .create(&json!({
                "name": name,
                "schedule": hourly,
                "target": { "kind": "task", "task_payload_json": env.task_request(name, env.quick_agents()) },
            }))
            .await;
        let id = created["id"].as_str().expect("id").to_string();
        let fire = instant(&created["next_fire_at"], "a jittered next_fire_at");
        let offset = (fire - base).num_seconds();
        assert!(
            offset.abs() <= 300,
            "{name}'s fire {fire} is {offset}s from {base}"
        );
        let (_, preview) = send(
            reqwest::Method::GET,
            &server.api(&format!("/scheduled-tasks/{id}/next-fires?count=1")),
            None,
        )
        .await;
        assert_eq!(
            preview[0], created["next_fire_at"],
            "the jittered fire is not reproducible"
        );
        fires.push((id, fire));
    }
    env.log.line(format!("jittered fires: {fires:?} around {base}"));
    assert_ne!(
        fires[0].1, fires[1].1,
        "scheduled-task jitter is never applied: equal fires"
    );
    let last = fires.iter().map(|(_, fire)| *fire).max().expect("fires");
    env.set_clock(last + ChronoDuration::seconds(1));
    for (id, fire) in &fires {
        let run = schedules
            .wait_run(id, 90, "the jittered fire", |r| {
                r["target_task_id"].is_string()
            })
            .await;
        assert_eq!(
            instant(&run["fire_at"], "fire_at"),
            *fire,
            "fired off its jittered instant"
        );
        assert_fired_run(&run, "jitter");
        schedules
            .wait_run(id, 120, "the jittered run to end", |r| {
                r["state"] == json!("Succeeded")
            })
            .await;
        schedules.delete(id).await;
    }
    let (status, refused) = send(
        reqwest::Method::POST,
        &server.api("/scheduled-tasks"),
        Some(&json!({
            "name": "jitter-too-large",
            "schedule": { "trigger": { "kind": "cron", "expression": "0 * * * *" }, "timezone": "UTC", "jitter_secs": 3601 },
            "target": { "kind": "task", "task_payload_json": env.task_request("x", env.quick_agents()) },
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(refused["kind"], json!("JitterTooLarge"));
}

/// Wait until every pid in `pids` has stopped.
async fn wait_stopped(env: &mut Environment, pids: &[i32], what: &str) {
    assert!(
        !pids.is_empty(),
        "vacuity: no agent pid was recorded for {what}"
    );
    let pids = pids.to_vec();
    wait_until(Duration::from_secs(60), what, || {
        let pids = pids.clone();
        async move { pids.iter().all(|pid| !process_running(*pid)) }
    })
    .await;
    env.log.line(format!("{what}: {pids:?} stopped"));
}

/// `Forbid` skips a fire while the previous run's task is still running, and
/// a `timeout_secs` expiry stops that task; `Replace` cancels the previous
/// run's running task and starts the new one.
async fn forbid_holds_and_timeout_and_replace_stop_the_task(
    env: &mut Environment,
    server: &RunningServer,
) {
    let schedules = Schedules { server };
    let created = schedules
        .create(&json!({
            "name": "forbid-slow",
            "schedule": every_minute(),
            "target": { "kind": "task", "task_payload_json": env.task_request("slow", env.slow_agents("forbid")) },
            "concurrency_policy": "Forbid",
            "timeout_secs": 300,
        }))
        .await;
    let id = created["id"].as_str().expect("id").to_string();
    env.set_clock(instant(&created["next_fire_at"], "next_fire_at"));
    let first = schedules
        .wait_run(&id, 90, "the Forbid task's first fire", |r| {
            r["target_task_id"].is_string()
        })
        .await;
    let task_id = assert_fired_run(&first, "Forbid");
    wait_until(Duration::from_secs(90), "the slow agent to start", || {
        let started = !env.pids("forbid").is_empty();
        async move { started }
    })
    .await;
    let agents = env.pids("forbid");

    // The next fire comes while the first run's task still runs.
    let next = instant(&schedules.get(&id).await["next_fire_at"], "next_fire_at");
    env.set_clock(next);
    let skipped = schedules
        .wait_run(&id, 90, "the second fire under Forbid", |r| {
            r["fire_at"] != first["fire_at"]
        })
        .await;
    assert_eq!(
        skipped["skipped_reason"],
        json!("ConcurrencyForbid"),
        "a scheduled run leaves the in-flight states at dispatch: Forbid did not hold while the \
         run's task was running: {skipped:#}"
    );
    let first_now = schedules.run(&id, first["id"].as_str().unwrap()).await;
    assert_eq!(first_now["state"], json!("Running"), "{first_now:#}");

    // Past `timeout_secs` from its start, the run fails and its task stops.
    let started = instant(&first["started_at"], "started_at");
    env.set_clock((started + ChronoDuration::seconds(301)).max(env.clock.now()));
    let timed_out = schedules
        .wait_run(&id, 90, "the run to time out", |r| {
            r["id"] == first["id"] && r["state"] == json!("Failed")
        })
        .await;
    assert_eq!(
        timed_out["failure_reason"],
        json!("Timeout"),
        "{timed_out:#}"
    );
    wait_until(
        Duration::from_secs(90),
        "the timed-out run's session to be cancelled",
        || {
            let schedules = Schedules { server };
            let task_id = task_id.clone();
            async move {
                let statuses = schedules.session_statuses(&task_id).await;
                !statuses.is_empty() && statuses.iter().all(|s| s == "cancelled")
            }
        },
    )
    .await;
    wait_stopped(env, &agents, "the timed-out run's agent").await;
    schedules.delete(&id).await;

    // Replace: the next fire cancels the previous run's running task.
    let created = schedules
        .create(&json!({
            "name": "replace-slow",
            "schedule": every_minute(),
            "target": { "kind": "task", "task_payload_json": env.task_request("slow", env.slow_agents("replace")) },
            "concurrency_policy": "Replace",
        }))
        .await;
    let id = created["id"].as_str().expect("id").to_string();
    env.set_clock(instant(&created["next_fire_at"], "next_fire_at"));
    let first = schedules
        .wait_run(&id, 90, "the Replace task's first fire", |r| {
            r["target_task_id"].is_string()
        })
        .await;
    let first_task = assert_fired_run(&first, "Replace");
    wait_until(Duration::from_secs(90), "the slow agent to start", || {
        let started = !env.pids("replace").is_empty();
        async move { started }
    })
    .await;
    let first_agents = env.pids("replace");
    let next = instant(&schedules.get(&id).await["next_fire_at"], "next_fire_at");
    env.set_clock(next);
    let second = schedules
        .wait_run(&id, 90, "the replacing fire", |r| {
            r["id"] != first["id"] && r["target_task_id"].is_string()
        })
        .await;
    let replaced = schedules.run(&id, first["id"].as_str().unwrap()).await;
    assert_eq!(replaced["state"], json!("Replaced"), "{replaced:#}");
    assert_eq!(replaced["skipped_reason"], json!("ConcurrencyReplace"));
    wait_until(
        Duration::from_secs(90),
        "the replaced run's session to be cancelled",
        || {
            let schedules = Schedules { server };
            let task_id = first_task.clone();
            async move {
                let statuses = schedules.session_statuses(&task_id).await;
                !statuses.is_empty() && statuses.iter().all(|s| s == "cancelled")
            }
        },
    )
    .await;
    wait_stopped(env, &first_agents, "the replaced run's agent").await;
    // Clean up: the replacing run's task is cancelled through its run.
    schedules.delete(&id).await;
    let (status, cancelled) = schedules
        .post(
            &id,
            &format!("runs/{}/cancel", second["id"].as_str().unwrap()),
            &json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(cancelled["state"], json!("Cancelled"), "{cancelled:#}");
    let second_task = second["target_task_id"].as_str().expect("task").to_string();
    wait_until(
        Duration::from_secs(90),
        "the cancelled run's session to end",
        || {
            let schedules = Schedules { server };
            let task_id = second_task.clone();
            async move {
                let statuses = schedules.session_statuses(&task_id).await;
                !statuses.is_empty() && statuses.iter().all(|s| s == "cancelled")
            }
        },
    )
    .await;
    // Its agent may not have started before the cancel; any that did stops.
    let later: Vec<i32> = env
        .pids("replace")
        .into_iter()
        .filter(|pid| !first_agents.contains(pid))
        .collect();
    if !later.is_empty() {
        wait_stopped(env, &later, "the cancelled run's agent").await;
    }
}

/// A task paused until an instant that passes resumes then, with its next
/// fire after it and no catch-up of the fires the pause skipped.
async fn paused_task_resumes_without_catch_up(env: &mut Environment, server: &RunningServer) {
    let schedules = Schedules { server };
    let created = schedules
        .create(&json!({
            "name": "paused-until",
            "schedule": every_minute(),
            "target": { "kind": "task", "task_payload_json": env.task_request("paused", env.quick_agents()) },
        }))
        .await;
    let id = created["id"].as_str().expect("id").to_string();
    let until = env.clock.now() + ChronoDuration::seconds(30);
    let paused = schedules
        .patch(
            &id,
            &json!({ "status": "Paused", "paused_until": until.to_rfc3339() }),
        )
        .await;
    assert_eq!(paused["status"], json!("Paused"));
    // Two of its fires fall inside the pause; then `paused_until` is past.
    // The clock lands five seconds past a minute, so the resumed task's
    // first regular fire is close to a minute away and cannot fall inside
    // the no-catch-up window below (the clock keeps advancing with real
    // time).
    let past_pause = env.clock.now() + ChronoDuration::seconds(150);
    let resume_at = past_pause
        .with_second(5)
        .and_then(|t| t.with_nanosecond(0))
        .expect("a whole second");
    assert!(resume_at > until, "{resume_at} is not after the pause");
    env.set_clock(resume_at);
    let resume_from = env.clock.now();
    wait_until(
        Duration::from_secs(60),
        "a paused scheduled task never resumes at paused_until",
        || {
            let schedules = Schedules { server };
            let id = id.clone();
            async move { schedules.get(&id).await["status"] == json!("Enabled") }
        },
    )
    .await;
    let resumed = schedules.get(&id).await;
    assert!(resumed["paused_until"].is_null(), "{resumed:#}");
    let next = instant(&resumed["next_fire_at"], "the resumed task's next_fire_at");
    assert!(
        next > resume_from,
        "the resumed task's next fire {next} is not after {resume_from}"
    );
    // No catch-up run of the fires the pause skipped.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        schedules.runs(&id).await,
        Vec::<Value>::new(),
        "a catch-up run was made"
    );
    schedules.delete(&id).await;
}

/// A reaper pass trims a task's run history to its `max_runs`.
async fn reaper_trims_runs_to_max_runs(env: &mut Environment, server: &RunningServer) {
    let schedules = Schedules { server };
    // Each fire fails at dispatch (the payload is no task request), which is
    // a terminal run like any other.
    let created = schedules
        .create(&json!({
            "name": "reaped",
            "schedule": every_minute(),
            "target": { "kind": "task", "task_payload_json": { "prompt": "not a task request" } },
            "history_retention": { "max_runs": 2 },
        }))
        .await;
    let id = created["id"].as_str().expect("id").to_string();
    for fired in 1..=5usize {
        let next = instant(&schedules.get(&id).await["next_fire_at"], "next_fire_at");
        env.set_clock(next);
        wait_until(Duration::from_secs(60), &format!("fire {fired}"), || {
            let schedules = Schedules { server };
            let id = id.clone();
            async move {
                let runs = schedules.runs(&id).await;
                runs.len() == fired && runs.iter().all(|r| r["state"] == json!("Failed"))
            }
        })
        .await;
    }
    let (status, _) = schedules.post(&id, "pause", &json!({})).await;
    assert_eq!(status, StatusCode::OK);
    let mut fires: Vec<String> = schedules
        .runs(&id)
        .await
        .iter()
        .map(|r| r["fire_at"].as_str().unwrap().to_string())
        .collect();
    fires.sort();
    // The daily reaper's next pass.
    env.set_clock(env.clock.now() + ChronoDuration::hours(24) + ChronoDuration::minutes(1));
    wait_until(
        Duration::from_secs(60),
        "scheduled-task run history is never reaped: max_runs = 2 after five runs",
        || {
            let schedules = Schedules { server };
            let id = id.clone();
            async move { schedules.runs(&id).await.len() == 2 }
        },
    )
    .await;
    let mut kept: Vec<String> = schedules
        .runs(&id)
        .await
        .iter()
        .map(|r| r["fire_at"].as_str().unwrap().to_string())
        .collect();
    kept.sort();
    assert_eq!(
        kept,
        fires[3..].to_vec(),
        "the reaper kept other than the newest two"
    );
    schedules.delete(&id).await;
}

/// `0 9 1 * MON` fires on a Monday that is not the 1st (POSIX day-of-month OR
/// day-of-week).
async fn monday_cron_fires_on_a_monday(env: &mut Environment, server: &RunningServer) {
    let schedules = Schedules { server };
    // Noon on the next Sunday whose Monday is not the 1st.
    let mut sunday = env.clock.now().date_naive() + ChronoDuration::days(1);
    while sunday.weekday() != chrono::Weekday::Sun || sunday.succ_opt().unwrap().day() == 1 {
        sunday += ChronoDuration::days(1);
    }
    env.set_clock(Utc.from_utc_datetime(&sunday.and_hms_opt(12, 0, 0).unwrap()));
    let monday = Utc.from_utc_datetime(&sunday.succ_opt().unwrap().and_hms_opt(9, 0, 0).unwrap());
    let created = schedules
        .create(&json!({
            "name": "first-or-monday",
            "schedule": { "trigger": { "kind": "cron", "expression": "0 9 1 * MON" }, "timezone": "UTC" },
            "target": { "kind": "task", "task_payload_json": env.task_request("monday", env.quick_agents()) },
        }))
        .await;
    let id = created["id"].as_str().expect("id").to_string();
    assert_eq!(
        instant(&created["next_fire_at"], "next_fire_at"),
        monday,
        "cron and RRULE schedules fire on different days than specified: `0 9 1 * MON` does \
         not fire on Monday {monday}"
    );
    env.set_clock(monday);
    let run = schedules
        .wait_run(&id, 90, "the Monday fire", |r| {
            r["target_task_id"].is_string()
        })
        .await;
    assert_eq!(instant(&run["fire_at"], "fire_at"), monday);
    assert_fired_run(&run, "0 9 1 * MON");
    schedules
        .wait_run(&id, 120, "the Monday run to end", |r| {
            r["state"] == json!("Succeeded")
        })
        .await;
    schedules.delete(&id).await;
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Through the real server and CLI, with an injected clock: every clause of
/// the EP5 verification entry (see the module docs for the issue each one
/// regresses).
#[test]
fn e2e_scheduler_defects_fixed() {
    let mut env = Environment::new("e2e_scheduler_defects_fixed");
    runtime().block_on(async {
        let mut daemon =
            ScopedTestDaemonEnvironment::install(env.dir(), env.ah.clone()).expect("daemon scope");
        let server = start_server(&env, false).await;
        env.log.line(format!("server {}", server.url));

        rest_task_fires_patch_and_trigger(&mut env, &server).await;
        env.log.line("clause: REST task, PATCH, trigger — ok");
        cli_schedules_fire_and_rrule_is_accepted(&mut env, &server).await;
        env.log.line("clause: ah task --schedule, RRULE — ok");
        jitter_spreads_equal_schedules(&mut env, &server).await;
        env.log.line("clause: jitter — ok");
        forbid_holds_and_timeout_and_replace_stop_the_task(&mut env, &server).await;
        env.log.line("clause: Forbid, timeout, Replace — ok");
        paused_task_resumes_without_catch_up(&mut env, &server).await;
        env.log.line("clause: paused_until — ok");
        reaper_trims_runs_to_max_runs(&mut env, &server).await;
        env.log.line("clause: reaper — ok");
        monday_cron_fires_on_a_monday(&mut env, &server).await;
        env.log.line("clause: 0 9 1 * MON — ok");

        drop(server);
        daemon.cleanup().expect("daemon cleanup");
    });
}

/// `specs/Scheduled-Tasks.md` § Verification points → Failure surfaces,
/// point 25: a run that cannot be placed records
/// `failure_reason = "NoMatchingExecutor"` and publishes one
/// `ScheduledTaskFailed` notification (issue
/// `2026-10-11-scheduled-run-failures-are-neither-classified-nor-notified`).
/// The server places on enrolled executors and none is enrolled, so a task
/// that requires `gpu.cuda` is refused.
#[test]
fn scheduled_run_that_cannot_be_placed_is_classified_and_notified() {
    let mut env =
        Environment::new("scheduled_run_that_cannot_be_placed_is_classified_and_notified");
    runtime().block_on(async {
        let mut daemon =
            ScopedTestDaemonEnvironment::install(env.dir(), env.ah.clone()).expect("daemon scope");
        let server = start_server(&env, true).await;
        let schedules = Schedules { server: &server };
        let mut request = env.task_request("needs a gpu", env.quick_agents());
        request["requires"] = json!([{ "name": "gpu.cuda" }]);
        let created = schedules
            .create(&json!({
                "name": "unplaceable",
                "schedule": every_minute(),
                "target": { "kind": "task", "task_payload_json": request },
                "notify_on_failure": true,
            }))
            .await;
        let id = created["id"].as_str().expect("id").to_string();
        env.set_clock(instant(&created["next_fire_at"], "next_fire_at"));
        let run = schedules
            .wait_run(&id, 90, "the unplaceable fire to fail", |r| r["state"] == json!("Failed"))
            .await;
        env.log.line(format!("failed run: {run:#}"));
        assert_eq!(run["failure_reason"], json!("NoMatchingExecutor"), "{run:#}");
        let run_id = run["id"].as_str().unwrap().to_string();
        let notifications = || async {
            sqlx::query_as::<_, (String,)>(
                "SELECT CAST(payload AS TEXT) FROM notifications WHERE kind = 'ScheduledTaskFailed'",
            )
            .fetch_all(server.state.db.pool())
            .await
            .expect("notifications")
        };
        wait_until(Duration::from_secs(30), "the ScheduledTaskFailed notification", || async {
            !notifications().await.is_empty()
        })
        .await;
        let published = notifications().await;
        assert_eq!(published.len(), 1, "{published:?}");
        assert!(published[0].0.contains(&run_id), "{published:?}");
        schedules.delete(&id).await;
        drop(server);
        daemon.cleanup().expect("daemon cleanup");
    });
}

/// The out-of-process [`ah_scheduled_tasks_runtime::RestFireDispatcher`]
/// records the task the server created for a fire (`task_id` of
/// `CreateTaskResponse`, issue
/// `2026-10-11-a-scheduled-runs-downstream-task-id-is-never-recorded`), keeps
/// the run in flight, and reads the task's outcome once it completes.
#[test]
fn rest_fire_dispatcher_records_the_created_task() {
    use ah_domain_types::scheduled_task::{RunState, ScheduledTaskRun};
    use ah_scheduled_tasks_runtime::{FireDispatcher as _, RestFireDispatcher, TargetTaskOutcome};
    let mut env = Environment::new("rest_fire_dispatcher_records_the_created_task");
    runtime().block_on(async {
        let mut daemon =
            ScopedTestDaemonEnvironment::install(env.dir(), env.ah.clone()).expect("daemon scope");
        let server = start_server(&env, false).await;
        let schedules = Schedules { server: &server };
        let created = schedules
            .create(&json!({
                "name": "dispatched-over-http",
                "schedule": { "trigger": { "kind": "cron", "expression": "0 0 1 1 *" }, "timezone": "UTC" },
                "target": { "kind": "task", "task_payload_json": env.task_request("over http", env.quick_agents()) },
            }))
            .await;
        let task: ah_domain_types::scheduled_task::ScheduledTask =
            serde_json::from_value(created).expect("a scheduled task");
        let run = ScheduledTaskRun {
            id: uuid::Uuid::now_v7().to_string(),
            scheduled_task_id: task.id.clone(),
            org_id: ORG.to_string(),
            fire_at: Utc::now(),
            started_at: Some(Utc::now()),
            ended_at: None,
            state: RunState::Running,
            target_session_id: None,
            target_task_id: None,
            error: None,
            skipped_reason: None,
            failure_reason: None,
            metadata_json: None,
            created_at: Utc::now(),
        };
        let dispatcher = RestFireDispatcher::new(server.api(""), None);
        let outcome = dispatcher.dispatch(&task, &run).await.expect("the dispatch");
        env.log.line(format!("outcome: {outcome:?}"));
        let task_id = outcome.target_task_id.clone().expect("the created task's ID is recorded");
        assert!(outcome.in_flight, "the run stays in flight while its task runs");
        assert_eq!(schedules.task(&task_id).await["prompt"], json!("over http"));
        wait_until(Duration::from_secs(120), "the task's outcome", || async {
            dispatcher.task_outcome(ORG, &task_id).await.ok().flatten().is_some()
        })
        .await;
        assert_eq!(
            dispatcher.task_outcome(ORG, &task_id).await.expect("outcome"),
            Some(TargetTaskOutcome::Succeeded)
        );
        drop(server);
        daemon.cleanup().expect("daemon cleanup");
    });
}
