// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ACP client terminals served by [`crate::acp_bridge::AcpBridge`].
//!
//! The bridge is the ACP client of every agent a `RealAgentDependencies`
//! server spawns, so it is what an agent's `terminal/create` reaches. ACP
//! terminals are asynchronous: `terminal/create` starts the command and returns
//! a terminal id at once, and the agent then polls `terminal/output` (the
//! accumulated output plus, once the command has exited, its exit status) or
//! blocks on `terminal/wait_for_exit`. This module keeps that per-terminal
//! state for one agent session.
//!
//! Commands run in the session's working directory (its provisioned git
//! worktree, for example) unless the request names a `cwd`, which must resolve
//! inside that directory.
//!
//! Spec: `resources/acp-specs/docs/protocol/terminals.mdx`.

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::{Mutex, oneshot, watch};
use tracing::{debug, info, warn};

/// How long a terminal's output readers may keep draining after the command
/// itself exits. A background grandchild that inherited the pipes would
/// otherwise hold the exit status back for as long as it lives.
const OUTPUT_DRAIN_AFTER_EXIT: Duration = Duration::from_secs(5);

/// Output kept per terminal when the agent does not set `outputByteLimit`.
const DEFAULT_OUTPUT_BYTE_LIMIT: usize = 10 * 1024 * 1024;

#[derive(Default)]
struct TerminalOutput {
    text: String,
    truncated: bool,
}

struct BridgeTerminal {
    output: Arc<std::sync::Mutex<TerminalOutput>>,
    /// `None` while the command runs; the ACP `TerminalExitStatus` once it exited.
    exit_status: watch::Receiver<Option<Value>>,
    kill: Option<oneshot::Sender<()>>,
}

/// The terminals one bridged agent session has created.
///
/// Dropping it kills every command still running (`kill_on_drop`), so the
/// terminals end with the agent session that owns them.
#[derive(Default)]
pub struct BridgeTerminals {
    terminals: Mutex<HashMap<String, BridgeTerminal>>,
    next_id: AtomicU64,
}

impl BridgeTerminals {
    pub fn new() -> Self {
        Self::default()
    }

    /// `terminal/create`: start the command and return its terminal id.
    pub async fn create(
        &self,
        session_id: &str,
        params: &Value,
        working_dir: &Path,
    ) -> Result<Value> {
        let command = params
            .get("command")
            .and_then(Value::as_str)
            .filter(|command| !command.is_empty())
            .ok_or_else(|| anyhow!("terminal/create: missing command"))?;
        let args: Vec<String> = params
            .get("args")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        let cwd = match params.get("cwd").and_then(Value::as_str) {
            Some(cwd) => resolve_cwd_inside(working_dir, Path::new(cwd))?,
            None => working_dir.to_path_buf(),
        };
        let output_byte_limit = params
            .get("outputByteLimit")
            .and_then(Value::as_u64)
            .map(|limit| limit as usize)
            .unwrap_or(DEFAULT_OUTPUT_BYTE_LIMIT);

        let mut cmd = terminal_command(command, &args, &cwd, params.get("env"));
        let mut child = cmd
            .spawn()
            .with_context(|| format!("terminal/create: spawn {command} in {}", cwd.display()))?;

        let terminal_id = format!(
            "{session_id}-term-{}",
            self.next_id.fetch_add(1, Ordering::SeqCst)
        );
        info!(
            session_id = %session_id,
            terminal_id = %terminal_id,
            command = %command,
            args = ?args,
            cwd = %cwd.display(),
            pid = ?child.id(),
            "Terminal process spawned"
        );

        let output = Arc::new(std::sync::Mutex::new(TerminalOutput::default()));
        let stdout = child
            .stdout
            .take()
            .map(|s| tokio::spawn(pump_output(s, Arc::clone(&output), output_byte_limit)));
        let stderr = child
            .stderr
            .take()
            .map(|s| tokio::spawn(pump_output(s, Arc::clone(&output), output_byte_limit)));
        let (exit_tx, exit_rx) = watch::channel(None);
        let (kill_tx, kill_rx) = oneshot::channel::<()>();
        let id_for_task = terminal_id.clone();
        tokio::spawn(async move {
            let status = tokio::select! {
                status = child.wait() => status,
                _ = kill_rx => {
                    let _ = child.start_kill();
                    child.wait().await
                }
            };
            for pump in [stdout, stderr].into_iter().flatten() {
                if tokio::time::timeout(OUTPUT_DRAIN_AFTER_EXIT, pump).await.is_err() {
                    warn!(
                        terminal_id = %id_for_task,
                        "Terminal output still open after the command exited; publishing exit status"
                    );
                }
            }
            let exit_status = match status {
                Ok(status) => exit_status_json(&status),
                Err(error) => {
                    warn!(terminal_id = %id_for_task, %error, "Waiting for terminal process failed");
                    json!({ "exitCode": null, "signal": null })
                }
            };
            debug!(terminal_id = %id_for_task, exit_status = %exit_status, "Terminal process exited");
            let _ = exit_tx.send(Some(exit_status));
        });

        self.terminals.lock().await.insert(
            terminal_id.clone(),
            BridgeTerminal {
                output,
                exit_status: exit_rx,
                kill: Some(kill_tx),
            },
        );
        Ok(json!({ "terminalId": terminal_id }))
    }

    /// `terminal/output`: the output so far and, once exited, the exit status.
    pub async fn output(&self, params: &Value) -> Result<Value> {
        let id = terminal_id(params)?;
        let terminals = self.terminals.lock().await;
        let terminal = terminals.get(id).ok_or_else(|| anyhow!("unknown terminal {id}"))?;
        // Read the exit status first: once it is set, the readers have finished,
        // so the output read after it is complete.
        let exit_status = terminal.exit_status.borrow().clone();
        let output =
            terminal.output.lock().map_err(|_| anyhow!("terminal output lock poisoned"))?;
        Ok(json!({
            "output": output.text,
            "truncated": output.truncated,
            "exitStatus": exit_status,
        }))
    }

    /// `terminal/wait_for_exit`: block until the command exits.
    pub async fn wait_for_exit(&self, params: &Value) -> Result<Value> {
        let id = terminal_id(params)?;
        let mut exit_status = {
            let terminals = self.terminals.lock().await;
            let terminal = terminals.get(id).ok_or_else(|| anyhow!("unknown terminal {id}"))?;
            terminal.exit_status.clone()
        };
        let status = exit_status
            .wait_for(Option::is_some)
            .await
            .map_err(|_| anyhow!("terminal {id} ended without an exit status"))?
            .clone()
            .unwrap_or(Value::Null);
        Ok(status)
    }

    /// `terminal/kill`: kill the command but keep the terminal readable.
    pub async fn kill(&self, params: &Value) -> Result<Value> {
        let id = terminal_id(params)?;
        let mut terminals = self.terminals.lock().await;
        let terminal = terminals.get_mut(id).ok_or_else(|| anyhow!("unknown terminal {id}"))?;
        if let Some(kill) = terminal.kill.take() {
            let _ = kill.send(());
        }
        Ok(json!({}))
    }

    /// `terminal/release`: kill the command if it still runs and forget the terminal.
    pub async fn release(&self, params: &Value) -> Result<Value> {
        let id = terminal_id(params)?;
        let terminal = self.terminals.lock().await.remove(id);
        let Some(mut terminal) = terminal else {
            bail!("unknown terminal {id}");
        };
        if let Some(kill) = terminal.kill.take() {
            let _ = kill.send(());
        }
        Ok(json!({}))
    }
}

/// The command an ACP `terminal/create` runs: the agent's program, which the
/// server does not vouch for, so it inherits none of the server's secrets
/// (`ah_core::server_secrets`, as `RestAcpClient`'s `terminal/create` does). The
/// request's own `env` is applied after the scrub and wins.
fn terminal_command(command: &str, args: &[String], cwd: &Path, env: Option<&Value>) -> Command {
    let mut cmd = Command::new(command);
    ah_core::server_secrets::scrub_tokio(&mut cmd);
    // cwd and `$PWD` together, as `RestAcpClient::create_terminal` does: the
    // command is usually a shell, and the two must agree.
    ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, cwd);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(env) = env.and_then(Value::as_array) {
        for var in env {
            if let (Some(name), Some(value)) = (
                var.get("name").and_then(Value::as_str),
                var.get("value").and_then(Value::as_str),
            ) {
                cmd.env(name, value);
            }
        }
    }
    cmd
}

fn terminal_id(params: &Value) -> Result<&str> {
    params
        .get("terminalId")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing terminalId"))
}

/// Resolve a requested `cwd` against the session directory and refuse one
/// that leaves it.
fn resolve_cwd_inside(working_dir: &Path, cwd: &Path) -> Result<PathBuf> {
    let resolved = if cwd.is_absolute() {
        cwd.to_path_buf()
    } else {
        working_dir.join(cwd)
    };
    let canonical = dunce::canonicalize(&resolved)
        .with_context(|| format!("terminal/create: cwd {} does not exist", resolved.display()))?;
    let root = dunce::canonicalize(working_dir)
        .with_context(|| format!("canonicalize session dir {}", working_dir.display()))?;
    if !canonical.starts_with(&root) {
        bail!(
            "terminal/create: cwd {} is outside the session directory {}",
            canonical.display(),
            root.display()
        );
    }
    Ok(canonical)
}

async fn pump_output(
    mut stream: impl AsyncRead + Unpin,
    output: Arc<std::sync::Mutex<TerminalOutput>>,
    byte_limit: usize,
) {
    let mut buf = vec![0u8; 8192];
    loop {
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                let Ok(mut out) = output.lock() else { return };
                out.text.push_str(&String::from_utf8_lossy(&buf[..n]));
                if out.text.len() > byte_limit {
                    // ACP truncates from the beginning, at a character boundary.
                    let mut cut = out.text.len() - byte_limit;
                    while !out.text.is_char_boundary(cut) {
                        cut += 1;
                    }
                    out.text.drain(..cut);
                    out.truncated = true;
                }
            }
        }
    }
}

fn exit_status_json(status: &std::process::ExitStatus) -> Value {
    #[cfg(unix)]
    let signal = {
        use std::os::unix::process::ExitStatusExt;
        status.signal().map(signal_name)
    };
    #[cfg(not(unix))]
    let signal: Option<String> = None;
    json!({ "exitCode": status.code(), "signal": signal })
}

#[cfg(unix)]
fn signal_name(signal: i32) -> String {
    match signal {
        libc::SIGINT => "SIGINT".into(),
        libc::SIGKILL => "SIGKILL".into(),
        libc::SIGTERM => "SIGTERM".into(),
        other => format!("signal {other}"),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use tempfile::TempDir;

    async fn run_to_exit(terminals: &BridgeTerminals, id: &str) -> Value {
        let params = json!({ "terminalId": id });
        tokio::time::timeout(Duration::from_secs(10), terminals.wait_for_exit(&params))
            .await
            .expect("terminal exits")
            .expect("wait_for_exit")
    }

    /// The agent's `terminal/create` command inherits none of the server's
    /// secrets, and the request's own `env` still reaches it. A real `env`
    /// process reports what it got; the secret is planted in this process.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn a_terminal_inherits_no_server_secret_and_keeps_the_requests_env() {
        const PLANTED: &str = "planted-server-secret-5c2e";
        let previous = ah_proc_contain::server_secrets::var_os("AH_VAULT_PASSPHRASE");
        // SAFETY: `serial(env)`; restored below.
        unsafe { std::env::set_var("AH_VAULT_PASSPHRASE", PLANTED) };
        let dir = TempDir::new().unwrap();
        let terminals = BridgeTerminals::new();
        let created = terminals
            .create(
                "s1",
                &json!({
                    "sessionId": "s1",
                    "command": "env",
                    "env": [{ "name": "AH_TERMINAL_EXPLICIT", "value": "kept" }],
                }),
                dir.path(),
            )
            .await;
        // SAFETY: as above.
        unsafe {
            match previous {
                Some(value) => std::env::set_var("AH_VAULT_PASSPHRASE", value),
                None => std::env::remove_var("AH_VAULT_PASSPHRASE"),
            }
        }
        let id = created.unwrap()["terminalId"].as_str().unwrap().to_string();
        run_to_exit(&terminals, &id).await;
        let output = terminals.output(&json!({ "terminalId": id })).await.unwrap();
        let text = output["output"].as_str().unwrap();
        assert!(
            text.contains("AH_TERMINAL_EXPLICIT=kept"),
            "vacuity guard: the command ran and the request's env reached it\n{text}"
        );
        assert!(
            !text.contains(PLANTED),
            "the terminal command inherited the server's vault passphrase"
        );
        let command = terminal_command("sh", &[], dir.path(), None);
        assert!(ah_core::server_secrets::command_is_scrubbed(
            command.as_std()
        ));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn create_runs_the_command_in_the_session_dir_and_reports_output_and_exit() {
        let dir = TempDir::new().unwrap();
        let terminals = BridgeTerminals::new();
        let created = terminals
            .create(
                "s1",
                &json!({
                    "sessionId": "s1",
                    "command": "sh",
                    "args": ["-c", "echo marker > made.txt; echo out; echo err >&2; exit 3"],
                }),
                dir.path(),
            )
            .await
            .unwrap();
        let id = created["terminalId"].as_str().unwrap().to_string();

        let exit = run_to_exit(&terminals, &id).await;
        assert_eq!(exit["exitCode"], 3);

        let output = terminals.output(&json!({ "terminalId": id })).await.unwrap();
        let text = output["output"].as_str().unwrap();
        assert!(
            text.contains("out") && text.contains("err"),
            "output={output}"
        );
        assert_eq!(output["exitStatus"]["exitCode"], 3);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("made.txt")).unwrap(),
            "marker\n",
            "the command must run in the session directory"
        );

        terminals.release(&json!({ "terminalId": id })).await.unwrap();
        assert!(terminals.output(&json!({ "terminalId": id })).await.is_err());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn output_has_no_exit_status_while_the_command_runs_and_kill_ends_it() {
        let dir = TempDir::new().unwrap();
        let terminals = BridgeTerminals::new();
        let created = terminals
            .create(
                "s1",
                &json!({ "command": "sleep", "args": ["30"] }),
                dir.path(),
            )
            .await
            .unwrap();
        let id = created["terminalId"].as_str().unwrap().to_string();

        let running = terminals.output(&json!({ "terminalId": id })).await.unwrap();
        assert!(running["exitStatus"].is_null(), "running={running}");

        terminals.kill(&json!({ "terminalId": id })).await.unwrap();
        let exit = run_to_exit(&terminals, &id).await;
        assert_eq!(exit["signal"], "SIGKILL", "exit={exit}");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn create_refuses_a_cwd_outside_the_session_dir() {
        let dir = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let terminals = BridgeTerminals::new();
        let error = terminals
            .create(
                "s1",
                &json!({ "command": "true", "cwd": outside.path() }),
                dir.path(),
            )
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("outside the session directory"),
            "{error}"
        );

        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let created = terminals
            .create(
                "s1",
                &json!({ "command": "sh", "args": ["-c", "pwd"], "cwd": "sub" }),
                dir.path(),
            )
            .await
            .unwrap();
        let id = created["terminalId"].as_str().unwrap().to_string();
        run_to_exit(&terminals, &id).await;
        let output = terminals.output(&json!({ "terminalId": id })).await.unwrap();
        assert!(
            output["output"].as_str().unwrap().trim_end().ends_with("/sub"),
            "{output}"
        );
    }
}
