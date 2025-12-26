// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TUI Test Runner - manages child processes and handles screenshot requests

use crate::protocol::TestResponse;
use anyhow::{Context, Result};
use futures_lite::AsyncReadExt;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tmq::{AsZmqSocket, Context as TmqContext, reply};
use tokio::sync::Mutex;
use tracing::{error, info};

fn normalize_absolute_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }

    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::RootDir => {}
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                parts.pop();
            }
            std::path::Component::Normal(part) => parts.push(part),
            std::path::Component::Prefix(_) => return None,
        }
    }

    let mut normalized = PathBuf::from("/");
    for part in parts {
        normalized.push(part);
    }
    Some(normalized)
}

fn infer_cargo_target_dir_from_current_exe() -> Option<PathBuf> {
    let exe_path = std::env::current_exe().ok()?;
    let exe_path = exe_path.canonicalize().unwrap_or(exe_path);

    for ancestor in exe_path.ancestors() {
        let Some(name) = ancestor.file_name().and_then(|val| val.to_str()) else {
            continue;
        };
        if matches!(name, "debug" | "release") {
            return ancestor.parent().map(PathBuf::from);
        }
    }

    None
}

fn strip_relpath_after_target_component(path: &Path) -> Option<PathBuf> {
    let mut rel = PathBuf::new();
    let mut saw_target = false;

    for component in path.components() {
        match component {
            std::path::Component::Normal(part) if part == "target" => {
                rel = PathBuf::new();
                saw_target = true;
            }
            std::path::Component::Normal(part) if saw_target => rel.push(part),
            _ => {}
        }
    }

    if saw_target && !rel.as_os_str().is_empty() {
        Some(rel)
    } else {
        None
    }
}

fn resolve_program_path(program: &str) -> PathBuf {
    let Some(normalized) = normalize_absolute_path(Path::new(program)) else {
        return PathBuf::from(program);
    };

    let cargo_target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .filter(|val| !val.is_empty())
        .or_else(|| std::env::var_os("AGENTFS_CARGO_TARGET_DIR").filter(|val| !val.is_empty()))
        .or_else(|| infer_cargo_target_dir_from_current_exe().map(|dir| dir.into_os_string()));
    let Some(cargo_target_dir) = cargo_target_dir else {
        return PathBuf::from(program);
    };

    let mut cargo_target_dir = PathBuf::from(cargo_target_dir);
    if !cargo_target_dir.is_absolute() {
        cargo_target_dir = std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(cargo_target_dir);
    }

    let rel = normalized
        .strip_prefix(Path::new("/target"))
        .map(PathBuf::from)
        .ok()
        .or_else(|| strip_relpath_after_target_component(&normalized));
    let Some(rel) = rel else {
        return PathBuf::from(program);
    };

    cargo_target_dir.join(rel)
}

async fn wait_for_path(path: &Path, timeout: std::time::Duration) -> Result<()> {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if path.exists() {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Err(anyhow::anyhow!(
        "Path did not appear within {:?}: {}",
        timeout,
        path.display()
    ))
}

/// Builder for TuiTestRunner configuration, similar to tokio::process::Command
#[derive(Debug)]
pub struct TestedTerminalProgram {
    program: String,
    args: Vec<String>,
    width: u16,
    height: u16,
    screenshot_dir: Option<PathBuf>,
    stdout: Option<std::process::Stdio>,
    stderr: Option<std::process::Stdio>,
    stdin: Option<std::process::Stdio>,
    env_vars: Vec<(String, String)>,
}

impl TestedTerminalProgram {
    /// Create a new TuiTestRunner builder for the specified program
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            width: 80,
            height: 24,
            screenshot_dir: None,
            stdout: None,
            stderr: None,
            stdin: None,
            env_vars: Vec::new(),
        }
    }

    /// Add an argument to the program command line
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Add multiple arguments to the program command line
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(|s| s.into()));
        self
    }

    /// Set the terminal width in characters
    pub fn width(mut self, width: u16) -> Self {
        self.width = width;
        self
    }

    /// Set the terminal height in characters
    pub fn height(mut self, height: u16) -> Self {
        self.height = height;
        self
    }

    /// Set the directory for storing screenshots
    pub fn screenshots(mut self, dir: impl Into<PathBuf>) -> Self {
        self.screenshot_dir = Some(dir.into());
        self
    }

    /// Configure stdout handling
    pub fn stdout(mut self, cfg: std::process::Stdio) -> Self {
        self.stdout = Some(cfg);
        self
    }

    /// Configure stderr handling
    pub fn stderr(mut self, cfg: std::process::Stdio) -> Self {
        self.stderr = Some(cfg);
        self
    }

    /// Configure stdin handling
    pub fn stdin(mut self, cfg: std::process::Stdio) -> Self {
        self.stdin = Some(cfg);
        self
    }

    /// Set an environment variable for the child process
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env_vars.push((key.into(), value.into()));
        self
    }

    /// Set multiple environment variables for the child process
    pub fn envs<I, K, V>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        self.env_vars.extend(vars.into_iter().map(|(k, v)| (k.into(), v.into())));
        self
    }

    /// Spawn the configured program and return a TuiTestRunner for interaction
    pub async fn spawn(self) -> Result<TuiTestRunner> {
        TuiTestRunner::spawn_from_builder(self).await
    }

    /// Execute the program and return its exit status
    pub async fn status(self) -> Result<std::process::ExitStatus> {
        let program = resolve_program_path(&self.program);
        let mut cmd = std::process::Command::new(&program);
        cmd.args(&self.args)
            .stdout(self.stdout.unwrap_or(std::process::Stdio::inherit()))
            .stderr(self.stderr.unwrap_or(std::process::Stdio::inherit()))
            .stdin(self.stdin.unwrap_or(std::process::Stdio::inherit()));
        for (key, value) in &self.env_vars {
            cmd.env(key, value);
        }

        let mut child = cmd.spawn().with_context(|| {
            format!("Failed to spawn process {}", program.to_string_lossy())
        })?;

        Ok(child.wait()?)
    }

    /// Execute the program and capture its output
    pub async fn output(self) -> Result<std::process::Output> {
        let program = resolve_program_path(&self.program);
        let mut cmd = std::process::Command::new(&program);
        cmd.args(&self.args)
            .stdout(self.stdout.unwrap_or(std::process::Stdio::piped()))
            .stderr(self.stderr.unwrap_or(std::process::Stdio::piped()))
            .stdin(self.stdin.unwrap_or(std::process::Stdio::inherit()));
        for (key, value) in &self.env_vars {
            cmd.env(key, value);
        }

        Ok(cmd.output()?)
    }
}

/// Manages an active TUI testing session with IPC-based screenshot capture and terminal emulation
pub struct TuiTestRunner {
    endpoint: String,
    screenshots: Arc<Mutex<HashMap<String, String>>>,
    screenshot_dir: PathBuf,
    _screenshot_temp_dir: Option<tempfile::TempDir>,
    vt100_parser: vt100::Parser,
    session: expectrl::session::Session,
    _exit_tx: tokio::sync::mpsc::UnboundedSender<i32>,
    exit_rx: tokio::sync::mpsc::UnboundedReceiver<i32>,
}

impl TuiTestRunner {
    /// Spawn a TUI test runner from a builder configuration
    async fn spawn_from_builder(builder: TestedTerminalProgram) -> Result<Self> {
        let debug_enabled = std::env::var_os("TUI_TESTING_DEBUG").is_some();

        // Determine screenshot directory
        let (screenshot_temp_dir, screenshot_dir) = match builder.screenshot_dir {
            Some(dir) => (None, dir),
            None => {
                let dir = tempfile::tempdir().context("Failed to create screenshot temp dir")?;
                let path = dir.path().to_path_buf();
                (Some(dir), path)
            }
        };
        std::fs::create_dir_all(&screenshot_dir).with_context(|| {
            format!(
                "Failed to create screenshot directory {}",
                screenshot_dir.display()
            )
        })?;

        // Initialize vt100 parser with the specified screen size
        let vt100_parser = vt100::Parser::new(builder.height, builder.width, 0);

        // Always start IPC server for screenshot capture. Use an ephemeral port to avoid
        // multi-process collisions (e.g. workspace_bench runs multiple `cargo test` processes).
        let bind_endpoint = "tcp://127.0.0.1:*".to_string();
        let (ready_tx, ready_rx) =
            tokio::sync::oneshot::channel::<std::result::Result<String, String>>();

        // Create exit signal channel
        let (exit_tx, exit_rx) = tokio::sync::mpsc::unbounded_channel::<i32>();

        // Start IPC server task
        let screenshots = Arc::new(Mutex::new(HashMap::new()));
        let screenshots_clone = Arc::clone(&screenshots);
        let endpoint_clone = bind_endpoint.clone();
        let exit_tx_clone = exit_tx.clone();
        tokio::spawn(async move {
            info!("Starting IPC server on {}", endpoint_clone);
            if let Err(e) = Self::start_ipc_server_task(
                endpoint_clone,
                ready_tx,
                screenshots_clone,
                exit_tx_clone,
            )
            .await
            {
                error!("IPC server error: {}", e);
            }
        });

        let endpoint_str = tokio::time::timeout(std::time::Duration::from_secs(3), ready_rx)
            .await
            .context("Timed out waiting for TUI testing IPC server bind")?
            .context("IPC server dropped readiness channel")?
            .map_err(anyhow::Error::msg)
            .context("IPC server failed to bind")?;

        // Prefer the bound endpoint over any hard-coded defaults in args.
        let mut args = builder.args.clone();
        for arg in &mut args {
            if arg == "tcp://127.0.0.1:5555" {
                *arg = endpoint_str.clone();
            }
        }

        let program = resolve_program_path(&builder.program);
        let program_requires_path_lookup = {
            let program_path = Path::new(&builder.program);
            program_path.is_absolute() || program_path.components().count() > 1
        };
        if debug_enabled {
            let cwd = std::env::current_dir()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|e| format!("<error: {e}>"));
            eprintln!(
                "[tui-testing] spawn: program={} resolved={} exists={} cwd={} CARGO_TARGET_DIR={:?} AGENTFS_CARGO_TARGET_DIR={:?}",
                builder.program,
                program.display(),
                program.exists(),
                cwd,
                std::env::var_os("CARGO_TARGET_DIR"),
                std::env::var_os("AGENTFS_CARGO_TARGET_DIR"),
            );
            eprintln!("[tui-testing] spawn: args={:?}", args);
        }
        if program_requires_path_lookup && !program.exists() {
            // Under pipelined `cargo test` builds, the `ah` binary may be produced after the test
            // harness begins running. Wait briefly for it to appear.
            if debug_enabled {
                eprintln!(
                    "[tui-testing] waiting for program to appear: {} (from {})",
                    program.display(),
                    builder.program
                );
            }
            wait_for_path(&program, std::time::Duration::from_secs(300))
                .await
                .with_context(|| {
                    format!(
                        "Program did not exist before spawn (program={}, resolved={})",
                        builder.program,
                        program.display()
                    )
                })?;
        }

        let mut command = std::process::Command::new(&program);
        command.args(&args);
        command.env("TUI_TESTING_URI", &endpoint_str);
        for (key, value) in &builder.env_vars {
            command.env(key, value);
        }

        info!("Spawning command: {} {:?}", program.display(), args);
        let session = match expectrl::session::Session::spawn(command) {
            Ok(session) => session,
            Err(err) => {
                if debug_enabled {
                    eprintln!(
                        "[tui-testing] PTY spawn failed (program={}): {err:?}",
                        program.display()
                    );
                }
                return Err(anyhow::Error::new(err))
                    .with_context(|| format!("Failed to spawn PTY process {}", program.display()));
            }
        };

        Ok(Self {
            endpoint: endpoint_str,
            screenshots,
            screenshot_dir,
            _screenshot_temp_dir: screenshot_temp_dir,
            vt100_parser,
            session,
            _exit_tx: exit_tx,
            exit_rx,
        })
    }

    /// Start the IPC server task
    async fn start_ipc_server_task(
        endpoint: String,
        ready_tx: tokio::sync::oneshot::Sender<std::result::Result<String, String>>,
        screenshots: Arc<Mutex<HashMap<String, String>>>,
        exit_tx: tokio::sync::mpsc::UnboundedSender<i32>,
    ) -> tmq::Result<()> {
        info!("IPC server binding to {}", endpoint);
        let mut socket = reply(&TmqContext::new()).bind(&endpoint)?;
        info!("IPC server successfully bound to {}", endpoint);

        let bound_endpoint = match socket.get_socket().get_last_endpoint()? {
            Ok(endpoint) => endpoint,
            Err(bytes) => {
                let msg = format!("ZMQ_LAST_ENDPOINT returned bytes: {bytes:?}");
                let _ = ready_tx.send(Err(msg.clone()));
                return Err(tmq::TmqError::Io(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    msg,
                )));
            }
        };
        let _ = ready_tx.send(Ok(bound_endpoint));

        loop {
            info!("IPC server waiting for request...");
            // Receive request
            let (msg, sender) = socket.recv().await?;
            let request_bytes = msg.iter().next().map(|m| m.as_ref()).unwrap_or(&[][..]);
            let request_str = String::from_utf8_lossy(request_bytes);

            info!("IPC server received request: {}", request_str);

            let response = Self::handle_request_static(request_bytes, &screenshots, &exit_tx).await;
            let response_str = match response {
                TestResponse::Ok => "ok".to_string(),
                TestResponse::Error(msg) => format!("error:{}", msg),
            };

            info!("IPC server sending response: {}", response_str);
            // Send response
            let response_socket =
                sender.send(tmq::Multipart::from(vec![response_str.as_bytes()])).await?;
            info!("IPC server response sent successfully");
            socket = response_socket;
        }
    }

    /// Handle IPC requests (static version for the task)
    async fn handle_request_static(
        request_bytes: &[u8],
        screenshots: &Arc<Mutex<HashMap<String, String>>>,
        exit_tx: &tokio::sync::mpsc::UnboundedSender<i32>,
    ) -> TestResponse {
        let request_str = String::from_utf8_lossy(request_bytes);
        info!("IPC server received request: {}", request_str);

        if let Some(label) = request_str.strip_prefix("screenshot:") {
            let label = label.to_string();
            info!("Capturing screenshot for label: {}", label);
            let mut screenshots_map = screenshots.lock().await;
            screenshots_map.insert(label.clone(), format!("Screenshot captured: {}", label));
            info!("Screenshot captured successfully");
            TestResponse::Ok
        } else if let Some(exit_code_str) = request_str.strip_prefix("exit:") {
            match exit_code_str.parse::<i32>() {
                Ok(exit_code) => {
                    info!("Received exit command with code: {}", exit_code);
                    // Send the exit code to the test runner to terminate the child process
                    if let Err(e) = exit_tx.send(exit_code) {
                        error!("Failed to send exit signal: {}", e);
                        return TestResponse::Error("Failed to send exit signal".to_string());
                    }
                    TestResponse::Ok
                }
                Err(_) => {
                    error!("Invalid exit code: {}", exit_code_str);
                    TestResponse::Error("Invalid exit code".to_string())
                }
            }
        } else if request_str == "ping" {
            info!("Received ping");
            TestResponse::Ok
        } else {
            error!("Unknown command: {}", request_str);
            TestResponse::Error("Unknown command".to_string())
        }
    }

    /// Wait for the child process to complete or receive an exit signal
    pub async fn wait_for_exit(mut self) -> Result<i32> {
        loop {
            tokio::select! {
                // Check for exit signal from IPC
                exit_code = self.exit_rx.recv() => {
                    match exit_code {
                        Some(code) => {
                            info!("Received exit signal with code: {}", code);

                            // Terminate the child process using OS-level APIs
                            // Get the PID from the session and use OS-specific termination
                            let pid = self.session.pid();
                            #[cfg(unix)]
                            {
                                // Send SIGTERM for graceful termination on Unix systems
                                let _ = nix::sys::signal::kill(
                                    nix::unistd::Pid::from_raw(pid.as_raw()),
                                    nix::sys::signal::Signal::SIGTERM
                                );
                            }

                            #[cfg(windows)]
                            {
                                // Use taskkill on Windows
                                use std::process::Command;
                                let _ = Command::new("taskkill")
                                    .args(&["/PID", &format!("{}", pid.as_raw()), "/T", "/F"])
                                    .status();
                            }

                            // Also send Ctrl+C through PTY as fallback
                            let _ = self.session.send_control('c').await;

                            // Wait a bit for the process to terminate gracefully
                            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                            return Ok(code);
                        }
                        None => {
                            // Channel closed, continue waiting for normal exit
                        }
                    }
                }
                // Check if the process has exited normally
                _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {
                    // Check if the session is still active
                    // For now, just continue - we could add more sophisticated process monitoring
                }
            }
        }
    }

    /// Get the ZeroMQ endpoint URI for child processes to connect to
    pub fn endpoint_uri(&self) -> &str {
        &self.endpoint
    }

    /// Get the screenshot directory
    pub fn screenshot_dir(&self) -> &PathBuf {
        &self.screenshot_dir
    }

    /// Send a string to the spawned program
    pub async fn send(&mut self, s: &str) -> Result<()> {
        self.session.send(s).await?;
        Ok(())
    }

    /// Send a control character to the spawned program
    pub async fn send_control(&mut self, c: char) -> Result<()> {
        self.session.send_control(c).await?;
        Ok(())
    }

    /// Expect a pattern in the output
    pub async fn expect(&mut self, pattern: &str) -> Result<()> {
        self.session.expect(pattern).await?;
        Ok(())
    }

    /// Read output and feed it to the vt100 parser
    pub async fn read_and_parse(&mut self) -> Result<usize> {
        let mut buf = [0u8; 8192];
        let n = self.session.read(&mut buf).await?;
        if n > 0 {
            self.vt100_parser.process(&buf[..n]);
        }
        Ok(n)
    }

    /// Get the current screen contents as formatted text
    pub fn screen_contents(&self) -> String {
        String::from_utf8_lossy(&self.vt100_parser.screen().contents_formatted()).to_string()
    }

    /// Get the current screen as raw cells
    pub fn screen(&self) -> &vt100::Screen {
        self.vt100_parser.screen()
    }

    /// Wait for the spawned program to complete
    pub async fn wait(&mut self) -> Result<()> {
        loop {
            let alive = self.session.is_alive().unwrap_or(false);

            match tokio::time::timeout(std::time::Duration::from_millis(50), self.read_and_parse())
                .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(err)) => return Err(err),
                Err(_) => {}
            }

            if !alive {
                return Ok(());
            }

            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// Get captured screenshots
    pub async fn get_screenshots(&self) -> HashMap<String, String> {
        self.screenshots.lock().await.clone()
    }
}
