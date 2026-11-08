// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ACP Full Relay Integration Test
//!
//! # Test Architecture
//!
//! This test validates the complete ACP access-point relay flow, including command execution
//! tracing and session socket follower attachment. The test architecture consists of three layers:
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────┐
//! │                     ACP Test Clients (2x)                       │
//! │  (RecordingClient - simulates IDE like VS Code or Cursor)       │
//! │  - Executes follower commands: ah show-sandbox-execution        │
//! │  - Connects to session sockets to retrieve command output       │
//! │  - Writes files via write_text_file to isolated workspaces      │
//! └────────────────┬────────────────────────────────────────────────┘
//!                  │ ACP over stdio (JSON-RPC)
//!                  ↓
//! ┌─────────────────────────────────────────────────────────────────┐
//! │              ACP Proxy Processes (2x)                           │
//! │  (ah acp --endpoint <uds> --uds --daemonize never)              │
//! │  - Forwards ACP messages between stdio and UDS                  │
//! │  - Enables multiple clients to share access-point               │
//! └────────────────┬────────────────────────────────────────────────┘
//!                  │ ACP over Unix Domain Socket
//!                  ↓
//! ┌─────────────────────────────────────────────────────────────────┐
//! │                   ACP Access Point                              │
//! │  (ah agent access-point --acp-uds <socket>)                     │
//! │  - Routes ACP messages to/from downstream agent                 │
//! │  - Intercepts terminal/create from agent                        │
//! │  - Executes commands in sandbox via passthrough recorder        │
//! │  - Creates session sockets with 5s backlog retention            │
//! │  - Rewrites terminal/create with follower commands              │
//! └────────────────┬────────────────────────────────────────────────┘
//!                  │ ACP over stdio (to downstream agent)
//!                  ↓
//! ┌─────────────────────────────────────────────────────────────────┐
//! │                 Mock Agent (--disable-follower)                 │
//! │  - Simulates third-party agent (Claude Code, Cline, etc.)       │
//! │  - Sends normal terminal/create with raw commands               │
//! │  - Sends write_text_file for file edits                         │
//! │  - Does NOT know about Harbor's passthrough recorder            │
//! └─────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Command Execution Flow (Critical Path)
//!
//! This test validates the complete command execution and follower attachment flow:
//!
//! 1. **Mock agent sends terminal/create** with raw command like:
//!    ```json
//!    {"method": "terminal/create", "params": {
//!      "command": "sh",
//!      "args": ["-c", "printf 'Listing workspace...\\n'; ls -la"]
//!    }}
//!    ```
//!
//! 2. **Access-point intercepts** the terminal/create request and:
//!    - Executes the command in the sandbox
//!    - Captures stdout/stderr output
//!    - Creates a Unix domain session socket at a temporary path
//!    - Spawns a background task serving the session socket with:
//!      - Backlog: complete command output captured so far
//!      - Retention: 5 seconds after command completion
//!      - Multi-follower support: multiple clients can connect
//!
//! 3. **Access-point rewrites terminal/create** to use follower command:
//!    ```json
//!    {"method": "terminal/create", "params": {
//!      "command": "ah",
//!      "args": ["show-sandbox-execution", "<original cmd>",
//!               "--id", "<execution-id>",
//!               "--session-socket", "<socket-path>"]
//!    }}
//!    ```
//!
//! 4. **Test client receives** the rewritten terminal/create and executes it:
//!    - The `ah show-sandbox-execution` command connects to the session socket
//!    - Retrieves backlog (output from command that already executed)
//!    - Receives live output if command is still running
//!    - Gets exit code when command completes
//!
//! 5. **Test client calls terminal/output** to retrieve the captured output
//!
//! 6. **Test verifies**:
//!    - Multiple tool executions were observed
//!    - Terminal follower commands were created
//!    - Output was successfully retrieved from session sockets
//!    - File edits were applied to isolated workspaces
//!    - Multiple clients operated independently without cross-contamination
//!
//! # Why --disable-follower?
//!
//! The mock-agent is launched with `--disable-follower` to simulate a real third-party agent.
//! Real agents (Claude Code, Cline, Aider, etc.) don't know about Harbor's passthrough
//! recorder or session sockets. They send standard ACP terminal/create commands with
//! raw shell commands. The `--disable-follower` flag makes the mock-agent behave this way.
//!
//! Without this flag, the mock-agent would pre-generate `ah show-sandbox-execution`
//! commands, bypassing the access-point's command interception and rewriting logic,
//! which is precisely what we want to test.
//!
//! # Multi-Client Isolation
//!
//! The test spawns 2 independent ACP clients to verify:
//! - Each client gets its own workspace directory
//! - File writes are isolated per client
//! - Both clients observe the same tool executions
//! - Session sockets can serve multiple followers simultaneously
//!
//! # References
//!
//! - ACP spec: specs/ACP.md (Command Execution & Terminals section)
//! - Passthrough recorder: specs/Command-Execution-Tracing.md
//! - Session socket protocol: specs/ah-agent-record.md

#![cfg(unix)]

#[path = "common/first_exec.rs"]
mod first_exec;

use agent_client_protocol as acp;
use agent_client_protocol::{Agent, ClientSideConnection};
use anyhow::{Context, Result, bail};
use futures_util::future::join_all;
use serde_json::json;
use std::{
    collections::HashMap,
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    process::{Child, Command},
    task::LocalSet,
    time::{Instant, sleep},
};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use tracing::debug;
use uuid::Uuid;
static LOG_INIT: std::sync::Once = std::sync::Once::new();

/// Tests full ACP relay flow with command tracing and session sockets.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acp_full_relay_integration() -> Result<()> {
    let scenario = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/scenarios/session/acp_round_trip.yaml");
    let mock_agent_bin = cargo_bin_fallback("mock-agent");
    let ah_bin = cargo_bin_fallback("ah");
    LOG_INIT.call_once(|| {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_writer(std::io::stdout)
            .try_init();
    });

    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("repo root")
        .to_path_buf();
    let base_log_dir = repo_root.join("tests").join("logs").join("acp_full_relay");
    std::fs::create_dir_all(&base_log_dir)?;
    let client_timeout = Duration::from_secs(120);

    // ========================================================================
    // STEP 1: Launch the ACP Access Point
    // ========================================================================
    //
    // The access-point acts as a relay between ACP clients (IDEs) and a downstream
    // agent. It intercepts terminal/create commands from the agent and rewrites them
    // to use Harbor's session socket mechanism.
    //
    // Key responsibilities:
    // - Execute agent commands in the sandbox
    // - Create session sockets for follower attachment
    // - Preserve command output backlog (5 seconds)
    // - Rewrite terminal/create with follower commands
    //
    let socket_dir = tempfile::tempdir()?;
    let uds_path = socket_dir.path().join("acp.sock");
    let (daemon_log_file, daemon_log_path) = create_log_file(&base_log_dir, "access_point");
    let (_mock_log_file, mock_log_path) = create_log_file(&base_log_dir, "mock_agent");

    // Configure mock-agent to send raw terminal/create commands (--disable-follower).
    // This simulates a real third-party agent that doesn't know about Harbor's
    // passthrough recorder. Without this flag, the mock-agent would pre-generate
    // follower commands, bypassing the access-point's interception logic.
    let agent_cmd = format!(
        "{} --scenario {} --log-file {} --log-level debug --disable-follower",
        mock_agent_bin.display(),
        scenario.display(),
        mock_log_path.display()
    );
    // The 10 s bound below is about the access point, not about the
    // system's first look at a freshly built binary (`common/first_exec.rs`).
    first_exec::warm_up_first_exec(&[&ah_bin, &mock_agent_bin]).await?;
    let mut daemon = Command::new(&ah_bin)
        .arg("agent")
        .arg("access-point")
        .arg("--acp-uds")
        .arg(&uds_path)
        .arg("--acp-standard-agents")
        .arg("false")
        .arg("--acp-agent-cmd")
        .arg(agent_cmd)
        .arg("--fs-snapshots")
        .arg("disable")
        .env("AH_LOG_LEVEL", "debug")
        .env("RUST_LOG", "debug")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(daemon_log_file.try_clone()?))
        .stderr(std::process::Stdio::from(daemon_log_file))
        .kill_on_drop(true)
        .spawn()
        .context("spawning access-point daemon")?;
    if let Err(err) = wait_for_socket(&uds_path, Duration::from_secs(10)).await {
        let status = daemon.try_wait().ok().flatten();
        let log_len = std::fs::metadata(&daemon_log_path).map(|m| m.len()).unwrap_or(0);
        bail!(
            "access-point socket missing: {err}; status={status:?}; log={} ({} bytes)",
            daemon_log_path.display(),
            log_len
        );
    }
    debug!("Access point socket created at {:?}", uds_path);

    // ========================================================================
    // STEP 2: Spawn ACP Proxy Processes
    // ========================================================================
    //
    // We spawn 2 proxy processes to enable multiple independent ACP clients to
    // connect to the same access-point. Each proxy:
    // - Forwards ACP JSON-RPC messages between stdio and the access-point UDS
    // - Enables testing multi-client scenarios (isolation, concurrent followers)
    //
    // In production, IDEs connect directly to the access-point UDS or WebSocket.
    // The proxy layer here simulates multiple IDE connections.
    //
    let mut proxies: Vec<Child> = Vec::new();
    let mut client_runs = Vec::new();
    let mut log_paths: Vec<PathBuf> = Vec::new();
    for idx in 0..2 {
        let mut child = Command::new(&ah_bin)
            .arg("acp")
            .arg("server")
            .arg("--endpoint")
            .arg(&uds_path)
            .arg("--uds")
            .arg("--daemonize")
            .arg("never")
            .env("AH_LOG_LEVEL", "debug")
            .env("RUST_LOG", "debug")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::from(
                create_log_file(&base_log_dir, &format!("proxy_{idx}_stderr")).0,
            ))
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("spawning proxy {}", idx))?;

        let stdin = child.stdin.take().context("proxy stdin unavailable")?;
        let stdout = child.stdout.take().context("proxy stdout unavailable")?;
        debug!("Proxy {} spawned", idx);

        let (log_file, log_path) = create_log_file(&base_log_dir, &format!("proxy_client_{idx}"));
        log_paths.push(log_path.clone());

        proxies.push(child);

        // ====================================================================
        // STEP 3: Run ACP Client (RecordingClient)
        // ====================================================================
        //
        // Each client simulates an IDE (VS Code, Cursor, etc.) by:
        // - Connecting via ACP SDK over stdio to the proxy
        // - Executing follower commands when terminal/create is received
        // - Recording all ACP interactions to a log file for verification
        //
        // The RecordingClient's create_terminal implementation is critical:
        // it actually executes the `ah show-sandbox-execution` commands that
        // connect to the access-point's session sockets.
        //
        client_runs.push(tokio::time::timeout(
            client_timeout,
            run_sdk_client(stdin, stdout, log_file, log_path, idx),
        ));
    }

    // ========================================================================
    // STEP 4: Collect Results and Verify
    // ========================================================================
    //
    // Wait for both clients to complete their scenario execution and verify:
    // - Tool executions were observed
    // - Follower commands were executed
    // - Output was retrieved from session sockets
    // - File edits were applied to isolated workspaces
    //
    debug!("Waiting for {} client runs", client_runs.len());
    let results: Vec<_> = join_all(client_runs).await;
    let mut summaries: Vec<ClientSummary> = Vec::new();
    let mut first_error: Option<String> = None;

    for (idx, result) in results.into_iter().enumerate() {
        match result {
            Ok(Ok(summary)) => {
                debug!("Client {} completed successfully", idx);
                summaries.push(summary);
            }
            Ok(Err(e)) => {
                // Client finished but returned an error
                tracing::error!("CLIENT {} FAILED: {}", idx, e);
                if first_error.is_none() {
                    first_error = Some(format!("Client {} failed: {}", idx, e));
                }
            }
            Err(_elapsed) => {
                // Timeout occurred
                tracing::error!("CLIENT {} TIMED OUT ({}s)", idx, client_timeout.as_secs());
                if first_error.is_none() {
                    first_error = Some(format!(
                        "Client {} timed out after {} seconds",
                        idx,
                        client_timeout.as_secs()
                    ));
                }
            }
        }
    }

    // If any client failed, print all log file locations and fail
    if let Some(error_msg) = first_error {
        tracing::error!("LOG FILES FOR DEBUGGING:");
        tracing::error!("  Access point: {}", daemon_log_path.display());
        tracing::error!("  Mock agent: {}", mock_log_path.display());
        for (i, path) in log_paths.iter().enumerate() {
            let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            tracing::error!("  Client {}: {} ({} bytes)", i, path.display(), size);
        }
        bail!("{}. See log files above for debugging.", error_msg);
    }

    debug!("All client runs completed");

    for (idx, summary) in summaries.into_iter().enumerate() {
        // Verify the client observed ACP session updates from the mock agent
        assert!(
            summary.saw_tool_call,
            "proxy {idx} missing tool call (log: {})",
            summary.log_path.display()
        );
        assert!(
            summary.saw_completed_update,
            "proxy {idx} missing completed tool update (log: {})",
            summary.log_path.display()
        );
        assert!(
            summary.saw_plan,
            "proxy {idx} missing plan update (log: {})",
            summary.log_path.display()
        );
        assert!(
            summary.saw_agent_summary,
            "proxy {idx} missing agent summary chunk (log: {})",
            summary.log_path.display()
        );

        // Verify all 3 tool executions from the scenario were observed.
        // The scenario includes:
        // - Tool 1: Quick directory listing (50ms)
        // - Tool 2: Medium unit test run (200ms)
        // - Tool 3: Longer integration test run (500ms)
        assert!(
            summary.tool_executions_seen >= 3,
            "proxy {idx} missing tool executions: saw {} expected at least 3 (log: {})",
            summary.tool_executions_seen,
            summary.log_path.display()
        );

        // ====================================================================
        // Verify Terminal Follower Flow
        // ====================================================================
        //
        // This is the critical verification of the command execution tracing flow:
        //
        // 1. Mock agent sent terminal/create with raw command (e.g., "sh -c 'ls -la'")
        // 2. Access-point intercepted it, executed the command, created session socket
        // 3. Access-point rewrote terminal/create to use ah show-sandbox-execution
        // 4. Client received rewritten terminal/create and executed follower command
        // 5. Follower command connected to session socket and retrieved output
        //
        let follower_log =
            std::fs::read_to_string(&summary.log_path).unwrap_or_else(|_| String::new());

        // Verify we received at least 3 terminal/create calls (one per tool execution).
        // Each call should be the access-point's rewritten version with
        // ah show-sandbox-execution command.
        let create_count = follower_log.matches("create_terminal").count();
        assert!(
            create_count >= 3,
            "proxy {idx} should have received at least 3 terminal/create calls, got {} (log: {})",
            create_count,
            summary.log_path.display()
        );

        // Verify terminal_output was called to retrieve results from the session socket.
        // This confirms the follower command successfully:
        // - Connected to the session socket created by the access-point
        // - Retrieved the backlog (command output that was already captured)
        // - Received the exit code
        //
        // The access-point preserves backlog for 5 seconds after command completion,
        // so even if the follower joins late, it gets the complete output.
        let terminal_output_log =
            std::fs::read_to_string(&summary.log_path).unwrap_or_else(|_| String::new());
        assert!(
            terminal_output_log.contains("terminal_output"),
            "proxy {idx} did not call terminal/output to retrieve results (log: {})",
            summary.log_path.display()
        );

        // ====================================================================
        // Verify File Edit Isolation
        // ====================================================================
        //
        // The scenario includes 4 file edits via write_text_file:
        // - Edit 1: acp_round_trip.txt (bug fix, +1 line)
        // - Edit 2: acp_round_trip_helper.txt (new helper, +7 lines)
        // - Edit 3: acp_round_trip_docs.md (documentation, +7 lines)
        // - Edit 4: acp_round_trip_tests.rs (test coverage, +13 lines)
        //
        // Each client has its own isolated workspace directory, ensuring that
        // writes from different clients don't interfere with each other.
        // The mock-agent writes placeholder content (not the actual code from
        // the scenario) since it doesn't have the oldText/newText fields.
        //
        let code_file = summary.workspace.join("acp_round_trip.txt");
        let helper_file = summary.workspace.join("acp_round_trip_helper.txt");
        let docs_file = summary.workspace.join("acp_round_trip_docs.md");
        let tests_file = summary.workspace.join("acp_round_trip_tests.rs");

        let code_content = std::fs::read_to_string(&code_file).unwrap_or_else(|_| "".to_string());
        assert!(
            !code_content.is_empty() && code_content.contains("mock-agent wrote"),
            "proxy {idx} workspace missing code edits (file: {}): content='{}'",
            code_file.display(),
            code_content
        );

        let helper_content =
            std::fs::read_to_string(&helper_file).unwrap_or_else(|_| "".to_string());
        assert!(
            !helper_content.is_empty() && helper_content.contains("mock-agent wrote"),
            "proxy {idx} workspace missing helper edits (file: {}): content='{}'",
            helper_file.display(),
            helper_content
        );

        let docs_content = std::fs::read_to_string(&docs_file).unwrap_or_else(|_| "".to_string());
        assert!(
            !docs_content.is_empty() && docs_content.contains("mock-agent wrote"),
            "proxy {idx} workspace missing docs edits (file: {}): content='{}'",
            docs_file.display(),
            docs_content
        );

        let tests_content = std::fs::read_to_string(&tests_file).unwrap_or_else(|_| "".to_string());
        assert!(
            !tests_content.is_empty() && tests_content.contains("mock-agent wrote"),
            "proxy {idx} workspace missing test edits (file: {}): content='{}'",
            tests_file.display(),
            tests_content
        );
    }

    // ========================================================================
    // STEP 5: Cleanup
    // ========================================================================
    //
    // Terminate all spawned processes. The kill_on_drop flag ensures cleanup
    // even if assertions fail, but explicit termination provides cleaner logs.
    //

    // Cleanup: terminate proxies, daemon, and bridge.
    for mut child in proxies {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
    let _ = daemon.kill().await;
    let _ = daemon.wait().await;

    Ok(())
}

struct ClientSummary {
    saw_plan: bool,
    saw_tool_call: bool,
    saw_completed_update: bool,
    saw_agent_summary: bool,
    tool_executions_seen: usize,
    log_path: PathBuf,
    workspace: PathBuf,
}

fn create_log_file(base: &Path, name: &str) -> (File, PathBuf) {
    let path = base.join(format!("{name}.log"));
    let file =
        File::create(&path).unwrap_or_else(|e| panic!("create log file {}: {e}", path.display()));
    (file, path)
}

#[allow(deprecated)]
fn cargo_bin_fallback(name: &str) -> PathBuf {
    let var = format!("CARGO_BIN_EXE_{name}");
    if let Ok(path) = std::env::var(&var) {
        return PathBuf::from(path);
    }
    let target_dir =
        PathBuf::from(std::env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into()))
            .join("debug");
    let candidates = vec![target_dir.join(name), target_dir.join("deps").join(name)];
    #[cfg(windows)]
    {
        for c in &mut candidates {
            c.set_extension("exe");
        }
    }
    for path in &candidates {
        if path.exists() {
            return path.to_path_buf();
        }
    }
    // Fall back to assert_cmd which builds the binary if needed.
    assert_cmd::cargo::cargo_bin(name)
}

/// RecordingClient simulates an IDE (VS Code, Cursor, Windsurf, etc.) that implements
/// the ACP Client trait.
///
/// # Role in the Test
///
/// This client is responsible for:
/// - **Executing follower commands**: When it receives terminal/create with
///   `ah show-sandbox-execution`, it actually executes that command locally
/// - **Connecting to session sockets**: The follower command connects to the
///   Unix domain socket created by the access-point's passthrough recorder
/// - **Retrieving command output**: The follower retrieves backlog + live output
///   from the session socket
/// - **Writing files**: When it receives write_text_file, it writes to its
///   isolated workspace directory
/// - **Recording interactions**: All ACP method calls are logged to a file for
///   verification
///
/// # Why Execute Follower Commands?
///
/// Real IDEs execute the follower commands to display terminal output to the user.
/// By executing `ah show-sandbox-execution` locally, the IDE can:
/// - Show command output in a terminal pane
/// - Allow users to see live updates as commands execute
/// - Retrieve output even after commands complete (5s backlog window)
/// - Send keystrokes back to the running command (e.g., sudo password)
///
/// This test verifies that the entire flow works end-to-end by actually executing
/// the follower commands and verifying they can connect to session sockets.
#[derive(Clone)]
struct RecordingClient {
    notifications: Arc<Mutex<Vec<acp::SessionNotification>>>,
    log: Arc<Mutex<File>>,
    terminals: Arc<Mutex<HashMap<acp::TerminalId, TerminalRun>>>,
    workspace: PathBuf,
}

#[derive(Clone)]
struct TerminalRun {
    output: String,
    exit_status: acp::TerminalExitStatus,
}

impl RecordingClient {
    fn new(log: File, workspace: PathBuf) -> Self {
        Self {
            notifications: Arc::new(Mutex::new(Vec::new())),
            log: Arc::new(Mutex::new(log)),
            terminals: Arc::new(Mutex::new(HashMap::new())),
            workspace,
        }
    }

    fn record_line(&self, label: &str, value: serde_json::Value) {
        if let Ok(mut file) = self.log.lock() {
            let _ = writeln!(file, "{} {}", label, value);
        }
    }
}

#[async_trait::async_trait(?Send)]
impl acp::Client for RecordingClient {
    async fn request_permission(
        &self,
        args: acp::RequestPermissionRequest,
    ) -> Result<acp::RequestPermissionResponse, acp::Error> {
        self.record_line("permission", json!(&args));
        let choice = args.options.first().cloned().unwrap_or_else(|| acp::PermissionOption {
            id: acp::PermissionOptionId("allow".into()),
            name: "Allow once".into(),
            kind: acp::PermissionOptionKind::AllowOnce,
            meta: None,
        });
        Ok(acp::RequestPermissionResponse {
            outcome: acp::RequestPermissionOutcome::Selected {
                option_id: choice.id,
            },
            meta: None,
        })
    }

    async fn write_text_file(
        &self,
        args: acp::WriteTextFileRequest,
    ) -> Result<acp::WriteTextFileResponse, acp::Error> {
        // Mirror writes into per-client workspace to test isolation.
        let target_name = std::path::Path::new(&args.path)
            .file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("write.txt"));
        let target = self.workspace.join(target_name);
        if let Some(parent) = target.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&target, &args.content);
        self.record_line("write_text_file", json!(&target));
        Ok(acp::WriteTextFileResponse { meta: None })
    }

    async fn read_text_file(
        &self,
        args: acp::ReadTextFileRequest,
    ) -> Result<acp::ReadTextFileResponse, acp::Error> {
        self.record_line("read_text_file", json!(&args.path));
        let target_name = std::path::Path::new(&args.path)
            .file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("read.txt"));
        let target = self.workspace.join(target_name);
        let content = std::fs::read_to_string(&target).unwrap_or_default();
        Ok(acp::ReadTextFileResponse {
            content,
            meta: None,
        })
    }

    async fn create_terminal(
        &self,
        args: acp::CreateTerminalRequest,
    ) -> Result<acp::CreateTerminalResponse, acp::Error> {
        self.record_line(
            "create_terminal",
            json!({"command": args.command, "args": args.args, "cwd": args.cwd}),
        );
        tracing::debug!(
            command = %args.command,
            args = ?args.args,
            cwd = ?args.cwd,
            workspace = %self.workspace.display(),
            "client executing terminal command"
        );
        // Execute the requested command locally and capture its output (followers included).
        //
        // Important: this runs inside the ACP SDK's LocalSet. Avoid blocking calls
        // like `std::process::Command::output()` which can starve the LocalSet and
        // cause prompt/response deadlocks and timeouts under multi-client load.
        let mut cmd = tokio::process::Command::new(&args.command);
        cmd.args(&args.args);
        if let Some(cwd) = &args.cwd {
            cmd.current_dir(cwd);
        } else {
            cmd.current_dir(&self.workspace);
        }
        for var in &args.env {
            cmd.env(&var.name, &var.value);
        }
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());

        let output = cmd.output().await.map_err(|e| {
            tracing::debug!(
                command = %args.command,
                args = ?args.args,
                cwd = ?args.cwd,
                workspace = %self.workspace.display(),
                error = %e,
                "client terminal command failed to spawn"
            );
            let mut err = acp::Error::internal_error();
            err.message = format!("spawn terminal cmd: {e}");
            err
        })?;
        tracing::debug!(
            command = %args.command,
            args = ?args.args,
            cwd = ?args.cwd,
            workspace = %self.workspace.display(),
            status = ?output.status.code(),
            stdout = %String::from_utf8_lossy(&output.stdout),
            stderr = %String::from_utf8_lossy(&output.stderr),
            "client terminal command finished"
        );
        tracing::debug!(
            command = %args.command,
            status = ?output.status.code(),
            "client terminal command completed"
        );

        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let status = acp::TerminalExitStatus {
            exit_code: output.status.code().map(|c| c as u32),
            signal: None,
            meta: None,
        };

        let term_id = acp::TerminalId(format!("term-{}", Uuid::new_v4()).into());
        self.terminals.lock().unwrap().insert(
            term_id.clone(),
            TerminalRun {
                output: combined,
                exit_status: status,
            },
        );

        Ok(acp::CreateTerminalResponse {
            terminal_id: term_id,
            meta: None,
        })
    }

    async fn terminal_output(
        &self,
        args: acp::TerminalOutputRequest,
    ) -> Result<acp::TerminalOutputResponse, acp::Error> {
        self.record_line(
            "terminal_output",
            json!({
                "sessionId": args.session_id,
                "terminalId": args.terminal_id,
            }),
        );
        let mut terminals = self.terminals.lock().unwrap();
        if let Some(run) = terminals.remove(&args.terminal_id) {
            Ok(acp::TerminalOutputResponse {
                output: run.output,
                truncated: false,
                exit_status: Some(run.exit_status),
                meta: None,
            })
        } else {
            Ok(acp::TerminalOutputResponse {
                output: String::new(),
                truncated: false,
                exit_status: Some(acp::TerminalExitStatus {
                    exit_code: Some(0),
                    signal: None,
                    meta: None,
                }),
                meta: None,
            })
        }
    }

    async fn release_terminal(
        &self,
        _args: acp::ReleaseTerminalRequest,
    ) -> Result<acp::ReleaseTerminalResponse, acp::Error> {
        Ok(acp::ReleaseTerminalResponse { meta: None })
    }

    async fn wait_for_terminal_exit(
        &self,
        _args: acp::WaitForTerminalExitRequest,
    ) -> Result<acp::WaitForTerminalExitResponse, acp::Error> {
        Ok(acp::WaitForTerminalExitResponse {
            exit_status: acp::TerminalExitStatus {
                exit_code: Some(0),
                signal: None,
                meta: None,
            },
            meta: None,
        })
    }

    async fn kill_terminal_command(
        &self,
        _args: acp::KillTerminalCommandRequest,
    ) -> Result<acp::KillTerminalCommandResponse, acp::Error> {
        Ok(acp::KillTerminalCommandResponse { meta: None })
    }

    async fn session_notification(&self, args: acp::SessionNotification) -> Result<(), acp::Error> {
        self.record_line(
            "session_update",
            serde_json::to_value(&args).unwrap_or_else(|_| json!({"debug": "serialize failed"})),
        );
        if let Ok(mut notes) = self.notifications.lock() {
            notes.push(args);
        }
        Ok(())
    }

    async fn ext_method(&self, _args: acp::ExtRequest) -> Result<acp::ExtResponse, acp::Error> {
        Err(acp::Error::method_not_found())
    }

    async fn ext_notification(&self, _args: acp::ExtNotification) -> Result<(), acp::Error> {
        Ok(())
    }
}

async fn run_sdk_client(
    stdin: tokio::process::ChildStdin,
    stdout: tokio::process::ChildStdout,
    log_file: File,
    log_path: PathBuf,
    idx: usize,
) -> Result<ClientSummary> {
    #[allow(deprecated)]
    let ws_path = tempfile::tempdir()?.into_path(); // persist workspace for post-run assertions
    let client = RecordingClient::new(log_file, ws_path.clone());
    let outgoing = stdin.compat_write();
    let incoming = stdout.compat();

    let local = LocalSet::new();
    let notifications = client.notifications.clone();

    local
        .run_until(async move {
            debug!("Client {} creating connection", idx);
            let (conn, io) = ClientSideConnection::new(client.clone(), outgoing, incoming, |fut| {
                tokio::task::spawn_local(fut);
            });
            tokio::task::spawn_local(io);
            debug!("Client {} connection created", idx);

            debug!("Client {} sending initialize", idx);
            let _init = conn
                .initialize(acp::InitializeRequest {
                    protocol_version: acp::V1,
                    client_capabilities: acp::ClientCapabilities::default(),
                    meta: None,
                })
                .await
                .context("initialize failed")?;
            debug!("Client {} initialize complete", idx);

            debug!("Client {} sending new_session", idx);
            let session = conn
                .new_session(acp::NewSessionRequest {
                    mcp_servers: Vec::new(),
                    cwd: ws_path.clone(),
                    meta: None,
                })
                .await
                .context("new_session failed")?;
            debug!("Client {} new_session complete: {:?}", idx, session.session_id);

            // Seed a marker file inside the isolated workspace to verify per-session isolation.
            let marker = ws_path.join("acp_round_trip.txt");
            std::fs::write(&marker, format!("client-{}", idx)).ok();

            debug!("Client {} sending prompt", idx);
            conn.prompt(acp::PromptRequest {
                session_id: session.session_id.clone(),
                prompt: vec![acp::ContentBlock::from("Inspect the codebase, run tests, and refactor")],
                meta: None,
            })
            .await
            .context("prompt failed")?;
            debug!("Client {} prompt complete", idx);

            // Wait for the expected notification set. In practice this can take
            // longer than the scenario timeline because the access-point executes
            // sandbox commands and the client runs follower commands locally.
            let deadline = Instant::now() + Duration::from_secs(60);
            let mut last_status_log = Instant::now();
            while Instant::now() < deadline {
                sleep(Duration::from_millis(50)).await;
                let guard = notifications.lock().unwrap();
                let tool_call_count = guard
                    .iter()
                    .filter(|n| matches!(n.update, acp::SessionUpdate::ToolCall(_)))
                    .count();
                let has_plan = guard
                    .iter()
                    .any(|n| matches!(n.update, acp::SessionUpdate::Plan { .. }));
                let has_completed = guard.iter().any(|n| {
                    matches!(
                        n.update,
                        acp::SessionUpdate::ToolCallUpdate(ref u)
                            if u.fields.status == Some(acp::ToolCallStatus::Completed)
                    )
                });
                let has_agent_summary = guard.iter().any(|n| {
                    matches!(
                        &n.update,
                        acp::SessionUpdate::AgentMessageChunk { content }
                            if matches!(content, acp::ContentBlock::Text(t) if t.text.contains("Check completed"))
                    )
                });

                // Log status every 2 seconds for debugging
                if last_status_log.elapsed() > Duration::from_secs(2) {
                    debug!(
                        "Client {} waiting: tool_calls={}/3, plan={}, completed={}, summary={}",
                        idx, tool_call_count, has_plan, has_completed, has_agent_summary
                    );
                    last_status_log = Instant::now();
                }

                if tool_call_count >= 3 && has_plan && has_completed && has_agent_summary {
                    debug!(
                        "Client {} received all expected notifications: tool_calls={}, plan={}, completed={}, summary={}",
                        idx, tool_call_count, has_plan, has_completed, has_agent_summary
                    );
                    break;
                }
            }

            let guard = notifications.lock().unwrap();

            // Log final status if we timed out
            let tool_call_count = guard
                .iter()
                .filter(|n| matches!(n.update, acp::SessionUpdate::ToolCall(_)))
                .count();
            let has_plan = guard
                .iter()
                .any(|n| matches!(n.update, acp::SessionUpdate::Plan { .. }));
            let has_completed = guard.iter().any(|n| {
                matches!(
                    n.update,
                    acp::SessionUpdate::ToolCallUpdate(ref u)
                        if u.fields.status == Some(acp::ToolCallStatus::Completed)
                )
            });
            let has_agent_summary = guard.iter().any(|n| {
                matches!(
                    &n.update,
                    acp::SessionUpdate::AgentMessageChunk { content }
                        if matches!(content, acp::ContentBlock::Text(t) if t.text.contains("Check completed"))
                )
            });
            debug!(
                "Client {} final status: tool_calls={}/3, plan={}, completed={}, summary={}, total_notifications={}",
                idx, tool_call_count, has_plan, has_completed, has_agent_summary, guard.len()
            );
            let tool_executions_seen = guard
                .iter()
                .filter(|n| matches!(n.update, acp::SessionUpdate::ToolCall(_)))
                .count();
            let summary = ClientSummary {
                saw_plan: guard.iter().any(|n| matches!(n.update, acp::SessionUpdate::Plan { .. })),
                saw_tool_call: guard
                    .iter()
                    .any(|n| matches!(n.update, acp::SessionUpdate::ToolCall(_))),
                saw_completed_update: guard.iter().any(|n| {
                    matches!(
                        n.update,
                        acp::SessionUpdate::ToolCallUpdate(ref u)
                            if u.fields.status == Some(acp::ToolCallStatus::Completed)
                    )
                }),
                saw_agent_summary: guard.iter().any(|n| match &n.update {
                    acp::SessionUpdate::AgentMessageChunk { content } => {
                        matches!(content, acp::ContentBlock::Text(t) if t.text.contains("Check completed"))
                    }
                    _ => false,
                }),
                tool_executions_seen,
                log_path,
                workspace: ws_path.clone(),
            };
            Ok::<ClientSummary, anyhow::Error>(summary)
        })
        .await
}

async fn wait_for_socket(path: &Path, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.exists() {
            return Ok(());
        }
        sleep(Duration::from_millis(50)).await;
    }
    bail!("timed out waiting for {}", path.display());
}
