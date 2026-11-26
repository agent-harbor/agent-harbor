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
use ah_rest_server::bootstrap_token::{DEFAULT_STATE_DIR, STATE_DIR_ENV};

/// Arguments for `ah daemon status`.
#[derive(Args, Debug, Clone)]
pub struct StatusArgs {
    /// Override the PID file path; mirrors the `ah daemon serve` flag.
    #[arg(long, hide = true)]
    pub pid_file: Option<PathBuf>,

    /// Emit machine-readable JSON.
    #[arg(long)]
    pub json: bool,

    /// Internal: probe one database in this process and print `ok: <detail>`
    /// or `error: <detail>`. `status` starts itself with this flag as the
    /// account that owns the database when it runs as root.
    #[cfg(unix)]
    #[arg(long, hide = true, value_name = "KIND", requires = "probe_target")]
    pub probe_database: Option<String>,

    /// Internal: the SQLite file or PostgreSQL URL of `--probe-database`.
    #[cfg(unix)]
    #[arg(long, hide = true, value_name = "TARGET")]
    pub probe_target: Option<String>,
}

impl StatusArgs {
    pub async fn run(self, json: bool) -> Result<()> {
        #[cfg(unix)]
        if let (Some(kind), Some(target)) = (&self.probe_database, &self.probe_target) {
            let code = crate::server::hub_status::run_probe(kind, target).await;
            std::process::exit(code);
        }
        let path = resolve_status_pid_file_path(self.pid_file.as_deref());
        let outcome = compute_status(&path);
        // The appliance's selection block (specs/One-Click-Cloud-Launchers.md
        // § Runtime Selection of TLS Mode and Database, section 3). The probes
        // block (a database, a child process), so they run off the runtime's
        // threads.
        #[cfg(unix)]
        let selection = tokio::task::spawn_blocking(|| {
            crate::server::hub_status::collect(
                &crate::server::hub_status::StatusPaths::from_env(),
                Utc::now(),
                &crate::server::hub_status::Probes::real(),
            )
        })
        .await
        .map_err(|error| anyhow::anyhow!("join the selection probes: {error}"))?;
        #[cfg(not(unix))]
        let selection: Option<()> = None;
        let (mut stdout_text, mut exit_code) = if json || self.json {
            render_status_json_with(&outcome, selection_value(&selection))?
        } else {
            render_status(&outcome)
        };
        #[cfg(unix)]
        if let Some(selection) = &selection {
            if !(json || self.json) {
                stdout_text.push_str(&selection.render());
            }
            if selection.failed() {
                exit_code = 1;
            }
        }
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

/// The `selection` member of the JSON output: the appliance block, if any.
#[cfg(unix)]
fn selection_value(
    selection: &Option<crate::server::hub_status::SelectionStatus>,
) -> Option<serde_json::Value> {
    selection.as_ref().and_then(|s| serde_json::to_value(s).ok())
}

#[cfg(not(unix))]
fn selection_value(_selection: &Option<()>) -> Option<serde_json::Value> {
    None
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
        /// An `AH_HOME` daemon's `run/task-manager/` socket, which a current
        /// client tries first (`specs/Auto-Daemonization.md` AD-AREQ10).
        task_manager_run_sock: Option<PathBuf>,
        /// Why such a daemon serves no `run/task-manager/` socket: its
        /// directory was refused (AD-AREQ10).
        task_manager_run_sock_problem: Option<String>,
        uptime_ms: u128,
        /// Which build the daemon is and where it logs ([`DaemonFacts`]).
        daemon: Box<DaemonFacts>,
    },
    NotRunning(String),
}

/// The daemon's version, the commit its build embeds, and its log file, as its
/// PID file records them (specs/Fleet-Observability.md § 4.2). An older
/// daemon's file has no commit or log file. Boxed in [`StatusOutcome`] to keep
/// its variants of similar size.
#[derive(Debug)]
pub struct DaemonFacts {
    pub version: String,
    pub commit: Option<String>,
    pub log_file: Option<PathBuf>,
}

/// Where `status` looks for the PID file.
///
/// The explicit sources (`--pid-file`, `AH_DAEMON_PID_FILE`, `AH_HOME`) mean
/// exactly [`resolve_pid_file_path`]. Without any of them the answer is the
/// user's default PID file if it is there, else the hub's
/// (`$AH_HUB_STATE_DIR`, else `/var/lib/ah`, then `server.pid`): the appliance's
/// unit runs the hub with `AH_HOME` set to its state directory, which an
/// operator's `ssh admin@host sudo ah server status` does not have. Only
/// `status` reads this way; `serve` and the other users of
/// [`resolve_pid_file_path`] keep writing and reading the user default
/// (specs/CLI/server.md § `ah server status`).
pub fn resolve_status_pid_file_path(override_path: Option<&Path>) -> PathBuf {
    let explicit = override_path.is_some()
        || std::env::var_os("AH_DAEMON_PID_FILE").is_some()
        || std::env::var_os("AH_HOME").is_some();
    let state_dir = std::env::var_os(STATE_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map_or_else(|| PathBuf::from(DEFAULT_STATE_DIR), PathBuf::from);
    resolve_status_pid_file_from(
        explicit,
        resolve_pid_file_path(override_path),
        state_dir.join("server.pid"),
    )
}

/// Pure core of [`resolve_status_pid_file_path`], with the environment already
/// read, so it is testable without touching process-wide state.
///
/// `user_default` is what [`resolve_pid_file_path`] returned. A candidate whose
/// metadata cannot be read because of permissions counts as present: the hub's
/// state directory is `0700 ah:ah`, so for a non-root caller its PID file is
/// there but unreachable, and [`compute_status`] then says so rather than
/// reporting a missing file at the user default.
pub fn resolve_status_pid_file_from(
    explicit: bool,
    user_default: PathBuf,
    hub_pid_file: PathBuf,
) -> PathBuf {
    if explicit || is_present_or_unreadable(&user_default) {
        return user_default;
    }
    if is_present_or_unreadable(&hub_pid_file) {
        return hub_pid_file;
    }
    user_default
}

/// Whether `path` exists, or may exist but is out of this user's reach.
fn is_present_or_unreadable(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(_) => true,
        Err(e) => e.kind() == ErrorKind::PermissionDenied,
    }
}

/// Inspect the PID file and decide whether the daemon is alive.
pub fn compute_status(path: &Path) -> StatusOutcome {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return StatusOutcome::NotRunning(format!("no PID file at {}", path.display()));
        }
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            return StatusOutcome::NotRunning(format!(
                "PID file {} is not readable by this user ({e}); run with sudo",
                path.display()
            ));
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
        task_manager_run_sock: parsed.task_manager_run_sock,
        task_manager_run_sock_problem: parsed.task_manager_run_sock_problem,
        uptime_ms,
        daemon: Box::new(DaemonFacts {
            version: parsed.version,
            commit: parsed.commit,
            log_file: parsed.log_file,
        }),
    }
}

/// What `status` prints for a field the daemon's PID file does not have.
const NOT_REPORTED: &str = "not reported";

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
            task_manager_run_sock,
            task_manager_run_sock_problem,
            uptime_ms,
            daemon,
        } => {
            let s = format!(
                "running\npid={pid}\ncontrol_sock={}\nrest={}\nfleet={}\nacp_sock={}\ntask_manager_sock={}\ntask_manager_run_sock={}\ntask_manager_run_sock_problem={}\nuptime={uptime_ms}\nversion={}\ncommit={}\nlog_file={}\n",
                control_sock.display(),
                render_endpoint(rest),
                render_endpoint(fleet),
                acp_sock.as_ref().map(|path| path.display().to_string()).unwrap_or_default(),
                task_manager_sock
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default(),
                task_manager_run_sock
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default(),
                task_manager_run_sock_problem.as_deref().unwrap_or_default(),
                daemon.version,
                daemon.commit.as_deref().unwrap_or(NOT_REPORTED),
                daemon.log_file.as_ref().map_or_else(
                    || NOT_REPORTED.to_string(),
                    |path| path.display().to_string()
                ),
            );
            (s, 0)
        }
        StatusOutcome::NotRunning(reason) => (format!("not running\n({reason})\n"), 1),
    }
}

pub fn render_status_json(outcome: &StatusOutcome) -> Result<(String, i32)> {
    render_status_json_with(outcome, None)
}

/// [`render_status_json`] with the appliance's `selection` object added when
/// there is one (a workstation daemon's output keeps its keys exactly).
pub fn render_status_json_with(
    outcome: &StatusOutcome,
    selection: Option<serde_json::Value>,
) -> Result<(String, i32)> {
    let (mut value, exit_code) = match outcome {
        StatusOutcome::Running {
            pid,
            control_sock,
            rest,
            fleet,
            acp_sock,
            task_manager_sock,
            task_manager_run_sock,
            task_manager_run_sock_problem,
            uptime_ms,
            daemon,
        } => (
            serde_json::json!({
                "status": "running",
                "pid": pid,
                "control_sock": control_sock,
                "rest": rest,
                "fleet": fleet,
                "acp_sock": acp_sock,
                "task_manager_sock": task_manager_sock,
                "task_manager_run_sock": task_manager_run_sock,
                "task_manager_run_sock_problem": task_manager_run_sock_problem,
                "uptime_ms": uptime_ms,
                "version": daemon.version,
                "commit": daemon.commit,
                "log_file": daemon.log_file,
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
    if let (Some(selection), Some(object)) = (selection, value.as_object_mut()) {
        object.insert("selection".to_string(), selection);
    }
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

    /// `ah daemon status` names which build the daemon is and where it logs
    /// (Fleet-Observability.md § 4.2: `version`, `commit`, `log_file`), and
    /// says `not reported` for what an older daemon's PID file lacks.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn status_names_the_daemons_version_commit_and_log_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("alive.pid");
        let contents = DaemonPidFile {
            pid: std::process::id(),
            version: "0.6.17".to_string(),
            started_at: Utc::now().to_rfc3339(),
            control_sock: PathBuf::from("/tmp/sock"),
            commit: Some("3c6591578f8a".to_string()),
            log_file: Some(PathBuf::from("/var/log/ah/daemon.log")),
            ..Default::default()
        };
        write_pid_file_atomic(&path, &contents).unwrap();
        let outcome = compute_status(&path);
        let (text, _) = render_status(&outcome);
        for line in [
            "version=0.6.17\n",
            "commit=3c6591578f8a\n",
            "log_file=/var/log/ah/daemon.log\n",
        ] {
            assert!(text.contains(line), "{line:?} in {text}");
        }
        let (json, _) = render_status_json(&outcome).unwrap();
        let json: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(json["version"], "0.6.17", "{json}");
        assert_eq!(json["commit"], "3c6591578f8a", "{json}");
        assert_eq!(json["log_file"], "/var/log/ah/daemon.log", "{json}");

        let older = DaemonPidFile {
            commit: None,
            log_file: None,
            ..contents
        };
        write_pid_file_atomic(&path, &older).unwrap();
        let (text, _) = render_status(&compute_status(&path));
        assert!(text.contains("commit=not reported\n"), "{text}");
        assert!(text.contains("log_file=not reported\n"), "{text}");
        let (json, _) = render_status_json(&compute_status(&path)).unwrap();
        let json: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(
            json["commit"].is_null() && json["log_file"].is_null(),
            "{json}"
        );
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
            task_manager_run_sock: Some(PathBuf::from("/tmp/run/task-manager/task-manager.sock")),
            ..Default::default()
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
        // AD-AREQ10: an `AH_HOME` daemon's `run/task-manager/` socket, which a
        // current client tries first, is shown beside the transition path.
        assert!(text.contains("task_manager_run_sock=/tmp/run/task-manager/task-manager.sock\n"));
        assert!(text.contains("uptime="));
        assert_eq!(exit, 0);

        let (json, exit) = render_status_json(&outcome).unwrap();
        assert_eq!(exit, 0);
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["status"], "running");
        assert_eq!(parsed["rest"]["port"], 3001);
        assert_eq!(parsed["fleet"]["port"], 4433);
        assert_eq!(parsed["task_manager_sock"], "/tmp/task-manager.sock");
        assert_eq!(
            parsed["task_manager_run_sock"],
            "/tmp/run/task-manager/task-manager.sock"
        );
    }

    /// A daemon that predates AD-AREQ10, or one without its own `AH_HOME`,
    /// names one task-manager socket: `task_manager_run_sock` prints empty and
    /// is `null` in JSON, the way the other optional sockets are.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn status_of_a_daemon_without_a_run_socket_leaves_the_field_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("alive.pid");
        let contents = DaemonPidFile {
            task_manager_sock: Some(PathBuf::from("/tmp/task-manager.sock")),
            ..pid_doc(std::process::id())
        };
        write_pid_file_atomic(&path, &contents).unwrap();
        let outcome = compute_status(&path);
        let (text, exit) = render_status(&outcome);
        assert_eq!(exit, 0);
        assert!(text.contains("task_manager_run_sock=\n"), "{text}");
        let (json, _) = render_status_json(&outcome).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(parsed["task_manager_run_sock"].is_null(), "{json}");
    }

    /// AD-AREQ10, the manager's ruling of 2026-11-25: a daemon whose
    /// `run/task-manager/` directory was refused serves the transition path
    /// alone and says why; `status` prints the reason after the run socket
    /// (empty, and `null` in JSON, when there is none).
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn status_reports_why_a_daemon_serves_no_run_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("alive.pid");
        let reason = "refusing the task-manager socket directory /h/run/task-manager: its mode is 755, not 700";
        let contents = DaemonPidFile {
            task_manager_sock: Some(PathBuf::from("/h/task-manager.sock")),
            task_manager_run_sock_problem: Some(reason.to_string()),
            ..pid_doc(std::process::id())
        };
        write_pid_file_atomic(&path, &contents).unwrap();
        let outcome = compute_status(&path);
        let (text, exit) = render_status(&outcome);
        assert_eq!(exit, 0);
        assert!(
            text.contains(&format!(
                "task_manager_run_sock=\ntask_manager_run_sock_problem={reason}\n"
            )),
            "{text}"
        );
        let (json, _) = render_status_json(&outcome).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["task_manager_run_sock_problem"], reason, "{json}");

        let fine = DaemonPidFile {
            task_manager_sock: Some(PathBuf::from("/h/task-manager.sock")),
            ..pid_doc(std::process::id())
        };
        write_pid_file_atomic(&path, &fine).unwrap();
        let outcome = compute_status(&path);
        let (text, _) = render_status(&outcome);
        assert!(text.contains("task_manager_run_sock_problem=\n"), "{text}");
        let (json, _) = render_status_json(&outcome).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(parsed["task_manager_run_sock_problem"].is_null(), "{json}");
    }

    /// A PID file document for the fallback tests.
    fn pid_doc(pid: u32) -> DaemonPidFile {
        DaemonPidFile {
            pid,
            version: "0.0.0".to_string(),
            started_at: Utc::now().to_rfc3339(),
            control_sock: PathBuf::from("/tmp/sock"),
            ..Default::default()
        }
    }

    /// The operator runs `sudo ah server status` on the appliance: root's
    /// user default (`~/.local/state/agent-harbor/server.pid`) does not exist,
    /// the hub's `$AH_HUB_STATE_DIR/server.pid` does. Status must find it.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn status_falls_back_to_the_hub_state_dir_pid_file() {
        let user = tempfile::tempdir().unwrap();
        let hub = tempfile::tempdir().unwrap();
        let hub_pid = hub.path().join("server.pid");
        write_pid_file_atomic(&hub_pid, &pid_doc(std::process::id())).unwrap();
        let path =
            resolve_status_pid_file_from(false, user.path().join("server.pid"), hub_pid.clone());
        assert_eq!(path, hub_pid);
        let (text, exit) = render_status(&compute_status(&path));
        assert!(text.starts_with("running\n"), "{text}");
        assert!(
            text.contains(&format!("pid={}", std::process::id())),
            "{text}"
        );
        assert_eq!(exit, 0);
    }

    /// The user's own PID file wins over the hub fallback when it exists.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn status_prefers_the_user_default_over_the_hub_fallback() {
        let user = tempfile::tempdir().unwrap();
        let hub = tempfile::tempdir().unwrap();
        let user_pid = user.path().join("server.pid");
        let hub_pid = hub.path().join("server.pid");
        write_pid_file_atomic(&user_pid, &pid_doc(std::process::id())).unwrap();
        write_pid_file_atomic(&hub_pid, &pid_doc(std::process::id())).unwrap();
        assert_eq!(
            resolve_status_pid_file_from(false, user_pid.clone(), hub_pid),
            user_pid
        );
    }

    /// Neither file exists: the message names the user default, as before.
    #[test]
    #[serial_test::parallel(env)]
    fn status_names_the_user_default_when_no_pid_file_exists() {
        let dir = tempfile::tempdir().unwrap();
        let user_pid = dir.path().join("user/server.pid");
        let hub_pid = dir.path().join("hub/server.pid");
        let path = resolve_status_pid_file_from(false, user_pid.clone(), hub_pid);
        assert_eq!(path, user_pid);
        let (text, exit) = render_status(&compute_status(&path));
        assert!(
            text.contains(&format!("no PID file at {}", user_pid.display())),
            "{text}"
        );
        assert_eq!(exit, 1);
    }

    /// An explicit `--pid-file`, `AH_DAEMON_PID_FILE` or `AH_HOME` is exactly
    /// what the caller asked about: the hub fallback never overrides it.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn status_explicit_pid_file_wins_over_the_hub_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let explicit = dir.path().join("explicit/server.pid");
        let hub = dir.path().join("hub");
        std::fs::create_dir_all(&hub).unwrap();
        let hub_pid = hub.join("server.pid");
        write_pid_file_atomic(&hub_pid, &pid_doc(std::process::id())).unwrap();
        assert_eq!(
            resolve_status_pid_file_from(true, explicit.clone(), hub_pid),
            explicit
        );
    }

    /// `/var/lib/ah` is `0700 ah:ah`. The hub's file exists but the caller may
    /// not traverse the directory: status must say so (and to use sudo)
    /// instead of claiming the daemon is not running at the root user default.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn status_says_when_the_hub_pid_file_is_not_readable() {
        use std::os::unix::fs::PermissionsExt;
        // Root ignores mode bits: the case cannot be produced, so skip.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let user_pid = dir.path().join("user/server.pid");
        let hub = dir.path().join("hub");
        std::fs::create_dir_all(&hub).unwrap();
        let hub_pid = hub.join("server.pid");
        write_pid_file_atomic(&hub_pid, &pid_doc(std::process::id())).unwrap();
        std::fs::set_permissions(&hub, std::fs::Permissions::from_mode(0o000)).unwrap();
        let path = resolve_status_pid_file_from(false, user_pid, hub_pid.clone());
        let (text, exit) = render_status(&compute_status(&path));
        // Restore before asserting so the tempdir can be removed.
        std::fs::set_permissions(&hub, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(path, hub_pid);
        assert!(text.contains("not readable by this user"), "{text}");
        assert!(text.contains("sudo"), "{text}");
        assert_eq!(exit, 1);
    }

    /// The appliance's `selection` object joins the JSON output when there is
    /// one and is absent otherwise, so a workstation daemon's output keeps its
    /// keys exactly.
    #[test]
    fn json_adds_the_selection_object_only_when_there_is_one() {
        let outcome = StatusOutcome::NotRunning("no PID file".to_string());
        let (plain, _) = render_status_json(&outcome).unwrap();
        let plain: serde_json::Value = serde_json::from_str(&plain).unwrap();
        assert!(plain.get("selection").is_none(), "{plain}");
        let selection = serde_json::json!({"tls_mode": "acme", "database": "sqlite"});
        let (with, exit) = render_status_json_with(&outcome, Some(selection)).unwrap();
        let with: serde_json::Value = serde_json::from_str(&with).unwrap();
        assert_eq!(with["selection"]["tls_mode"], "acme");
        assert_eq!(with["status"], "not-running");
        assert_eq!(exit, 1);
    }
}
