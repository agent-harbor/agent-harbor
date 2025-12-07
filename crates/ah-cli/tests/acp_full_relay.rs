// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]

use agent_client_protocol as acp;
use agent_client_protocol::{Agent, ClientSideConnection};
use anyhow::{Context, Result, bail};
use futures_util::future::try_join_all;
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
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acp_full_relay_integration() -> Result<()> {
    let scenario = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/tools/mock-agent-acp/scenarios/acp_round_trip.yaml");
    let mock_agent_bin = cargo_bin_fallback("mock-agent");
    let ah_bin = cargo_bin_fallback("ah");

    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("repo root")
        .to_path_buf();
    let base_log_dir = repo_root.join("tests").join("logs").join("acp_full_relay");
    std::fs::create_dir_all(&base_log_dir)?;

    // 1) Launch the ACP access-point, pointing it at the mock-agent command.
    let socket_dir = tempfile::tempdir()?;
    let uds_path = socket_dir.path().join("acp.sock");
    let (daemon_log_file, daemon_log_path) = create_log_file(&base_log_dir, "access_point");
    let agent_cmd = format!(
        "{} --scenario {}",
        mock_agent_bin.display(),
        scenario.display()
    );
    let mut daemon = Command::new(&ah_bin)
        .arg("agent")
        .arg("access-point")
        .arg("--acp-uds")
        .arg(&uds_path)
        .arg("--acp-standard-agents")
        .arg("false")
        .arg("--acp-agent-cmd")
        .arg(agent_cmd)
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

    // 2) Spawn two proxy processes that talk stdio to the SDK client and UDS to the daemon.
    let mut proxies: Vec<Child> = Vec::new();
    let mut client_runs = Vec::new();
    for idx in 0..2 {
        let mut child = Command::new(&ah_bin)
            .arg("acp")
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

        let (log_file, log_path) = create_log_file(&base_log_dir, &format!("proxy_client_{idx}"));

        proxies.push(child);
        client_runs.push(run_sdk_client(stdin, stdout, log_file, log_path));
    }

    // 4) Collect results and assert both clients observed the full scenario.
    let summaries: Vec<ClientSummary> = try_join_all(client_runs).await?;
    for (idx, summary) in summaries.into_iter().enumerate() {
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
    }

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
    log_path: PathBuf,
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

#[derive(Clone)]
struct RecordingClient {
    notifications: Arc<Mutex<Vec<acp::SessionNotification>>>,
    log: Arc<Mutex<File>>,
    terminals: Arc<Mutex<HashMap<acp::TerminalId, TerminalRun>>>,
}

#[derive(Clone)]
struct TerminalRun {
    output: String,
    exit_status: acp::TerminalExitStatus,
}

impl RecordingClient {
    fn new(log: File) -> Self {
        Self {
            notifications: Arc::new(Mutex::new(Vec::new())),
            log: Arc::new(Mutex::new(log)),
            terminals: Arc::new(Mutex::new(HashMap::new())),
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
        self.record_line("write_text_file", json!(&args.path));
        Ok(acp::WriteTextFileResponse { meta: None })
    }

    async fn read_text_file(
        &self,
        args: acp::ReadTextFileRequest,
    ) -> Result<acp::ReadTextFileResponse, acp::Error> {
        self.record_line("read_text_file", json!(&args.path));
        Ok(acp::ReadTextFileResponse {
            content: String::new(),
            meta: None,
        })
    }

    async fn create_terminal(
        &self,
        args: acp::CreateTerminalRequest,
    ) -> Result<acp::CreateTerminalResponse, acp::Error> {
        self.record_line("create_terminal", json!(&args.command));
        // Execute the requested command locally and capture its output.
        let mut cmd = std::process::Command::new(&args.command);
        cmd.args(&args.args);
        if let Some(cwd) = &args.cwd {
            cmd.current_dir(cwd);
        }
        for var in &args.env {
            cmd.env(&var.name, &var.value);
        }
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());

        let output = cmd.output().map_err(|e| {
            let mut err = acp::Error::internal_error();
            err.message = format!("spawn terminal cmd: {e}");
            err
        })?;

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
) -> Result<ClientSummary> {
    let client = RecordingClient::new(log_file);
    let outgoing = stdin.compat_write();
    let incoming = stdout.compat();

    let local = LocalSet::new();
    let notifications = client.notifications.clone();

    local
        .run_until(async move {
            let (conn, io) = ClientSideConnection::new(client.clone(), outgoing, incoming, |fut| {
                tokio::task::spawn_local(fut);
            });
            tokio::task::spawn_local(io);

            let _init = conn
                .initialize(acp::InitializeRequest {
                    protocol_version: acp::V1,
                    client_capabilities: acp::ClientCapabilities::default(),
                    meta: None,
                })
                .await
                .context("initialize failed")?;

            let session = conn
                .new_session(acp::NewSessionRequest {
                    mcp_servers: Vec::new(),
                    cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/tmp")),
                    meta: None,
                })
                .await
                .context("new_session failed")?;

            conn.prompt(acp::PromptRequest {
                session_id: session.session_id.clone(),
                prompt: vec![acp::ContentBlock::from("ping the system")],
                meta: None,
            })
            .await
            .context("prompt failed")?;

            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                sleep(Duration::from_millis(50)).await;
                let guard = notifications.lock().unwrap();
                if guard.iter().any(|n| matches!(n.update, acp::SessionUpdate::ToolCall(_)))
                    && guard.iter().any(|n| matches!(n.update, acp::SessionUpdate::Plan { .. }))
                    && guard.iter().any(|n| {
                        matches!(
                            n.update,
                            acp::SessionUpdate::ToolCallUpdate(ref u)
                                if u.fields.status
                                    == Some(acp::ToolCallStatus::Completed)
                        )
                    })
                    && guard.iter().any(|n| {
                        matches!(
                            &n.update,
                            acp::SessionUpdate::AgentMessageChunk { content }
                                if matches!(content, acp::ContentBlock::Text(t) if t.text.contains("Check completed"))
                        )
                    })
                {
                    break;
                }
            }

            let guard = notifications.lock().unwrap();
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
                log_path,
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
