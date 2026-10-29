// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah daemon status` — inspect the PID file and report whether the
//! unified daemon is alive. Side-effect free; suitable for scripted
//! liveness checks.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::Utc;
use clap::Args;

use super::{DaemonPidFile, RestEndpoint, is_pid_alive, resolve_pid_file_path};

/// Arguments for `ah daemon status`.
#[derive(Args, Debug, Clone)]
pub struct StatusArgs {
    /// Override the PID file path; mirrors the `ah daemon serve` flag.
    #[arg(long, hide = true)]
    pub pid_file: Option<PathBuf>,

    /// Emit machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

impl StatusArgs {
    pub async fn run(self, json: bool) -> Result<()> {
        let path = resolve_pid_file_path(self.pid_file.as_deref());
        let outcome = compute_status(&path);
        let (stdout_text, exit_code) = if json || self.json {
            render_status_json(&outcome)?
        } else {
            render_status(&outcome)
        };
        // Direct stdout write; this is a user-facing CLI command.
        #[allow(clippy::disallowed_methods)]
        {
            print!("{stdout_text}");
        }
        if exit_code == 0 {
            Ok(())
        } else {
            std::process::exit(exit_code)
        }
    }
}

/// Result of inspecting the PID file for `ah daemon status`.
#[derive(Debug)]
pub enum StatusOutcome {
    Running {
        pid: u32,
        control_sock: PathBuf,
        rest: Option<RestEndpoint>,
        fleet: Option<RestEndpoint>,
        acp_sock: Option<PathBuf>,
        task_manager_sock: Option<PathBuf>,
        uptime_ms: u128,
    },
    NotRunning(String),
}

/// Inspect the PID file and decide whether the daemon is alive.
pub fn compute_status(path: &Path) -> StatusOutcome {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return StatusOutcome::NotRunning(format!("no PID file at {}", path.display()));
        }
        Err(e) => {
            return StatusOutcome::NotRunning(format!(
                "failed to read PID file {}: {}",
                path.display(),
                e
            ));
        }
    };
    let parsed: DaemonPidFile = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            return StatusOutcome::NotRunning(format!("unparseable PID file: {}", e));
        }
    };
    if !is_pid_alive(parsed.pid) {
        return StatusOutcome::NotRunning(format!("pid {} not alive", parsed.pid));
    }
    let uptime_ms = chrono::DateTime::parse_from_rfc3339(&parsed.started_at)
        .ok()
        .map(|started| {
            let now = Utc::now();
            now.signed_duration_since(started.with_timezone(&Utc)).num_milliseconds().max(0) as u128
        })
        .unwrap_or(0);
    StatusOutcome::Running {
        pid: parsed.pid,
        control_sock: parsed.control_sock,
        rest: parsed.rest,
        fleet: parsed.fleet,
        acp_sock: parsed.acp_sock,
        task_manager_sock: parsed.task_manager_sock,
        uptime_ms,
    }
}

fn render_endpoint(endpoint: &Option<RestEndpoint>) -> String {
    endpoint
        .as_ref()
        .map(|endpoint| format!("{}:{}", endpoint.host, endpoint.port))
        .unwrap_or_default()
}

/// Convert a `StatusOutcome` into the human-readable lines documented in
/// acceptance criterion B7 plus an exit code (0 = running, 1 otherwise).
pub fn render_status(outcome: &StatusOutcome) -> (String, i32) {
    match outcome {
        StatusOutcome::Running {
            pid,
            control_sock,
            rest,
            fleet,
            acp_sock,
            task_manager_sock,
            uptime_ms,
        } => {
            let s = format!(
                "running\npid={pid}\ncontrol_sock={}\nrest={}\nfleet={}\nacp_sock={}\ntask_manager_sock={}\nuptime={uptime_ms}\n",
                control_sock.display(),
                render_endpoint(rest),
                render_endpoint(fleet),
                acp_sock.as_ref().map(|path| path.display().to_string()).unwrap_or_default(),
                task_manager_sock
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default(),
            );
            (s, 0)
        }
        StatusOutcome::NotRunning(reason) => (format!("not running\n({reason})\n"), 1),
    }
}

pub fn render_status_json(outcome: &StatusOutcome) -> Result<(String, i32)> {
    let (value, exit_code) = match outcome {
        StatusOutcome::Running {
            pid,
            control_sock,
            rest,
            fleet,
            acp_sock,
            task_manager_sock,
            uptime_ms,
        } => (
            serde_json::json!({
                "status": "running",
                "pid": pid,
                "control_sock": control_sock,
                "rest": rest,
                "fleet": fleet,
                "acp_sock": acp_sock,
                "task_manager_sock": task_manager_sock,
                "uptime_ms": uptime_ms,
            }),
            0,
        ),
        StatusOutcome::NotRunning(reason) => (
            serde_json::json!({
                "status": "not-running",
                "reason": reason,
            }),
            1,
        ),
    };
    Ok((
        format!("{}\n", serde_json::to_string_pretty(&value)?),
        exit_code,
    ))
}

#[cfg(test)]
mod tests {
    // `write_pid_file_atomic` is only called from the `#[cfg(unix)]` test at
    // line 216 below (writing a POSIX PID file to a tempdir).
    #[cfg(unix)]
    use super::super::write_pid_file_atomic;
    use super::*;

    /// Missing PID file is reported as not-running.
    #[test]
    #[serial_test::parallel(env)]
    fn status_handles_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("does-not-exist.pid");
        let outcome = compute_status(&path);
        assert!(matches!(outcome, StatusOutcome::NotRunning(_)));
        let (text, exit) = render_status(&outcome);
        assert!(text.starts_with("not running\n"));
        assert_eq!(exit, 1);
    }

    /// Unparseable PID file is reported as not-running.
    #[test]
    #[serial_test::parallel(env)]
    fn status_handles_garbage_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("garbage.pid");
        std::fs::write(&path, b"not json").unwrap();
        let outcome = compute_status(&path);
        match outcome {
            StatusOutcome::NotRunning(reason) => {
                assert!(reason.contains("unparseable"), "got: {reason}");
            }
            other => panic!("expected NotRunning, got {other:?}"),
        }
    }

    /// Live PID file produces a `running` payload.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn status_running_payload_for_self_pid() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("alive.pid");
        let contents = DaemonPidFile {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            started_at: Utc::now().to_rfc3339(),
            control_sock: PathBuf::from("/tmp/sock"),
            rest: Some(RestEndpoint {
                host: "127.0.0.1".to_string(),
                port: 3001,
            }),
            fleet: Some(RestEndpoint {
                host: "127.0.0.1".to_string(),
                port: 4433,
            }),
            acp_sock: Some(PathBuf::from("/tmp/acp.sock")),
            task_manager_sock: Some(PathBuf::from("/tmp/task-manager.sock")),
            build: None,
        };
        write_pid_file_atomic(&path, &contents).unwrap();
        let outcome = compute_status(&path);
        match &outcome {
            StatusOutcome::Running {
                pid, control_sock, ..
            } => {
                assert_eq!(*pid, std::process::id());
                assert_eq!(control_sock, &PathBuf::from("/tmp/sock"));
            }
            other => panic!("expected Running, got {other:?}"),
        }
        let (text, exit) = render_status(&outcome);
        assert!(text.contains("running\n"));
        assert!(text.contains(&format!("pid={}", std::process::id())));
        assert!(text.contains("control_sock=/tmp/sock"));
        assert!(text.contains("rest=127.0.0.1:3001"));
        assert!(text.contains("fleet=127.0.0.1:4433"));
        assert!(text.contains("acp_sock=/tmp/acp.sock"));
        assert!(text.contains("task_manager_sock=/tmp/task-manager.sock"));
        assert!(text.contains("uptime="));
        assert_eq!(exit, 0);

        let (json, exit) = render_status_json(&outcome).unwrap();
        assert_eq!(exit, 0);
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["status"], "running");
        assert_eq!(parsed["rest"]["port"], 3001);
        assert_eq!(parsed["fleet"]["port"], 4433);
    }
}
