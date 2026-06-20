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

use super::{DaemonPidFile, is_pid_alive, resolve_pid_file_path};

/// Arguments for `ah daemon status`.
#[derive(Args, Debug, Clone)]
pub struct StatusArgs {
    /// Override the PID file path; mirrors the `ah daemon serve` flag.
    #[arg(long, hide = true)]
    pub pid_file: Option<PathBuf>,
}

impl StatusArgs {
    pub async fn run(self, json: bool) -> Result<()> {
        let path = resolve_pid_file_path(self.pid_file.as_deref());
        let outcome = compute_status(&path);
        let (stdout_text, exit_code) = if json {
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
        rest: Option<String>,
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
        rest: parsed
            .rest
            .as_ref()
            .and_then(|rest| super::local_rest_base_url_from_pid_endpoint(path, rest).ok()),
        uptime_ms,
    }
}

/// Convert a `StatusOutcome` into the human-readable lines documented in
/// acceptance criterion B7 plus an exit code (0 = running, 1 otherwise).
pub fn render_status(outcome: &StatusOutcome) -> (String, i32) {
    match outcome {
        StatusOutcome::Running {
            pid,
            control_sock,
            rest,
            uptime_ms,
        } => {
            let rest = rest.as_deref().unwrap_or("");
            let s = format!(
                "running\npid={pid}\ncontrol_sock={}\nrest={rest}\nuptime={uptime_ms}\n",
                control_sock.display()
            );
            (s, 0)
        }
        StatusOutcome::NotRunning(reason) => (format!("not running\n({reason})\n"), 1),
    }
}

/// Convert a `StatusOutcome` into a machine-readable payload. Mirrors
/// [`render_status`] so the global `--json` flag is useful for daemon
/// liveness probes and scripts.
pub fn render_status_json(outcome: &StatusOutcome) -> Result<(String, i32)> {
    let (value, exit_code) = match outcome {
        StatusOutcome::Running {
            pid,
            control_sock,
            rest,
            uptime_ms,
        } => (
            serde_json::json!({
                "status": "running",
                "pid": pid,
                "control_sock": control_sock,
                "rest": rest,
                "uptime_ms": uptime_ms,
            }),
            0,
        ),
        StatusOutcome::NotRunning(reason) => (
            serde_json::json!({
                "status": "not_running",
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
    use super::super::write_pid_file_atomic;
    use super::*;

    /// Missing PID file is reported as not-running.
    #[test]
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
    fn status_running_payload_for_self_pid() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("alive.pid");
        let contents = DaemonPidFile {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            started_at: Utc::now().to_rfc3339(),
            control_sock: PathBuf::from("/tmp/sock"),
            rest: None,
            acp_sock: None,
            task_manager_sock: None,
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
        assert!(text.contains("rest="));
        assert!(text.contains("uptime="));
        assert_eq!(exit, 0);
    }

    /// PID-file REST endpoints are rendered in both text and JSON
    /// status output.
    #[cfg(unix)]
    #[test]
    fn status_running_payload_includes_rest_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("alive.pid");
        let contents = DaemonPidFile {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            started_at: Utc::now().to_rfc3339(),
            control_sock: PathBuf::from("/tmp/sock"),
            rest: Some(super::super::RestEndpoint {
                host: "127.0.0.1".to_string(),
                port: 38765,
            }),
            acp_sock: None,
            task_manager_sock: None,
        };
        write_pid_file_atomic(&path, &contents).unwrap();
        let outcome = compute_status(&path);
        let (text, exit) = render_status(&outcome);
        assert_eq!(exit, 0);
        assert!(
            text.contains("rest=http://127.0.0.1:38765"),
            "text status should expose REST endpoint, got: {text}"
        );

        let (json_text, exit) = render_status_json(&outcome).unwrap();
        assert_eq!(exit, 0);
        let value: serde_json::Value = serde_json::from_str(&json_text).unwrap();
        assert_eq!(value["status"], "running");
        assert_eq!(value["rest"], "http://127.0.0.1:38765");
    }

    /// Not-running JSON keeps the non-zero exit semantic and exposes
    /// the reason in structured form.
    #[test]
    fn status_not_running_json_payload() {
        let outcome = StatusOutcome::NotRunning("pid 123 not alive".to_string());
        let (json_text, exit) = render_status_json(&outcome).unwrap();
        assert_eq!(exit, 1);
        let value: serde_json::Value = serde_json::from_str(&json_text).unwrap();
        assert_eq!(value["status"], "not_running");
        assert_eq!(value["reason"], "pid 123 not alive");
    }
}
