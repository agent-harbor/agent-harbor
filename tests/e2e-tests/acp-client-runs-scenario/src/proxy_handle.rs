// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process handle for the LLM API Proxy test server.
//!
//! This module provides `ProxyHandle` which manages the lifecycle of the LLM API Proxy
//! process running in test-server mode. It includes health checking, cleanup, and
//! automatic process termination when the handle is dropped.
//!
//! # Dynamic Port Allocation
//!
//! When spawning with port 0, the proxy will bind to an OS-assigned port and print
//! the actual port to stdout. The `ProxyHandle` will scan stdout for this announcement
//! and store the actual port. This eliminates race conditions when multiple tests
//! run in parallel.

use anyhow::{Context, Result};
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use tracing::{debug, info, warn};

/// Default timeout for health check requests (5 seconds)
const HEALTH_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Default interval between health check retries (500ms)
const HEALTH_CHECK_RETRY_INTERVAL: Duration = Duration::from_millis(500);

/// Maximum number of health check retries (10 attempts)
const HEALTH_CHECK_MAX_RETRIES: usize = 10;

/// Timeout for waiting for the child-owned port announcement.
pub(crate) const PORT_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);

/// Prefix used by the proxy when announcing its listening port.
/// The full line format is: `[llm-api-proxy] Server listening on port {PORT}`
pub const PORT_ANNOUNCEMENT_PREFIX: &str = "[llm-api-proxy] Server listening on port ";

/// Handle to a running LLM API Proxy test server process
///
/// This handle manages the lifecycle of the proxy process, including health checks
/// and cleanup. When dropped, it will attempt to kill the process.
#[derive(Clone)]
pub struct ProxyHandle {
    /// Shared state for the proxy process
    inner: Arc<Mutex<ProxyHandleInner>>,

    /// Process ID (cached for logging, stored outside Mutex for LocalSet compatibility)
    pid: Option<u32>,

    /// Port the proxy is listening on (actual port after binding)
    port: u16,

    /// Path to the scenario file being used
    scenario_file: PathBuf,

    /// Path to the LLM-proxy expected-events notification socket, when the
    /// proxy was launched with `--notification-socket` (used by the proxy ->
    /// AHR tool-event bridge, Agent-Test-Matrix-Completion M4). `None` when the
    /// proxy was launched without a notification socket.
    notification_socket_path: Option<PathBuf>,

    /// Persistent combined stdout/stderr lifecycle log, when configured.
    process_log_path: Option<PathBuf>,

    /// Open append handle shared with the stdout/stderr drain tasks.
    process_log: Option<Arc<ProcessLog>>,

    /// Exact argument vector from the command object passed to `spawn`.
    command_arguments: Arc<[OsString]>,
}

struct ProxyHandleInner {
    /// The child process
    child: Option<Child>,

    /// Whether the proxy has been verified as ready
    ready: bool,

    /// Output readers retained until explicit teardown proves both pipes closed.
    drain_tasks: Vec<JoinHandle<()>>,
}

struct ProcessLog {
    path: PathBuf,
    file: StdMutex<File>,
    first_error: StdMutex<Option<String>>,
}

impl ProcessLog {
    fn write(&self, stream: &str, message: &str) {
        let write_result = (|| -> std::io::Result<()> {
            let mut file = match self.file.lock() {
                Ok(file) => file,
                Err(poisoned) => {
                    self.record_error("diagnostic file lock was poisoned".to_owned());
                    poisoned.into_inner()
                }
            };
            writeln!(file, "[{stream}] {message}")?;
            file.flush()
        })();
        if let Err(error) = write_result {
            self.record_error(format!("write failed: {error}"));
        }
    }

    fn record_error(&self, error: String) {
        let first_occurrence = match self.first_error.lock() {
            Ok(mut first_error) => {
                if first_error.is_none() {
                    *first_error = Some(error);
                    true
                } else {
                    false
                }
            }
            Err(poisoned) => {
                let mut first_error = poisoned.into_inner();
                if first_error.is_none() {
                    *first_error = Some(error);
                    true
                } else {
                    false
                }
            }
        };
        if first_occurrence {
            let size = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            let first_error = self
                .first_error
                .lock()
                .map(|error| error.clone())
                .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
                .unwrap_or_else(|| "unknown diagnostic failure".to_owned());
            warn!(
                "Proxy diagnostic log {} ({} bytes): {}",
                self.path.display(),
                size,
                first_error
            );
        }
    }

    fn check(&self) -> Result<()> {
        let first_error = match self.first_error.lock() {
            Ok(first_error) => first_error.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        if let Some(error) = first_error {
            let size = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            anyhow::bail!(
                "Proxy diagnostic log failed at {} ({size} bytes): {error}",
                self.path.display(),
            );
        }
        Ok(())
    }
}

impl ProxyHandle {
    /// Spawn the LLM API Proxy in test-server mode.
    ///
    /// The proxy prints [`PORT_ANNOUNCEMENT_PREFIX`] only after its listener has
    /// bound successfully. This method requires that announcement for both fixed
    /// and dynamically allocated ports, so a health response from an unrelated
    /// process already listening on the requested port can never make this child
    /// appear ready.
    ///
    /// # Arguments
    /// * `command` - The configured command to spawn
    /// * `port` - Port the proxy should listen on (0 for dynamic allocation)
    /// * `scenario_file` - Path to the scenario file
    ///
    /// # Returns
    /// A `ProxyHandle` that manages the process lifecycle, with the actual port
    /// (which may differ from the requested port if 0 was passed).
    pub async fn spawn(command: Command, port: u16, scenario_file: PathBuf) -> Result<Self> {
        Self::spawn_with_log(command, port, scenario_file, None).await
    }

    /// Spawn the proxy while preserving its command, stdout, stderr, and exit
    /// status in a unique artifact for post-failure diagnosis.
    pub async fn spawn_with_log(
        command: Command,
        port: u16,
        scenario_file: PathBuf,
        process_log_path: Option<PathBuf>,
    ) -> Result<Self> {
        Self::spawn_with_log_timeout(
            command,
            port,
            scenario_file,
            process_log_path,
            PORT_DISCOVERY_TIMEOUT,
        )
        .await
    }

    /// Spawn the proxy with a caller-selected deadline for the child-owned
    /// port announcement. The timeout is handled inside the lifecycle owner so
    /// every failure path can kill, reap, and drain the spawned child.
    pub(crate) async fn spawn_with_log_timeout(
        mut command: Command,
        port: u16,
        scenario_file: PathBuf,
        process_log_path: Option<PathBuf>,
        port_discovery_timeout: Duration,
    ) -> Result<Self> {
        debug!("Spawning proxy process: {:?}", command);

        let command_arguments: Arc<[OsString]> =
            command.as_std().get_args().map(OsStr::to_os_string).collect::<Vec<_>>().into();

        let process_log = match process_log_path.as_ref() {
            Some(path) => {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).with_context(|| {
                        format!("Failed to create proxy log directory {}", parent.display())
                    })?;
                }
                let file =
                    OpenOptions::new().create_new(true).append(true).open(path).with_context(
                        || format!("Failed to create proxy log {}", path.display()),
                    )?;
                let log = Arc::new(ProcessLog {
                    path: path.clone(),
                    file: StdMutex::new(file),
                    first_error: StdMutex::new(None),
                });
                log.write("command", &format!("{command:?}"));
                log.check()?;
                Some(log)
            }
            None => None,
        };

        // Configure stdout/stderr capture for logging
        command.stdout(std::process::Stdio::piped());
        command.stderr(std::process::Stdio::piped());
        command.kill_on_drop(true);

        // Spawn the process
        let mut child = command.spawn().context("Failed to spawn proxy process")?;

        let pid = child.id();
        Self::write_process_log(&process_log, "lifecycle", &format!("spawned pid={pid:?}"));
        debug!("Proxy process spawned with PID: {:?}", pid);

        // Drain stderr so the proxy never blocks on a full stderr pipe. Without
        // this the proxy hangs after writing ~64 KB of debug output (which adds
        // up quickly under RUST_LOG=debug), and downstream requests never get a
        // response. Start draining before waiting for the stdout announcement:
        // startup itself can emit enough diagnostics to fill the pipe.
        let mut drain_tasks = Vec::new();
        if let Some(stderr) = child.stderr.take() {
            let stderr_log = process_log.clone();
            drain_tasks.push(tokio::spawn(async move {
                Self::drain_output(BufReader::new(stderr), "stderr", stderr_log).await;
            }));
        }

        let stdout = match child.stdout.take() {
            Some(stdout) => stdout,
            None => {
                let cleanup_result =
                    Self::kill_and_reap_startup_child(&mut child, &process_log).await;
                let drain_result = Self::finish_drain_tasks(&mut drain_tasks, &process_log).await;
                return Err(Self::startup_failure(
                    anyhow::anyhow!("Failed to capture proxy stdout for port discovery"),
                    cleanup_result,
                    drain_result,
                    &process_log,
                ));
            }
        };

        // Drain stdout from the moment the pipe is captured. Port discovery is
        // reported through a one-shot channel so malformed output and timeout
        // paths keep consuming diagnostics until the child has been reaped.
        let (port_sender, port_receiver) = oneshot::channel();
        let stdout_log = process_log.clone();
        drain_tasks.push(tokio::spawn(async move {
            Self::drain_stdout_and_discover(BufReader::new(stdout), stdout_log, port_sender).await;
        }));

        // The announcement is emitted by this exact child after a successful
        // bind. A generic HTTP health response cannot establish that ownership:
        // another concurrent test may already be serving `/health` on a fixed
        // port while this child is still exiting with EADDRINUSE.
        let discovery_result =
            match timeout(port_discovery_timeout, port_receiver).await {
                Ok(Ok(result)) => result.context("Failed to discover proxy port from stdout"),
                Ok(Err(error)) => Err(anyhow::Error::new(error)
                    .context("Proxy stdout drain ended before reporting port discovery")),
                Err(error) => Err(anyhow::Error::new(error)
                    .context("Timeout waiting for proxy port announcement")),
            };
        let actual_port = match discovery_result {
            Ok(actual_port) => actual_port,
            Err(error) => {
                Self::write_process_log(&process_log, "error", &format!("{error:#}"));
                let cleanup_result =
                    Self::kill_and_reap_startup_child(&mut child, &process_log).await;
                let drain_result = Self::finish_drain_tasks(&mut drain_tasks, &process_log).await;
                return Err(Self::startup_failure(
                    error,
                    cleanup_result,
                    drain_result,
                    &process_log,
                ));
            }
        };

        if port != 0 && actual_port != port {
            let cleanup_result = Self::kill_and_reap_startup_child(&mut child, &process_log).await;
            let drain_result = Self::finish_drain_tasks(&mut drain_tasks, &process_log).await;
            return Err(Self::startup_failure(
                anyhow::anyhow!(
                    "Proxy child announced port {actual_port}, but fixed port {port} was requested"
                ),
                cleanup_result,
                drain_result,
                &process_log,
            ));
        }

        if port == 0 {
            info!(
                "Discovered proxy listening on dynamically assigned port {}",
                actual_port
            );
        } else {
            info!("Confirmed proxy child owns fixed port {}", actual_port);
        }

        if let Some(process_log) = process_log.as_ref() {
            if let Err(error) = process_log.check() {
                let cleanup_result =
                    Self::kill_and_reap_startup_child(&mut child, &Some(process_log.clone())).await;
                let drain_result =
                    Self::finish_drain_tasks(&mut drain_tasks, &Some(process_log.clone())).await;
                return Err(Self::startup_failure(
                    error.context("Proxy diagnostic logging failed during startup"),
                    cleanup_result,
                    drain_result,
                    &Some(process_log.clone()),
                ));
            }
        }

        let inner = Arc::new(Mutex::new(ProxyHandleInner {
            child: Some(child),
            ready: false,
            drain_tasks,
        }));

        Ok(Self {
            inner,
            pid,
            port: actual_port,
            scenario_file,
            notification_socket_path: None,
            process_log_path,
            process_log,
            command_arguments,
        })
    }

    /// Record the LLM-proxy notification socket path the proxy was launched
    /// with, so callers can wire it into the proxy -> AHR tool-event bridge
    /// (Agent-Test-Matrix-Completion M4).
    pub fn set_notification_socket_path(&mut self, path: Option<PathBuf>) {
        self.notification_socket_path = path;
    }

    /// Drain stdout while reporting the first child-owned port announcement.
    async fn drain_stdout_and_discover<R: AsyncBufRead + Unpin>(
        mut reader: R,
        process_log: Option<Arc<ProcessLog>>,
        discovery_sender: oneshot::Sender<Result<u16>>,
    ) {
        let mut discovery_sender = Some(discovery_sender);
        loop {
            match Self::read_output_line(&mut reader, "stdout", &process_log).await {
                Ok(Some(line)) => {
                    debug!("Proxy stdout: {}", line);
                    if let Some(port_str) = line.strip_prefix(PORT_ANNOUNCEMENT_PREFIX) {
                        if let Some(sender) = discovery_sender.take() {
                            let result = port_str
                                .trim()
                                .parse::<u16>()
                                .with_context(|| format!("Failed to parse port from: {line}"));
                            let _ = sender.send(result);
                        }
                    }
                }
                Ok(None) => {
                    if let Some(sender) = discovery_sender.take() {
                        let _ = sender.send(Err(anyhow::anyhow!(
                            "Proxy process ended without printing port announcement (expected line starting with '{}')",
                            PORT_ANNOUNCEMENT_PREFIX
                        )));
                    }
                    return;
                }
                Err(error) => {
                    let detail = format!("stdout drain failed: {error:#}");
                    if let Some(process_log) = process_log.as_ref() {
                        process_log.record_error(detail);
                    } else {
                        warn!("Proxy stdout drain failed: {error:#}");
                    }
                    if let Some(sender) = discovery_sender.take() {
                        let _ = sender.send(Err(error));
                    }
                    return;
                }
            }
        }
    }

    async fn read_output_line<R: AsyncBufRead + Unpin>(
        reader: &mut R,
        stream: &str,
        process_log: &Option<Arc<ProcessLog>>,
    ) -> Result<Option<String>> {
        let mut bytes = Vec::new();
        let count = reader
            .read_until(b'\n', &mut bytes)
            .await
            .with_context(|| format!("Failed to drain proxy {stream}"))?;
        if count == 0 {
            return Ok(None);
        }
        while matches!(bytes.last(), Some(b'\n' | b'\r')) {
            bytes.pop();
        }
        let line = String::from_utf8_lossy(&bytes).into_owned();
        Self::write_process_log(process_log, stream, &line);
        Ok(Some(line))
    }

    async fn drain_output<R: AsyncBufRead + Unpin>(
        mut reader: R,
        stream: &'static str,
        process_log: Option<Arc<ProcessLog>>,
    ) {
        loop {
            match Self::read_output_line(&mut reader, stream, &process_log).await {
                Ok(Some(line)) => debug!("proxy {}: {}", stream, line),
                Ok(None) => return,
                Err(error) => {
                    if let Some(process_log) = process_log.as_ref() {
                        process_log.record_error(format!("{stream} drain failed: {error:#}"));
                    } else {
                        warn!("Proxy {stream} drain failed: {error:#}");
                    }
                    return;
                }
            }
        }
    }

    async fn finish_drain_tasks(
        drain_tasks: &mut Vec<JoinHandle<()>>,
        process_log: &Option<Arc<ProcessLog>>,
    ) -> Result<()> {
        let mut first_error = None;
        for mut task in drain_tasks.drain(..) {
            match timeout(Duration::from_secs(5), &mut task).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    let message = format!("output drain task failed: {error}");
                    if let Some(process_log) = process_log.as_ref() {
                        process_log.record_error(message.clone());
                    } else {
                        warn!("Proxy {message}");
                    }
                    first_error.get_or_insert_with(|| anyhow::anyhow!(message));
                }
                Err(_) => {
                    task.abort();
                    let _ = task.await;
                    let message = "output drain task timed out".to_owned();
                    if let Some(process_log) = process_log.as_ref() {
                        process_log.record_error(message.clone());
                    } else {
                        warn!("Proxy {message}");
                    }
                    first_error.get_or_insert_with(|| anyhow::anyhow!(message));
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Force a child that failed its startup handshake to exit and reap it.
    ///
    /// `tokio::process::Child` does not wait for a process merely because the
    /// handle is dropped. Explicit cleanup prevents failed bind attempts from
    /// becoming zombies or lingering alongside the next test attempt.
    async fn kill_and_reap_startup_child(
        child: &mut Child,
        process_log: &Option<Arc<ProcessLog>>,
    ) -> Result<()> {
        #[cfg(windows)]
        if let Some(pid) = child.id() {
            let _ = std::process::Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }

        // `start_kill` is harmless if the child already exited (the common
        // EADDRINUSE path); `wait` still performs the necessary reap.
        let start_kill_error = child.start_kill().err();
        match timeout(Duration::from_secs(5), child.wait()).await {
            Ok(Ok(status)) => {
                Self::write_process_log(
                    process_log,
                    "lifecycle",
                    &format!("reaped failed startup status={status:?}"),
                );
                debug!("Reaped failed proxy startup with status: {:?}", status);
                Ok(())
            }
            Ok(Err(error)) => {
                Self::write_process_log(
                    process_log,
                    "error",
                    &format!("failed to reap after startup error: {error}"),
                );
                warn!("Failed to reap proxy after startup error: {}", error);
                Err(error).context("Failed to reap proxy after startup error")
            }
            Err(_) => {
                Self::write_process_log(
                    process_log,
                    "error",
                    "timed out reaping proxy after startup error",
                );
                warn!("Timed out reaping proxy after startup error");
                match start_kill_error {
                    Some(error) => Err(error)
                        .context("Failed to kill and timed out reaping proxy after startup error"),
                    None => anyhow::bail!("Timed out reaping proxy after startup error"),
                }
            }
        }
    }

    fn startup_failure(
        mut primary: anyhow::Error,
        cleanup_result: Result<()>,
        drain_result: Result<()>,
        process_log: &Option<Arc<ProcessLog>>,
    ) -> anyhow::Error {
        if let Err(error) = cleanup_result {
            primary = primary.context(format!("Proxy startup cleanup also failed: {error:#}"));
        }
        if let Err(error) = drain_result {
            primary = primary.context(format!("Proxy output drain also failed: {error:#}"));
        }
        if let Some(process_log) = process_log {
            if let Err(error) = process_log.check() {
                primary =
                    primary.context(format!("Proxy diagnostic logging also failed: {error:#}"));
            }
        }
        primary
    }

    fn write_process_log(process_log: &Option<Arc<ProcessLog>>, stream: &str, message: &str) {
        if let Some(process_log) = process_log {
            process_log.write(stream, message);
        }
    }

    /// Get the process ID of the proxy
    pub fn pid(&self) -> u32 {
        // PID is cached at spawn time and stored outside the Mutex
        // This allows access from LocalSet contexts without block_in_place
        self.pid.unwrap_or(0)
    }

    /// Get the port the proxy is listening on
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Get the path to the scenario file
    pub fn scenario_file(&self) -> &PathBuf {
        &self.scenario_file
    }

    /// Get the path to the LLM-proxy notification socket, if the proxy was
    /// launched with `--notification-socket` (proxy -> AHR tool-event bridge,
    /// Agent-Test-Matrix-Completion M4).
    pub fn notification_socket_path(&self) -> Option<&Path> {
        self.notification_socket_path.as_deref()
    }

    /// Return the persistent process log configured for this proxy.
    pub fn process_log_path(&self) -> Option<&Path> {
        self.process_log_path.as_deref()
    }

    /// Return the value following an option in the exact spawned command.
    pub fn command_option_value(&self, option: &str) -> Option<&OsStr> {
        self.command_arguments.windows(2).find_map(|arguments| {
            (arguments[0] == OsStr::new(option)).then(|| arguments[1].as_os_str())
        })
    }

    /// Wait for the proxy to be ready (health check)
    ///
    /// This method performs HTTP health checks against the proxy's health endpoint
    /// until it responds successfully or the maximum retry count is reached.
    pub async fn wait_ready(&self) -> Result<()> {
        let mut inner = self.inner.lock().await;

        // Check if already ready
        if inner.ready {
            debug!("Proxy already marked as ready");
            return Ok(());
        }

        // Perform health checks
        info!("Performing health checks for proxy on port {}", self.port);

        for attempt in 1..=HEALTH_CHECK_MAX_RETRIES {
            debug!(
                "Health check attempt {}/{}",
                attempt, HEALTH_CHECK_MAX_RETRIES
            );

            // Check if process is still running. Treat inability to inspect the
            // owned child as a startup failure rather than falling through to a
            // health probe that any listener on the port could satisfy.
            let Some(child) = inner.child.as_mut() else {
                anyhow::bail!("Proxy process handle missing before health check");
            };
            match child.try_wait() {
                Ok(Some(status)) => {
                    anyhow::bail!("Proxy process exited prematurely with status: {:?}", status);
                }
                Ok(None) => {}
                Err(error) => {
                    return Err(error)
                        .context("Failed to verify proxy process before health check");
                }
            }

            // Try to connect to the health endpoint.
            // Use 127.0.0.1 instead of localhost to avoid DNS resolution delays
            // on macOS where localhost may resolve to IPv6 first.
            let health_url = format!("http://127.0.0.1:{}/health", self.port);
            let health_check = timeout(HEALTH_CHECK_TIMEOUT, async {
                // Use a minimal reqwest client configured for HTTP-only health checks.
                // This avoids the slow TLS certificate loading that happens with
                // reqwest::Client::new() on macOS.
                let client = reqwest::Client::builder()
                    .no_proxy()
                    .timeout(Duration::from_secs(2))
                    .build()
                    .expect("Failed to build HTTP client");
                client.get(&health_url).send().await
            });

            match health_check.await {
                Ok(Ok(response)) if response.status().is_success() => {
                    // The child proved ownership by announcing its post-bind
                    // port during spawn. Check it again after the asynchronous
                    // request so an exit racing the health response is not
                    // recorded as successful readiness.
                    if let Some(ref mut child) = inner.child {
                        match child.try_wait() {
                            Ok(Some(status)) => {
                                anyhow::bail!(
                                    "Proxy process exited during health check with status: {:?}",
                                    status
                                );
                            }
                            Ok(None) => {}
                            Err(error) => {
                                return Err(error)
                                    .context("Failed to verify proxy process after health check");
                            }
                        }
                    } else {
                        anyhow::bail!("Proxy process handle missing after health check");
                    }
                    info!("Proxy health check passed on attempt {}", attempt);
                    inner.ready = true;
                    return Ok(());
                }
                Ok(Ok(response)) => {
                    debug!(
                        "Health check returned non-success status: {}",
                        response.status()
                    );
                }
                Ok(Err(e)) => {
                    debug!("Health check request failed: {}", e);
                }
                Err(_) => {
                    debug!("Health check timed out");
                }
            }

            // Wait before retrying
            if attempt < HEALTH_CHECK_MAX_RETRIES {
                sleep(HEALTH_CHECK_RETRY_INTERVAL).await;
            }
        }

        anyhow::bail!(
            "Proxy health check failed after {} attempts",
            HEALTH_CHECK_MAX_RETRIES
        )
    }

    /// Check if the proxy process is still running
    pub async fn is_running(&self) -> bool {
        let mut inner = self.inner.lock().await;
        if let Some(ref mut child) = inner.child {
            child.try_wait().ok().and_then(|status| status).is_none()
        } else {
            false
        }
    }

    /// Kill the proxy process
    ///
    /// This method sends a SIGTERM (or equivalent on Windows) to the process
    /// and waits for it to exit.
    pub async fn kill(&self) -> Result<()> {
        let mut inner = self.inner.lock().await;

        let child_result = if let Some(mut child) = inner.child.take() {
            let pid = child.id();
            debug!("Killing proxy process PID: {:?}", pid);

            // Try graceful shutdown first
            #[cfg(unix)]
            {
                if let Some(pid) = pid {
                    use nix::sys::signal::{Signal, kill};
                    use nix::unistd::Pid;
                    let _ = kill(Pid::from_raw(pid as i32), Signal::SIGTERM);
                }
            }

            // On Windows, terminate the whole process tree — the proxy can
            // spawn helper children (e.g. command-trace / TLS-MITM helpers)
            // that `child.kill()` (TerminateProcess on the direct child)
            // would leave orphaned, holding inherited pipe handles open and
            // stalling test-process exit. `taskkill /T /F` walks the tree.
            #[cfg(windows)]
            {
                if let Some(pid) = pid {
                    let _ = std::process::Command::new("taskkill")
                        .args(["/PID", &pid.to_string(), "/T", "/F"])
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status();
                }
            }

            // Wait for process to exit (with timeout)
            let wait_result = timeout(Duration::from_secs(5), child.wait()).await;

            let result = match wait_result {
                Ok(Ok(status)) => {
                    Self::write_process_log(
                        &self.process_log,
                        "lifecycle",
                        &format!("exited status={status:?}"),
                    );
                    debug!("Proxy process exited with status: {:?}", status);
                    Ok(())
                }
                Ok(Err(e)) => {
                    warn!("Error waiting for proxy process: {}", e);
                    Err(e.into())
                }
                Err(_) => {
                    warn!("Timeout waiting for proxy to exit, sending SIGKILL");
                    match child.kill().await {
                        Err(error) => Err(error).context("Failed to kill proxy after timeout"),
                        Ok(()) => match timeout(Duration::from_secs(5), child.wait()).await {
                            Ok(Ok(_)) => Ok(()),
                            Ok(Err(error)) => {
                                Err(error).context("Failed to reap proxy after SIGKILL")
                            }
                            Err(error) => Err(anyhow::Error::new(error)
                                .context("Timed out reaping proxy after SIGKILL")),
                        },
                    }
                }
            };
            result
        } else {
            debug!("Proxy process already killed");
            Ok(())
        };

        let drain_result =
            Self::finish_drain_tasks(&mut inner.drain_tasks, &self.process_log).await;
        let mut cleanup_result = match (child_result, drain_result) {
            (Err(child_error), Err(drain_error)) => Err(child_error.context(format!(
                "Proxy output drain also failed during cleanup: {drain_error:#}"
            ))),
            (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
            (Ok(()), Ok(())) => Ok(()),
        };
        if let Some(process_log) = self.process_log.as_ref() {
            if let Err(log_error) = process_log.check() {
                cleanup_result = match cleanup_result {
                    Ok(()) => Err(log_error),
                    Err(error) => Err(error.context(format!(
                        "Proxy diagnostic logging also failed during cleanup: {log_error:#}"
                    ))),
                };
            }
        }
        cleanup_result
    }

    /// Get the base URL for the proxy.
    ///
    /// Uses 127.0.0.1 instead of localhost to avoid DNS resolution delays
    /// on macOS where localhost may resolve to IPv6 first.
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Get the health check URL for the proxy
    pub fn health_url(&self) -> String {
        format!("{}/health", self.base_url())
    }
}

// Implement Drop to ensure cleanup
impl Drop for ProxyHandleInner {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            warn!("ProxyHandle dropped without explicit cleanup, killing process");
            // Kill the whole process tree on Windows — see the rationale in
            // `kill()`. Prevents proxy helper children from orphaning.
            #[cfg(windows)]
            if let Some(pid) = child.id() {
                let _ = std::process::Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
            let _ = child.start_kill();
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                    Err(_) => break,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies URL format types compile correctly for proxy handle.
    #[test]
    fn test_proxy_handle_construction() {
        // We can't easily test actual process spawning in unit tests,
        // but we can test the structure
        let port = 18081;

        // Just verify the types compile
        let _base_url_format = format!("http://localhost:{}", port);
        let _health_url_format = format!("http://localhost:{}/health", port);
    }

    /// Tests health check URL appends /health to base URL correctly.
    /// Uses 127.0.0.1 to match the actual implementation which avoids DNS delays.
    #[test]
    fn test_health_check_url_generation() {
        // Test URL generation logic (uses 127.0.0.1 to avoid DNS resolution delays)
        let port = 18081;
        let base_url = format!("http://127.0.0.1:{}", port);
        let health_url = format!("{}/health", base_url);

        assert_eq!(base_url, "http://127.0.0.1:18081");
        assert_eq!(health_url, "http://127.0.0.1:18081/health");
    }

    /// Tests that port announcement prefix is correctly formatted.
    #[test]
    fn test_port_announcement_prefix() {
        let line = format!("{}12345", PORT_ANNOUNCEMENT_PREFIX);
        assert_eq!(line, "[llm-api-proxy] Server listening on port 12345");

        // Verify we can parse it back
        let port_str = line.strip_prefix(PORT_ANNOUNCEMENT_PREFIX).unwrap();
        let port: u16 = port_str.parse().unwrap();
        assert_eq!(port, 12345);
    }

    #[test]
    fn diagnostic_log_write_failures_are_reported() {
        let temp = tempfile::tempdir().expect("create diagnostic failure fixture");
        let read_only_path = temp.path().join("read-only.log");
        std::fs::write(&read_only_path, "fixture\n").expect("write read-only fixture");
        let process_log = ProcessLog {
            path: read_only_path.clone(),
            file: StdMutex::new(File::open(&read_only_path).expect("open fixture read-only")),
            first_error: StdMutex::new(None),
        };

        process_log.write("stdout", "must fail");
        let error = process_log.check().expect_err("a diagnostic write failure must not be silent");
        let evidence_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/acp-client-runs-scenario/proxy-handle");
        std::fs::create_dir_all(&evidence_dir).expect("create proxy handle test log directory");
        let evidence = evidence_dir.join(format!(
            "proxy-diagnostic-write-failure-{}.log",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(
            &evidence,
            format!("fixture={}\nerror={error:#}\n", read_only_path.display()),
        )
        .expect("write persistent proxy handle test log");
        let size = std::fs::metadata(&evidence).map(|metadata| metadata.len()).unwrap_or(0);
        assert!(
            error.to_string().contains("Proxy diagnostic log failed") && size > 0,
            "diagnostic failure was not retained; log={} ({size} bytes)",
            evidence.display()
        );
    }

    #[test]
    fn diagnostic_log_lock_poisoning_is_reported() {
        let evidence_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/acp-client-runs-scenario/proxy-handle");
        std::fs::create_dir_all(&evidence_dir).expect("create proxy handle test log directory");
        let evidence = evidence_dir.join(format!(
            "proxy-diagnostic-lock-poisoning-{}.log",
            uuid::Uuid::new_v4()
        ));
        let process_log = ProcessLog {
            path: evidence.clone(),
            file: StdMutex::new(File::create(&evidence).expect("create lock-poisoning fixture")),
            first_error: StdMutex::new(None),
        };

        let poison_result = std::panic::catch_unwind(|| {
            let _guard = process_log.file.lock().expect("lock fixture process log");
            panic!("poison diagnostic file lock");
        });
        assert!(poison_result.is_err(), "fixture must poison the file lock");
        process_log.write("stdout", "write after lock poisoning");
        let error = process_log.check().expect_err("a poisoned diagnostic lock must not be silent");
        let content = std::fs::read_to_string(&evidence).expect("read lock-poisoning evidence");
        let size = std::fs::metadata(&evidence).map(|metadata| metadata.len()).unwrap_or(0);

        assert!(
            error.to_string().contains("diagnostic file lock was poisoned"),
            "lock failure lost its cause: {error:#}; log={} ({size} bytes)",
            evidence.display()
        );
        assert!(
            content.contains("write after lock poisoning"),
            "poison recovery failed to preserve subsequent diagnostics; log={} ({size} bytes)",
            evidence.display()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn startup_failure_reaps_child_and_drains_lossy_output() {
        use nix::sys::signal::kill;
        use nix::unistd::Pid;

        let temp = tempfile::tempdir().expect("create failed-startup fixture");
        let pid_file = temp.path().join("proxy.pid");
        let evidence_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/acp-client-runs-scenario/proxy-handle");
        std::fs::create_dir_all(&evidence_dir).expect("create proxy handle evidence directory");
        let process_log = evidence_dir.join(format!(
            "proxy-startup-failure-{}.log",
            uuid::Uuid::new_v4()
        ));

        let mut command = Command::new("bash");
        command
            .arg("-c")
            .arg(
                r#"
set -euo pipefail
printf '%s\n' "$$" >"$1"
printf 'startup stdout\n[llm-api-proxy] Server listening on port invalid\nstdout after malformed announcement\n'
printf '\377invalid stderr\nstderr after malformed announcement\n' >&2
exec sleep 30
"#,
            )
            .arg("proxy-startup-failure-fixture")
            .arg(&pid_file);

        let startup_result = ProxyHandle::spawn_with_log(
            command,
            0,
            PathBuf::from("failed-startup-fixture.yaml"),
            Some(process_log.clone()),
        )
        .await;
        let error = match startup_result {
            Ok(proxy) => {
                proxy.kill().await.expect("clean up unexpectedly started proxy");
                panic!("a malformed child-owned port announcement must fail startup")
            }
            Err(error) => error,
        };
        let pid = std::fs::read_to_string(&pid_file)
            .expect("read failed-startup child PID")
            .trim()
            .parse::<i32>()
            .expect("parse failed-startup child PID");
        let process_is_live = kill(Pid::from_raw(pid), None).is_ok();
        let log_content = std::fs::read_to_string(&process_log)
            .expect("read persistent failed-startup process log");
        let size = std::fs::metadata(&process_log).map(|metadata| metadata.len()).unwrap_or(0);

        assert!(
            !process_is_live,
            "failed-startup child PID {pid} was not killed and reaped; log={} ({size} bytes)",
            process_log.display()
        );
        let error_chain = format!("{error:#}");
        assert!(
            error_chain.contains("Failed to parse port"),
            "startup error lost the malformed announcement cause: {error:#}; log={} ({size} bytes)",
            process_log.display()
        );
        for expected in [
            "[command]",
            "[stdout] startup stdout",
            "[stderr] �invalid stderr",
            "[stdout] [llm-api-proxy] Server listening on port invalid",
            "[stdout] stdout after malformed announcement",
            "[stderr] stderr after malformed announcement",
            "[lifecycle] reaped failed startup",
        ] {
            assert!(
                log_content.contains(expected),
                "failed-startup process log omitted {expected:?}; log={} ({size} bytes)",
                process_log.display()
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn port_discovery_timeout_reaps_child_and_finishes_output_drains() {
        use nix::sys::signal::kill;
        use nix::unistd::Pid;

        let temp = tempfile::tempdir().expect("create port-timeout fixture");
        let pid_file = temp.path().join("proxy.pid");
        let evidence_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/acp-client-runs-scenario/proxy-handle");
        std::fs::create_dir_all(&evidence_dir).expect("create proxy handle evidence directory");
        let process_log =
            evidence_dir.join(format!("proxy-port-timeout-{}.log", uuid::Uuid::new_v4()));

        let mut command = Command::new("bash");
        command
            .arg("-c")
            .arg(
                r#"
set -euo pipefail
printf '%s\n' "$$" >"$1"
printf 'stdout before timeout\n'
printf 'stderr before timeout\n' >&2
exec sleep 30
"#,
            )
            .arg("proxy-port-timeout-fixture")
            .arg(&pid_file);

        let startup_result = ProxyHandle::spawn_with_log_timeout(
            command,
            0,
            PathBuf::from("port-timeout-fixture.yaml"),
            Some(process_log.clone()),
            Duration::from_millis(100),
        )
        .await;
        let error = match startup_result {
            Ok(proxy) => {
                proxy.kill().await.expect("clean up unexpectedly started proxy");
                panic!("a child without a port announcement must time out")
            }
            Err(error) => error,
        };
        let pid = std::fs::read_to_string(&pid_file)
            .expect("read timed-out child PID")
            .trim()
            .parse::<i32>()
            .expect("parse timed-out child PID");
        let process_is_live = kill(Pid::from_raw(pid), None).is_ok();
        let log_content =
            std::fs::read_to_string(&process_log).expect("read persistent timeout process log");
        let size = std::fs::metadata(&process_log).map(|metadata| metadata.len()).unwrap_or(0);

        assert!(
            !process_is_live,
            "timed-out child PID {pid} was not killed and reaped; log={} ({size} bytes)",
            process_log.display()
        );
        assert!(
            format!("{error:#}").contains("Timeout waiting for proxy port announcement"),
            "startup error lost its timeout cause: {error:#}; log={} ({size} bytes)",
            process_log.display()
        );
        for expected in [
            "[stdout] stdout before timeout",
            "[stderr] stderr before timeout",
            "[lifecycle] reaped failed startup",
        ] {
            assert!(
                log_content.contains(expected),
                "timeout process log omitted {expected:?}; log={} ({size} bytes)",
                process_log.display()
            );
        }
    }
}
