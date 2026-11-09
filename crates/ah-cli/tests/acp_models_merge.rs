// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration test: access-point merges models from multiple real upstream agents and preserves
//! unique agent prefixes.
//!
//! Layout:
//! - Launch `ah agent access-point` with two real `opencode-local acp` upstreams.
//! - Give each OpenCode process its own HOME, config, and workspace so startup state is isolated
//!   without replacing the third-party binary.
//! - Launch `ah acp --uds <socket> --daemonize disabled` and speak ACP over its stdio.
//! - Call initialize + session/new, then assert the merged model list contains
//!   prefixed entries from both upstreams.
//!
//! Unix-only — see the doc comment on `access_point_merges_models_with_prefixes`
//! for why this end-to-end test cannot complete within the harness's per-test
//! time budget on Windows (the external `opencode-local` tool's ACP
//! `session/new` is ~40s per call on Windows with a custom provider).
#![cfg(unix)]

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use agent_client_protocol::{
    Agent, ClientCapabilities, ClientSideConnection, Error as AcpError, InitializeRequest,
    InitializeResponse, NewSessionRequest, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, SessionNotification,
};
use anyhow::Context;
use serde_json::json;
use tokio::{fs, process::Command, task::LocalSet};

const ACCESS_POINT_IPC_READY_TIMEOUT: Duration = Duration::from_secs(120);
const ACCESS_POINT_IPC_READY_POLL: Duration = Duration::from_millis(100);
const ACCESS_POINT_MODEL_READY_TIMEOUT: Duration = Duration::from_secs(120);
const ACCESS_POINT_MODEL_READY_POLL: Duration = Duration::from_secs(2);
const OPENCODE_PREWARM_READY_TIMEOUT: Duration = Duration::from_secs(300);
const OPENCODE_PREWARM_REAP_TIMEOUT: Duration = Duration::from_secs(90);
#[cfg(test)]
const ACCESS_POINT_NEXTEST_TIMEOUT: Duration = Duration::from_secs(720);
#[cfg(test)]
const ACCESS_POINT_TIMEOUT_HEADROOM: Duration = Duration::from_secs(90);

fn ah_bin() -> PathBuf {
    assert_cmd::cargo::cargo_bin("ah")
}

/// Send SIGKILL to an entire process group on Unix. We make `ap_child` the
/// group leader (`process_group(0)`) so that the access-point and every
/// upstream agent it `fork+exec`'d are reaped together. Plain `Child::kill()`
/// only SIGKILLs the access-point itself; its children are reparented to
/// `init` and survive past the test boundary, where nextest correctly flags
/// them as a leak and where they go on to starve subsequent parallel runs
/// of FDs and ports.
#[cfg(unix)]
fn kill_process_group(pid: u32) {
    // Negative target = process group (see kill(2)). `pid` is the PGID
    // because we passed `process_group(0)` at spawn time, making the child
    // the leader of a brand-new group equal to its own PID.
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}

struct IsolatedOpenCode {
    home: PathBuf,
    config_path: PathBuf,
    config_text: String,
    workspace: PathBuf,
    provider_id: String,
    model_name: String,
}

fn opencode_stderr_line_signals_readiness(line: &str) -> bool {
    line.contains("service=acp-command setup connection")
        || line.contains("service=server")
        || line.contains("Database migration complete")
        || line.contains("message=\"setup connection\"")
        || line.contains("message=setup connection")
}

#[test]
fn opencode_readiness_accepts_current_and_legacy_log_lines() {
    assert!(opencode_stderr_line_signals_readiness(
        "timestamp=2026-07-03T02:43:59.959Z level=INFO run=d212167e message=\"setup connection\""
    ));
    assert!(opencode_stderr_line_signals_readiness(
        "timestamp=2026-07-02T13:20:07.818Z level=INFO service=acp-command setup connection"
    ));
    assert!(!opencode_stderr_line_signals_readiness(
        "timestamp=2026-07-03T02:43:59.959Z level=INFO message=loading path=/tmp/opencode.jsonc"
    ));
}

#[test]
fn access_point_ipc_ready_timeout_has_full_suite_headroom() {
    assert!(
        ACCESS_POINT_IPC_READY_TIMEOUT >= Duration::from_secs(120),
        "access-point startup spawns two real upstream agents and needs \
         enough readiness headroom under full-suite process pressure"
    );
    assert!(
        OPENCODE_PREWARM_READY_TIMEOUT >= Duration::from_secs(300),
        "fresh OpenCode SQLite migrations have exceeded 200s under full-suite I/O pressure"
    );
    assert_eq!(
        OPENCODE_PREWARM_READY_TIMEOUT
            + OPENCODE_PREWARM_REAP_TIMEOUT
            + ACCESS_POINT_IPC_READY_TIMEOUT
            + ACCESS_POINT_MODEL_READY_TIMEOUT
            + ACCESS_POINT_TIMEOUT_HEADROOM,
        ACCESS_POINT_NEXTEST_TIMEOUT,
        "the concurrent prewarm, readiness probes, and cleanup must fit beneath nextest"
    );
}

fn contains_all_expected_model_ids<'a>(
    model_ids: impl IntoIterator<Item = &'a str>,
    expected_model_ids: &[&str],
) -> bool {
    let model_ids = model_ids.into_iter().collect::<std::collections::HashSet<_>>();
    expected_model_ids.iter().all(|expected| model_ids.contains(expected))
}

#[test]
fn access_point_readiness_requires_each_expected_upstream_model() {
    let first = "OpenCode/test-proxy-a/test-model-a";
    let second = "OpenCode-2/test-proxy-b/test-model-b";
    let first_upstream_only = [
        "OpenCode/opencode/big-pickle",
        "OpenCode/opencode/gpt-5-nano",
        first,
    ];

    assert!(
        !contains_all_expected_model_ids(first_upstream_only, &[first, second]),
        "multiple built-in models from one upstream must not satisfy readiness"
    );
    assert!(contains_all_expected_model_ids(
        first_upstream_only.into_iter().chain([second]),
        &[first, second]
    ));
}

impl IsolatedOpenCode {
    async fn create(
        root: &Path,
        name: &str,
        provider_id: &str,
        model_name: &str,
    ) -> anyhow::Result<Self> {
        let home = root.join(format!("{name}-home"));
        let workspace = root.join(format!("{name}-workspace"));
        let config_path = root.join(format!("{name}-opencode.jsonc"));

        fs::create_dir_all(&home).await?;
        fs::create_dir_all(home.join(".config")).await?;
        fs::create_dir_all(&workspace).await?;
        let config_text = write_opencode_config(&config_path, provider_id, model_name).await?;

        Ok(Self {
            home,
            config_path,
            config_text,
            workspace,
            provider_id: provider_id.to_string(),
            model_name: model_name.to_string(),
        })
    }

    async fn prewarm(&self) -> anyhow::Result<()> {
        // Spawn `opencode-local acp` so the isolated HOME runs through the
        // one-time SQLite migration before the access-point starts probing
        // models. The acp subcommand has no "exit after init" flag, so we
        // read stderr until we see the migration-complete banner, then kill
        // the process. Without this prewarm, under heavy parallel-test load
        // the migration races the access-point's bounded model probe and the
        // merged model list ends up empty.
        //
        // Resolve via `which::which` so `Command::new` finds the Windows
        // `.cmd` shim (std doesn't traverse `PATHEXT`).
        use tokio::io::{AsyncBufReadExt, BufReader};

        let opencode_path = which::which("opencode-local")
            .map_err(|e| anyhow::anyhow!("opencode-local not on PATH: {e}"))?;
        let mut cmd = Command::new(opencode_path);
        cmd.arg("acp")
            .arg("--print-logs")
            .arg("--cwd")
            .arg(&self.workspace)
            .envs(self.env())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child =
            cmd.spawn().with_context(|| "failed to prewarm isolated opencode-local acp")?;
        let stderr = child.stderr.take().expect("piped stderr");
        let mut reader = BufReader::new(stderr).lines();

        let deadline = Instant::now() + OPENCODE_PREWARM_READY_TIMEOUT;
        let mut stderr_tail = Vec::new();
        let wait_result = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break Err(anyhow::anyhow!(
                    "timed out prewarming isolated opencode-local acp after {}s; stderr tail: {}",
                    OPENCODE_PREWARM_READY_TIMEOUT.as_secs(),
                    stderr_tail.join("\n")
                ));
            }

            match tokio::time::timeout(remaining, reader.next_line()).await {
                Ok(Ok(Some(line))) => {
                    if stderr_tail.len() == 8 {
                        stderr_tail.remove(0);
                    }
                    stderr_tail.push(line.clone());
                    if opencode_stderr_line_signals_readiness(&line) {
                        break Ok(());
                    }
                }
                Ok(Ok(None)) => {
                    break Err(anyhow::anyhow!(
                        "opencode-local acp exited before signaling readiness; stderr tail: {}",
                        stderr_tail.join("\n")
                    ));
                }
                Ok(Err(error)) => break Err(error.into()),
                Err(_) => {
                    break Err(anyhow::anyhow!(
                        "timed out prewarming isolated opencode-local acp after {}s; stderr tail: {}",
                        OPENCODE_PREWARM_READY_TIMEOUT.as_secs(),
                        stderr_tail.join("\n")
                    ));
                }
            }
        };

        // `Child::kill().await` includes an unbounded wait. Split signaling
        // from reaping so a descheduled Node process cannot hide the readiness
        // result past the test's outer diagnostic budget.
        let _ = child.start_kill();
        let reap_result = tokio::time::timeout(OPENCODE_PREWARM_REAP_TIMEOUT, child.wait()).await;

        wait_result?;
        match reap_result {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(error)) => Err(error.into()),
            Err(_) => anyhow::bail!(
                "timed out reaping isolated opencode-local acp after {}s",
                OPENCODE_PREWARM_REAP_TIMEOUT.as_secs()
            ),
        }
    }

    fn acp_command(&self) -> String {
        let env_args = self
            .env()
            .into_iter()
            .map(|(key, value)| format!("{key}={}", quote_shell_arg(&value)))
            .collect::<Vec<_>>()
            .join(" ");

        format!(
            "env {env_args} opencode-local acp --cwd {}",
            quote_shell_arg(&self.workspace.to_string_lossy())
        )
    }

    fn expected_prefixed_model_id(&self, prefix: &str) -> String {
        format!("{prefix}/{}/{}", self.provider_id, self.model_name)
    }

    fn env(&self) -> Vec<(String, String)> {
        vec![
            ("HOME".to_string(), self.home.to_string_lossy().to_string()),
            (
                "XDG_CONFIG_HOME".to_string(),
                self.home.join(".config").to_string_lossy().to_string(),
            ),
            // OpenCode keeps its SQLite database under `XDG_DATA_HOME`
            // (`opencode/opencode.db`) and its logs and caches under the
            // state and cache bases. `scripts/run-test-suite.sh` exports one
            // suite-wide value for each, which every child inherits, so with
            // HOME alone the two upstreams prewarmed concurrently below
            // migrated the SAME database and one exited with "database is
            // locked". Each instance gets all of its stores under its home.
            (
                "XDG_DATA_HOME".to_string(),
                self.home.join(".local/share").to_string_lossy().to_string(),
            ),
            (
                "XDG_STATE_HOME".to_string(),
                self.home.join(".local/state").to_string_lossy().to_string(),
            ),
            (
                "XDG_CACHE_HOME".to_string(),
                self.home.join(".cache").to_string_lossy().to_string(),
            ),
            (
                "OPENCODE_CONFIG".to_string(),
                self.config_path.to_string_lossy().to_string(),
            ),
            (
                "OPENCODE_CONFIG_CONTENT".to_string(),
                self.config_text.clone(),
            ),
            (
                "OPENCODE_DISABLE_PROJECT_CONFIG".to_string(),
                "true".to_string(),
            ),
            (
                "OPENCODE_DISABLE_MODELS_FETCH".to_string(),
                "true".to_string(),
            ),
            (
                "OPENCODE_DISABLE_DEFAULT_PLUGINS".to_string(),
                "true".to_string(),
            ),
        ]
    }
}

async fn write_opencode_config(
    config_path: &Path,
    provider_id: &str,
    model_name: &str,
) -> anyhow::Result<String> {
    let mut provider_models = serde_json::Map::new();
    provider_models.insert(
        model_name.to_string(),
        json!({
            "id": "gpt-4",
            "tool_call": true,
            "limit": {
                "context": 128000,
                "output": 4096
            }
        }),
    );

    let mut providers = serde_json::Map::new();
    providers.insert(
        provider_id.to_string(),
        json!({
            "name": format!("Test provider {provider_id}"),
            "npm": "@ai-sdk/openai-compatible",
            "options": {
                "baseURL": "http://127.0.0.1:9/v1",
                "apiKey": "test-key"
            },
            "models": provider_models
        }),
    );

    let model_id = format!("{provider_id}/{model_name}");
    let config = json!({
        "$schema": "https://opencode.ai/config.json",
        "provider": providers,
        "model": model_id.clone(),
        "small_model": model_id,
        "lsp": false,
        "disabled_providers": ["anthropic", "openai", "google"]
    });

    let config = serde_json::to_string_pretty(&config)?;
    fs::write(config_path, &config).await?;
    Ok(config)
}

fn quote_shell_arg(value: &str) -> String {
    shell_words::quote(value).into_owned()
}

/// Tests access-point merges models from multiple real agents with prefixes.
///
/// This test requires `opencode-local` on `PATH`. The project's Nix dev-shell
/// provides it unconditionally. Per M14 strict-test rules, this test asserts
/// (rather than gracefully skips) when the binary is missing.
///
/// Unix-only. The access-point itself, the `ah-ipc` named-pipe transport, and
/// `opencode-local` all run on Windows (verified end-to-end manually). However
/// `opencode-local`'s ACP `session/new` takes ~40s per call on Windows when a
/// custom provider (`@ai-sdk/openai-compatible`) is configured — versus
/// sub-second on Unix — because the provider module is resolved/bundled on
/// every session. This test issues `session/new` repeatedly across two
/// isolated upstreams plus the access-point's own per-upstream model probe, so
/// on Windows it cannot complete within nextest's maximum 240s per-test
/// budget. The slow `session/new` is a Windows performance characteristic of
/// the external tool, not an `ah` defect. The whole file is gated via the
/// crate-level `#![cfg(unix)]` above.
#[tokio::test]
async fn access_point_merges_models_with_prefixes() -> anyhow::Result<()> {
    ci_skip_tracker::skip_if_env_set!(
        "AH_TEST_OPENCODE_INCOMPATIBLE",
        "OpenCode binary is incompatible with this host (runner pre-flight)"
    );
    which::which("opencode-local").expect(
        "opencode-local must be on PATH; the workspace Nix dev-shell provides it. \
         Use a `just test-rust*` target so the test runs in that environment.",
    );

    let tmp = tempfile::tempdir()?;
    let ah_home = tmp.path().join("ah-home");
    std::fs::create_dir_all(&ah_home)?;
    let uds_path = tmp.path().join("acp.sock");
    let first =
        IsolatedOpenCode::create(tmp.path(), "first", "test-proxy-a", "test-model-a").await?;
    let second =
        IsolatedOpenCode::create(tmp.path(), "second", "test-proxy-b", "test-model-b").await?;

    // OpenCode may run first-start database migrations. Warm both isolated
    // homes concurrently so their independent migrations fit inside one
    // bounded full-suite startup window rather than consuming it serially.
    tokio::try_join!(first.prewarm(), second.prewarm())?;

    // Spawn access-point with two isolated real OpenCode ACP processes.
    let mut ap = Command::new(ah_bin());
    ap.arg("agent")
        .arg("access-point")
        .arg("--acp-standard-agents")
        .arg("false")
        .arg("--acp-uds")
        .arg(&uds_path)
        .arg("--acp-agent-cmd")
        .arg(first.acp_command())
        .arg("--fs-snapshots")
        .arg("disable")
        .arg("--acp-agent-cmd")
        .arg(second.acp_command())
        .env("AH_HOME", &ah_home)
        .env("AH_DAEMON_DB_PATH", ah_home.join("daemon.sqlite"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    // `kill_on_drop` so the OS reaps the access-point process if the test
    // panics before we explicitly wait. Without this, the access-point's
    // spawned upstream children leak between
    // tests and starve later parallel runs of file descriptors.
    //
    // `process_group(0)` makes the access-point the leader of a brand-new
    // process group. Combined with the `killpg` cleanup below, this lets
    // us SIGKILL every descendant in one atomic step. Without
    // this, `Child::kill()` only signals the access-point process itself,
    // its upstream children get reparented to init,
    // and nextest detects them as leaked subprocesses (and the next test
    // in parallel mode can collide with the still-bound UDS listener).
    ap.kill_on_drop(true);
    #[cfg(unix)]
    ap.process_group(0);
    let mut ap_child = ap.spawn()?;
    let ap_pgid = ap_child.id().expect("access-point child has a pid");

    // Wait for the access-point IPC endpoint to become reachable. Under heavy
    // parallel-test load (12k tests, dozens of concurrent jobs), `ah agent
    // access-point` can take well over 10s to spawn its mock-agent +
    // opencode-local upstreams and bind the endpoint.
    //
    // The endpoint transport is platform-specific: a Unix-domain socket on
    // Unix (a filesystem path) and a named pipe on Windows (NOT a filesystem
    // path, so `Path::exists()` would never be true). Probe with the
    // cross-platform `ah_ipc::connect`, which handles both transports. The
    // access-point's accept loop creates a fresh listener instance after each
    // accepted connection, so a probe connect-and-drop is harmless.
    let endpoint_deadline = Instant::now() + ACCESS_POINT_IPC_READY_TIMEOUT;
    let mut endpoint_ready = false;
    while Instant::now() < endpoint_deadline {
        if ah_ipc::connect(&uds_path).await.is_ok() {
            endpoint_ready = true;
            break;
        }
        tokio::time::sleep(ACCESS_POINT_IPC_READY_POLL).await;
    }
    assert!(
        endpoint_ready,
        "access-point IPC endpoint not reachable (waited {}s)",
        ACCESS_POINT_IPC_READY_TIMEOUT.as_secs()
    );

    // Spawn ah acp connected to that socket
    let mut ah = Command::new(ah_bin());
    ah.arg("acp")
        .arg("server")
        .arg("--endpoint")
        .arg(&uds_path)
        .arg("--uds")
        .arg("--daemonize")
        .arg("disabled")
        .env("AH_HOME", &ah_home)
        .env("AH_DAEMON_DB_PATH", ah_home.join("daemon.sqlite"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    ah.kill_on_drop(true);
    #[cfg(unix)]
    ah.process_group(0);
    let mut ah_child = ah.spawn()?;
    let ah_pgid = ah_child.id().expect("ah child has a pid");
    let ah_stdin = ah_child.stdin.take().expect("ah stdin");
    let ah_stdout = ah_child.stdout.take().expect("ah stdout");

    let first_expected_model = first.expected_prefixed_model_id("OpenCode");
    let second_expected_model = second.expected_prefixed_model_id("OpenCode-2");

    // Build ACP client over ah acp stdio using a LocalSet (RPC uses !Send)
    let local = LocalSet::new();
    let result = local
        .run_until(async move {
            let (client, io_task) = ClientSideConnection::new(
                TestClient,
                tokio_util::compat::TokioAsyncWriteCompatExt::compat_write(ah_stdin),
                tokio_util::compat::TokioAsyncReadCompatExt::compat(ah_stdout),
                |fut| {
                    tokio::task::spawn_local(async move {
                        let _ = fut.await;
                    });
                },
            );
            tokio::task::spawn_local(io_task);

            let init_resp: InitializeResponse = client
                .initialize(InitializeRequest {
                    protocol_version: agent_client_protocol::VERSION,
                    client_capabilities: ClientCapabilities::default(),
                    meta: None,
                })
                .await?;

            assert_eq!(init_resp.protocol_version, agent_client_protocol::VERSION);

            // Under heavy parallel-test load, `opencode-local` takes noticeably
            // longer to finish its own initialize handshake than the
            // access-point itself. opencode-local wraps a Node/tsx-based binary
            // whose cold startup under CPU contention routinely runs past 60s.
            // If we call `new_session` before opencode is fully advertising its
            // models, the merged list is short or empty. Poll a few sessions
            // until both opencode upstreams have registered, with a generous
            // overall 120s budget. The final assertions still fail
            // loudly if opencode never registers within the polling window.
            //
            // NOTE: This test was originally written against a mock-agent +
            // opencode-local pair; the break condition used to also require
            // `has_mock`. After 324bbcc69 switched both upstreams to real
            // opencode-local instances, the `has_mock` guard kept the loop
            // running for the full 120s every time. Drop it.
            let model_deadline = Instant::now() + ACCESS_POINT_MODEL_READY_TIMEOUT;
            let models = loop {
                let session = client
                    .new_session(NewSessionRequest {
                        cwd: PathBuf::from("/"),
                        mcp_servers: vec![],
                        meta: None,
                    })
                    .await?;
                let models = session
                    .models
                    .as_ref()
                    .map(|m| &m.available_models)
                    .cloned()
                    .unwrap_or_default();
                if contains_all_expected_model_ids(
                    models.iter().map(|model| model.model_id.0.as_ref()),
                    &[&first_expected_model, &second_expected_model],
                ) {
                    break models;
                }
                if Instant::now() >= model_deadline {
                    break models;
                }
                tokio::time::sleep(ACCESS_POINT_MODEL_READY_POLL).await;
            };

            let model_ids = models
                .iter()
                .map(|m| m.model_id.0.to_string())
                .collect::<Vec<_>>();

            assert!(
                model_ids.contains(&first_expected_model),
                "first OpenCode model missing from merged list. expected: {first_expected_model}; models: {model_ids:?}",
            );
            assert!(
                model_ids.contains(&second_expected_model),
                "second OpenCode model missing from merged list. expected: {second_expected_model}; models: {model_ids:?}",
            );

            Ok::<(), anyhow::Error>(())
        })
        .await;

    // Explicit, awaited cleanup of both process groups. Earlier this test used
    // `scopeguard::defer { start_kill() }`, which only sent SIGKILL to the
    // access-point process and never awaited any child's exit. The follow-up
    // fix added `kill_on_drop` + an awaited `wait()` on `ap_child`, which
    // closed the test-process leak but still left the access-point's
    // *grandchildren* reparented to `init` once the
    // access-point itself died from SIGKILL. Those orphans kept holding the
    // UDS listener and FDs they had inherited; nextest reported them as
    // leaks and parallel-load runs flaked on a follow-up test that observed
    // a stale socket or hit the per-process FD limit.
    //
    // `killpg` here signals the entire process group we created at spawn
    // time, so every descendant gets SIGKILL atomically. We then `wait()`
    // the direct child so its exit status is reaped (preventing zombies)
    // and so the test itself doesn't return until the kernel has finished
    // tearing the whole group down.
    #[cfg(unix)]
    {
        kill_process_group(ah_pgid);
        kill_process_group(ap_pgid);
    }
    let _ = ah_child.wait().await;
    let _ = ap_child.wait().await;

    result
}

#[derive(Clone, Default)]
struct TestClient;

#[async_trait::async_trait(?Send)]
impl agent_client_protocol::Client for TestClient {
    async fn request_permission(
        &self,
        _args: RequestPermissionRequest,
    ) -> Result<RequestPermissionResponse, AcpError> {
        Ok(RequestPermissionResponse {
            outcome: RequestPermissionOutcome::Cancelled,
            meta: None,
        })
    }

    async fn session_notification(&self, _args: SessionNotification) -> Result<(), AcpError> {
        Ok(())
    }
}
