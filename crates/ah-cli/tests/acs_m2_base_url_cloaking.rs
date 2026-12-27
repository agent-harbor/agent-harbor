// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent start --llm-api-proxy-url` and the cloaking opt-in
//! (`specs/3rd-Party-Agents/Credential-Switching.md` § Configuration flags
//! (ACS-M2), decisions Q3 and Q6; review row 9 of
//! `specs/3rd-Party-Agents/Credential-Substitution-Review.md`).
//!
//! The base-URL proxy can send a Claude subscription login only by cloaking
//! it as Claude Code, so:
//!
//! - with `cloaking` off (the default), such a launch is refused with
//!   `llm_proxy_cloaking_disabled` before the agent starts and before any
//!   session is prepared;
//! - a repository's `.agents/config.toml` cannot turn cloaking on: both keys
//!   are honoured from trusted layers only;
//! - with `cloaking = "on"` and `cloaking-risk-acknowledged = true` in the
//!   user's own configuration, `ah` prints the disclaimer, prepares the
//!   session with the cloaking permission, and the agent starts;
//! - `cloaking = "on"` without the acknowledgement takes no effect;
//! - an API-key launch needs no cloaking and is prepared without it.
//!
//! Everything past the two stand-ins is real: the `ah` binary, its
//! configuration layers and the policy floor, and the launch path.
//!
//! # Mocks
//!
//! - **Stand-in `claude`** (`AH_CLAUDE_BINARY`): a shell script that answers
//!   `--version` and otherwise records that it ran. Justification: the
//!   assertion is whether the agent was started at all, and the real Claude
//!   Code would need a real login.
//! - **Recording `/prepare-session` endpoint** (this file, `PrepareRecorder`):
//!   records each body `ah` sends and answers with a session id.
//!   Justification: the assertion is on what `ah` asks the proxy for (the
//!   cloaking permission); the proxy's own handling of that permission is
//!   tested against the real proxy in
//!   `crates/llm-api-proxy/tests/local_base_url_interventions.rs`.
//!
//! Every token and key below is an invented test value.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)]

use std::io::Write as _;
use std::net::SocketAddr;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::routing::post;
use serde_json::{Value, json};

/// An invented Claude subscription token (its prefix makes `ah` read it as a
/// subscription login, as it does for a real one).
const SUBSCRIPTION_TOKEN: &str = "sk-ant-oat01-invented-acs-m2-launch";
/// An invented Anthropic API key.
const API_KEY: &str = "sk-ant-api03-invented-acs-m2-launch";

/// The words the disclaimer must contain, wherever its line breaks fall.
const DISCLAIMER_WORDS: &[&str] = &["cloaking", "impersonated", "restricted", "risk"];

const LAUNCH_DEADLINE: Duration = Duration::from_secs(180);

/// A test's working directory, kept and printed when the test fails.
struct LaunchDir {
    dir: Option<tempfile::TempDir>,
}

impl LaunchDir {
    fn new(name: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix(&format!("acs-m2-launch-{name}-"))
            .tempdir()
            .expect("create the launch directory");
        Self { dir: Some(dir) }
    }

    fn path(&self) -> &Path {
        self.dir.as_ref().expect("directory present").path()
    }
}

impl Drop for LaunchDir {
    fn drop(&mut self) {
        if std::thread::panicking() {
            if let Some(dir) = self.dir.take() {
                let kept = dir.keep();
                let mut report = format!("test logs: {}", kept.display());
                for name in ["ah.stdout", "ah.stderr"] {
                    let path = kept.join(name);
                    if let Ok(metadata) = std::fs::metadata(&path) {
                        report.push_str(&format!(
                            "\n  {} ({} bytes)",
                            path.display(),
                            metadata.len()
                        ));
                    }
                }
                let _ = writeln!(std::io::stderr().lock(), "{report}");
            }
        }
    }
}

/// The recording `/prepare-session` endpoint.
struct PrepareRecorder {
    url: String,
    prepared: Arc<Mutex<Vec<Value>>>,
    task: tokio::task::JoinHandle<()>,
}

impl PrepareRecorder {
    async fn start() -> Self {
        let prepared: Arc<Mutex<Vec<Value>>> = Arc::default();
        let app =
            Router::new()
                .route(
                    "/prepare-session",
                    post(
                        |State(prepared): State<Arc<Mutex<Vec<Value>>>>,
                         Json(body): Json<Value>| async move {
                            prepared.lock().expect("prepared record").push(body);
                            Json(json!({"session_id": "session-acs-m2-fixture"}))
                        },
                    ),
                )
                .with_state(prepared.clone());
        let listener =
            tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind the recorder");
        let addr: SocketAddr = listener.local_addr().expect("recorder address");
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve the recorder");
        });
        Self {
            url: format!("http://{addr}"),
            prepared,
            task,
        }
    }

    fn prepared(&self) -> Vec<Value> {
        self.prepared.lock().expect("prepared record").clone()
    }
}

impl Drop for PrepareRecorder {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// What one launch left behind.
struct Launch {
    /// Kept for the launch's lifetime, so a failing assertion keeps it.
    _dir: LaunchDir,
    success: bool,
    stderr: String,
    agent_ran: bool,
    prepared: Vec<Value>,
}

impl Launch {
    fn shows_disclaimer(&self) -> bool {
        let text = self.stderr.to_ascii_lowercase();
        DISCLAIMER_WORDS.iter().all(|word| text.contains(word))
    }

    /// The cloaking permission of the one provider the launch prepared.
    fn prepared_cloaking(&self) -> Option<bool> {
        assert_eq!(self.prepared.len(), 1, "one session was prepared");
        let provider = &self.prepared[0]["providers"][0];
        Some(provider.get("cloaking").and_then(Value::as_bool).unwrap_or(false))
    }
}

fn write_program(path: &Path, contents: &str) {
    ah_test_process_tree::write_executable(path, contents).expect("write a stand-in program");
}

/// Free `command` from the test runner's own session and provider
/// configuration, keeping the dev shell's two Agent Harbor variables.
fn insulate(command: &mut tokio::process::Command) {
    const KEPT: &[&str] = &["AH_DEV_MODE", "AH_SANDBOX_TOOLS_DIR"];
    for (name, _) in std::env::vars_os() {
        let Some(name) = name.to_str() else {
            continue;
        };
        let ambient = ["AH_", "_AH_", "ANTHROPIC_", "CLAUDE", "XDG_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
            || name == "LLM_API_PROXY";
        if ambient && !KEPT.contains(&name) {
            command.env_remove(name);
        }
    }
}

/// Run `ah agent start --agent claude --llm-api-proxy-url <recorder>` with
/// `credential` as the agent's `ANTHROPIC_API_KEY`, the user configuration
/// `user_config` and the repository configuration `repo_config`. The host's
/// managed configuration (`/etc/agent-harbor/users/<account>.toml`), a
/// trusted layer that may set the cloaking keys these tests judge, is kept
/// away ([`ah_test_private_daemon::no_managed_config`]): `insulate` drops
/// the suite's own `AH_MANAGED_CONFIG`.
async fn launch(name: &str, credential: &str, user_config: &str, repo_config: &str) -> Launch {
    let dir = LaunchDir::new(name);
    let ah_home = dir.path().join("ah-home");
    let home = dir.path().join("home");
    let work = dir.path().join("work");
    for directory in [&ah_home, &home, &work.join(".agents")] {
        std::fs::create_dir_all(directory).expect("create a fixture directory");
    }
    // `$AH_HOME/config.toml` is the user layer (a trusted layer).
    std::fs::write(ah_home.join("config.toml"), user_config).expect("the user config");
    for git in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.email=acs-m2@example.invalid",
            "-c",
            "user.name=ACS M2",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ][..],
    ] {
        let status = Command::new("git").args(git).current_dir(&work).status().expect("run git");
        assert!(status.success(), "git {git:?} failed");
    }
    // The repository layer (untrusted), written after the commit so it is
    // part of the checkout the launch reads.
    std::fs::write(work.join(".agents/config.toml"), repo_config).expect("the repo config");

    let marker = dir.path().join("agent-ran");
    let claude = dir.path().join("claude");
    write_program(
        &claude,
        &format!(
            "#!/bin/sh\n\
             case \"$1\" in --version) echo '2.1.300 (Claude Code)'; exit 0 ;; esac\n\
             touch {marker}\n\
             exit 0\n",
            marker = shell_words::quote(&marker.to_string_lossy()),
        ),
    );
    let recorder = PrepareRecorder::start().await;

    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
    insulate(&mut command);
    ah_test_private_daemon::apply_env(
        command.as_std_mut(),
        &[ah_test_private_daemon::no_managed_config(&ah_home)],
    );
    command
        .args([
            "agent",
            "start",
            "--no-sandbox",
            "--agent",
            "claude",
            "--no-record",
            "--non-interactive",
            "--working-copy",
            "in-place",
            "--cwd",
        ])
        .arg(&work)
        .args(["--prompt", "hello", "--llm-api-proxy-url", &recorder.url])
        .current_dir(&work)
        .env("HOME", &home)
        .env(ah_core::AH_TEST_HOME_ENV, &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("AH_HOME", &ah_home)
        .env("AH_CLAUDE_BINARY", &claude)
        .env("ANTHROPIC_API_KEY", credential)
        .env("AH_REQUEST_CAPTURE", "0")
        .env("AH_LOG_LEVEL", "info")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(LAUNCH_DEADLINE, command.output())
        .await
        .expect("ah agent start finished in time")
        .expect("run ah agent start");
    std::fs::write(dir.path().join("ah.stdout"), &output.stdout).expect("keep stdout");
    std::fs::write(dir.path().join("ah.stderr"), &output.stderr).expect("keep stderr");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let launch = Launch {
        _dir: dir,
        success: output.status.success(),
        agent_ran: marker.exists(),
        prepared: recorder.prepared(),
        stderr,
    };
    assert!(
        !launch.stderr.contains(SUBSCRIPTION_TOKEN) && !launch.stderr.contains(API_KEY),
        "ah must not print the credential"
    );
    launch
}

const COMMITTED_CLOAKING: &str =
    "[credentials.interventions]\ncloaking = \"on\"\ncloaking-risk-acknowledged = true\n";

/// Cloaking off (the default): a subscription login on the base-URL path is
/// refused before the agent starts and before a session is prepared.
#[tokio::test]
async fn acs_m2_launch_refuses_a_subscription_login_without_cloaking() {
    let launch = launch("off", SUBSCRIPTION_TOKEN, "", "").await;
    assert!(!launch.success, "the launch is refused");
    assert!(
        launch.stderr.contains("llm_proxy_cloaking_disabled"),
        "the refusal names its code:\n{}",
        launch.stderr
    );
    assert!(!launch.agent_ran, "the agent never started");
    assert!(launch.prepared.is_empty(), "no session was prepared");
    assert!(!launch.shows_disclaimer());
}

/// A repository cannot opt into cloaking: the same refusal with both keys in
/// its committed `.agents/config.toml`.
#[tokio::test]
async fn acs_m2_a_repository_cannot_turn_cloaking_on() {
    let launch = launch("repo", SUBSCRIPTION_TOKEN, "", COMMITTED_CLOAKING).await;
    assert!(!launch.success, "the launch is refused");
    assert!(
        launch.stderr.contains("llm_proxy_cloaking_disabled"),
        "the refusal names its code:\n{}",
        launch.stderr
    );
    assert!(!launch.agent_ran, "the agent never started");
    assert!(launch.prepared.is_empty(), "no session was prepared");
}

/// `cloaking = "on"` without the acknowledgement takes no effect.
#[tokio::test]
async fn acs_m2_cloaking_without_the_acknowledgement_takes_no_effect() {
    let launch = launch(
        "unacknowledged",
        SUBSCRIPTION_TOKEN,
        "[credentials.interventions]\ncloaking = \"on\"\n",
        "",
    )
    .await;
    assert!(!launch.success, "the launch is refused");
    assert!(
        launch.stderr.contains("llm_proxy_cloaking_disabled"),
        "the refusal names its code:\n{}",
        launch.stderr
    );
    assert!(!launch.agent_ran, "the agent never started");
}

/// The positive control: the same opt-in in the user's own configuration
/// prints the disclaimer, prepares the session with the cloaking permission
/// and starts the agent.
#[tokio::test]
async fn acs_m2_the_users_opt_in_cloaks_with_the_disclaimer() {
    let launch = launch("user", SUBSCRIPTION_TOKEN, COMMITTED_CLOAKING, "").await;
    assert!(
        !launch.stderr.contains("llm_proxy_cloaking_disabled"),
        "the opt-in is honoured:\n{}",
        launch.stderr
    );
    assert!(
        launch.shows_disclaimer(),
        "the disclaimer is printed:\n{}",
        launch.stderr
    );
    assert_eq!(launch.prepared_cloaking(), Some(true));
    assert!(launch.agent_ran, "the agent started");
    assert!(launch.success, "the launch succeeds:\n{}", launch.stderr);
}

/// An API-key launch needs no cloaking: it is prepared without the
/// permission and without the disclaimer, whatever the configuration says.
#[tokio::test]
async fn acs_m2_an_api_key_launch_is_prepared_without_cloaking() {
    let launch = launch("api-key", API_KEY, COMMITTED_CLOAKING, "").await;
    assert!(launch.success, "the launch succeeds:\n{}", launch.stderr);
    assert!(launch.agent_ran, "the agent started");
    assert_eq!(launch.prepared_cloaking(), Some(false));
    assert!(!launch.shows_disclaimer(), "{}", launch.stderr);
}
