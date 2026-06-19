// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop {sr-start,sr-stop,sr-get-speech,sr-last-utterance,
//! sr-navigate,sr-speak-element,sr-assert-speech}` — Linux screen-reader
//! speech capture and assertion commands.
//!
//! This module implements milestones M2.g1 (speech-dispatcher output module
//! integration), M2.g2 (public `desktop_sr_*` CLI tools), and M2.g3
//! (Appium + Orca concurrency contract).
//!
//! # Architecture
//!
//! A small Python speech-dispatcher output module
//! (`fixtures/computer-use/speech-dispatcher/ah-agent-harbor.py`) receives
//! utterances from speech-dispatcher and writes them as NDJSON over a Unix
//! domain socket.  The [`SpeechCaptureManager`] connects to that socket,
//! reads events into a thread-safe buffer, and exposes query / assertion
//! helpers consumed by the seven CLI commands below.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

use ah_domain_types::desktop_protocol::DesktopResult;
use ah_domain_types::speech_events::{NavigationDirection, SpeechEvent, SpeechEventKind};
use anyhow::{Context, Result};
use clap::Args;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------
// Shared speech event buffer (M2.g3 concurrency contract)
// ---------------------------------------------------------------------------

/// Thread-safe, append-only buffer of captured speech events.
///
/// Both the background reader task and the CLI query commands share this
/// buffer via `Arc`.  Appium automation running concurrently in another
/// process can rely on timestamps and sequence numbers to correlate
/// actions with speech output.
#[derive(Debug, Clone, Default)]
pub struct SpeechEventBuffer {
    inner: Arc<Mutex<Vec<SpeechEvent>>>,
}

impl SpeechEventBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append an event (called from the reader task).
    pub fn push(&self, event: SpeechEvent) {
        self.inner.lock().expect("speech buffer lock poisoned").push(event);
    }

    /// Snapshot of all events collected so far.
    pub fn snapshot(&self) -> Vec<SpeechEvent> {
        self.inner.lock().expect("speech buffer lock poisoned").clone()
    }

    /// Most recent event, if any.
    pub fn last(&self) -> Option<SpeechEvent> {
        self.inner.lock().expect("speech buffer lock poisoned").last().cloned()
    }

    /// Filter events by kind.
    pub fn filter_by_kind(&self, kind: &SpeechEventKind) -> Vec<SpeechEvent> {
        self.inner
            .lock()
            .expect("speech buffer lock poisoned")
            .iter()
            .filter(|e| &e.kind == kind)
            .cloned()
            .collect()
    }

    /// Return `true` if any event's text contains `needle` (case-insensitive).
    pub fn contains_text(&self, needle: &str) -> bool {
        let needle_lower = needle.to_lowercase();
        self.inner
            .lock()
            .expect("speech buffer lock poisoned")
            .iter()
            .any(|e| e.text.to_lowercase().contains(&needle_lower))
    }

    /// Clear all events.
    pub fn clear(&self) {
        self.inner.lock().expect("speech buffer lock poisoned").clear();
    }

    /// Number of buffered events.
    pub fn len(&self) -> usize {
        self.inner.lock().expect("speech buffer lock poisoned").len()
    }

    /// Whether the buffer is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

// ---------------------------------------------------------------------------
// Speech capture manager
// ---------------------------------------------------------------------------

/// Default Unix socket path used by the speech-dispatcher output module.
const DEFAULT_SOCKET_PATH: &str = "/tmp/ah-speech-dispatcher.sock";

/// Manages the lifecycle of Orca + speech-dispatcher capture.
///
/// The manager:
/// 1. Launches Orca with the custom speech-dispatcher output module.
/// 2. Connects to the Unix socket and spawns a background reader task.
/// 3. Buffers incoming [`SpeechEvent`]s for later query / assertion.
///
/// The background task is cancelled on [`SpeechCaptureManager::stop`].
#[cfg(unix)]
pub struct SpeechCaptureManager {
    buffer: SpeechEventBuffer,
    socket_path: PathBuf,
    /// Handle to the background reader task (if running).
    reader_handle: Option<tokio::task::JoinHandle<()>>,
    /// Handle to the Orca child process (if we started it).
    orca_process: Option<tokio::process::Child>,
}

#[cfg(unix)]
impl SpeechCaptureManager {
    pub fn new(socket_path: Option<PathBuf>) -> Self {
        Self {
            buffer: SpeechEventBuffer::new(),
            socket_path: socket_path.unwrap_or_else(|| PathBuf::from(DEFAULT_SOCKET_PATH)),
            reader_handle: None,
            orca_process: None,
        }
    }

    /// Start Orca with the custom output module and begin capture.
    pub async fn start(&mut self) -> Result<()> {
        // 1. Ensure the socket file does not already exist.
        if self.socket_path.exists() {
            std::fs::remove_file(&self.socket_path)
                .context("failed to remove stale speech socket")?;
        }

        // 2. Create the Unix listener *before* launching Orca so the
        //    output module can connect immediately.
        let listener = tokio::net::UnixListener::bind(&self.socket_path)
            .context("failed to bind speech capture socket")?;

        // 3. Launch Orca with the AH output module.
        //    speech-dispatcher must be configured to route to the
        //    ah-agent-harbor module, which writes NDJSON to our socket.
        let orca = tokio::process::Command::new("orca")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .context("failed to launch Orca screen reader — is it installed?")?;
        self.orca_process = Some(orca);

        // 4. Spawn the reader task.
        let buf = self.buffer.clone();
        let handle = tokio::spawn(async move {
            Self::reader_loop(listener, buf).await;
        });
        self.reader_handle = Some(handle);

        Ok(())
    }

    /// Background loop: accept a single client (the output module) and
    /// read NDJSON lines until EOF or cancellation.
    async fn reader_loop(listener: tokio::net::UnixListener, buffer: SpeechEventBuffer) {
        // Accept one connection from the speech-dispatcher output module.
        let stream = match listener.accept().await {
            Ok((stream, _addr)) => stream,
            Err(e) => {
                tracing::error!("speech capture: accept failed: {e}");
                return;
            }
        };

        let reader = tokio::io::BufReader::new(stream);
        use tokio::io::AsyncBufReadExt;
        let mut lines = reader.lines();

        while let Ok(Some(line)) = lines.next_line().await {
            if line.is_empty() {
                continue;
            }
            match serde_json::from_str::<SpeechEvent>(&line) {
                Ok(event) => {
                    tracing::debug!(seq = event.seq, text = %event.text, "speech event captured");
                    buffer.push(event);
                }
                Err(e) => {
                    tracing::warn!("speech capture: malformed NDJSON line: {e}");
                }
            }
        }

        tracing::info!("speech capture reader: connection closed");
    }

    /// Stop capture: kill the reader task and Orca process.
    pub async fn stop(&mut self) -> Result<()> {
        if let Some(handle) = self.reader_handle.take() {
            handle.abort();
            let _ = handle.await;
        }

        if let Some(mut child) = self.orca_process.take() {
            let _ = child.kill().await;
        }

        // Clean up socket.
        if self.socket_path.exists() {
            let _ = std::fs::remove_file(&self.socket_path);
        }

        Ok(())
    }

    /// Reference to the event buffer.
    pub fn buffer(&self) -> &SpeechEventBuffer {
        &self.buffer
    }
}

// ---------------------------------------------------------------------------
// Concurrent speech capture wrapper (M2.g3)
// ---------------------------------------------------------------------------

#[cfg(unix)]
/// Provides synchronised access to speech capture that can run alongside
/// Appium automation without missed actions or corrupted speech capture.
///
/// # Concurrency contract
///
/// * The capture reader runs on a dedicated Tokio task.
/// * The event buffer uses `Arc<Mutex<…>>` — lock contention is minimal
///   because the reader only holds the lock briefly to append, and query
///   commands clone the snapshot.
/// * Timestamps on events allow post-hoc correlation with Appium action
///   logs.
pub struct ConcurrentSpeechCapture {
    manager: SpeechCaptureManager,
}

#[cfg(unix)]
impl ConcurrentSpeechCapture {
    pub fn new(socket_path: Option<PathBuf>) -> Self {
        Self {
            manager: SpeechCaptureManager::new(socket_path),
        }
    }

    pub async fn start(&mut self) -> Result<()> {
        self.manager.start().await
    }

    pub async fn stop(&mut self) -> Result<()> {
        self.manager.stop().await
    }

    pub fn buffer(&self) -> &SpeechEventBuffer {
        self.manager.buffer()
    }
}

// ---------------------------------------------------------------------------
// CLI arg structs
// ---------------------------------------------------------------------------

/// Start speech capture (launch Orca with custom output module).
#[derive(Args, Clone, Debug)]
pub struct SrStartArgs {
    /// Path to the Unix socket for speech-dispatcher NDJSON output.
    #[arg(long, default_value = DEFAULT_SOCKET_PATH)]
    pub socket: PathBuf,

    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,
}

/// Stop speech capture.
#[derive(Args, Clone, Debug)]
pub struct SrStopArgs {
    /// Path to the Unix socket for speech-dispatcher NDJSON output.
    #[arg(long, default_value = DEFAULT_SOCKET_PATH)]
    pub socket: PathBuf,

    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,
}

/// Get all captured speech events.
#[derive(Args, Clone, Debug)]
pub struct SrGetSpeechArgs {
    /// Path to the Unix socket for speech-dispatcher NDJSON output.
    #[arg(long, default_value = DEFAULT_SOCKET_PATH)]
    pub socket: PathBuf,

    /// Filter by event kind (navigation, announcement, alert, read_all, label, state).
    #[arg(long)]
    pub kind: Option<String>,

    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,
}

/// Get the most recent utterance.
#[derive(Args, Clone, Debug)]
pub struct SrLastUtteranceArgs {
    /// Path to the Unix socket for speech-dispatcher NDJSON output.
    #[arg(long, default_value = DEFAULT_SOCKET_PATH)]
    pub socket: PathBuf,

    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,
}

/// Send a navigation command to Orca (next, previous, read_all).
#[derive(Args, Clone, Debug)]
pub struct SrNavigateArgs {
    /// Direction: next, previous, or read_all.
    pub direction: String,

    /// Target application name.
    #[arg(long)]
    pub app: Option<String>,

    /// Existing desktop session ID or friendly name.
    #[arg(long)]
    pub session: Option<String>,

    /// Create a fresh desktop lifecycle session before running the command.
    #[arg(long = "new")]
    pub new_session: bool,

    /// Appium server endpoint.
    #[arg(long, default_value = "http://127.0.0.1:4723")]
    pub endpoint: String,

    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,
}

/// Speak a specific element via AT-SPI.
#[derive(Args, Clone, Debug)]
pub struct SrSpeakElementArgs {
    /// Element path (e.g., "/app/frame[0]/push button[0]").
    pub path: String,

    /// Target application name.
    #[arg(long)]
    pub app: Option<String>,

    /// Existing desktop session ID or friendly name.
    #[arg(long)]
    pub session: Option<String>,

    /// Create a fresh desktop lifecycle session before running the command.
    #[arg(long = "new")]
    pub new_session: bool,

    /// Appium server endpoint.
    #[arg(long, default_value = "http://127.0.0.1:4723")]
    pub endpoint: String,

    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,
}

/// Assert expected text was spoken.
#[derive(Args, Clone, Debug)]
pub struct SrAssertSpeechArgs {
    /// Expected text (substring match, case-insensitive).
    pub expected: String,

    /// Path to the Unix socket for speech-dispatcher NDJSON output.
    #[arg(long, default_value = DEFAULT_SOCKET_PATH)]
    pub socket: PathBuf,

    /// Timeout in seconds to wait for the expected speech.
    #[arg(long, default_value = "5")]
    pub timeout: u64,

    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,
}

// ---------------------------------------------------------------------------
// Command implementations
// ---------------------------------------------------------------------------

impl SrStartArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            anyhow::bail!("desktop sr-start is only supported on Linux");
        }

        #[cfg(target_os = "linux")]
        {
            let mut capture = ConcurrentSpeechCapture::new(Some(self.socket.clone()));
            capture.start().await?;

            // Write a PID file so sr-stop can find the process.
            let pid_path = self.socket.with_extension("pid");
            std::fs::write(&pid_path, std::process::id().to_string())
                .context("failed to write speech capture PID file")?;

            if self.json {
                let dr = DesktopResult {
                    session_id: String::new(),
                    command: "desktop_sr_start".into(),
                    success: true,
                    data: Some(serde_json::json!({
                        "socket": self.socket.display().to_string(),
                        "status": "capturing",
                    })),
                    error: None,
                };
                println!("{}", serde_json::to_string_pretty(&dr)?);
            } else {
                println!("Speech capture started. Socket: {}", self.socket.display());
            }

            // Keep running until interrupted (the reader task is in the background).
            // In production this would be daemonised; for now we wait.
            tokio::signal::ctrl_c().await?;
            capture.stop().await?;

            // Clean up PID file.
            let _ = std::fs::remove_file(&pid_path);
            Ok(())
        }
    }
}

impl SrStopArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            anyhow::bail!("desktop sr-stop is only supported on Linux");
        }

        #[cfg(target_os = "linux")]
        {
            let pid_path = self.socket.with_extension("pid");
            if pid_path.exists() {
                let pid_str =
                    std::fs::read_to_string(&pid_path).context("failed to read PID file")?;
                if let Ok(pid) = pid_str.trim().parse::<i32>() {
                    // Send SIGTERM to the capture process.
                    unsafe {
                        libc::kill(pid, libc::SIGTERM);
                    }
                }
                let _ = std::fs::remove_file(&pid_path);
            }

            // Also kill any Orca process we may have spawned.
            let _ = tokio::process::Command::new("pkill").args(["-f", "orca"]).status().await;

            // Clean up socket.
            if self.socket.exists() {
                let _ = std::fs::remove_file(&self.socket);
            }

            if self.json {
                let dr = DesktopResult {
                    session_id: String::new(),
                    command: "desktop_sr_stop".into(),
                    success: true,
                    data: Some(serde_json::json!({ "status": "stopped" })),
                    error: None,
                };
                println!("{}", serde_json::to_string_pretty(&dr)?);
            } else {
                println!("Speech capture stopped.");
            }
            Ok(())
        }
    }
}

impl SrGetSpeechArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            anyhow::bail!("desktop sr-get-speech is only supported on Linux");
        }

        #[cfg(target_os = "linux")]
        {
            let events = read_events_from_log(&self.socket)?;

            let filtered = if let Some(ref kind_str) = self.kind {
                let kind: SpeechEventKind = serde_json::from_str(&format!("\"{kind_str}\""))
                    .context("invalid event kind filter")?;
                events.into_iter().filter(|e| e.kind == kind).collect()
            } else {
                events
            };

            if self.json {
                let dr = DesktopResult {
                    session_id: String::new(),
                    command: "desktop_sr_get_speech".into(),
                    success: true,
                    data: Some(serde_json::to_value(&filtered)?),
                    error: None,
                };
                println!("{}", serde_json::to_string_pretty(&dr)?);
            } else {
                if filtered.is_empty() {
                    println!("No speech events captured.");
                } else {
                    for event in &filtered {
                        println!(
                            "[{}] seq={} kind={:?}: {}",
                            event.timestamp, event.seq, event.kind, event.text
                        );
                    }
                    println!("\nTotal: {} event(s)", filtered.len());
                }
            }
            Ok(())
        }
    }
}

impl SrLastUtteranceArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            anyhow::bail!("desktop sr-last-utterance is only supported on Linux");
        }

        #[cfg(target_os = "linux")]
        {
            let events = read_events_from_log(&self.socket)?;
            let last = events.last().cloned();

            if self.json {
                let dr = DesktopResult {
                    session_id: String::new(),
                    command: "desktop_sr_last_utterance".into(),
                    success: true,
                    data: Some(serde_json::to_value(&last)?),
                    error: None,
                };
                println!("{}", serde_json::to_string_pretty(&dr)?);
            } else {
                match last {
                    Some(event) => println!("{}", event.text),
                    None => println!("No speech events captured."),
                }
            }
            Ok(())
        }
    }
}

impl SrNavigateArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            anyhow::bail!("desktop sr-navigate is only supported on Linux");
        }

        #[cfg(target_os = "linux")]
        {
            let direction: NavigationDirection =
                self.direction.parse().map_err(|e: String| anyhow::anyhow!(e))?;

            // Map navigation directions to Orca keyboard shortcuts.
            let key_combo = match direction {
                NavigationDirection::Next => "Tab",
                NavigationDirection::Previous => "shift+Tab",
                NavigationDirection::ReadAll => "KP_Add", // Orca read-all
            };

            // Use the existing key-press infrastructure via Appium.
            use super::actions::build_key_actions_payload;
            use super::tree::appium_client::AppiumClient;

            let target = super::session::resolve_or_create_target_session(
                self.session.as_deref(),
                self.new_session,
                &self.endpoint,
            )
            .await?;

            if target.is_mock() {
                if self.json {
                    let dr = DesktopResult {
                        session_id: target.entity.id,
                        command: "desktop_sr_navigate".into(),
                        success: true,
                        data: Some(serde_json::json!({
                            "direction": direction.to_string(),
                            "mock": true,
                        })),
                        error: None,
                    };
                    println!("{}", serde_json::to_string_pretty(&dr)?);
                } else {
                    println!("Navigated: {direction}");
                }
                return Ok(());
            }

            let client = AppiumClient::new(target.endpoint());
            client.check_status().await?;
            let webdriver_session_id = client.create_session(self.app.as_deref()).await?;

            let payload = build_key_actions_payload(key_combo);
            let result = client.perform_actions(&webdriver_session_id, &payload).await;
            let _ = client.delete_session(&webdriver_session_id).await;

            match result {
                Ok(()) => {
                    if self.json {
                        let dr = DesktopResult {
                            session_id: target.entity.id,
                            command: "desktop_sr_navigate".into(),
                            success: true,
                            data: Some(serde_json::json!({
                                "direction": direction.to_string(),
                                "webdriver_session_id": webdriver_session_id,
                            })),
                            error: None,
                        };
                        println!("{}", serde_json::to_string_pretty(&dr)?);
                    } else {
                        println!("Navigated: {direction}");
                    }
                    Ok(())
                }
                Err(e) => {
                    if self.json {
                        let dr = DesktopResult {
                            session_id: target.entity.id,
                            command: "desktop_sr_navigate".into(),
                            success: false,
                            data: None,
                            error: Some(ah_domain_types::desktop_protocol::DesktopError {
                                session_id: String::new(),
                                source: "orca".into(),
                                capability: "sr.navigate".into(),
                                code: "NAVIGATE_FAILED".into(),
                                message: e.to_string(),
                                recovery_hint: "Ensure Orca is running and Appium is available"
                                    .into(),
                            }),
                        };
                        println!("{}", serde_json::to_string_pretty(&dr)?);
                        Ok(())
                    } else {
                        Err(e)
                    }
                }
            }
        }
    }
}

impl SrSpeakElementArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            anyhow::bail!("desktop sr-speak-element is only supported on Linux");
        }

        #[cfg(target_os = "linux")]
        {
            use super::actions::path_to_xpath;
            use super::tree::appium_client::AppiumClient;

            let target = super::session::resolve_or_create_target_session(
                self.session.as_deref(),
                self.new_session,
                &self.endpoint,
            )
            .await?;

            if target.is_mock() {
                if self.json {
                    let dr = DesktopResult {
                        session_id: target.entity.id,
                        command: "desktop_sr_speak_element".into(),
                        success: true,
                        data: Some(serde_json::json!({
                            "path": self.path,
                            "mock": true,
                        })),
                        error: None,
                    };
                    println!("{}", serde_json::to_string_pretty(&dr)?);
                } else {
                    println!("Spoke element at '{}'.", self.path);
                }
                return Ok(());
            }

            let client = AppiumClient::new(target.endpoint());
            client.check_status().await?;
            let webdriver_session_id = client.create_session(self.app.as_deref()).await?;

            let result = async {
                let xpath = path_to_xpath(&self.path);
                let element_id =
                    client.find_element_by_xpath(&webdriver_session_id, &xpath).await?;
                // Clicking the element causes Orca to announce it.
                client.click_element(&webdriver_session_id, &element_id).await?;
                Ok::<_, anyhow::Error>(())
            }
            .await;

            let _ = client.delete_session(&webdriver_session_id).await;

            match result {
                Ok(()) => {
                    if self.json {
                        let dr = DesktopResult {
                            session_id: target.entity.id,
                            command: "desktop_sr_speak_element".into(),
                            success: true,
                            data: Some(serde_json::json!({
                                "path": self.path,
                                "webdriver_session_id": webdriver_session_id,
                            })),
                            error: None,
                        };
                        println!("{}", serde_json::to_string_pretty(&dr)?);
                    } else {
                        println!("Spoke element at '{}'.", self.path);
                    }
                    Ok(())
                }
                Err(e) => {
                    if self.json {
                        let dr = DesktopResult {
                            session_id: target.entity.id,
                            command: "desktop_sr_speak_element".into(),
                            success: false,
                            data: None,
                            error: Some(ah_domain_types::desktop_protocol::DesktopError {
                                session_id: String::new(),
                                source: "orca".into(),
                                capability: "sr.speak".into(),
                                code: "SPEAK_FAILED".into(),
                                message: e.to_string(),
                                recovery_hint: "Re-read the tree and verify the element path"
                                    .into(),
                            }),
                        };
                        println!("{}", serde_json::to_string_pretty(&dr)?);
                        Ok(())
                    } else {
                        Err(e)
                    }
                }
            }
        }
    }
}

impl SrAssertSpeechArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            anyhow::bail!("desktop sr-assert-speech is only supported on Linux");
        }

        #[cfg(target_os = "linux")]
        {
            let deadline =
                tokio::time::Instant::now() + tokio::time::Duration::from_secs(self.timeout);
            let needle = self.expected.to_lowercase();

            loop {
                let events = read_events_from_log(&self.socket)?;
                let found = events.iter().any(|e| e.text.to_lowercase().contains(&needle));

                if found {
                    if self.json {
                        let dr = DesktopResult {
                            session_id: String::new(),
                            command: "desktop_sr_assert_speech".into(),
                            success: true,
                            data: Some(serde_json::json!({
                                "expected": self.expected,
                                "matched": true,
                            })),
                            error: None,
                        };
                        println!("{}", serde_json::to_string_pretty(&dr)?);
                    } else {
                        println!("Assertion passed: found '{}'.", self.expected);
                    }
                    return Ok(());
                }

                if tokio::time::Instant::now() >= deadline {
                    let msg = format!(
                        "Assertion failed: '{}' not found in {} captured event(s) within {}s timeout",
                        self.expected,
                        events.len(),
                        self.timeout,
                    );
                    if self.json {
                        let dr = DesktopResult {
                            session_id: String::new(),
                            command: "desktop_sr_assert_speech".into(),
                            success: false,
                            data: None,
                            error: Some(ah_domain_types::desktop_protocol::DesktopError {
                                session_id: String::new(),
                                source: "speech_capture".into(),
                                capability: "sr.assert".into(),
                                code: "ASSERT_TIMEOUT".into(),
                                message: msg,
                                recovery_hint:
                                    "Check that speech capture is running and the expected text is correct"
                                        .into(),
                            }),
                        };
                        println!("{}", serde_json::to_string_pretty(&dr)?);
                        return Ok(());
                    } else {
                        anyhow::bail!("{msg}");
                    }
                }

                tokio::time::sleep(tokio::time::Duration::from_millis(250)).await;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Read captured events from the NDJSON log file that the output module
/// appends alongside the socket.
///
/// The output module writes to `<socket_path>.log` as a persistent log
/// so that query commands can read events even across process boundaries.
#[cfg(target_os = "linux")]
fn read_events_from_log(socket_path: &std::path::Path) -> Result<Vec<SpeechEvent>> {
    let log_path = socket_path.with_extension("log");
    if !log_path.exists() {
        return Ok(Vec::new());
    }

    let contents = std::fs::read_to_string(&log_path)
        .with_context(|| format!("failed to read speech log at {}", log_path.display()))?;

    let mut events = Vec::new();
    for line in contents.lines() {
        if line.is_empty() {
            continue;
        }
        match serde_json::from_str::<SpeechEvent>(line) {
            Ok(ev) => events.push(ev),
            Err(e) => tracing::warn!("malformed NDJSON in speech log: {e}"),
        }
    }
    Ok(events)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_push_and_snapshot() {
        let buf = SpeechEventBuffer::new();
        assert!(buf.is_empty());

        buf.push(SpeechEvent {
            text: "hello".into(),
            kind: SpeechEventKind::Announcement,
            source: "orca".into(),
            timestamp: "2025-06-01T00:00:00Z".into(),
            seq: 1,
        });

        assert_eq!(buf.len(), 1);
        let snap = buf.snapshot();
        assert_eq!(snap[0].text, "hello");
    }

    #[test]
    fn buffer_last() {
        let buf = SpeechEventBuffer::new();
        assert!(buf.last().is_none());

        for i in 1..=3 {
            buf.push(SpeechEvent {
                text: format!("event {i}"),
                kind: SpeechEventKind::Navigation,
                source: "orca".into(),
                timestamp: format!("2025-06-01T00:00:0{i}Z"),
                seq: i,
            });
        }

        assert_eq!(buf.last().unwrap().text, "event 3");
    }

    #[test]
    fn buffer_filter_by_kind() {
        let buf = SpeechEventBuffer::new();
        buf.push(SpeechEvent {
            text: "nav".into(),
            kind: SpeechEventKind::Navigation,
            source: "orca".into(),
            timestamp: "t1".into(),
            seq: 1,
        });
        buf.push(SpeechEvent {
            text: "alert".into(),
            kind: SpeechEventKind::Alert,
            source: "orca".into(),
            timestamp: "t2".into(),
            seq: 2,
        });
        buf.push(SpeechEvent {
            text: "nav2".into(),
            kind: SpeechEventKind::Navigation,
            source: "orca".into(),
            timestamp: "t3".into(),
            seq: 3,
        });

        let nav_events = buf.filter_by_kind(&SpeechEventKind::Navigation);
        assert_eq!(nav_events.len(), 2);
        assert_eq!(nav_events[0].text, "nav");
        assert_eq!(nav_events[1].text, "nav2");
    }

    #[test]
    fn buffer_contains_text_case_insensitive() {
        let buf = SpeechEventBuffer::new();
        buf.push(SpeechEvent {
            text: "Login Button".into(),
            kind: SpeechEventKind::Label,
            source: "orca".into(),
            timestamp: "t1".into(),
            seq: 1,
        });

        assert!(buf.contains_text("login"));
        assert!(buf.contains_text("LOGIN BUTTON"));
        assert!(buf.contains_text("Button"));
        assert!(!buf.contains_text("submit"));
    }

    #[test]
    fn buffer_clear() {
        let buf = SpeechEventBuffer::new();
        buf.push(SpeechEvent {
            text: "x".into(),
            kind: SpeechEventKind::Announcement,
            source: "orca".into(),
            timestamp: "t".into(),
            seq: 1,
        });
        assert_eq!(buf.len(), 1);
        buf.clear();
        assert!(buf.is_empty());
    }

    #[test]
    fn concurrent_buffer_access() {
        use std::thread;

        let buf = SpeechEventBuffer::new();
        let mut handles = Vec::new();

        for i in 0..10 {
            let buf_clone = buf.clone();
            handles.push(thread::spawn(move || {
                buf_clone.push(SpeechEvent {
                    text: format!("thread-{i}"),
                    kind: SpeechEventKind::Announcement,
                    source: "orca".into(),
                    timestamp: format!("t{i}"),
                    seq: i,
                });
            }));
        }

        for h in handles {
            h.join().unwrap();
        }

        assert_eq!(buf.len(), 10);
    }
}
