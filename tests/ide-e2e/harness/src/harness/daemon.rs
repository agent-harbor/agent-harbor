// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use tokio::process::Command;
use tokio::time::sleep;
use tracing::{debug, info, warn};
use url::Url;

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

/// Running daemon started through the production `ah webui` discover/spawn path.
pub(crate) struct AhWebuiDaemon {
    base_url: String,
    pid: u32,
    pid_file: PathBuf,
    webui_pid_file: PathBuf,
}

impl AhWebuiDaemon {
    pub(crate) async fn start(runtime_dir: &Path, evidence_dir: &Path) -> Result<Self> {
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
        let socket_dir = xdg_runtime_dir.join("ah");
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

        let mut command = Command::new(binary);
        command
            .arg("webui")
            .arg("--host")
            .arg("127.0.0.1")
            .arg("--port")
            .arg(port.to_string())
            .env("AH_DAEMON_PID_FILE", &pid_file)
            .env("AH_DAEMON_CONTROL_SOCK", &control_sock)
            .env("AH_WEBUI_PID_FILE", &webui_pid_file)
            .env("AH_HOME", &ah_home)
            .env("AH_LOG_FILE", &daemon_log)
            .env("AH_SOCKET_DIR", &socket_dir)
            .env("XDG_STATE_HOME", &xdg_state_home)
            .env("XDG_RUNTIME_DIR", &xdg_runtime_dir)
            .env("XDG_DATA_HOME", &xdg_data_home)
            .env("HOME", &home)
            .env("TMPDIR", runtime_dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.kill_on_drop(true);

        let output = tokio::time::timeout(WEBUI_COMMAND_TIMEOUT, command.output())
            .await
            .context("timed out waiting for `ah webui` to announce the daemon URL")?
            .context("running `ah webui`")?;

        std::fs::write(evidence_dir.join("ah-webui.stdout.log"), &output.stdout)
            .context("writing ah webui stdout log")?;
        std::fs::write(evidence_dir.join("ah-webui.stderr.log"), &output.stderr)
            .context("writing ah webui stderr log")?;

        if !output.status.success() {
            bail!(
                "`ah webui` failed with status {}\nstdout:\n{}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }

        let announced_url = parse_announced_url(&output.stdout)
            .context("parsing `ah webui` announced daemon URL")?;
        let pid_file_contents = read_pid_file(&pid_file)?;
        let rest = pid_file_contents
            .rest
            .as_ref()
            .context("daemon PID file did not advertise REST endpoint")?;
        let pid_base_url = format!("http://{}:{}", rest.host, rest.port);
        let announced_base_url = normalize_base_url(&announced_url)?;

        if announced_base_url != pid_base_url {
            bail!(
                "`ah webui` announced {announced_base_url} but daemon PID file advertised {pid_base_url}"
            );
        }

        let daemon = Self {
            base_url: announced_base_url,
            pid: pid_file_contents.pid,
            pid_file,
            webui_pid_file,
        };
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
                    "daemon pid {} exited before health check succeeded",
                    self.pid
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
        terminate_process(self.pid);
        let deadline = tokio::time::Instant::now() + SHUTDOWN_TIMEOUT;
        while process_is_alive(self.pid) && tokio::time::Instant::now() < deadline {
            sleep(Duration::from_millis(100)).await;
        }
        if process_is_alive(self.pid) {
            kill_process(self.pid);
            sleep(Duration::from_millis(100)).await;
        }
        Ok(())
    }
}

impl Drop for AhWebuiDaemon {
    fn drop(&mut self) {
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

fn parse_announced_url(stdout: &[u8]) -> Result<String> {
    let stdout = String::from_utf8_lossy(stdout);
    stdout
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("http://") || line.starts_with("https://"))
        .map(ToOwned::to_owned)
        .context("`ah webui` did not print a daemon URL")
}

fn normalize_base_url(raw: &str) -> Result<String> {
    let url = Url::parse(raw).with_context(|| format!("parsing URL `{raw}`"))?;
    let host = url.host_str().context("URL has no host")?;
    let port = url.port_or_known_default().context("URL has no port")?;
    Ok(format!("{}://{}:{}", url.scheme(), host, port))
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
