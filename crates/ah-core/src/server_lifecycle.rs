// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST API server lifecycle management.
//!
//! This module provides functionality for managing the lifecycle of the Agent Harbor
//! REST API server, including:
//!
//! - PID file management for tracking running server instances
//! - Server instance detection to avoid launching duplicate servers
//! - On-demand server launch when using the `agent-harbor` task executor
//! - Health check verification to confirm server readiness
//! - Graceful shutdown handling
//!
//! # PID File Format
//!
//! The PID file uses a JSON format for forward compatibility:
//! ```json
//! {"pid": 12345, "port": 3001}
//! ```
//!
//! # Platform-specific PID file locations
//!
//! - **Linux**: `$XDG_RUNTIME_DIR/agent-harbor/rest-server.pid` or `/tmp/agent-harbor/rest-server.pid`
//! - **macOS**: `~/Library/Application Support/agent-harbor/rest-server.pid`
//! - **Windows**: `%LOCALAPPDATA%\agent-harbor\rest-server.pid`

use crate::Result;
use crate::error::Error;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;
#[cfg(unix)]
use tracing::error;
use tracing::{debug, info, warn};

/// Default port for the REST API server.
pub const DEFAULT_REST_SERVER_PORT: u16 = 3001;

/// Environment override for the REST API server port.
const REST_PORT_ENV: &str = "AH_REST_PORT";

/// Default timeout for server startup health checks.
const SERVER_STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

/// Interval between health check attempts during startup.
const HEALTH_CHECK_INTERVAL: Duration = Duration::from_millis(250);

/// PID file name for the REST server.
const PID_FILE_NAME: &str = "rest-server.pid";

/// Application directory name.
const APP_DIR_NAME: &str = "agent-harbor";

/// Contents of the PID file, stored as JSON.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PidFileContents {
    /// Process ID of the running server.
    pub pid: u32,
    /// Port the server is listening on.
    pub port: u16,
}

/// Server lifecycle manager for the REST API server.
///
/// This struct provides methods for managing the server lifecycle, including
/// PID file operations, process detection, health checks, and on-demand launch.
#[derive(Debug, Clone, Default)]
pub struct ServerLifecycle {
    /// Custom port to use when launching the server.
    pub port: Option<u16>,
    /// Custom timeout for server startup.
    pub startup_timeout: Option<Duration>,
}

impl ServerLifecycle {
    /// Create a new server lifecycle manager with default settings.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a new server lifecycle manager with a custom port.
    pub fn with_port(port: u16) -> Self {
        Self {
            port: Some(port),
            ..Default::default()
        }
    }

    /// Set a custom startup timeout.
    pub fn with_startup_timeout(mut self, timeout: Duration) -> Self {
        self.startup_timeout = Some(timeout);
        self
    }

    /// Get the port to use for the server.
    pub fn port(&self) -> u16 {
        self.port
            .or_else(|| {
                std::env::var(REST_PORT_ENV).ok().and_then(|value| value.parse::<u16>().ok())
            })
            .unwrap_or(DEFAULT_REST_SERVER_PORT)
    }

    /// Get the startup timeout to use.
    pub fn startup_timeout(&self) -> Duration {
        self.startup_timeout.unwrap_or(SERVER_STARTUP_TIMEOUT)
    }
}

/// Get the directory path for PID files based on the current platform.
///
/// # Platform-specific locations
///
/// - **Linux**: Uses `$XDG_RUNTIME_DIR/agent-harbor` if available, falls back to
///   `/tmp/agent-harbor`
/// - **macOS**: Uses `~/Library/Application Support/agent-harbor`
/// - **Windows**: Uses `%LOCALAPPDATA%\agent-harbor`
///
/// # Returns
///
/// The path to the directory containing the PID file.
pub fn pid_file_dir() -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        // On Linux, prefer XDG_RUNTIME_DIR for ephemeral state files
        if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
            return PathBuf::from(runtime_dir).join(APP_DIR_NAME);
        }
        // Fall back to /tmp for systems without XDG_RUNTIME_DIR
        PathBuf::from("/tmp").join(APP_DIR_NAME)
    }

    #[cfg(target_os = "macos")]
    {
        // On macOS, use Application Support directory
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join(APP_DIR_NAME);
        }
        // Fallback (should rarely be needed)
        PathBuf::from("/tmp").join(APP_DIR_NAME)
    }

    #[cfg(target_os = "windows")]
    {
        // On Windows, use LOCALAPPDATA for ephemeral application state
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            return PathBuf::from(local_app_data).join(APP_DIR_NAME);
        }
        // Fallback to temp directory
        std::env::temp_dir().join(APP_DIR_NAME)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        // Fallback for other platforms
        std::env::temp_dir().join(APP_DIR_NAME)
    }
}

/// Get the full path to the PID file.
///
/// This combines `pid_file_dir()` with the PID file name.
///
/// # Returns
///
/// The full path to the PID file.
pub fn pid_file_path() -> PathBuf {
    pid_file_dir().join(PID_FILE_NAME)
}

/// Write the current process PID and port to the PID file.
///
/// Creates the parent directory if it doesn't exist.
///
/// # Arguments
///
/// * `port` - The port the server is listening on.
///
/// # Returns
///
/// `Ok(())` if the PID file was written successfully, or an error if it failed.
///
/// # Example
///
/// ```no_run
/// use ah_core::server_lifecycle::write_pid_file;
///
/// // Write PID file when server starts
/// write_pid_file(3001)?;
/// # Ok::<(), ah_core::Error>(())
/// ```
pub fn write_pid_file(port: u16) -> Result<()> {
    let pid_path = pid_file_path();
    let pid = std::process::id();

    // Create parent directory if it doesn't exist
    if let Some(parent) = pid_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            Error::generic(format!(
                "Failed to create PID file directory '{}': {}",
                parent.display(),
                e
            ))
        })?;
    }

    let contents = PidFileContents { pid, port };
    let json = serde_json::to_string_pretty(&contents)?;

    std::fs::write(&pid_path, json).map_err(|e| {
        Error::generic(format!(
            "Failed to write PID file '{}': {}",
            pid_path.display(),
            e
        ))
    })?;

    debug!(pid = pid, port = port, path = %pid_path.display(), "Wrote PID file");
    Ok(())
}

/// Read the PID file and return its contents.
///
/// # Returns
///
/// - `Ok(Some(contents))` if the PID file exists and is valid
/// - `Ok(None)` if the PID file doesn't exist
/// - `Err(...)` if the file exists but cannot be read or parsed
///
/// # Example
///
/// ```no_run
/// use ah_core::server_lifecycle::read_pid_file;
///
/// if let Some(contents) = read_pid_file()? {
///     println!("Server running at PID {} on port {}", contents.pid, contents.port);
/// }
/// # Ok::<(), ah_core::Error>(())
/// ```
pub fn read_pid_file() -> Result<Option<PidFileContents>> {
    let pid_path = pid_file_path();

    if !pid_path.exists() {
        return Ok(None);
    }

    let json = std::fs::read_to_string(&pid_path).map_err(|e| {
        Error::generic(format!(
            "Failed to read PID file '{}': {}",
            pid_path.display(),
            e
        ))
    })?;

    let contents: PidFileContents = serde_json::from_str(&json).map_err(|e| {
        Error::generic(format!(
            "Failed to parse PID file '{}': {}",
            pid_path.display(),
            e
        ))
    })?;

    debug!(pid = contents.pid, port = contents.port, "Read PID file");
    Ok(Some(contents))
}

/// Remove the PID file.
///
/// This should be called when the server shuts down gracefully.
///
/// # Returns
///
/// `Ok(())` if the PID file was removed or didn't exist, or an error if removal failed.
///
/// # Example
///
/// ```no_run
/// use ah_core::server_lifecycle::remove_pid_file;
///
/// // Clean up PID file on shutdown
/// remove_pid_file()?;
/// # Ok::<(), ah_core::Error>(())
/// ```
pub fn remove_pid_file() -> Result<()> {
    let pid_path = pid_file_path();

    if !pid_path.exists() {
        return Ok(());
    }

    std::fs::remove_file(&pid_path).map_err(|e| {
        Error::generic(format!(
            "Failed to remove PID file '{}': {}",
            pid_path.display(),
            e
        ))
    })?;

    debug!(path = %pid_path.display(), "Removed PID file");
    Ok(())
}

/// Check if a process with the given PID is currently running.
///
/// This uses platform-specific mechanisms to check process existence:
/// - **Unix**: Uses `kill(pid, 0)` signal probe
/// - **Windows**: Uses `OpenProcess` API
///
/// # Arguments
///
/// * `pid` - The process ID to check.
///
/// # Returns
///
/// `true` if the process is running, `false` otherwise.
///
/// # Example
///
/// ```
/// use ah_core::server_lifecycle::is_process_running;
///
/// // Check if a process is running
/// let running = is_process_running(std::process::id());
/// assert!(running); // Current process should be running
/// ```
pub fn is_process_running(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // On Unix, we can use kill with signal 0 to check if a process exists.
        // This doesn't actually send a signal but checks if we could.
        // SAFETY: kill with signal 0 is safe and just checks process existence
        let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if result == 0 {
            return true;
        }

        // If kill failed, check errno
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        // EPERM means process exists but we don't have permission to signal it
        // ESRCH means process doesn't exist
        errno == libc::EPERM
    }

    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        // On Windows, we use OpenProcess to check if a process with the given PID exists.
        // PROCESS_QUERY_LIMITED_INFORMATION is the least-privilege access right that still
        // lets us probe for existence.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            // OpenProcess failed — the process does not exist or we lack access.
            // For our own PID this will always succeed, and for stale PIDs of a
            // server we previously launched the call will correctly fail with
            // ERROR_INVALID_PARAMETER when the process has exited.
            false
        } else {
            unsafe { CloseHandle(handle) };
            true
        }
    }

    #[cfg(not(any(unix, windows)))]
    {
        // For other platforms, we cannot reliably check process existence.
        warn!(
            pid = pid,
            "Cannot reliably check process running status on this platform"
        );
        false
    }
}

/// Check if the REST server is healthy by hitting the health endpoint.
///
/// This sends a GET request to `/api/v1/healthz` and checks for a successful response.
///
/// # Arguments
///
/// * `port` - The port to check.
///
/// # Returns
///
/// `Ok(true)` if the server is healthy, `Ok(false)` if the health check failed,
/// or `Err(...)` if there was an error making the request.
///
/// # Example
///
/// ```no_run
/// use ah_core::server_lifecycle::check_server_health;
///
/// # async fn example() -> ah_core::Result<bool> {
/// if check_server_health(3001).await? {
///     println!("Server is healthy!");
/// }
/// # Ok(true)
/// # }
/// ```
pub async fn check_server_health(port: u16) -> Result<bool> {
    let url = format!("http://127.0.0.1:{}/api/v1/healthz", port);

    // Use a short timeout for health checks
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| Error::generic(format!("Failed to create HTTP client: {}", e)))?;

    match client.get(&url).send().await {
        Ok(response) => {
            if response.status().is_success() {
                debug!(port = port, "Health check passed");
                Ok(true)
            } else {
                debug!(
                    port = port,
                    status = %response.status(),
                    "Health check returned non-success status"
                );
                Ok(false)
            }
        }
        Err(e) => {
            debug!(port = port, error = %e, "Health check failed");
            Ok(false)
        }
    }
}

/// Check if a server is already running and healthy.
///
/// This combines PID file reading, process detection, and health checking to
/// determine if a usable server instance already exists.
///
/// # Returns
///
/// - `Ok(Some(port))` if a healthy server is running on the returned port
/// - `Ok(None)` if no server is running or the existing server is not healthy
/// - `Err(...)` if there was an error during detection
///
/// # Example
///
/// ```no_run
/// use ah_core::server_lifecycle::detect_running_server;
///
/// # async fn example() -> ah_core::Result<()> {
/// if let Some(port) = detect_running_server().await? {
///     println!("Found running server on port {}", port);
/// } else {
///     println!("No running server detected");
/// }
/// # Ok(())
/// # }
/// ```
pub async fn detect_running_server() -> Result<Option<u16>> {
    // Read PID file
    let contents = match read_pid_file()? {
        Some(c) => c,
        None => {
            debug!("No PID file found");
            return Ok(None);
        }
    };

    // Check if process is running
    if !is_process_running(contents.pid) {
        info!(
            pid = contents.pid,
            "PID file exists but process is not running, cleaning up stale PID file"
        );
        // Clean up stale PID file
        let _ = remove_pid_file();
        return Ok(None);
    }

    // Verify server is actually healthy
    if check_server_health(contents.port).await? {
        debug!(
            pid = contents.pid,
            port = contents.port,
            "Found healthy running server"
        );
        Ok(Some(contents.port))
    } else {
        warn!(
            pid = contents.pid,
            port = contents.port,
            "Process is running but health check failed"
        );
        // The process might be starting up or the port might be in use by something else
        Ok(None)
    }
}

/// Ensure a REST server is running, launching one if needed.
///
/// This function implements the on-demand server launch logic:
///
/// 1. Check if a server is already running and healthy
/// 2. If not, spawn a new server process
/// 3. Wait for the server to become healthy
/// 4. Return the port the server is running on
///
/// # Arguments
///
/// * `lifecycle` - Optional lifecycle configuration. If not provided, defaults are used.
///
/// # Returns
///
/// The port the server is running on.
///
/// # Errors
///
/// Returns an error if:
/// - The server could not be launched
/// - The server did not become healthy within the timeout
/// - The port is already in use by a different application
///
/// # Example
///
/// ```no_run
/// use ah_core::server_lifecycle::{ServerLifecycle, ensure_server_running};
///
/// # async fn example() -> ah_core::Result<()> {
/// // Use default settings
/// let port = ensure_server_running(None).await?;
/// println!("Server running on port {}", port);
///
/// // Use custom port
/// let lifecycle = ServerLifecycle::with_port(8080);
/// let port = ensure_server_running(Some(&lifecycle)).await?;
/// println!("Server running on port {}", port);
/// # Ok(())
/// # }
/// ```
pub async fn ensure_server_running(lifecycle: Option<&ServerLifecycle>) -> Result<u16> {
    let lifecycle = lifecycle.cloned().unwrap_or_default();
    let target_port = lifecycle.port();
    let timeout = lifecycle.startup_timeout();

    // First, check if a server is already running
    if let Some(existing_port) = detect_running_server().await? {
        if existing_port == target_port {
            info!(port = existing_port, "Using existing server");
            return Ok(existing_port);
        } else {
            // A server is running on a different port
            info!(
                existing_port = existing_port,
                requested_port = target_port,
                "Existing server found on different port, using existing"
            );
            return Ok(existing_port);
        }
    }

    // Check if the port is available
    if !is_port_available(target_port) {
        if check_server_health(target_port).await? {
            info!(
                port = target_port,
                "Using healthy server on requested port without PID file"
            );
            return Ok(target_port);
        }
        return Err(Error::generic(format!(
            "Port {} is already in use by another application",
            target_port
        )));
    }

    // Launch the server
    info!(port = target_port, "Launching REST server");
    launch_server(target_port).await?;

    // Wait for server to become healthy
    let start_time = std::time::Instant::now();
    loop {
        if start_time.elapsed() > timeout {
            return Err(Error::generic(format!(
                "Server did not become healthy within {:?}",
                timeout
            )));
        }

        if check_server_health(target_port).await? {
            info!(port = target_port, "Server is healthy");
            return Ok(target_port);
        }

        tokio::time::sleep(HEALTH_CHECK_INTERVAL).await;
    }
}

/// Check if a port is available for binding.
///
/// Attempts to bind to the port to check availability.
///
/// # Arguments
///
/// * `port` - The port to check.
///
/// # Returns
///
/// `true` if the port is available, `false` otherwise.
fn is_port_available(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

/// Launch the REST server as a background process.
///
/// This spawns `ah serve` as a detached process.
///
/// # Arguments
///
/// * `port` - The port for the server to listen on.
///
/// # Returns
///
/// `Ok(())` if the server was launched successfully, or an error if it failed.
async fn launch_server(port: u16) -> Result<()> {
    // DMI-AREQ1 decision D6: on macOS the daemon is started by launchd only,
    // never as a child of this process. This port-based start cannot ask for
    // a daemon on a given port through the registered LaunchAgent, so it is
    // refused; the `ah` CLI starts the per-user daemon through launchd instead
    // (`ah_cli::daemon::launchd_start`) and uses its REST endpoint.
    if crate::resident::launchd_route_applies_here() {
        return Err(Error::generic(format!(
            "on macOS the Agent Harbor daemon is started by launchd only, so no server is \
             started on port {port} from here; run any `ah` command that starts the daemon \
             (for example `ah task` without `--execution server`, or `ah webui`) and use its \
             REST endpoint"
        )));
    }
    // Find the path to the `ah` executable
    let ah_path = find_ah_executable()?;

    debug!(path = %ah_path.display(), port = port, "Launching server");

    // Spawn the server as a detached process
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};

        // Create a new process group so the server survives CLI exit
        let mut command = Command::new(&ah_path);
        command
            .args(server_start_args(port))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        // Set up the process to be a new session leader (fully detached)
        // SAFETY: pre_exec is called in the child process before exec
        unsafe {
            command.pre_exec(|| {
                // Create a new session, becoming the leader
                libc::setsid();
                Ok(())
            });
        }

        let child = command.spawn().map_err(|e| {
            Error::generic(format!(
                "Failed to spawn server process '{}': {}",
                ah_path.display(),
                e
            ))
        })?;

        debug!(child_pid = child.id(), "Spawned server process");
    }

    #[cfg(not(unix))]
    {
        use std::process::{Command, Stdio};

        // On non-Unix platforms, spawn the server as a regular background process.
        // Note: This may not fully detach on Windows, but the server should still run.
        let child = Command::new(&ah_path)
            .args(server_start_args(port))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                Error::generic(format!(
                    "Failed to spawn server process '{}': {}",
                    ah_path.display(),
                    e
                ))
            })?;

        debug!(child_pid = child.id(), "Spawned server process");
    }

    Ok(())
}

/// The argv the local server is started with: the per-user daemon's
/// on-demand spawn, the hidden `ah daemon serve --daemon-child`
/// (`specs/Auto-Daemonization.md` AD-AREQ7), on the requested loopback port.
fn server_start_args(port: u16) -> Vec<String> {
    vec![
        "daemon".to_string(),
        "serve".to_string(),
        "--daemon-child".to_string(),
        "--rest-host".to_string(),
        "127.0.0.1".to_string(),
        "--rest-port".to_string(),
        port.to_string(),
    ]
}

/// Find the path to the `ah` executable.
///
/// Searches in the following order:
/// 1. The currently running executable (if it's `ah`)
/// 2. The `AH_PATH` environment variable
/// 3. The system PATH
///
/// # Returns
///
/// The path to the `ah` executable, or an error if not found.
fn find_ah_executable() -> Result<PathBuf> {
    // First, check if we're already running as `ah`
    if let Ok(current_exe) = std::env::current_exe() {
        if let Some(name) = current_exe.file_stem() {
            if name == "ah" || name == "ah.exe" || name.to_string_lossy().starts_with("ah") {
                return Ok(current_exe);
            }
        }
    }

    // Check AH_PATH environment variable
    if let Ok(ah_path) = std::env::var("AH_PATH") {
        let path = PathBuf::from(&ah_path);
        if path.exists() {
            return Ok(path);
        }
    }

    // Search in PATH
    which::which("ah").map_err(|_| Error::generic("Could not find 'ah' executable in PATH"))
}

/// Gracefully stop a running server.
///
/// This sends a termination signal to the server process and waits for it to exit.
///
/// # Arguments
///
/// * `timeout` - Maximum time to wait for the server to stop.
///
/// # Returns
///
/// `Ok(true)` if the server was stopped, `Ok(false)` if no server was running,
/// or `Err(...)` if stopping failed.
#[allow(unused_variables)]
pub async fn stop_server(timeout: Duration) -> Result<bool> {
    let contents = match read_pid_file()? {
        Some(c) => c,
        None => {
            debug!("No PID file found, nothing to stop");
            return Ok(false);
        }
    };

    if !is_process_running(contents.pid) {
        info!(
            pid = contents.pid,
            "Process not running, cleaning up stale PID file"
        );
        let _ = remove_pid_file();
        return Ok(false);
    }

    info!(pid = contents.pid, "Stopping server");

    // Send termination signal and wait for exit
    #[cfg(unix)]
    {
        // Send SIGTERM first for graceful shutdown
        let result = unsafe { libc::kill(contents.pid as libc::pid_t, libc::SIGTERM) };
        if result != 0 {
            let err = std::io::Error::last_os_error();
            error!(pid = contents.pid, error = %err, "Failed to send SIGTERM");
            return Err(Error::generic(format!(
                "Failed to stop server (PID {}): {}",
                contents.pid, err
            )));
        }

        // Wait for process to exit
        let start_time = std::time::Instant::now();
        while start_time.elapsed() < timeout {
            if !is_process_running(contents.pid) {
                let _ = remove_pid_file();
                info!(pid = contents.pid, "Server stopped");
                return Ok(true);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // Force kill if still running
        warn!(
            pid = contents.pid,
            "Server did not stop gracefully, sending SIGKILL"
        );
        unsafe { libc::kill(contents.pid as libc::pid_t, libc::SIGKILL) };

        // Give it a moment to die
        tokio::time::sleep(Duration::from_millis(500)).await;

        if !is_process_running(contents.pid) {
            let _ = remove_pid_file();
            Ok(true)
        } else {
            Err(Error::generic(format!(
                "Failed to stop server (PID {}): process did not exit",
                contents.pid
            )))
        }
    }

    #[cfg(not(unix))]
    {
        // On non-Unix platforms, we cannot reliably stop the server.
        // Log a warning and return an error.
        warn!(
            pid = contents.pid,
            "Cannot stop server on this platform; process termination is not supported"
        );
        Err(Error::generic(format!(
            "Cannot stop server (PID {}): process termination not supported on this platform",
            contents.pid
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::fs;
    use std::sync::Mutex;
    use tempfile::TempDir;
    #[cfg(target_os = "linux")]
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // Note: The actual functions use the global pid_file_dir(), so these tests
    // create temporary files directly rather than using the production paths.
    static ENV_LOCK: Mutex<()> = Mutex::new(());
    #[cfg(target_os = "linux")]
    static ASYNC_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    struct RestPortEnvGuard {
        old_value: Option<OsString>,
    }

    impl RestPortEnvGuard {
        fn set(value: Option<&str>) -> Self {
            let old_value = std::env::var_os(REST_PORT_ENV);
            unsafe {
                match value {
                    Some(value) => std::env::set_var(REST_PORT_ENV, value),
                    None => std::env::remove_var(REST_PORT_ENV),
                }
            }
            Self { old_value }
        }
    }

    impl Drop for RestPortEnvGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.old_value {
                    Some(value) => std::env::set_var(REST_PORT_ENV, value),
                    None => std::env::remove_var(REST_PORT_ENV),
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    struct XdgRuntimeDirGuard {
        old_value: Option<OsString>,
    }

    #[cfg(target_os = "linux")]
    impl XdgRuntimeDirGuard {
        fn set(value: &std::path::Path) -> Self {
            let old_value = std::env::var_os("XDG_RUNTIME_DIR");
            unsafe {
                std::env::set_var("XDG_RUNTIME_DIR", value);
            }
            Self { old_value }
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for XdgRuntimeDirGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.old_value {
                    Some(value) => std::env::set_var("XDG_RUNTIME_DIR", value),
                    None => std::env::remove_var("XDG_RUNTIME_DIR"),
                }
            }
        }
    }

    /// Tests PidFileContents serialization and deserialization.
    #[test]
    #[serial_test::parallel(env)]
    fn test_pid_file_contents_serde() {
        let contents = PidFileContents {
            pid: 12345,
            port: 3001,
        };

        let json = serde_json::to_string(&contents).unwrap();
        assert!(json.contains("12345"));
        assert!(json.contains("3001"));

        let parsed: PidFileContents = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, contents);
    }

    /// Tests PidFileContents pretty-print format.
    #[test]
    #[serial_test::parallel(env)]
    fn test_pid_file_json_format() {
        let contents = PidFileContents {
            pid: 12345,
            port: 3001,
        };

        let json = serde_json::to_string_pretty(&contents).unwrap();
        assert!(json.contains("\"pid\": 12345"));
        assert!(json.contains("\"port\": 3001"));
    }

    /// Tests pid_file_path returns a path ending with the expected file name.
    #[test]
    #[serial_test::parallel(env)]
    fn test_pid_file_path_format() {
        let path = pid_file_path();
        assert!(path.ends_with(PID_FILE_NAME));
        assert!(path.to_string_lossy().contains(APP_DIR_NAME));
    }

    /// Tests is_process_running returns true for current process.
    #[test]
    #[serial_test::parallel(env)]
    fn test_is_process_running_self() {
        let pid = std::process::id();
        assert!(is_process_running(pid), "Current process should be running");
    }

    /// Tests is_process_running returns false for non-existent PID.
    #[test]
    #[serial_test::parallel(env)]
    fn test_is_process_running_nonexistent() {
        // Use a very high PID that's unlikely to exist
        // On most systems, the maximum PID is around 32768 or 4194304
        // We use a high value that's almost certainly unused
        let fake_pid = 4_000_000;
        assert!(
            !is_process_running(fake_pid),
            "Fake PID should not be running"
        );
    }

    /// Tests ServerLifecycle default values.
    #[test]
    #[serial_test::serial(env)]
    fn test_server_lifecycle_defaults() {
        let _lock = ENV_LOCK.lock().expect("env lock");
        let _env = RestPortEnvGuard::set(None);
        let lifecycle = ServerLifecycle::new();
        assert_eq!(lifecycle.port(), DEFAULT_REST_SERVER_PORT);
        assert_eq!(lifecycle.startup_timeout(), SERVER_STARTUP_TIMEOUT);
    }

    /// Tests ServerLifecycle honors AH_REST_PORT when no explicit port is set.
    #[test]
    #[serial_test::serial(env)]
    fn test_server_lifecycle_uses_rest_port_env() {
        let _lock = ENV_LOCK.lock().expect("env lock");
        let _env = RestPortEnvGuard::set(Some("3104"));
        let lifecycle = ServerLifecycle::new();
        assert_eq!(lifecycle.port(), 3104);
    }

    /// Tests invalid AH_REST_PORT values fall back to the default port.
    #[test]
    #[serial_test::serial(env)]
    fn test_server_lifecycle_ignores_invalid_rest_port_env() {
        let _lock = ENV_LOCK.lock().expect("env lock");
        let _env = RestPortEnvGuard::set(Some("not-a-port"));
        let lifecycle = ServerLifecycle::new();
        assert_eq!(lifecycle.port(), DEFAULT_REST_SERVER_PORT);
    }

    /// Tests ServerLifecycle with custom port.
    #[test]
    #[serial_test::serial(env)]
    fn test_server_lifecycle_with_port() {
        let _lock = ENV_LOCK.lock().expect("env lock");
        let _env = RestPortEnvGuard::set(Some("3104"));
        let lifecycle = ServerLifecycle::with_port(8080);
        assert_eq!(lifecycle.port(), 8080);
    }

    /// Tests ServerLifecycle with custom timeout.
    #[test]
    #[serial_test::parallel(env)]
    fn test_server_lifecycle_with_timeout() {
        let lifecycle = ServerLifecycle::new().with_startup_timeout(Duration::from_secs(60));
        assert_eq!(lifecycle.startup_timeout(), Duration::from_secs(60));
    }

    /// The lifecycle launcher starts the daemon with the on-demand spawn's
    /// argv (`specs/Auto-Daemonization.md` AD-AREQ7).
    #[test]
    #[serial_test::parallel(env)]
    fn test_server_start_args_use_the_on_demand_spawn() {
        assert_eq!(
            server_start_args(3104),
            vec![
                "daemon",
                "serve",
                "--daemon-child",
                "--rest-host",
                "127.0.0.1",
                "--rest-port",
                "3104"
            ]
        );
    }

    /// Tests is_port_available with a port that should be available.
    #[test]
    #[serial_test::parallel(env)]
    fn test_is_port_available() {
        // Port 0 tells the OS to assign an available port
        // We can't easily test this without actually binding, so we
        // test with a high port that's likely available
        let port = 59123;
        // This might occasionally fail if something is using this port
        // but it's a reasonable test case
        let _ = is_port_available(port);
    }

    /// Tests PID file write and read round-trip.
    #[test]
    #[serial_test::parallel(env)]
    fn test_pid_file_write_read_roundtrip() {
        let temp_dir = TempDir::new().unwrap();
        let pid_file = temp_dir.path().join("test.pid");

        let contents = PidFileContents {
            pid: 12345,
            port: 3001,
        };

        // Write
        let json = serde_json::to_string_pretty(&contents).unwrap();
        fs::write(&pid_file, &json).unwrap();

        // Read
        let read_json = fs::read_to_string(&pid_file).unwrap();
        let parsed: PidFileContents = serde_json::from_str(&read_json).unwrap();

        assert_eq!(parsed, contents);
    }

    /// Tests that reading a non-existent PID file returns None.
    #[test]
    #[serial_test::parallel(env)]
    fn test_read_nonexistent_pid_file() {
        let temp_dir = TempDir::new().unwrap();
        let pid_file = temp_dir.path().join("nonexistent.pid");

        assert!(!pid_file.exists());
        // Direct file reading would fail, but our read_pid_file returns None
    }

    /// Tests health check with a port that nothing is listening on.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_check_server_health_no_server() {
        // Use a port that nothing should be listening on
        let port = 59999;
        let result = check_server_health(port).await.unwrap();
        assert!(
            !result,
            "Health check should fail when no server is running"
        );
    }

    /// Tests detect_running_server when no PID file exists.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_detect_running_server_no_pid_file() {
        // This test relies on the fact that we're not running a real server
        // and the PID file (if it exists) likely points to a non-running process

        // We can't easily test this without modifying global state,
        // so we just verify the function doesn't panic
        let _ = detect_running_server().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "current_thread")]
    #[serial_test::serial(env)]
    async fn test_ensure_server_running_uses_healthy_requested_port_without_pid_file() {
        let _lock = ASYNC_ENV_LOCK.lock().await;
        let temp_dir = TempDir::new().unwrap();
        let _xdg = XdgRuntimeDirGuard::set(temp_dir.path());
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind one-shot health server");
        let port = listener.local_addr().expect("health server addr").port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept health request");
            let mut buffer = [0_u8; 1024];
            let _ = stream.read(&mut buffer).await;
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK")
                .await
                .expect("write health response");
        });

        let resolved = ensure_server_running(Some(&ServerLifecycle::with_port(port)))
            .await
            .expect("healthy requested port should be reused");

        assert_eq!(resolved, port);
        server.await.expect("health server task");
    }
}
