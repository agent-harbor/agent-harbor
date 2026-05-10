// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration test: access-point merges models from multiple upstream agents and preserves
//! agent prefixes (including agentInfo.name when provided).
//!
//! Layout:
//! - Launch `ah agent access-point` with two upstreams:
//!     1) mock-agent with a scenario that advertises two models.
//!     2) opencode-local acp (requires `opencode-local` on PATH); test is skipped if missing.
//! - Launch `ah acp --uds <socket> --daemonize disabled` and speak ACP over its stdio.
//! - Call initialize + session/new, then assert the merged model list contains
//!   prefixed entries from both upstreams (at least 2 from opencode).

use std::{path::PathBuf, process::Stdio, time::Duration};

use agent_client_protocol::{
    Agent, ClientCapabilities, ClientSideConnection, Error as AcpError, InitializeRequest,
    InitializeResponse, NewSessionRequest, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, SessionNotification,
};
use tokio::{fs, process::Command, task::LocalSet};

fn which(bin: &str) -> bool {
    which::which(bin).is_ok()
}

fn ah_bin() -> PathBuf {
    assert_cmd::cargo::cargo_bin("ah")
}

/// Send SIGKILL to an entire process group on Unix. We make `ap_child` the
/// group leader (`process_group(0)`) so that the access-point and every
/// upstream agent it `fork+exec`'d (mock-agent, opencode-local, plus any
/// shell-wrapper grandchildren) are reaped together. Plain `Child::kill()`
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

/// Tests access-point merges models from multiple agents with prefixes.
///
/// This test requires `opencode-local` and `mock-agent` on `PATH`. The
/// project's Nix dev-shell provides both unconditionally, and `mock-agent`
/// is built by the workspace's `build-rust-test-binaries` step before the
/// suite runs (see Justfile). Per M14 strict-test rules, this test asserts
/// (rather than gracefully skips) when either binary is missing.
#[tokio::test]
async fn access_point_merges_models_with_prefixes() -> anyhow::Result<()> {
    assert!(
        which("opencode-local"),
        "opencode-local must be on PATH (provided by the Nix dev-shell). \
         Enter the dev-shell with `nix develop` or `direnv allow` before running tests."
    );
    assert!(
        which("mock-agent"),
        "mock-agent must be on PATH; the workspace builds it via \
         `just build-rust-test-binaries` (or any `just test-rust*` target) \
         before the suite runs. Run that first if invoking the test directly."
    );

    let tmp = tempfile::tempdir()?;
    let uds_path = tmp.path().join("acp.sock");
    let scenario_path = tmp.path().join("scenario_models.yaml");

    // Scenario with two mock models
    let scenario = r#"
name: mock_models
tags: [acp]
acp:
  unstable: true
  models:
    - modelId: mock-fast-1
      name: Mock Fast
    - modelId: mock-smart-1
      name: Mock Smart
timeline: []
"#;
    fs::write(&scenario_path, scenario).await?;

    // Spawn access-point with mock-agent + opencode
    let mut ap = Command::new(ah_bin());
    ap.arg("agent")
        .arg("access-point")
        .arg("--acp-standard-agents")
        .arg("false")
        .arg("--acp-uds")
        .arg(&uds_path)
        .arg("--acp-agent-cmd")
        .arg(format!("mock-agent --scenario {}", scenario_path.display()))
        .arg("--fs-snapshots")
        .arg("disable")
        .arg("--acp-agent-cmd")
        .arg("opencode-local acp")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    // `kill_on_drop` so the OS reaps the access-point process if the test
    // panics before we explicitly wait. Without this, the access-point's
    // spawned upstream children (mock-agent, opencode-local) leak between
    // tests and starve later parallel runs of file descriptors.
    //
    // `process_group(0)` makes the access-point the leader of a brand-new
    // process group. Combined with the `killpg` cleanup below, this lets
    // us SIGKILL every descendant — including grandchildren spawned by
    // bash wrappers like `opencode-local` — in one atomic step. Without
    // this, `Child::kill()` only signals the access-point process itself,
    // its mock-agent / opencode-local children get reparented to init,
    // and nextest detects them as leaked subprocesses (and the next test
    // in parallel mode can collide with the still-bound UDS listener).
    ap.kill_on_drop(true);
    #[cfg(unix)]
    ap.process_group(0);
    let mut ap_child = ap.spawn()?;
    let ap_pgid = ap_child.id().expect("access-point child has a pid");

    // Wait for socket - longer timeout for concurrent test scenarios
    // Under high parallel test load, daemon startup can be significantly slower
    for _ in 0..100 {
        if uds_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        uds_path.exists(),
        "access-point socket not created (waited 10s)"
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

            let has_mock = models.iter().any(|m| m.model_id.0.starts_with("mock-"));
            let opencode_count = models
                .iter()
                .filter(|m| m.model_id.0.to_lowercase().starts_with("opencode/"))
                .count();

            assert!(
                has_mock,
                "mock models missing from merged list: {:?}",
                models
            );
            assert!(
                opencode_count >= 2,
                "opencode models missing from merged list (count: {}). models: {:?}",
                opencode_count,
                models
            );

            Ok::<(), anyhow::Error>(())
        })
        .await;

    // Explicit, awaited cleanup of both process groups. Earlier this test used
    // `scopeguard::defer { start_kill() }`, which only sent SIGKILL to the
    // access-point process and never awaited any child's exit. The follow-up
    // fix added `kill_on_drop` + an awaited `wait()` on `ap_child`, which
    // closed the test-process leak but still left the access-point's
    // *grandchildren* (mock-agent, opencode-local, plus opencode-local's
    // bash-wrapper exec'd `opencode` binary) reparented to `init` once the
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
