// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TUI Test Runner - manages child processes and handles screenshot requests
//!
//! Spawns a terminal program inside a PTY via `expectrl`, captures its output
//! through a `vt100` parser, and provides helpers for sending keystrokes, mouse
//! events (SGR encoding), and polling for expected screen content.
//!
//! ## Dynamic Port Allocation
//!
//! The IPC server binds to `tcp://127.0.0.1:0` and reads back the OS-assigned
//! port. This allows parallel test execution without port conflicts (the
//! previous hardcoded `:5555` made parallel tests impossible).
//!
//! ## PTY Size Synchronization
//!
//! After spawning the child process, `set_window_size()` is called on the PTY
//! to match the builder's `width`/`height`. This ensures the child process
//! receives a `SIGWINCH` with the correct dimensions and that `stty size`
//! inside the PTY reports the same values used by the `vt100` parser.

use crate::protocol::TestResponse;
use ah_process_output::ReliableOutput;
use anyhow::{Context, Result};
use futures_lite::AsyncReadExt;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tmq::{Context as TmqContext, reply};
use tokio::sync::Mutex;
use tracing::{error, info};

/// Environment variables that are always removed from spawned test processes
/// to prevent them from detecting and interacting with the test runner's
/// multiplexer session. Without this, a dashboard spawned inside tmux tries
/// to rename windows, install key bindings, etc. against a session it doesn't
/// own — producing "can't find window" errors instead of rendering the TUI.
const SANITIZED_MUX_ENV_VARS: &[&str] = &["TMUX", "TMUX_PANE"];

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
    env_removes: Vec<String>,
    current_dir: Option<PathBuf>,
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
            env_removes: SANITIZED_MUX_ENV_VARS.iter().map(|s| (*s).to_string()).collect(),
            current_dir: None,
        }
    }

    /// Add an environment variable to remove from the child process.
    ///
    /// Multiplexer variables (`TMUX`, `TMUX_PANE`) are removed by default
    /// to isolate test processes from the runner's terminal multiplexer.
    pub fn env_remove(mut self, key: impl Into<String>) -> Self {
        self.env_removes.push(key.into());
        self
    }

    /// Run the program in `dir` instead of this process's working directory.
    ///
    /// Tests share one process (and so one working directory) under a plain
    /// `cargo test`; a test that needs its program to start somewhere names
    /// the directory here rather than changing the process's own.
    pub fn current_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.current_dir = Some(dir.into());
        self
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
        let mut command = std::process::Command::new(&self.program);
        if let Some(dir) = &self.current_dir {
            command.current_dir(dir);
        }
        let mut child = command
            .args(&self.args)
            .stdout(self.stdout.unwrap_or(std::process::Stdio::inherit()))
            .stderr(self.stderr.unwrap_or(std::process::Stdio::inherit()))
            .stdin(self.stdin.unwrap_or(std::process::Stdio::inherit()))
            .spawn()
            .context("Failed to spawn process")?;

        Ok(child.wait()?)
    }

    /// Execute the program and capture its output
    pub async fn output(self) -> Result<std::process::Output> {
        let mut command = std::process::Command::new(&self.program);
        if let Some(dir) = &self.current_dir {
            command.current_dir(dir);
        }
        Ok(command
            .args(&self.args)
            .stdout(self.stdout.unwrap_or(std::process::Stdio::piped()))
            .stderr(self.stderr.unwrap_or(std::process::Stdio::piped()))
            .stdin(self.stdin.unwrap_or(std::process::Stdio::inherit()))
            .reliable_output()?)
    }
}

/// Manages an active TUI testing session with IPC-based screenshot capture and terminal emulation
/// The exit code in a `WaitStatus` debug string, or `-1` when it carries none.
///
/// `expectrl` exposes the child's status only as a `Debug` rendering, so this
/// reads the code back out of `Exited(Pid(123), 0)`. A signal death
/// (`Signaled(...)`) has no exit code; `-1` marks "ended, but not with a code
/// of its own" rather than pretending it succeeded.
fn exit_code_from_status(status: &str) -> i32 {
    status
        .rsplit_once(',')
        .map(|(_, tail)| tail.trim_end_matches(')').trim())
        .and_then(|code| code.parse::<i32>().ok())
        .unwrap_or(-1)
}

/// How long [`TuiTestRunner::feed_pending_output`] waits for the first read
/// of a polling round.
const PENDING_OUTPUT_FIRST_WAIT: Duration = Duration::from_millis(50);

/// The longest [`TuiTestRunner::feed_pending_output`] keeps reading a child
/// that never pauses its output.
const PENDING_OUTPUT_MAX_ROUND: Duration = Duration::from_millis(250);

pub struct TuiTestRunner {
    endpoint: String,
    screenshots: Arc<Mutex<HashMap<String, String>>>,
    screenshot_dir: PathBuf,
    vt100_parser: vt100::Parser,
    session: expectrl::session::Session,
    last_child_status: Option<String>,
    _exit_tx: tokio::sync::mpsc::UnboundedSender<i32>,
    exit_rx: tokio::sync::mpsc::UnboundedReceiver<i32>,
}

/// Result of a bounded PTY output drain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrainOutputResult {
    /// Number of bytes processed into the terminal parser.
    pub bytes: usize,
    /// `true` when the drain ended because the PTY went idle or closed.
    /// `false` when the caller-provided elapsed-time bound was reached first.
    pub reached_idle: bool,
}

impl TuiTestRunner {
    /// Spawn a TUI test runner from a builder configuration
    async fn spawn_from_builder(builder: TestedTerminalProgram) -> Result<Self> {
        // Determine screenshot directory
        let screenshot_dir = builder
            .screenshot_dir
            .unwrap_or_else(|| tempfile::tempdir().unwrap().path().to_path_buf());

        // Initialize vt100 parser with the specified screen size
        let vt100_parser = vt100::Parser::new(builder.height, builder.width, 0);

        // Allocate a free TCP port for the IPC server.
        // We bind a TcpListener to :0, read back the OS-assigned port, then
        // drop the listener to free the port before the ZMQ socket binds to it.
        // This eliminates the previous hardcoded :5555 which blocked parallel
        // test execution.
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0")
                .context("Failed to bind ephemeral port for IPC server")?;
            listener.local_addr()?.port()
        };
        let endpoint_str = format!("tcp://127.0.0.1:{}", port);

        // Create exit signal channel
        let (exit_tx, exit_rx) = tokio::sync::mpsc::unbounded_channel::<i32>();

        // Start IPC server task
        let screenshots = Arc::new(Mutex::new(HashMap::new()));
        let screenshots_clone = Arc::clone(&screenshots);
        let endpoint_clone = endpoint_str.clone();
        let exit_tx_clone = exit_tx.clone();
        tokio::spawn(async move {
            info!("Starting IPC server on {}", endpoint_clone);
            if let Err(e) =
                Self::start_ipc_server_task(endpoint_clone, screenshots_clone, exit_tx_clone).await
            {
                error!("IPC server error: {}", e);
            }
        });

        // Give the IPC server a moment to start and be ready
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        // The child's environment is set on its own `Command` (which the PTY
        // spawn uses as is), never on this process: the test process's
        // environment is shared by every test running in it, and a value set
        // here (an `AH_HOME` naming a temporary directory, the endpoint of a
        // runner that has since stopped) would outlive this runner and leak
        // into every other test and every process they start.
        let mut env_vars = builder.env_vars.clone();
        env_vars.push(("TUI_TESTING_URI".to_string(), endpoint_str.clone()));

        let mut command = std::process::Command::new(&builder.program);
        if let Some(dir) = &builder.current_dir {
            command.current_dir(dir);
        }
        command.args(&builder.args);
        for var in &builder.env_removes {
            command.env_remove(var);
        }
        for (key, value) in &env_vars {
            command.env(key, value);
        }

        info!(
            program = %builder.program,
            args = ?builder.args,
            "Spawning command"
        );
        let mut session = expectrl::session::Session::spawn(command)?;

        // Synchronize the PTY dimensions with the vt100 parser.
        // `expectrl::spawn()` inherits the parent terminal's size, which is
        // typically wrong for tests.  `set_window_size()` sends TIOCSWINSZ so
        // the child receives SIGWINCH and `stty size` reports the correct
        // values.  This must happen after spawn — the PtyProcess API requires
        // an active PTY fd.
        session
            .set_window_size(builder.width, builder.height)
            .context("Failed to set PTY window size")?;

        Ok(Self {
            endpoint: endpoint_str,
            screenshots,
            screenshot_dir,
            vt100_parser,
            session,
            last_child_status: None,
            _exit_tx: exit_tx,
            exit_rx,
        })
    }

    /// Start the IPC server task
    async fn start_ipc_server_task(
        endpoint: String,
        screenshots: Arc<Mutex<HashMap<String, String>>>,
        exit_tx: tokio::sync::mpsc::UnboundedSender<i32>,
    ) -> tmq::Result<()> {
        info!("IPC server binding to {}", endpoint);
        let mut socket = reply(&TmqContext::new()).bind(&endpoint)?;
        info!("IPC server successfully bound to {}", endpoint);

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
                // Check whether the process has exited on its own.
                //
                // This branch used to do nothing but loop, with a note saying
                // process monitoring could be added "for now". The effect was
                // that `wait_for_exit` never returned for any program that was
                // not instrumented to send an IPC exit signal: an ordinary
                // binary that ran to completion left the caller waiting until
                // its own timeout, reporting a hang that had already exited
                // cleanly. It now reaps the child the same way
                // [`Self::child_is_alive`] observes it.
                _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {
                    if !self.child_is_alive() {
                        let status = self.child_last_status().unwrap_or("").to_string();
                        info!("Child exited on its own: {status}");
                        return Ok(exit_code_from_status(&status));
                    }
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

    /// Send a string to the spawned program.
    ///
    /// Writes the string bytes to the PTY master and flushes to ensure they
    /// reach the slave immediately.
    pub async fn send(&mut self, s: &str) -> Result<()> {
        use futures_lite::AsyncWriteExt;
        self.session.send(s).await?;
        self.session.flush().await?;
        Ok(())
    }

    /// Send a control character to the spawned program.
    ///
    /// Flushes after writing to ensure the byte reaches the slave immediately.
    pub async fn send_control(&mut self, c: char) -> Result<()> {
        use futures_lite::AsyncWriteExt;
        self.session.send_control(c).await?;
        self.session.flush().await?;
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

    /// Return whether the spawned child process is still alive.
    pub fn child_is_alive(&mut self) -> bool {
        match self.session.status() {
            Ok(status) => {
                let status = format!("{status:?}");
                if status == "StillAlive" {
                    true
                } else {
                    self.last_child_status.get_or_insert(status);
                    false
                }
            }
            Err(err) => {
                self.last_child_status.get_or_insert(format!("error: {err}"));
                false
            }
        }
    }

    /// Return the operating-system process id for the spawned child.
    pub fn child_pid(&self) -> i32 {
        self.session.pid().as_raw()
    }

    /// Return the last child status observed by [`Self::child_is_alive`].
    pub fn child_last_status(&self) -> Option<&str> {
        self.last_child_status.as_deref()
    }

    /// Drain all currently-buffered PTY output into the vt100 parser.
    ///
    /// A single [`read_and_parse`] call reads at most one kernel buffer chunk
    /// (≤ 8192 B), which is frequently smaller than a full truecolor TUI
    /// first-frame (typically 10–20 KB for an 80 × 24 terminal with themed
    /// backgrounds and borders).  Stopping after one read leaves the parser
    /// with an incomplete frame and `screen_contents()` returns a blank screen.
    ///
    /// This method reads in a tight loop, stopping only when no data arrives
    /// within `idle_ms` milliseconds, so the parser has seen the complete
    /// current frame before the caller captures [`screen_contents`].
    ///
    /// Returns the total number of bytes processed.
    pub async fn drain_output(&mut self, idle_ms: u64) -> Result<usize> {
        let mut total = 0;
        loop {
            let mut buf = [0u8; 8192];
            match tokio::time::timeout(
                std::time::Duration::from_millis(idle_ms),
                self.session.read(&mut buf),
            )
            .await
            {
                Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
                Ok(Ok(n)) => {
                    self.vt100_parser.process(&buf[..n]);
                    total += n;
                }
            }
        }
        Ok(total)
    }

    /// Drain PTY output until the stream goes idle or `max_wait` elapses.
    ///
    /// This variant is useful for polling loops that must continue doing
    /// out-of-band validation even when a child process produces continuous
    /// output and never leaves the regular [`Self::drain_output`] idle gap.
    pub async fn drain_output_bounded(
        &mut self,
        idle_ms: u64,
        max_wait: Duration,
    ) -> Result<DrainOutputResult> {
        let idle = Duration::from_millis(idle_ms);
        let deadline = tokio::time::Instant::now() + max_wait;
        let mut total = 0;

        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Ok(DrainOutputResult {
                    bytes: total,
                    reached_idle: false,
                });
            }

            let remaining = deadline.saturating_duration_since(now);
            let read_wait = idle.min(remaining);
            let limited_by_deadline = read_wait < idle;
            let mut buf = [0u8; 8192];

            match tokio::time::timeout(read_wait, self.session.read(&mut buf)).await {
                Ok(Ok(0)) | Ok(Err(_)) => {
                    return Ok(DrainOutputResult {
                        bytes: total,
                        reached_idle: true,
                    });
                }
                Err(_) if limited_by_deadline => {
                    return Ok(DrainOutputResult {
                        bytes: total,
                        reached_idle: false,
                    });
                }
                Err(_) => {
                    return Ok(DrainOutputResult {
                        bytes: total,
                        reached_idle: true,
                    });
                }
                Ok(Ok(n)) => {
                    self.vt100_parser.process(&buf[..n]);
                    total += n;
                }
            }
        }
    }

    /// Wait for the TUI to render visible content, polling up to `max_wait_ms`.
    ///
    /// The TUI startup pipeline (database init, task manager creation, repository
    /// scanning) can take longer than a fixed sleep.  This method reads PTY output
    /// in a loop and returns as soon as the vt100 parser screen contains non-blank
    /// visible text, so callers don't need to guess how long initialisation takes.
    ///
    /// After visible content is found, a final `drain_output(idle_ms)` pass
    /// consumes any remaining bytes belonging to the same frame before returning.
    ///
    /// Returns an error if no visible content appears within `max_wait_ms`.
    pub async fn wait_for_render(&mut self, max_wait_ms: u64, idle_ms: u64) -> Result<usize> {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(max_wait_ms);
        let mut total = 0;

        loop {
            // Drain whatever is currently buffered.
            total += self.drain_output(idle_ms).await?;

            // Check whether any visible text is present on screen.
            // `contents()` returns plain text; `trim()` is empty on a blank screen
            // (all spaces / newlines) and non-empty once the TUI has drawn anything.
            if !self.vt100_parser.screen().contents().trim().is_empty() {
                return Ok(total);
            }

            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow::anyhow!(
                    "TUI did not render visible content within {}ms (received {} bytes total)",
                    max_wait_ms,
                    total
                ));
            }

            // Brief yield so the spawned process can make progress before we
            // try to read again.
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// Get the current screen contents as formatted text
    pub fn screen_contents(&self) -> String {
        String::from_utf8_lossy(&self.vt100_parser.screen().contents_formatted()).to_string()
    }

    /// Get the current screen as raw cells
    pub fn screen(&self) -> &vt100::Screen {
        self.vt100_parser.screen()
    }

    /// Resize the terminal the program runs in, as a user resizing their
    /// window does: the PTY gets the new size (`TIOCSWINSZ`, so the child
    /// receives `SIGWINCH`) and the parser's screen takes the same size, so
    /// what the program draws next is parsed at the size it was told.
    pub fn resize(&mut self, width: u16, height: u16) -> Result<()> {
        self.session
            .set_window_size(width, height)
            .context("Failed to set PTY window size")?;
        self.vt100_parser.screen_mut().set_size(height, width);
        Ok(())
    }

    /// Wait for the spawned program to complete
    pub async fn wait(&mut self) -> Result<()> {
        // Try to read any remaining output
        let _ = self.read_and_parse().await;
        Ok(())
    }

    /// Get captured screenshots
    pub async fn get_screenshots(&self) -> HashMap<String, String> {
        self.screenshots.lock().await.clone()
    }

    // ── Mouse event helpers ──────────────────────────────────────────
    //
    // These emit SGR (mode 1006) mouse escape sequences, which is what
    // crossterm parses when mouse capture is enabled.  SGR uses **1-based**
    // column/row coordinates.
    //
    // Reference: https://invisible-island.net/xterm/ctlseqs/ctlseqs.html
    //   CSI < button ; column ; row M   (press)
    //   CSI < button ; column ; row m   (release)
    //   button 0 = left click
    //   button 64 = scroll up, button 65 = scroll down

    /// Send an SGR left-click press+release at the given **0-based** column and row.
    ///
    /// Internally converts to 1-based SGR coordinates.  The press (`M`) is
    /// followed immediately by the release (`m`) so crossterm sees a full
    /// `MouseButton::Left` Down+Up cycle.
    pub async fn send_mouse_click(&mut self, col: u16, row: u16) -> Result<()> {
        use futures_lite::AsyncWriteExt;
        let c = col + 1; // SGR is 1-based
        let r = row + 1;
        // Button 0 = left mouse button
        let press = format!("\x1b[<0;{};{}M", c, r);
        let release = format!("\x1b[<0;{};{}m", c, r);
        self.session.send(&press).await?;
        self.session.send(&release).await?;
        self.session.flush().await?;
        Ok(())
    }

    /// Send an SGR scroll-up event at the given **0-based** column and row.
    ///
    /// SGR button 64 = scroll up.  Only a press event is sent (scroll events
    /// have no corresponding release in the SGR protocol).
    pub async fn send_mouse_scroll_up(&mut self, col: u16, row: u16) -> Result<()> {
        use futures_lite::AsyncWriteExt;
        let c = col + 1;
        let r = row + 1;
        let seq = format!("\x1b[<64;{};{}M", c, r);
        self.session.send(&seq).await?;
        self.session.flush().await?;
        Ok(())
    }

    /// Send an SGR scroll-down event at the given **0-based** column and row.
    ///
    /// SGR button 65 = scroll down.
    pub async fn send_mouse_scroll_down(&mut self, col: u16, row: u16) -> Result<()> {
        use futures_lite::AsyncWriteExt;
        let c = col + 1;
        let r = row + 1;
        let seq = format!("\x1b[<65;{};{}M", c, r);
        self.session.send(&seq).await?;
        self.session.flush().await?;
        Ok(())
    }

    // ── Mouse motion / hover / drag (M5 — Session-Viewer-UI-Extensions) ─────
    //
    // SGR motion is encoded by adding the motion flag (32) to the button code.
    // A move with no button held is button 35 (32 + 3, "no button"); a drag with
    // the left button held is button 32 (32 + 0). crossterm decodes these as
    // `MouseEventKind::Moved` and `MouseEventKind::Drag(Left)` respectively.

    /// Send an SGR mouse **move / hover** event (no button held) at the given
    /// **0-based** column and row. Drives hover affordances such as the
    /// click-to-open link underline.
    pub async fn send_mouse_move(&mut self, col: u16, row: u16) -> Result<()> {
        use futures_lite::AsyncWriteExt;
        // 35 = motion flag (32) + "no button" (3).
        let seq = format!("\x1b[<35;{};{}M", col + 1, row + 1);
        self.session.send(&seq).await?;
        self.session.flush().await?;
        Ok(())
    }

    /// Perform a button-held **drag** with the left button from `(from_col,
    /// from_row)` to `(to_col, to_row)` (all **0-based**): a left press at the
    /// start, a motion-with-button-held event at the destination, then a
    /// release. Used to exercise text-selection / drag affordances.
    pub async fn send_mouse_drag(
        &mut self,
        from_col: u16,
        from_row: u16,
        to_col: u16,
        to_row: u16,
    ) -> Result<()> {
        use futures_lite::AsyncWriteExt;
        // Left press at the start.
        let press = format!("\x1b[<0;{};{}M", from_col + 1, from_row + 1);
        // 32 = motion flag (32) + left button (0): drag with the button held.
        let drag = format!("\x1b[<32;{};{}M", to_col + 1, to_row + 1);
        // Left release at the destination.
        let release = format!("\x1b[<0;{};{}m", to_col + 1, to_row + 1);
        self.session.send(&press).await?;
        self.session.send(&drag).await?;
        self.session.send(&release).await?;
        self.session.flush().await?;
        Ok(())
    }

    // ── Content-addressed clicking (M5) ────────────────────────────────────

    /// Build one plain-text string per visible screen row (wide-char
    /// continuations collapsed) so a substring can be located by content.
    fn screen_rows(&self) -> Vec<String> {
        let screen = self.vt100_parser.screen();
        let (rows, cols) = screen.size();
        let mut out = Vec::with_capacity(rows as usize);
        for row in 0..rows {
            let mut line = String::new();
            for col in 0..cols {
                match screen.cell(row, col) {
                    Some(cell) if cell.is_wide_continuation() => {}
                    Some(cell) => {
                        let c = cell.contents();
                        if c.is_empty() {
                            line.push(' ');
                        } else {
                            line.push_str(c);
                        }
                    }
                    None => line.push(' '),
                }
            }
            out.push(line);
        }
        out
    }

    /// Locate every occurrence of `substr` on the current screen, returning the
    /// **0-based** `(col, row)` of each occurrence's first character, in
    /// row-major order.
    pub fn find_all_text(&self, substr: &str) -> Vec<(u16, u16)> {
        let mut hits = Vec::new();
        if substr.is_empty() {
            return hits;
        }
        for (row, line) in self.screen_rows().iter().enumerate() {
            let mut search_from = 0usize;
            while let Some(byte_idx) = line[search_from..].find(substr) {
                let abs_byte = search_from + byte_idx;
                // Convert the byte offset to a column (char) index.
                let col = line[..abs_byte].chars().count();
                hits.push((col as u16, row as u16));
                search_from = abs_byte + substr.len();
            }
        }
        hits
    }

    /// Locate the **first** occurrence of `substr` on the current screen,
    /// returning the **0-based** `(col, row)` of its first character.
    pub fn find_text(&self, substr: &str) -> Option<(u16, u16)> {
        self.find_all_text(substr).into_iter().next()
    }

    /// Click the `occurrence`-th (**0-based**) on-screen occurrence of `substr`,
    /// at the horizontal middle of the matched text, without hard-coding
    /// coordinates. Returns an error when the requested occurrence is absent.
    pub async fn click_text(&mut self, substr: &str, occurrence: usize) -> Result<(u16, u16)> {
        let hits = self.find_all_text(substr);
        let (start_col, row) = *hits.get(occurrence).ok_or_else(|| {
            anyhow::anyhow!(
                "text {substr:?} occurrence {occurrence} not found on screen (found {} occurrence(s))",
                hits.len()
            )
        })?;
        let mid = start_col + (substr.chars().count() as u16) / 2;
        self.send_mouse_click(mid, row).await?;
        Ok((mid, row))
    }

    /// Move the mouse to hover the middle of the first on-screen occurrence of
    /// `substr`. Returns the hovered cell, or an error when the text is absent.
    pub async fn hover_text(&mut self, substr: &str) -> Result<(u16, u16)> {
        let (start_col, row) = self
            .find_text(substr)
            .ok_or_else(|| anyhow::anyhow!("text {substr:?} not found on screen"))?;
        let mid = start_col + (substr.chars().count() as u16) / 2;
        self.send_mouse_move(mid, row).await?;
        Ok((mid, row))
    }

    // ── Screen content helpers ───────────────────────────────────────

    /// Return the current screen as plain text (no ANSI escapes).
    ///
    /// Each row is separated by `\n`.  This complements [`screen_contents()`]
    /// which returns the formatted (ANSI-escaped) representation.
    pub fn screen_text(&self) -> String {
        self.vt100_parser.screen().contents()
    }

    /// Read the text content of a rectangular screen region.
    ///
    /// Rows and columns are 0-based. Returns one string per row, joined by
    /// newlines. Each row is extracted by iterating over individual cells via
    /// `screen().cell(row, col)` and concatenating their contents.
    ///
    /// Cells that are wide-character continuations are skipped (the leading
    /// cell already contains the full character). Empty trailing cells are
    /// included as spaces to preserve column alignment.
    pub fn region_text(&self, x: u16, y: u16, width: u16, height: u16) -> String {
        let screen = self.vt100_parser.screen();
        let mut lines = Vec::with_capacity(height as usize);
        for row in y..y + height {
            let mut line = String::new();
            for col in x..x + width {
                if let Some(cell) = screen.cell(row, col) {
                    if cell.is_wide_continuation() {
                        continue;
                    }
                    let c = cell.contents();
                    if c.is_empty() {
                        line.push(' ');
                    } else {
                        line.push_str(c);
                    }
                } else {
                    line.push(' ');
                }
            }
            lines.push(line);
        }
        lines.join("\n")
    }

    /// Feed the vt100 parser the output the child has written so far, one
    /// read at a time, and return `true` as soon as `done` holds after a read.
    ///
    /// The first read waits up to [`PENDING_OUTPUT_FIRST_WAIT`] for output;
    /// later reads take only what is already there. A read yields at most
    /// 128 bytes (`expectrl`'s async session reads the PTY through a 128-byte
    /// buffer), so taking a single read per polling round — as the waits once
    /// did — let the parser fall behind any child that writes more than about
    /// a kilobyte a second: on a Linux VM the mock viewer's 1.6 KB first frame
    /// took ~1.5 s to reach the screen, by which time its next frame was
    /// already queued behind it. Reading everything pending keeps the screen
    /// current, and checking `done` after each read still reports the first
    /// state that satisfies it. A child that never stops writing is read for at
    /// most [`PENDING_OUTPUT_MAX_ROUND`] per call, so callers still reach their
    /// own deadline checks.
    async fn feed_pending_output(&mut self, mut done: impl FnMut(&Self) -> bool) -> bool {
        let round_end = tokio::time::Instant::now() + PENDING_OUTPUT_MAX_ROUND;
        let mut wait = PENDING_OUTPUT_FIRST_WAIT;
        loop {
            match tokio::time::timeout(wait, self.read_and_parse()).await {
                Ok(Ok(n)) if n > 0 => {
                    if done(self) {
                        return true;
                    }
                }
                // EOF, a read error, or nothing pending: this round is over.
                _ => return done(self),
            }
            if tokio::time::Instant::now() >= round_end {
                return false;
            }
            wait = Duration::ZERO;
        }
    }

    /// Monitor a rectangular screen region and wait until its content changes.
    ///
    /// This is useful for watching status bars, counters, or gutter columns
    /// without having to know what text will appear. The method:
    /// 1. Captures the initial content of the region (rows `y..y+height`,
    ///    cols `x..x+width`)
    /// 2. Polls PTY output and checks the region content after each drain
    /// 3. Returns when the region content differs from the initial capture
    ///
    /// Returns the new content of the region as a string.
    pub async fn wait_for_region_change(
        &mut self,
        x: u16,
        y: u16,
        width: u16,
        height: u16,
        timeout: Duration,
    ) -> Result<String> {
        // Drain any buffered output so the initial capture reflects a
        // complete frame rather than a partially-received one. We use a
        // short idle timeout to avoid blocking when the child is
        // continuously rendering.
        self.drain_output(30).await?;
        let initial = self.region_text(x, y, width, height);
        let deadline = tokio::time::Instant::now() + timeout;

        loop {
            // Feed the parser what the child has written, checking the region
            // after every chunk so the first change is the one reported.
            if self
                .feed_pending_output(|runner| runner.region_text(x, y, width, height) != initial)
                .await
            {
                return Ok(self.region_text(x, y, width, height));
            }

            if tokio::time::Instant::now() >= deadline {
                anyhow::bail!(
                    "Timed out after {:?} waiting for region change at ({}, {}) {}x{}.\n\
                     Region content (unchanged): {:?}",
                    timeout,
                    x,
                    y,
                    width,
                    height,
                    initial,
                );
            }

            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Poll the PTY output until `text` appears on screen or `timeout` expires.
    ///
    /// This is the primary synchronization primitive for PTY-level integration
    /// tests.  The loop reads output in 50 ms intervals, feeds it to the vt100
    /// parser, and checks `screen().contents()` for the expected substring.
    ///
    /// Returns `Ok(())` on match, or an error if the timeout elapses without
    /// the text appearing.
    pub async fn wait_for_text(&mut self, text: &str, timeout: Duration) -> Result<()> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            // Feed the parser what the child has written, checking the screen
            // after every chunk. A read error (EOF etc.) or no output yet just
            // ends this round; the loop keeps trying until the timeout.
            if self
                .feed_pending_output(|runner| {
                    runner.vt100_parser.screen().contents().contains(text)
                })
                .await
            {
                return Ok(());
            }

            if tokio::time::Instant::now() >= deadline {
                let screen = self.vt100_parser.screen().contents();
                anyhow::bail!(
                    "Timed out after {:?} waiting for text {:?} on screen.\n\
                     Current screen contents:\n{}",
                    timeout,
                    text,
                    screen,
                );
            }

            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[cfg(test)]
mod exit_status_tests {
    use super::exit_code_from_status;

    #[test]
    fn reads_the_code_out_of_an_exited_status() {
        assert_eq!(exit_code_from_status("Exited(Pid(21423), 0)"), 0);
        assert_eq!(exit_code_from_status("Exited(Pid(7), 2)"), 2);
        assert_eq!(exit_code_from_status("Exited(Pid(7), 101)"), 101);
    }

    #[test]
    fn a_status_without_a_code_is_not_reported_as_success() {
        // A signal death and an unparseable status must not read as 0; a test
        // asserting `code == 0` would otherwise pass for a crashed child.
        assert_eq!(
            exit_code_from_status("Signaled(Pid(7), SIGKILL, false)"),
            -1
        );
        assert_eq!(exit_code_from_status("StillAlive"), -1);
        assert_eq!(exit_code_from_status(""), -1);
    }
}
