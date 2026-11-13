// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M29 verification: `ah task create` routes to the REST server because the
//! CALLER said so, not because the prompt happened to contain one of seven
//! phrases.
//!
//! Before M29, `ah task create` posted to `/api/v1/tasks` only when
//! `prompt_suggests_loop_driver()` matched a lowercase substring heuristic
//! over the prompt (`"dogfooding campaign"`, `"fix all failing tests"`, …).
//! Every other prompt fell through to a local `SessionLauncher`, and
//! `--remote-server` was read only inside that heuristic-gated branch — so
//! naming a server explicitly did not send the task there, and nothing said
//! so.
//!
//! Each test here drives the real binary against an in-process axum stub that
//! records `POST /api/v1/tasks`. No LLM provider is involved (campaign test
//! policy, M14): the stub answers with a canned `CreateTaskResponse`.

use ah_process_output::ReliableOutput;
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result};
use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{net::TcpListener, task::JoinHandle};

// ---------------------------------------------------------------------------
// REST stub
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Capture {
    create_calls: Arc<Mutex<Vec<Value>>>,
}

impl Capture {
    fn calls(&self) -> Vec<Value> {
        self.create_calls.lock().expect("capture mutex").clone()
    }
}

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
    capture: Capture,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn start_stub() -> Result<RunningServer> {
    let capture = Capture::default();
    let app = Router::new()
        .route("/api/v1/tasks", post(create_task))
        .with_state(capture.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base_url = format!("http://{}", listener.local_addr()?);
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("mock task server");
    });
    Ok(RunningServer {
        base_url,
        handle,
        capture,
    })
}

async fn create_task(
    State(capture): State<Capture>,
    Json(payload): Json<Value>,
) -> (StatusCode, Json<Value>) {
    capture.create_calls.lock().expect("capture mutex").push(payload);
    let body = json!({
        "task_id": "m29-task",
        "session_ids": ["m29-session"],
        "status": "running",
        "links": {
            "self": "/api/v1/tasks/m29-task",
            "events": "/api/v1/tasks/m29-task/events",
            "logs": "/api/v1/tasks/m29-task/logs",
        },
    });
    (StatusCode::CREATED, Json(body))
}

/// A TCP port with nothing listening on it: bound, read back, released.
async fn closed_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

// ---------------------------------------------------------------------------
// Repository fixture
// ---------------------------------------------------------------------------

struct Fixture {
    _home: TempDir,
    ah_home: TempDir,
    repo: TempDir,
    ah_bin: PathBuf,
}

fn git(repo: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .reliable_output()
        .with_context(|| format!("failed to run git {args:?}"))?;
    anyhow::ensure!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn fixture() -> Result<Fixture> {
    let home = TempDir::new().context("temp HOME")?;
    let ah_home = TempDir::new().context("temp AH_HOME")?;
    let repo = TempDir::new().context("temp repo")?;

    git(repo.path(), &["init", "-b", "main"])?;
    git(repo.path(), &["config", "user.email", "tester@example.com"])?;
    git(repo.path(), &["config", "user.name", "Tester"])?;
    std::fs::write(repo.path().join("README.md"), "initial").context("seed README")?;
    git(repo.path(), &["add", "README.md"])?;
    git(repo.path(), &["commit", "-m", "initial"])?;

    Ok(Fixture {
        _home: home,
        ah_home,
        repo,
        ah_bin: assert_cmd::cargo::cargo_bin("ah"),
    })
}

struct Run {
    success: bool,
    stdout: String,
    stderr: String,
}

impl Fixture {
    /// Run `ah` in the fixture repository with a hermetic environment.
    ///
    /// `AH_TASK_FORCE_MOCK_MANAGER=1` substitutes the LOCAL task manager (this
    /// host has no multiplexer under test). It is deliberately left on for the
    /// server-route tests too: before M29 that flag also suppressed the REST
    /// branch outright, which is exactly the "ran locally and reported
    /// success" shape these tests must discriminate against.
    fn run(&self, args: &[&str], extra_env: &[(&str, &str)]) -> Result<Run> {
        let mut command = Command::new(&self.ah_bin);
        command
            .current_dir(self.repo.path())
            .args(args)
            .env("AH_HOME", self.ah_home.path())
            .env("HOME", self._home.path())
            .env(
                "AH_DAEMON_DB_PATH",
                self.ah_home.path().join("daemon.sqlite"),
            )
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("AH_TASK_FORCE_MOCK_MANAGER", "1")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL");
        for (k, v) in extra_env {
            command.env(k, v);
        }
        let output = command.reliable_output().context("failed to run ah")?;
        Ok(Run {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        })
    }
}

fn create_args<'a>(branch: &'a str, prompt: &'a str) -> Vec<&'a str> {
    vec![
        "task",
        "create",
        branch,
        "--prompt",
        prompt,
        "--non-interactive",
        "--push-to-remote",
        "false",
    ]
}

/// A prompt that matches NONE of the seven phrases the removed heuristic knew.
const ORDINARY_PROMPT: &str = "Add a hello function to the README.";
/// A prompt that DID match it (`"fix all failing tests"` + `until`/`green`).
const FORMER_MAGIC_PROMPT: &str = "Fix all failing tests and keep going until green.";

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// M29 Verification 1: `--remote-server <url> "<ordinary prompt>"` reaches the
/// server.
///
/// FAILS BEFORE THE FIX: the ordinary prompt matches no phrase, so the CLI
/// took the local path, ignored `--remote-server`, and exited 0 with the stub
/// never contacted.
#[tokio::test(flavor = "multi_thread")]
async fn remote_server_routes_an_ordinary_prompt_to_the_server() {
    let server = start_stub().await.expect("start stub");
    let fx = fixture().expect("fixture");

    let mut args = create_args("m29-ordinary", ORDINARY_PROMPT);
    args.extend_from_slice(&["--remote-server", &server.base_url]);
    let run = fx.run(&args, &[]).expect("run ah");

    let calls = server.capture.calls();
    server.stop().await;

    assert!(
        run.success,
        "ah task create --remote-server must succeed. stdout: {} stderr: {}",
        run.stdout, run.stderr
    );
    assert_eq!(
        calls.len(),
        1,
        "an ordinary prompt must reach POST /api/v1/tasks when a server is named. \
         stdout: {} stderr: {}",
        run.stdout,
        run.stderr
    );
    assert_eq!(
        calls[0].get("prompt").and_then(Value::as_str),
        Some(ORDINARY_PROMPT),
        "the server must receive the prompt the caller gave"
    );
}

/// M29 Verification 2: no residue of the heuristic — a prompt carrying a
/// former magic phrase behaves exactly like one that does not.
///
/// FAILS BEFORE THE FIX: with `--remote-server`, the magic prompt posted and
/// the ordinary one did not, so the two runs did not match.
#[tokio::test(flavor = "multi_thread")]
async fn former_magic_phrase_and_ordinary_prompt_take_the_same_route() {
    let server = start_stub().await.expect("start stub");

    // Arm 1 — a server is named: BOTH prompts must reach it, with request
    // bodies that differ only in the prompt field.
    let mut requests = Vec::new();
    for (branch, prompt) in [
        ("m29-same-ordinary", ORDINARY_PROMPT),
        ("m29-same-magic", FORMER_MAGIC_PROMPT),
    ] {
        let fx = fixture().expect("fixture");
        let mut args = create_args(branch, prompt);
        args.extend_from_slice(&["--remote-server", &server.base_url]);
        let run = fx.run(&args, &[]).expect("run ah");
        assert!(
            run.success,
            "prompt {prompt:?} must succeed. stdout: {} stderr: {}",
            run.stdout, run.stderr
        );
        let calls = server.capture.calls();
        assert_eq!(
            calls.len(),
            requests.len() + 1,
            "prompt {prompt:?} must reach the named server exactly once"
        );
        let mut body = calls.last().expect("captured body").clone();
        assert_eq!(
            body.get("prompt").and_then(Value::as_str),
            Some(prompt),
            "the server must receive the prompt the caller gave"
        );
        // Normalize the two fields that legitimately differ between runs.
        if let Some(obj) = body.as_object_mut() {
            obj.remove("prompt");
            obj.remove("workspace_path");
        }
        requests.push(body);
    }
    assert_eq!(
        requests[0], requests[1],
        "the two prompts must produce the same request, prompt text aside"
    );

    // Arm 2 — no server is named anywhere: NEITHER prompt may reach the stub.
    let before = server.capture.calls().len();
    for (branch, prompt) in [
        ("m29-local-ordinary", ORDINARY_PROMPT),
        ("m29-local-magic", FORMER_MAGIC_PROMPT),
    ] {
        let fx = fixture().expect("fixture");
        let run = fx.run(&create_args(branch, prompt), &[]).expect("run ah");
        assert!(
            run.success,
            "prompt {prompt:?} must succeed locally. stdout: {} stderr: {}",
            run.stdout, run.stderr
        );
    }
    let after = server.capture.calls().len();
    server.stop().await;
    assert_eq!(
        before, after,
        "with no server named, no prompt may be posted to one"
    );
}

/// M29 Verification 3: an unreachable named server FAILS. It must never fall
/// back to a local run, because a caller who named a server and got a local
/// run has been told nothing went wrong.
///
/// FAILS BEFORE THE FIX: `--remote-server` was ignored for this prompt, the
/// task ran locally, and the command exited 0.
#[tokio::test(flavor = "multi_thread")]
async fn unreachable_remote_server_fails_instead_of_running_locally() {
    let port = closed_port().await.expect("closed port");
    let url = format!("http://127.0.0.1:{port}");
    let fx = fixture().expect("fixture");

    let mut args = create_args("m29-unreachable", ORDINARY_PROMPT);
    args.extend_from_slice(&["--remote-server", &url]);
    let run = fx.run(&args, &[]).expect("run ah");

    assert!(
        !run.success,
        "an unreachable named server must fail the command, not fall back to \
         local execution. stdout: {} stderr: {}",
        run.stdout, run.stderr
    );
    assert!(
        run.stderr.contains(&url),
        "the failure must name the server that could not be reached. stderr: {}",
        run.stderr
    );
}

/// M29: the environment form of naming a server (`AH_REMOTE_SERVER`) routes
/// too — `specs/Configuration.md` defines flag / TOML / env as one
/// setting.
///
/// FAILS BEFORE THE FIX: the env var was read only inside the heuristic-gated
/// branch, which an ordinary prompt never entered.
#[tokio::test(flavor = "multi_thread")]
async fn ah_remote_server_env_routes_an_ordinary_prompt_to_the_server() {
    let server = start_stub().await.expect("start stub");
    let fx = fixture().expect("fixture");

    let run = fx
        .run(
            &create_args("m29-env", ORDINARY_PROMPT),
            &[("AH_REMOTE_SERVER", server.base_url.as_str())],
        )
        .expect("run ah");

    let calls = server.capture.calls();
    server.stop().await;

    assert!(
        run.success,
        "AH_REMOTE_SERVER must route successfully. stdout: {} stderr: {}",
        run.stdout, run.stderr
    );
    assert_eq!(
        calls.len(),
        1,
        "AH_REMOTE_SERVER must route an ordinary prompt to the server. \
         stdout: {} stderr: {}",
        run.stdout,
        run.stderr
    );
}

/// M29: `--execution local --remote-server <url>` is one command line saying
/// two different things. It is refused rather than silently resolved — the
/// silent resolution is what this milestone exists to remove.
///
/// FAILS BEFORE THE FIX: `--execution` did not exist, so clap rejected the
/// flag with a different (unrelated) message.
#[tokio::test(flavor = "multi_thread")]
async fn execution_local_with_an_explicit_remote_server_is_refused() {
    let server = start_stub().await.expect("start stub");
    let fx = fixture().expect("fixture");

    let mut args = create_args("m29-conflict", ORDINARY_PROMPT);
    args.extend_from_slice(&["--remote-server", &server.base_url, "--execution", "local"]);
    let run = fx.run(&args, &[]).expect("run ah");

    let calls = server.capture.calls();
    server.stop().await;

    assert!(!run.success, "contradictory flags must be refused");
    assert!(
        run.stderr.contains("--execution local conflicts with --remote-server"),
        "the refusal must name both flags. stderr: {}",
        run.stderr
    );
    assert!(
        calls.is_empty(),
        "a refused command line must not create a task"
    );
}

/// M29: `--dry-run` states the route it would take, so the decision is
/// inspectable without side effects.
///
/// FAILS BEFORE THE FIX: the dry-run plan had no execution-route section at
/// all, and `--execution` did not exist.
#[tokio::test(flavor = "multi_thread")]
async fn dry_run_states_the_execution_route() {
    let fx = fixture().expect("fixture");

    let local = fx
        .run(
            &[
                "task",
                "create",
                "m29-dry",
                "--prompt",
                ORDINARY_PROMPT,
                "--dry-run",
            ],
            &[],
        )
        .expect("run ah");
    assert!(local.success, "dry run must succeed: {}", local.stderr);
    assert!(
        local.stdout.contains("## Execution Route")
            && local.stdout.contains("this machine (local task manager)"),
        "local dry run must state the local route. stdout: {}",
        local.stdout
    );

    let remote = fx
        .run(
            &[
                "task",
                "create",
                "m29-dry",
                "--prompt",
                ORDINARY_PROMPT,
                "--dry-run",
                "--remote-server",
                "http://127.0.0.1:65000",
            ],
            &[],
        )
        .expect("run ah");
    assert!(remote.success, "dry run must succeed: {}", remote.stderr);
    assert!(
        remote.stdout.contains("REST server http://127.0.0.1:65000"),
        "named-server dry run must state that server. stdout: {}",
        remote.stdout
    );
}
