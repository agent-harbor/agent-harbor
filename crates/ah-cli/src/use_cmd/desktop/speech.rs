// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop {sr-start,sr-stop,sr-get-speech,sr-last-utterance,
//! sr-navigate,sr-speak-element,sr-assert-speech}` — screen-reader speech
//! capture and assertion commands.
//!
//! This module implements milestones M2.g1 (speech-dispatcher output module
//! integration), M2.g2 (public `desktop_sr_*` CLI tools), M2.g3
//! (Appium + Orca concurrency contract), M3.b1 (the macOS custom speech
//! synthesis provider) and M3.b2 (the macOS notification fallback).
//!
//! # Architecture
//!
//! Both platforms use the same shape: a *tap* installed where the speech
//! would be synthesised, writing normalized [`SpeechEvent`]s as NDJSON to a
//! Unix domain socket and appending the same lines to `<socket>.log` so that
//! query commands can read a capture from a different process.
//!
//! * **Linux** — a speech-dispatcher output module,
//!   `fixtures/computer-use/speech-dispatcher/ah-agent-harbor.py`, fed by
//!   Orca.
//! * **macOS** — a custom speech *synthesis provider*,
//!   `fixtures/computer-use/speech-provider/ah_speech_provider.m`: an
//!   `AVSpeechSynthesisProviderAudioUnit` packaged as a
//!   `com.apple.AudioUnit-Speech` app extension, which publishes a voice that
//!   VoiceOver (or any `AVSpeechSynthesizer` client) can be pointed at.
//! * **macOS, fallback** — an `AXObserver` on
//!   `kAXAnnouncementRequestedNotification`, selected by `--backend
//!   notification`. It is *not* a general speech tap: it sees only the
//!   announcements an application posts on purpose, never VoiceOver's own
//!   readout. It exists because the provider API is `macos(13.0)` while the
//!   announcement notification is `macos(10.7)`. See
//!   [`super::macos_announcements`] and [`resolve_macos_speech_backend`].
//!
//! The wire schema is identical on both, deliberately: the same `text`,
//! `kind`, `source`, `timestamp` and `seq` fields, differing only in the
//! `source` value (`orca` vs `voiceover`). [`SpeechCaptureManager`] connects
//! to the socket, reads events into a thread-safe buffer, and exposes query /
//! assertion helpers consumed by the CLI commands below.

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

/// Default Unix socket path used by the Linux speech-dispatcher output module.
#[cfg(not(target_os = "macos"))]
const DEFAULT_SOCKET_PATH: &str = "/tmp/ah-speech-dispatcher.sock";

/// Default Unix socket path used by the macOS speech synthesis provider.
///
/// Must stay equal to `kAHDefaultSocketPath` in
/// `fixtures/computer-use/speech-provider/ah_speech_provider.m`: an app
/// extension inherits no environment from whoever started the capture, so a
/// compiled-in default is the only thing that lets the tap write somewhere
/// useful before `sr-start` has published a configuration.
#[cfg(target_os = "macos")]
const DEFAULT_SOCKET_PATH: &str = "/tmp/ah-speech-voiceover.sock";

/// File the macOS speech provider extension reads its capture configuration
/// from (`{"socket": "<path>"}`).
///
/// Must stay equal to `kAHConfigPath` in `ah_speech_provider.m`.
#[cfg(target_os = "macos")]
const MACOS_PROVIDER_CONFIG_PATH: &str = "/tmp/ah-speech-provider.json";

// ---------------------------------------------------------------------------
// Which macOS capture path to use (M3.b2)
// ---------------------------------------------------------------------------

/// The two macOS speech-capture paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacosSpeechBackend {
    /// M3.b1: the `AVSpeechSynthesisProviderAudioUnit` app extension, selected
    /// as VoiceOver's primary voice. Captures everything VoiceOver says.
    Provider,
    /// M3.b2: an `AXObserver` on
    /// `kAXAnnouncementRequestedNotification`. Captures only the announcements
    /// applications post on purpose — see
    /// [`super::macos_announcements`] for the exact bound.
    Notification,
}

impl std::fmt::Display for MacosSpeechBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Provider => write!(f, "provider"),
            Self::Notification => write!(f, "notification"),
        }
    }
}

/// The macOS release that first shipped `AVSpeechSynthesisProviderAudioUnit`.
///
/// Read off the annotation in
/// `AVFAudio.framework/Headers/AVSpeechSynthesisProvider.h`:
/// `API_AVAILABLE(ios(16.0), macos(13.0), tvos(16.0))`. This is the floor the
/// whole notion of a "fallback for older managed test images" rests on: below
/// it there is no synthesis-provider API to register at all, while
/// `NSAccessibilityAnnouncementRequestedNotification` and
/// `AXObserverCreateWithInfoCallback` both go back to macOS 10.7.
pub const MACOS_PROVIDER_MIN_VERSION: (u32, u32) = (13, 0);

/// Pick the macOS capture path.
///
/// `requested` is the operator's `--backend` (`auto`, `provider`,
/// `notification`); `product_version` is `sw_vers -productVersion` for the host
/// the capture will run on.
///
/// The rules, in order:
///
/// 1. An explicit `provider` or `notification` always wins. The milestone's
///    test needs to force the fallback *on an image where the provider path
///    works*, so "auto picked provider for you" must never be unskippable.
/// 2. Otherwise the version decides, against [`MACOS_PROVIDER_MIN_VERSION`].
/// 3. An unreadable version falls back to `Provider` rather than guessing
///    `Notification`, because the provider path is the complete one: silently
///    degrading a working capture to "announcements only" would look exactly
///    like a screen reader that had gone quiet.
pub fn resolve_macos_speech_backend(
    requested: Option<&str>,
    product_version: Option<&str>,
) -> Result<MacosSpeechBackend> {
    match requested.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("provider") => return Ok(MacosSpeechBackend::Provider),
        Some("notification") => return Ok(MacosSpeechBackend::Notification),
        None | Some("") | Some("auto") => {}
        Some(other) => anyhow::bail!(
            "unknown speech backend '{other}'; expected auto, provider or notification"
        ),
    }

    let Some(version) = product_version.and_then(parse_macos_version) else {
        return Ok(MacosSpeechBackend::Provider);
    };
    if version >= MACOS_PROVIDER_MIN_VERSION {
        Ok(MacosSpeechBackend::Provider)
    } else {
        Ok(MacosSpeechBackend::Notification)
    }
}

/// `(major, minor)` from a `sw_vers -productVersion` string, or `None`.
///
/// Tolerates `13`, `13.0`, `13.0.1` and trailing whitespace; rejects anything
/// whose leading component is not a number, because a wrong guess here silently
/// selects the wrong capture path.
fn parse_macos_version(raw: &str) -> Option<(u32, u32)> {
    let mut parts = raw.trim().split('.');
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = match parts.next() {
        Some(part) => part.parse().ok()?,
        None => 0,
    };
    Some((major, minor))
}

// ---------------------------------------------------------------------------
// The screen-reader vocabulary each platform's `sr-*` verbs drive (M3.b3)
// ---------------------------------------------------------------------------

/// The keystroke that moves **VoiceOver's own cursor** in `direction`.
///
/// This is the macOS half of M3.b3's first deliverable, and the two platforms'
/// vocabularies are emphatically *not* interchangeable:
///
/// * **Orca** (Linux) rides ordinary keyboard focus, so `Tab` / `Shift-Tab`
///   move it and the numeric-keypad `+` starts "say all".
/// * **VoiceOver** (macOS) has a cursor of its own, moved with the VoiceOver
///   modifier — Control-Option — and the arrow keys: VO-→ next, VO-← previous.
///   "Read all" is VO-A.
///
/// A macOS `sr-navigate` built on `Tab` would be navigating the *application*
/// rather than the screen reader. That is not a pedantic distinction: it is
/// only VoiceOver's default "cursor tracks keyboard focus" setting that makes
/// the two look alike, and they come apart the moment the VoiceOver cursor
/// enters a region keyboard focus cannot reach (a static-text group, a table's
/// interaction mode) — at which point a Tab-driven `sr-navigate` silently moves
/// something else and reports success.
///
/// The returned string is fed to [`super::provider::press_key`], the same entry
/// point `ah desktop key` uses, so `sr-navigate` drives the real automation
/// substrate instead of a private second input path. Every combination is
/// re-parsed by the substrate's own parser in the unit tests below, so a
/// spelling this platform cannot press fails here rather than inside a guest.
pub fn voiceover_navigation_combo(direction: &NavigationDirection) -> &'static str {
    match direction {
        NavigationDirection::Next => "ctrl+alt+right",
        NavigationDirection::Previous => "ctrl+alt+left",
        NavigationDirection::ReadAll => "ctrl+alt+a",
    }
}

/// The `pkill -f` pattern `sr-stop` uses to stop this platform's screen reader.
///
/// `sr-stop` used to hunt for `orca` on *both* platforms, which on macOS meant
/// the one thing the verb exists to do — leave the machine without a screen
/// reader running — did not happen: VoiceOver belongs to launchd, the capture
/// process is killed by signal before it can run its own teardown, and nothing
/// else turns VoiceOver off. Worse than a no-op, `-f orca` is a *command-line
/// substring* match, so on a developer's Mac it can match an unrelated process
/// that merely mentions the word.
#[cfg(target_os = "macos")]
pub const SCREEN_READER_KILL_PATTERN: &str = "CoreServices/VoiceOver.app/Contents/MacOS/VoiceOver";

/// The `pkill -f` pattern `sr-stop` uses to stop this platform's screen reader.
#[cfg(not(target_os = "macos"))]
pub const SCREEN_READER_KILL_PATTERN: &str = "orca";

/// The command [`SpeechCaptureManager::stop`] runs to turn VoiceOver off.
///
/// **Not `VoiceOverStarter`.** Despite being documented as a toggle, running
/// the starter against a VoiceOver that is already up leaves the same pid
/// running and only re-logs "Launching VoiceOver from starter application" —
/// measured on macOS 26.5 across three consecutive invocations, which is why
/// `tests/computer-use/support/macos_voiceover_lib.sh`'s `voiceover_stop`
/// signals it too. Killing the process is what actually stops it, and launchd
/// does not bring it back.
///
/// `stop()` used the starter, so a capture that ran its own teardown left
/// VoiceOver speaking. That is a different code path from the one M3.b3 fixed
/// in `sr-stop` — which never reaches `stop()` at all, because the capture
/// process is killed by signal — and it survived that fix.
#[cfg(target_os = "macos")]
pub(crate) fn voiceover_teardown_argv() -> [&'static str; 3] {
    ["pkill", "-f", SCREEN_READER_KILL_PATTERN]
}

/// `sw_vers -productVersion` for this host.
#[cfg(target_os = "macos")]
fn macos_product_version() -> Option<String> {
    use ah_process_output::ReliableOutput;
    let out = std::process::Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .reliable_output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The VoiceOver on/off toggle. It is a toggle, not a start, so
/// [`voiceover_is_running`] gates every call to it.
#[cfg(target_os = "macos")]
const VOICEOVER_STARTER: &str =
    "/System/Library/CoreServices/VoiceOver.app/Contents/MacOS/VoiceOverStarter";

/// Whether VoiceOver is currently up.
#[cfg(target_os = "macos")]
fn voiceover_is_running() -> bool {
    std::process::Command::new("pgrep")
        .args(["-f", "CoreServices/VoiceOver.app/Contents/MacOS/VoiceOver"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Manages the lifecycle of screen-reader speech capture.
///
/// The manager:
/// 1. Binds the capture socket and makes the tap's configuration visible.
/// 2. Starts the platform's screen reader (Orca on Linux, VoiceOver on macOS).
/// 3. Spawns a background reader task that buffers incoming [`SpeechEvent`]s
///    for later query / assertion.
///
/// The background task is cancelled on [`SpeechCaptureManager::stop`].
#[cfg(unix)]
pub struct SpeechCaptureManager {
    buffer: SpeechEventBuffer,
    socket_path: PathBuf,
    /// Handle to the background reader task (if running).
    reader_handle: Option<tokio::task::JoinHandle<()>>,
    /// Handle to the screen-reader child process, when the platform gives us
    /// one to own. VoiceOver does not: `VoiceOverStarter` asks launchd to
    /// bring it up and exits, so on macOS this stays `None` and
    /// [`SpeechCaptureManager::stop`] toggles VoiceOver back off instead.
    screen_reader_process: Option<tokio::process::Child>,
}

#[cfg(unix)]
impl SpeechCaptureManager {
    pub fn new(socket_path: Option<PathBuf>) -> Self {
        Self {
            buffer: SpeechEventBuffer::new(),
            socket_path: socket_path.unwrap_or_else(|| PathBuf::from(DEFAULT_SOCKET_PATH)),
            reader_handle: None,
            screen_reader_process: None,
        }
    }

    /// Start the platform screen reader against the Agent Harbor tap and
    /// begin capture.
    pub async fn start(&mut self) -> Result<()> {
        // 1. Ensure the socket file does not already exist.
        if self.socket_path.exists() {
            std::fs::remove_file(&self.socket_path)
                .context("failed to remove stale speech socket")?;
        }

        // 2. Create the Unix listener *before* starting the screen reader so
        //    the tap can connect immediately.
        let listener = tokio::net::UnixListener::bind(&self.socket_path)
            .context("failed to bind speech capture socket")?;

        // 3. Start the screen reader.
        self.start_screen_reader().await?;

        // 4. Spawn the reader task.
        let buf = self.buffer.clone();
        let handle = tokio::spawn(async move {
            Self::reader_loop(listener, buf).await;
        });
        self.reader_handle = Some(handle);

        Ok(())
    }

    /// Bring up Orca (Linux) or VoiceOver (macOS).
    #[cfg(target_os = "linux")]
    async fn start_screen_reader(&mut self) -> Result<()> {
        // speech-dispatcher must be configured to route to the
        // ah-agent-harbor module, which writes NDJSON to our socket.
        let orca = tokio::process::Command::new("orca")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .context("failed to launch Orca screen reader — is it installed?")?;
        self.screen_reader_process = Some(orca);
        Ok(())
    }

    /// Bring up VoiceOver against the speech provider extension.
    ///
    /// Two things have to be true before VoiceOver starts, and neither can be
    /// passed to it as an argument:
    ///
    /// * the provider extension has to know where to write, which it learns
    ///   from [`MACOS_PROVIDER_CONFIG_PATH`] because an app extension
    ///   inherits no environment; and
    /// * both the configuration and the socket have to be reachable by the
    ///   extension, which runs as the *session* user under the App Sandbox
    ///   while `ah` may be running as root.
    #[cfg(target_os = "macos")]
    async fn start_screen_reader(&mut self) -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let config = serde_json::json!({ "socket": self.socket_path.display().to_string() });
        std::fs::write(
            MACOS_PROVIDER_CONFIG_PATH,
            serde_json::to_vec_pretty(&config)?,
        )
        .with_context(|| format!("failed to publish {MACOS_PROVIDER_CONFIG_PATH}"))?;
        std::fs::set_permissions(
            MACOS_PROVIDER_CONFIG_PATH,
            std::fs::Permissions::from_mode(0o644),
        )?;
        std::fs::set_permissions(&self.socket_path, std::fs::Permissions::from_mode(0o666))?;

        // VoiceOverStarter *toggles*, so starting it while VoiceOver is up
        // would silently turn capture off.
        if !voiceover_is_running() {
            let status = tokio::process::Command::new(VOICEOVER_STARTER)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .await
                .with_context(|| format!("failed to run {VOICEOVER_STARTER}"))?;
            if !status.success() {
                anyhow::bail!("{VOICEOVER_STARTER} exited with {status}");
            }
        }
        Ok(())
    }

    /// No screen reader is wired up on this platform.
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    async fn start_screen_reader(&mut self) -> Result<()> {
        anyhow::bail!("speech capture is only implemented for Linux and macOS")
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

    /// Stop capture: kill the reader task and the screen reader.
    pub async fn stop(&mut self) -> Result<()> {
        if let Some(handle) = self.reader_handle.take() {
            handle.abort();
            let _ = handle.await;
        }

        if let Some(mut child) = self.screen_reader_process.take() {
            let _ = child.kill().await;
        }

        // VoiceOver belongs to launchd rather than to us. It is stopped by
        // signal, *not* by re-running `VoiceOverStarter` — see
        // [`voiceover_teardown_argv`] for the measurement.
        #[cfg(target_os = "macos")]
        if voiceover_is_running() {
            let argv = voiceover_teardown_argv();
            let _ = tokio::process::Command::new(argv[0])
                .args(&argv[1..])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .await;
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

    /// macOS capture path: `auto` (default), `provider` (M3.b1) or
    /// `notification` (M3.b2, announcements only). Ignored on Linux, which has
    /// one tap.
    #[arg(long, default_value = "auto")]
    pub backend: String,

    /// Application whose announcements to observe. Required by, and only used
    /// by, the `notification` backend: AX notification delivery is per-process,
    /// so there is no desktop-wide announcement stream to subscribe to.
    #[arg(long)]
    pub app: Option<String>,

    /// Stop capturing after this many seconds instead of waiting for Ctrl-C.
    /// Required by the `notification` backend, whose run loop owns its thread.
    #[arg(long)]
    pub duration: Option<u64>,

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
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = &self;
            anyhow::bail!("desktop sr-start is only supported on Linux and macOS");
        }

        // The macOS fallback path (M3.b2) shares nothing with the socket-based
        // capture above: it is an AX observer, not a tap that a separate
        // process writes into, so it owns the whole command rather than
        // parameterising a step of it.
        #[cfg(target_os = "macos")]
        {
            if resolve_macos_speech_backend(
                Some(&self.backend),
                macos_product_version().as_deref(),
            )? == MacosSpeechBackend::Notification
            {
                return self.run_notification_capture().await;
            }
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            // The active capture path, reported to the caller.
            //
            // M3.b2 left this open deliberately: the two macOS paths are *not*
            // interchangeable — the provider hears everything VoiceOver says,
            // the notification observer only what an application posts on
            // purpose — so a caller that cannot see which one is running cannot
            // tell "the screen reader said nothing" from "this backend could
            // never have heard it". M3.b3 owns the `desktop_sr_*` surface, and
            // this is where it answers: every `sr-start` names its backend.
            #[cfg(target_os = "macos")]
            let backend = resolve_macos_speech_backend(
                Some(&self.backend),
                macos_product_version().as_deref(),
            )?
            .to_string();
            #[cfg(not(target_os = "macos"))]
            let backend = "speech-dispatcher".to_string();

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
                        "backend": backend,
                        "status": "capturing",
                    })),
                    error: None,
                };
                println!("{}", serde_json::to_string_pretty(&dr)?);
            } else {
                println!(
                    "Speech capture started ({backend}). Socket: {}",
                    self.socket.display()
                );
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

/// How long the notification backend captures for when `--duration` is absent.
///
/// Bounded rather than open-ended because the isolated-session dispatch runs
/// the capture as a one-shot LaunchAgent and waits for it to exit
/// (`DISPATCH_TIMEOUT` is 180s); an unbounded run there would be reported as a
/// dispatch timeout rather than as a capture.
#[cfg(target_os = "macos")]
const DEFAULT_NOTIFICATION_CAPTURE_SECONDS: u64 = 30;

#[cfg(target_os = "macos")]
impl SrStartArgs {
    /// The M3.b2 fallback: observe `kAXAnnouncementRequestedNotification` on
    /// one application for a bounded window and append every announcement to
    /// the same capture log the provider tap writes.
    ///
    /// Writing to the *same* log, in the *same* `SpeechEvent` shape, is what
    /// makes this a fallback rather than a second product: `sr-get-speech`,
    /// `sr-last-utterance` and `sr-assert-speech` are untouched and cannot tell
    /// which path produced an event.
    async fn run_notification_capture(self) -> Result<()> {
        use super::macos_announcements as announcements;

        let app = self.app.clone().ok_or_else(|| {
            anyhow::anyhow!(
                "desktop sr-start --backend notification needs --app: AX notification \
                 delivery is per-process, so there is no desktop-wide announcement \
                 stream to subscribe to"
            )
        })?;
        let seconds = self.duration.unwrap_or(DEFAULT_NOTIFICATION_CAPTURE_SECONDS);

        // On the managed executor image the Accessibility grant belongs to the
        // signed bundle identity, and only a launchd job inside the executor
        // account's Aqua session is attributed to it. An observer registered
        // from an SSH-attributed process gets kAXErrorAPIDisabled.
        if let Some(isolated) = super::macos_isolated::active()? {
            if !isolated.running_inside() {
                let stdout = isolated.dispatch(
                    &super::macos_isolated::sr_start_notification_argv(&app, seconds, &self.socket),
                )?;
                print!("{stdout}");
                return Ok(());
            }
        }

        let pid = announcements::resolve_app_pid(&app)?;
        let log_path = speech_log_path(&self.socket);
        // Seed from the capture already on disk, exactly as the provider tap
        // does: `seq` orders the capture, not the process.
        let mut seq = std::fs::read_to_string(&log_path)
            .map(|existing| existing.lines().filter(|l| !l.trim().is_empty()).count() as u64)
            .unwrap_or(0);

        let captured = tokio::task::spawn_blocking(move || {
            let mut events: Vec<SpeechEvent> = Vec::new();
            let count = announcements::observe_announcements(
                pid,
                std::time::Duration::from_secs(seconds),
                |raw| {
                    let text = announcements::normalize_announcement(&raw);
                    // A pure-control-character announcement normalizes away;
                    // publishing it would put a control character in the
                    // schema's `text`.
                    if text.is_empty() {
                        return;
                    }
                    seq += 1;
                    events.push(SpeechEvent {
                        kind: announcements::classify_kind(&text),
                        text,
                        // The platform tag the schema already carries. In this
                        // mode VoiceOver need not be running at all — the
                        // notification is a *request addressed to* an assistive
                        // application — but the source is still the macOS
                        // screen-reader channel, and a macOS-only third value
                        // would be a schema change M3.b3 has to answer for.
                        source: "voiceover".to_string(),
                        timestamp: chrono::Utc::now().to_rfc3339(),
                        seq,
                    });
                },
            )?;
            anyhow::Ok((count, events))
        })
        .await??;

        let (_delivered, events) = captured;
        // The log file is the only channel out of this capture. The notification
        // backend is a bounded, self-contained run with no long-lived manager to
        // hang an in-process buffer off, and `sr-get-speech` reads the log from a
        // separate process anyway -- so a buffer here would be written and then
        // dropped unread. Appending to the log is the whole durable step.
        append_events_to_log(&log_path, &events)?;

        if self.json {
            let dr = DesktopResult {
                session_id: String::new(),
                command: "desktop_sr_start".into(),
                success: true,
                data: Some(serde_json::json!({
                    "socket": self.socket.display().to_string(),
                    "log": log_path.display().to_string(),
                    "backend": MacosSpeechBackend::Notification.to_string(),
                    "app": app,
                    "durationSeconds": seconds,
                    "captured": events.len(),
                    "status": "completed",
                })),
                error: None,
            };
            println!("{}", serde_json::to_string_pretty(&dr)?);
        } else {
            println!(
                "Captured {} announcement(s) from {app} in {seconds}s. Log: {}",
                events.len(),
                log_path.display()
            );
        }
        Ok(())
    }
}

/// Append events to the capture log in the NDJSON spelling both taps use.
#[cfg(target_os = "macos")]
fn append_events_to_log(log_path: &std::path::Path, events: &[SpeechEvent]) -> Result<()> {
    use std::io::Write;

    if events.is_empty() {
        return Ok(());
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .with_context(|| format!("open the speech capture log {}", log_path.display()))?;
    for event in events {
        writeln!(file, "{}", serde_json::to_string(event)?)
            .with_context(|| format!("append to {}", log_path.display()))?;
    }
    Ok(())
}

impl SrStopArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = &self;
            anyhow::bail!("desktop sr-stop is only supported on Linux and macOS");
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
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

            // And stop the screen reader itself. The capture process above is
            // killed by signal, so it never reaches its own teardown — which is
            // why this is the only thing that turns VoiceOver off after a macOS
            // capture. See [`SCREEN_READER_KILL_PATTERN`].
            let _ = tokio::process::Command::new("pkill")
                .args(["-f", SCREEN_READER_KILL_PATTERN])
                .status()
                .await;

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
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = &self;
            anyhow::bail!("desktop sr-get-speech is only supported on Linux and macOS");
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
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
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = &self;
            anyhow::bail!("desktop sr-last-utterance is only supported on Linux and macOS");
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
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
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = &self;
            anyhow::bail!("desktop sr-navigate is only supported on Linux and macOS");
        }

        // macOS moves *VoiceOver's* cursor with VoiceOver's own modifier rather
        // than driving keyboard focus through Appium (see
        // [`voiceover_navigation_combo`]), and it presses that combination
        // through [`super::provider::press_key`] — the same routing `ah desktop
        // key` takes, into the isolated session's launchd job when the macOS
        // isolated backend is selected and straight at the CGEvent substrate
        // otherwise. `--app`, `--session`, `--new` and `--endpoint` are the
        // Appium session-management flags and have no meaning here.
        #[cfg(target_os = "macos")]
        {
            let direction: NavigationDirection =
                self.direction.parse().map_err(|e: String| anyhow::anyhow!(e))?;
            let combo = voiceover_navigation_combo(&direction);
            let result = super::provider::press_key(combo).await;

            match result {
                Ok(()) => {
                    if self.json {
                        let dr = DesktopResult {
                            session_id: String::new(),
                            command: "desktop_sr_navigate".into(),
                            success: true,
                            data: Some(serde_json::json!({
                                "direction": direction.to_string(),
                                "screenReader": "voiceover",
                                "keys": combo,
                            })),
                            error: None,
                        };
                        println!("{}", serde_json::to_string_pretty(&dr)?);
                    } else {
                        println!("Navigated: {direction} (VoiceOver {combo})");
                    }
                    Ok(())
                }
                Err(e) => {
                    if self.json {
                        let dr = DesktopResult {
                            session_id: String::new(),
                            command: "desktop_sr_navigate".into(),
                            success: false,
                            data: None,
                            error: Some(ah_domain_types::desktop_protocol::DesktopError {
                                session_id: String::new(),
                                source: "voiceover".into(),
                                capability: "sr.navigate".into(),
                                code: "NAVIGATE_FAILED".into(),
                                message: e.to_string(),
                                recovery_hint:
                                    "Ensure VoiceOver is running and this process is trusted for \
                                     Accessibility"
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
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = &self;
            anyhow::bail!("desktop sr-speak-element is only supported on Linux and macOS");
        }

        // macOS **focuses** the element rather than clicking it.
        //
        // Linux clicks because that is what makes Orca announce the widget; on
        // macOS the equivalent is a focus change, which VoiceOver follows and
        // reads out. Clicking would additionally *activate* the element — the
        // Linux implementation's one real wart — so a `sr-speak-element` aimed
        // at a "Delete" button would delete something in order to hear its
        // name. `provider::focus_element` is the same routing `ah desktop
        // focus` takes, isolated session included.
        #[cfg(target_os = "macos")]
        {
            let result = super::provider::focus_element(
                self.session.as_deref(),
                self.new_session,
                &self.endpoint,
                self.app.as_deref(),
                &self.path,
            )
            .await;

            match result {
                Ok(()) => {
                    if self.json {
                        let dr = DesktopResult {
                            session_id: String::new(),
                            command: "desktop_sr_speak_element".into(),
                            success: true,
                            data: Some(serde_json::json!({
                                "path": self.path,
                                "screenReader": "voiceover",
                                "via": "focus",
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
                            session_id: String::new(),
                            command: "desktop_sr_speak_element".into(),
                            success: false,
                            data: None,
                            error: Some(ah_domain_types::desktop_protocol::DesktopError {
                                session_id: String::new(),
                                source: "voiceover".into(),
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
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = &self;
            anyhow::bail!("desktop sr-assert-speech is only supported on Linux and macOS");
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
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

/// The NDJSON log a tap appends alongside its socket.
///
/// The `.log` suffix is *appended* to the whole socket path rather than
/// substituted for its extension: both taps spell it that way
/// (`LOG_PATH = SOCKET_PATH + ".log"` in the speech-dispatcher module,
/// `[_socketPath stringByAppendingString:@".log"]` in the macOS provider), so
/// the default socket `…/ah-speech-voiceover.sock` is logged to
/// `…/ah-speech-voiceover.sock.log`, not `…/ah-speech-voiceover.log`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn speech_log_path(socket_path: &std::path::Path) -> PathBuf {
    PathBuf::from(format!("{}.log", socket_path.display()))
}

/// Read captured events from the NDJSON log file that the tap appends
/// alongside the socket.
///
/// The tap writes this log as well as the socket so that query commands can
/// read a capture even across process boundaries — which is the normal case
/// on both platforms, because the tap lives inside the screen reader's
/// synthesis stack rather than inside `ah`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn read_events_from_log(socket_path: &std::path::Path) -> Result<Vec<SpeechEvent>> {
    let log_path = speech_log_path(socket_path);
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

    /// The version floor that decides which macOS capture path runs.
    ///
    /// This is the whole of M3.b2's "where needed": the provider path cannot
    /// exist below macOS 13.0 because
    /// `AVSpeechSynthesisProviderAudioUnit` is annotated
    /// `API_AVAILABLE(…, macos(13.0), …)`, while the notification path reaches
    /// back to 10.7. The e2e cannot reach this decision at all — the only
    /// managed image is 26.5, where the version arm always picks `Provider` —
    /// so the sub-13.0 half of the rule has no other guard.
    ///
    /// Verified non-vacuous by changing `MACOS_PROVIDER_MIN_VERSION` to
    /// `(10, 7)`: the 12.6 and 10.15 cases fail with
    /// `left: Provider, right: Notification`.
    #[test]
    #[serial_test::parallel(env)]
    fn the_provider_path_is_selected_only_from_macos_13_0_up() {
        let auto =
            |version: &str| resolve_macos_speech_backend(Some("auto"), Some(version)).unwrap();

        // Below the floor there is no synthesis-provider API to register.
        assert_eq!(auto("10.15"), MacosSpeechBackend::Notification);
        assert_eq!(auto("12.6"), MacosSpeechBackend::Notification);
        assert_eq!(auto("12.7.6"), MacosSpeechBackend::Notification);
        // The floor itself is inclusive.
        assert_eq!(auto("13.0"), MacosSpeechBackend::Provider);
        assert_eq!(auto("13.0.1"), MacosSpeechBackend::Provider);
        assert_eq!(auto("14.5"), MacosSpeechBackend::Provider);
        // The only version this milestone actually measured.
        assert_eq!(auto("26.5"), MacosSpeechBackend::Provider);
        // A major-only string is a valid productVersion.
        assert_eq!(auto("13"), MacosSpeechBackend::Provider);
        assert_eq!(auto("12"), MacosSpeechBackend::Notification);
    }

    /// An explicit `--backend` must beat the version rule in *both*
    /// directions.
    ///
    /// The forcing direction is load-bearing for the milestone: M3.b2's test
    /// exercises the fallback on an image where the provider path works, so an
    /// `auto` that could not be overridden would make the fallback
    /// unmeasurable on every image this repository can reach.
    #[test]
    #[serial_test::parallel(env)]
    fn an_explicit_backend_overrides_the_version_rule_in_both_directions() {
        assert_eq!(
            resolve_macos_speech_backend(Some("notification"), Some("26.5")).unwrap(),
            MacosSpeechBackend::Notification,
            "the fallback has to be forceable on an image new enough for the provider"
        );
        assert_eq!(
            resolve_macos_speech_backend(Some("provider"), Some("12.6")).unwrap(),
            MacosSpeechBackend::Provider,
            "and the provider has to be forceable, so a wrong version read cannot hide it"
        );
        // Spelling is tolerated the way a CLI flag has to be.
        assert_eq!(
            resolve_macos_speech_backend(Some(" Notification "), Some("26.5")).unwrap(),
            MacosSpeechBackend::Notification,
        );
        assert!(resolve_macos_speech_backend(Some("provider-ish"), Some("26.5")).is_err());
    }

    /// An unreadable version keeps the *complete* path rather than silently
    /// degrading to announcements-only, which would present as "the screen
    /// reader went quiet" with nothing in the output to say why.
    #[test]
    #[serial_test::parallel(env)]
    fn an_unreadable_version_keeps_the_provider_path() {
        for version in [None, Some(""), Some("tahoe"), Some("x.y")] {
            assert_eq!(
                resolve_macos_speech_backend(Some("auto"), version).unwrap(),
                MacosSpeechBackend::Provider,
                "productVersion {version:?}"
            );
        }
        assert_eq!(
            resolve_macos_speech_backend(None, Some("12.6")).unwrap(),
            MacosSpeechBackend::Notification,
            "an absent --backend is `auto`, not `provider`"
        );
    }

    /// The log suffix is appended to the whole socket path, never substituted
    /// for its extension.
    ///
    /// Both taps spell it `<socket> + ".log"` — `LOG_PATH = SOCKET_PATH +
    /// ".log"` in the speech-dispatcher output module, `[_socketPath
    /// stringByAppendingString:@".log"]` in the macOS provider — so a
    /// `Path::with_extension("log")` here looks for `…dispatcher.log` while
    /// the tap is writing `…dispatcher.sock.log`. That is not a cosmetic
    /// mismatch: it is why `ah desktop sr-get-speech` on **Linux** always
    /// reported "No speech events captured.", reading a file that never
    /// exists. The M2.g1 tests are `pending`, so this unit test is the only
    /// thing standing between that regression and a shipped platform.
    #[test]
    #[serial_test::parallel(env)]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn speech_log_path_appends_the_suffix_instead_of_replacing_the_extension() {
        // The Linux default socket. `with_extension("log")` yields
        // `/tmp/ah-speech-dispatcher.log` here, which is the bug.
        assert_eq!(
            speech_log_path(std::path::Path::new("/tmp/ah-speech-dispatcher.sock")),
            PathBuf::from("/tmp/ah-speech-dispatcher.sock.log"),
        );
        // The macOS default socket, same rule.
        assert_eq!(
            speech_log_path(std::path::Path::new("/tmp/ah-speech-voiceover.sock")),
            PathBuf::from("/tmp/ah-speech-voiceover.sock.log"),
        );
        // A socket path with no extension at all: the suffix is still just
        // appended, which happens to agree with `with_extension` — which is
        // precisely why the extension-bearing cases above are the load-bearing
        // ones.
        assert_eq!(
            speech_log_path(std::path::Path::new("/run/user/1000/ah-speech")),
            PathBuf::from("/run/user/1000/ah-speech.log"),
        );
        // And a directory component carrying a dot must not be mistaken for
        // the file's extension.
        assert_eq!(
            speech_log_path(std::path::Path::new("/tmp/ah.run/speech.sock")),
            PathBuf::from("/tmp/ah.run/speech.sock.log"),
        );

        // The default the manager uses without an explicit `--socket` is
        // covered by the constants above, so a change to either default keeps
        // the same spelling.
        assert_eq!(
            speech_log_path(std::path::Path::new(DEFAULT_SOCKET_PATH))
                .to_string_lossy()
                .strip_suffix(".log"),
            Some(DEFAULT_SOCKET_PATH),
        );
    }

    /// `sr-navigate` on macOS must speak *VoiceOver's* vocabulary, and every
    /// combination it emits must be one the macOS key substrate can actually
    /// press.
    ///
    /// The second half is the load-bearing one. `press_key` rejects an unknown
    /// key name, but only at the moment of pressing — inside a guest, inside a
    /// dispatched launchd job, where the failure surfaces as a non-zero exit in
    /// a log file. Re-parsing the combinations here with the substrate's own
    /// parser turns "VO-Right is spelled `ctrl+alt+right`" into a fact this
    /// test holds rather than a guess the e2e discovers.
    ///
    /// Verified non-vacuous three ways: spelling `Next` as Orca's `"Tab"` fails
    /// the modifier assertion (`left: 0, right: 786432`); spelling `ReadAll` as
    /// VoiceOver Utility's written form `"VO-A"` fails to parse at all; and
    /// dropping `alt` to `"ctrl+right"` — a plausible typo that presses a real
    /// key and therefore would *not* fail at run time, it would just move the
    /// cursor somewhere else — fails with `left: 262144, right: 786432`.
    #[test]
    #[serial_test::parallel(env)]
    #[cfg(target_os = "macos")]
    fn every_macos_navigation_combo_is_voiceovers_own_and_the_substrate_can_press_it() {
        use super::super::macos_substrate::{
            K_CG_EVENT_FLAG_MASK_ALTERNATE, K_CG_EVENT_FLAG_MASK_CONTROL, parse_key_combination,
        };

        // VoiceOver's modifier is Control-Option, and nothing else.
        let vo_modifier = K_CG_EVENT_FLAG_MASK_CONTROL | K_CG_EVENT_FLAG_MASK_ALTERNATE;

        let mut keycodes = Vec::new();
        for direction in [
            NavigationDirection::Next,
            NavigationDirection::Previous,
            NavigationDirection::ReadAll,
        ] {
            let combo = voiceover_navigation_combo(&direction);
            let (flags, keycode) = parse_key_combination(combo).unwrap_or_else(|e| {
                panic!("sr-navigate {direction} presses `{combo}`, which this platform cannot: {e}")
            });
            assert_eq!(
                flags, vo_modifier,
                "sr-navigate {direction} presses `{combo}`, whose modifiers are not \
                 Control-Option — it would move something other than the VoiceOver cursor"
            );
            keycodes.push(keycode);
        }

        // Three directions, three distinct keys: a table that collapsed two of
        // them would still parse and still carry the right modifier.
        keycodes.sort_unstable();
        keycodes.dedup();
        assert_eq!(keycodes.len(), 3, "two directions press the same key");
    }

    /// The spellings themselves, pinned on every platform so Linux CI catches a
    /// change to the macOS table too.
    #[test]
    #[serial_test::parallel(env)]
    fn the_macos_navigation_table_is_vo_arrows_and_vo_a() {
        assert_eq!(
            voiceover_navigation_combo(&NavigationDirection::Next),
            "ctrl+alt+right"
        );
        assert_eq!(
            voiceover_navigation_combo(&NavigationDirection::Previous),
            "ctrl+alt+left"
        );
        assert_eq!(
            voiceover_navigation_combo(&NavigationDirection::ReadAll),
            "ctrl+alt+a"
        );
        // Orca's vocabulary must not leak in: `Tab` moves keyboard focus, which
        // VoiceOver only *follows*, and `KP_Add` is an X11 keysym name that
        // means nothing to CGEvent.
        for direction in [
            NavigationDirection::Next,
            NavigationDirection::Previous,
            NavigationDirection::ReadAll,
        ] {
            let combo = voiceover_navigation_combo(&direction);
            assert!(combo.starts_with("ctrl+alt+"), "{combo}");
            assert!(!combo.contains("tab"), "{combo}");
            assert!(!combo.contains("KP_"), "{combo}");
        }
    }

    /// `sr-stop` must stop the screen reader *this* platform runs.
    ///
    /// Verified non-vacuous by restoring the literal it replaced: with
    /// `SCREEN_READER_KILL_PATTERN = "orca"` this fails on macOS with
    /// `left: "orca", right: "CoreServices/VoiceOver.app/…"`, which is exactly
    /// the state in which `sr-stop` left VoiceOver running — the capture
    /// process is killed by signal and never reaches its own teardown, so this
    /// `pkill` is the only thing that turns it off.
    #[test]
    #[serial_test::parallel(env)]
    #[cfg(target_os = "macos")]
    fn sr_stop_stops_voiceover_rather_than_hunting_for_orca() {
        assert_eq!(
            SCREEN_READER_KILL_PATTERN,
            "CoreServices/VoiceOver.app/Contents/MacOS/VoiceOver"
        );
        // The pattern has to match the process `voiceover_is_running` looks for,
        // or `sr-stop` would report success against a VoiceOver still speaking.
        assert!(
            VOICEOVER_STARTER.contains(SCREEN_READER_KILL_PATTERN),
            "the kill pattern does not match the VoiceOver the starter launches"
        );
        // A bare word would be matched against every process's whole command
        // line by `pkill -f`.
        assert!(SCREEN_READER_KILL_PATTERN.contains('/'));
    }

    #[test]
    #[serial_test::parallel(env)]
    #[cfg(target_os = "linux")]
    fn sr_stop_stops_orca_on_linux() {
        assert_eq!(SCREEN_READER_KILL_PATTERN, "orca");
    }

    /// The capture manager's *own* teardown must stop VoiceOver too.
    ///
    /// This is a different path from `sr-stop`, and M3.b3's fix did not reach
    /// it: `SpeechCaptureManager::stop` re-ran `VoiceOverStarter`, which does
    /// not turn a running VoiceOver off. `stop()` talks to the process table
    /// and so cannot run under `cargo test`; the command it runs is therefore
    /// `voiceover_teardown_argv`, tested here.
    ///
    /// Verified non-vacuous by restoring what it replaced — returning
    /// `["", "", VOICEOVER_STARTER]`-shaped argv, i.e. invoking the starter —
    /// at which point the first assertion fails with
    /// `left: "/System/Library/CoreServices/VoiceOver.app/Contents/MacOS/VoiceOverStarter",
    /// right: "pkill"`.
    #[test]
    #[serial_test::parallel(env)]
    #[cfg(target_os = "macos")]
    fn the_capture_manager_stops_voiceover_by_signal_not_by_the_starter() {
        let argv = voiceover_teardown_argv();
        assert_eq!(argv[0], "pkill");
        assert_eq!(argv[1], "-f");
        assert_eq!(argv[2], SCREEN_READER_KILL_PATTERN);
        // The starter is a toggle that does not toggle off; using it here is
        // the bug this test exists to prevent coming back.
        assert!(
            !argv.iter().any(|a| a.contains("VoiceOverStarter")),
            "the teardown must not re-run the starter"
        );
        // And it must aim at the same process `voiceover_is_running` gates on,
        // or `stop()` would report success against a VoiceOver still speaking.
        assert!(VOICEOVER_STARTER.contains(argv[2]));
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
