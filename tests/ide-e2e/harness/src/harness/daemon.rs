// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use tokio::process::{Child, Command};
use tokio::time::sleep;
use tracing::{debug, info, warn};
use url::Url;

use super::binaries::workspace_root;
use super::resolve_or_build_workspace_binary;

const WEBUI_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const HEALTH_CHECK_TIMEOUT: Duration = Duration::from_secs(20);
const HEALTH_CHECK_INTERVAL: Duration = Duration::from_millis(250);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Deserialize)]
struct DaemonPidFile {
    pid: u32,
    rest: Option<RestEndpoint>,
}

#[derive(Debug, Clone, Deserialize)]
struct RestEndpoint {
    host: String,
    port: u16,
}

/// Running daemon started through the production daemon serve path.
pub(crate) struct AhWebuiDaemon {
    base_url: String,
    pid: u32,
    pid_file: PathBuf,
    webui_pid_file: PathBuf,
    child: Mutex<Child>,
}

impl AhWebuiDaemon {
    pub(crate) async fn start(runtime_dir: &Path, evidence_dir: &Path) -> Result<Self> {
        Self::start_with_user_config(runtime_dir, evidence_dir, None).await
    }

    pub(crate) async fn start_with_user_config(
        runtime_dir: &Path,
        evidence_dir: &Path,
        user_config_toml: Option<&str>,
    ) -> Result<Self> {
        let binary = resolve_or_build_workspace_binary("ah")?;
        std::fs::create_dir_all(runtime_dir)
            .with_context(|| format!("creating runtime dir {}", runtime_dir.display()))?;
        std::fs::create_dir_all(evidence_dir)
            .with_context(|| format!("creating evidence dir {}", evidence_dir.display()))?;

        let port = reserve_local_port()?;
        let pid_file = runtime_dir.join("daemon.pid");
        let control_sock = runtime_dir.join("daemon.sock");
        let webui_pid_file = runtime_dir.join("webui.pid");
        let xdg_state_home = runtime_dir.join("xdg-state");
        let xdg_runtime_dir = runtime_dir.join("xdg-runtime");
        let xdg_data_home = runtime_dir.join("xdg-data");
        let ah_home = runtime_dir.join("ah-home");
        let home = runtime_dir.join("home");
        let socket_dir = std::env::var_os("AH_SOCKET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| xdg_runtime_dir.join("ah"));
        let daemon_log = evidence_dir.join("daemon.log");

        for dir in [
            &xdg_state_home,
            &xdg_runtime_dir,
            &xdg_data_home,
            &ah_home,
            &home,
            &socket_dir,
        ] {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("creating isolated daemon dir {}", dir.display()))?;
        }
        if let Some(user_config_toml) = user_config_toml {
            std::fs::write(ah_home.join("config.toml"), user_config_toml)
                .with_context(|| format!("writing daemon config under {}", ah_home.display()))?;
        }

        let stdout_log = evidence_dir.join("ah-webui.stdout.log");
        let stderr_log = evidence_dir.join("ah-webui.stderr.log");
        let stdout_file = std::fs::File::create(&stdout_log)
            .with_context(|| format!("creating {}", stdout_log.display()))?;
        let stderr_file = std::fs::File::create(&stderr_log)
            .with_context(|| format!("creating {}", stderr_log.display()))?;

        let mut command = Command::new(binary);
        command
            .arg("--log-file")
            .arg(&daemon_log)
            .arg("daemon")
            .arg("serve")
            .arg("--daemon-child")
            .arg("--no-acp")
            .arg("--no-recording")
            .arg("--pid-file")
            .arg(&pid_file)
            .arg("--control-sock")
            .arg(&control_sock)
            .arg("--webui-pid-file")
            .arg(&webui_pid_file)
            .arg("--rest-host")
            .arg("127.0.0.1")
            .arg("--rest-port")
            .arg(port.to_string())
            .env("AH_DAEMON_PID_FILE", &pid_file)
            .env("AH_DAEMON_CONTROL_SOCK", &control_sock)
            .env("AH_WEBUI_PID_FILE", &webui_pid_file)
            // The IDE evidence contract requires a real daemon log even when
            // the parent test environment is quiet, e.g. `RUST_LOG=error`.
            .env("RUST_LOG", "info")
            .env("AH_HOME", &ah_home)
            // Isolate the daemon's session-reconciliation SQLite per test. The
            // daemon's DB resolver only honors AH_DAEMON_DB_PATH (not AH_HOME)
            // for this database and otherwise falls back to a process-global
            // ~/.local/state/agent-harbor/daemon.sqlite. Under concurrent
            // multi-worktree test load, dozens of daemons then contend on that
            // one file and fail to start (SQLite disk-I/O / lock errors, or a
            // cross-branch migration mismatch). Point each test's daemon at a
            // unique path under its runtime dir — the Class-1 per-test resource
            // isolation the test-concurrency guide prescribes.
            .env("AH_DAEMON_DB_PATH", ah_home.join("daemon.sqlite"))
            .env("AH_LOG_FILE", &daemon_log)
            .env("AH_SOCKET_DIR", &socket_dir)
            .env("XDG_STATE_HOME", &xdg_state_home)
            .env("XDG_RUNTIME_DIR", &xdg_runtime_dir)
            .env("XDG_DATA_HOME", &xdg_data_home)
            .env("HOME", &home)
            .env("TMPDIR", runtime_dir)
            // Tell every in-daemon TaskExecutor that the REST server
            // is already bound on this port — skip the chicken-and-egg
            // `ensure_server_running()` path that would otherwise call
            // `is_port_available(port)` and trip on the daemon's own
            // socket, surfacing as "Port X is already in use by another
            // application".  See crates/ah-core/src/task_executor.rs
            // line 701 (the AH_SERVER_PORT short-circuit) and
            // crates/ah-core/src/server_lifecycle.rs::ensure_server_running.
            .env("AH_SERVER_PORT", port.to_string())
            // Point the daemon's TaskExecutor at the workspace's built
            // loop-driver CLI bundle.  Without an absolute path the
            // executor falls back to the relative `lib/loop-driver/
            // cli.js`, resolved against each task's working dir
            // (a random session tempdir like
            // `/run/user/.../ah3/.../`), which doesn't ship the
            // loop driver and surfaces as a node ENOENT/MODULE_NOT_FOUND
            // on every AgentHarbor task and a 30s panel-state timeout
            // in the page-object/scenario tests.  See
            // `crates/ah-core/src/task_executor.rs::resolve_loop_driver_path`.
            //
            // Crucially, this must be `dist/cli.js` and not `dist/index.js`:
            // `index.js` is the library entry point (pure ES exports — no
            // side effects).  Spawning `node index.js run ...` loads the
            // exports and exits 0 without ever invoking the CLI, leaving the
            // multi-role pipeline (manager/implementer/coordinator/reviewer/
            // supervisor) un-launched and the panel-state test stuck waiting
            // for "Review approved" cards that no agent ever streams.  The
            // CLI with `program.parse()` lives in `dist/cli.js` (declared as
            // `"bin"` in `packages/loop-driver/package.json`).
            .env(
                "AH_LOOP_DRIVER_SCRIPT",
                workspace_root()?.join("packages/loop-driver/dist/cli.js"),
            )
            .stdout(Stdio::from(stdout_file))
            .stderr(Stdio::from(stderr_file));

        let mut child = command.spawn().context("spawning `ah daemon serve`")?;
        let spawned_pid = child.id();
        wait_for_pid_file(&pid_file, &mut child, WEBUI_COMMAND_TIMEOUT).await?;
        let pid_file_contents = read_pid_file(&pid_file)?;
        let rest = pid_file_contents
            .rest
            .as_ref()
            .context("daemon PID file did not advertise REST endpoint")?;
        let pid_base_url = format!("http://{}:{}", rest.host, rest.port);
        let announced_base_url = normalize_base_url(&pid_base_url)?;
        std::fs::write(&stdout_log, format!("{announced_base_url}/\n"))
            .context("writing announced daemon URL to ah-webui stdout log")?;

        let daemon = Self {
            base_url: announced_base_url,
            pid: pid_file_contents.pid,
            pid_file,
            webui_pid_file,
            child: Mutex::new(child),
        };
        if let Some(child_pid) = spawned_pid {
            if child_pid != daemon.pid {
                warn!(
                    child_pid,
                    daemon_pid = daemon.pid,
                    "spawned daemon child PID differed from PID file"
                );
            }
        }
        daemon.wait_ready().await?;
        Ok(daemon)
    }

    pub(crate) fn base_url(&self) -> &str {
        &self.base_url
    }

    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    pub(crate) fn pid_file(&self) -> &Path {
        &self.pid_file
    }

    pub(crate) fn webui_pid_file(&self) -> &Path {
        &self.webui_pid_file
    }

    pub(crate) fn liveness_summary(&self) -> String {
        match self.process_exit_status() {
            Ok(Some(status)) => format!("daemon pid {} exited with {status}", self.pid),
            Ok(None) if process_is_alive(self.pid) => {
                format!("daemon pid {} is still running", self.pid)
            }
            Ok(None) => format!(
                "daemon pid {} is no longer alive but no exit status was reaped",
                self.pid
            ),
            Err(err) => format!("daemon pid {} liveness check failed: {err:#}", self.pid),
        }
    }

    pub(crate) async fn wait_ready(&self) -> Result<()> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .context("building daemon health client")?;
        let healthz = format!("{}/api/v1/healthz", self.base_url);
        let deadline = tokio::time::Instant::now() + HEALTH_CHECK_TIMEOUT;

        loop {
            if !process_is_alive(self.pid) {
                bail!(
                    "daemon pid {} exited before health check succeeded ({})",
                    self.pid,
                    self.liveness_summary()
                );
            }

            match client.get(&healthz).send().await {
                Ok(response) if response.status().is_success() => {
                    info!(base_url = %self.base_url, pid = self.pid, "daemon health check passed");
                    return Ok(());
                }
                Ok(response) => debug!(status = %response.status(), "daemon health not ready"),
                Err(error) => debug!(%error, "daemon health request failed"),
            }

            if tokio::time::Instant::now() >= deadline {
                bail!("daemon did not become healthy at {healthz}");
            }
            sleep(HEALTH_CHECK_INTERVAL).await;
        }
    }

    pub(crate) async fn shutdown(&mut self) -> Result<()> {
        if self.process_exit_status()?.is_some() {
            return Ok(());
        }

        terminate_process(self.pid);
        let deadline = tokio::time::Instant::now() + SHUTDOWN_TIMEOUT;
        while process_is_alive(self.pid) && tokio::time::Instant::now() < deadline {
            if self.process_exit_status()?.is_some() {
                return Ok(());
            }
            sleep(Duration::from_millis(100)).await;
        }
        if process_is_alive(self.pid) && self.process_exit_status()?.is_none() {
            kill_process(self.pid);
            sleep(Duration::from_millis(100)).await;
            let _ = self.process_exit_status();
        }
        Ok(())
    }

    fn process_exit_status(&self) -> Result<Option<ExitStatus>> {
        let mut child = self
            .child
            .lock()
            .map_err(|_| anyhow::anyhow!("daemon child handle lock poisoned"))?;
        child.try_wait().context("checking daemon child exit status")
    }
}

impl Drop for AhWebuiDaemon {
    fn drop(&mut self) {
        if self.process_exit_status().ok().flatten().is_some() {
            return;
        }

        if process_is_alive(self.pid) {
            warn!(
                pid = self.pid,
                "AhWebuiDaemon dropped without shutdown; terminating daemon"
            );
            terminate_process(self.pid);
            let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
            while process_is_alive(self.pid) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
            }
            if process_is_alive(self.pid) {
                kill_process(self.pid);
            }
        }
    }
}

fn reserve_local_port() -> Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).context("reserving local daemon port")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

fn normalize_base_url(raw: &str) -> Result<String> {
    let url = Url::parse(raw).with_context(|| format!("parsing URL `{raw}`"))?;
    let host = url.host_str().context("URL has no host")?;
    let port = url.port_or_known_default().context("URL has no port")?;
    Ok(format!("{}://{}:{}", url.scheme(), host, port))
}

async fn wait_for_pid_file(pid_file: &Path, child: &mut Child, timeout: Duration) -> Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if pid_file.exists() {
            return Ok(());
        }
        if let Some(status) =
            child.try_wait().context("checking daemon process while waiting for PID file")?
        {
            let pid =
                child.id().map(|pid| pid.to_string()).unwrap_or_else(|| "<unknown>".to_string());
            bail!(
                "daemon process {pid} exited with {status} before PID file appeared at {}",
                pid_file.display()
            );
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "timed out waiting for daemon PID file at {}",
                pid_file.display()
            );
        }
        sleep(Duration::from_millis(50)).await;
    }
}

fn read_pid_file(path: &Path) -> Result<DaemonPidFile> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("reading daemon PID file {}", path.display()))?;
    serde_json::from_str(&raw)
        .with_context(|| format!("parsing daemon PID file {}", path.display()))
}

pub(crate) fn process_is_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        if pid == 0 {
            return false;
        }
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if rc == 0 {
            return true;
        }
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or_default();
        errno == libc::EPERM
    }

    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

fn terminate_process(pid: u32) {
    #[cfg(unix)]
    unsafe {
        let _ = libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }

    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

fn kill_process(pid: u32) {
    #[cfg(unix)]
    unsafe {
        let _ = libc::kill(pid as libc::pid_t, libc::SIGKILL);
    }

    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}
