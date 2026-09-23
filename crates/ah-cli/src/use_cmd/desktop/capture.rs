// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop {screenshot,record,record-start,record-stop}`.
//!
//! Linux screenshot and recording use `grim`/`ffmpeg` (screenshot) and
//! `wf-recorder` (video). macOS uses `screencapture(1)`, Apple's own front-end
//! to ScreenCaptureKit, run inside the managed image's isolated Aqua session —
//! see [`super::macos_capture`] for why that combination and no other.
//!
//! Captured files are registered in an [`ArtifactManifest`] from
//! `ah_domain_types::desktop_artifacts` — the M1.c schema, unchanged, so a
//! macOS capture and a Linux one describe themselves in the same vocabulary.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

use ah_domain_types::desktop_artifacts::{ArtifactEntry, ArtifactManifest, ArtifactType};
#[cfg(target_os = "linux")]
use ah_domain_types::desktop_session::DesktopSession;
use anyhow::{Context, Result};
use clap::Args;

// ---------------------------------------------------------------------------
// CLI args
// ---------------------------------------------------------------------------

/// Take a screenshot of the desktop or a specific region.
#[derive(Args, Clone, Debug)]
pub struct ScreenshotArgs {
    /// Target application name (informational; screenshot captures the full
    /// screen unless `--region` is specified).
    #[arg(long)]
    pub app: Option<String>,

    /// Capture region as "x1,y1,x2,y2" (Wayland pixel coordinates).
    #[arg(long)]
    pub region: Option<String>,

    /// Existing desktop session ID or friendly name.
    #[arg(long)]
    pub session: Option<String>,

    /// Create a fresh desktop lifecycle session before running the command.
    #[arg(long = "new")]
    pub new_session: bool,

    /// Output file path (default: screenshot-<timestamp>.png in current dir).
    #[arg(long, short)]
    pub output: Option<String>,

    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,
}

/// Record the desktop for a fixed duration.
#[derive(Args, Clone, Debug)]
pub struct RecordArgs {
    /// Recording duration in seconds.
    #[arg(long)]
    pub duration: f64,

    /// Output file path (default: recording-<timestamp>.mp4 in current dir).
    #[arg(long, short)]
    pub output: Option<String>,

    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,
}

/// Start an asynchronous recording (returns immediately).
#[derive(Args, Clone, Debug)]
pub struct RecordStartArgs {
    /// Output file path (default: recording-<timestamp>.mp4 in current dir).
    #[arg(long, short)]
    pub output: Option<String>,

    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,
}

/// Stop a previously started asynchronous recording.
#[derive(Args, Clone, Debug)]
pub struct RecordStopArgs {
    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Generate a timestamped default filename.
fn default_filename(prefix: &str, ext: &str) -> String {
    let ts = chrono::Utc::now().format("%Y%m%dT%H%M%S");
    format!("{prefix}-{ts}.{ext}")
}

/// Resolve the output path: use the user-supplied value or generate a default.
fn resolve_output(user: &Option<String>, prefix: &str, ext: &str) -> std::path::PathBuf {
    match user {
        Some(p) => std::path::PathBuf::from(p),
        None => std::path::PathBuf::from(default_filename(prefix, ext)),
    }
}

/// Parse a region string "x1,y1,x2,y2" into `(x, y, width, height)` for grim
/// (and, on macOS, for `screencapture -R`).
pub(crate) fn parse_region(s: &str) -> Result<(i64, i64, i64, i64)> {
    let parts: Vec<&str> = s.split(',').collect();
    if parts.len() != 4 {
        anyhow::bail!("Expected region as 'x1,y1,x2,y2', got '{s}'");
    }
    let nums: Vec<i64> = parts
        .iter()
        .map(|p| p.trim().parse::<i64>())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| anyhow::anyhow!("Invalid region coordinate: {e}"))?;
    let (x1, y1, x2, y2) = (nums[0], nums[1], nums[2], nums[3]);
    Ok((x1, y1, x2 - x1, y2 - y1))
}

/// Build a screenshot `ArtifactEntry` from a captured file.
pub fn build_screenshot_artifact(
    path: &std::path::Path,
    dimensions: Option<[u32; 2]>,
) -> Result<ArtifactEntry> {
    let meta =
        std::fs::metadata(path).map_err(|e| anyhow::anyhow!("cannot stat screenshot file: {e}"))?;
    Ok(ArtifactEntry {
        artifact_type: ArtifactType::Screenshot,
        path: path.display().to_string(),
        mime_type: "image/png".into(),
        created_at: chrono::Utc::now().to_rfc3339(),
        dimensions,
        duration_secs: None,
        frame_count: None,
        size_bytes: meta.len(),
    })
}

/// Build a video `ArtifactEntry` from a captured file.
pub fn build_video_artifact(
    path: &std::path::Path,
    dimensions: Option<[u32; 2]>,
    duration_secs: f64,
) -> Result<ArtifactEntry> {
    let meta =
        std::fs::metadata(path).map_err(|e| anyhow::anyhow!("cannot stat recording file: {e}"))?;
    let frame_count = (duration_secs * 30.0).round() as u32; // assume 30 fps
    Ok(ArtifactEntry {
        artifact_type: ArtifactType::Video,
        path: path.display().to_string(),
        mime_type: "video/mp4".into(),
        created_at: chrono::Utc::now().to_rfc3339(),
        dimensions,
        duration_secs: Some(duration_secs),
        frame_count: Some(frame_count),
        size_bytes: meta.len(),
    })
}

/// Build a video `ArtifactEntry` for a capture whose frame count was not
/// measured.
///
/// `frame_count` is optional in the M1.c schema, and macOS leaves it out on
/// purpose. `screencapture(1)` reports no frame count and records at the
/// display's own refresh rate rather than a rate we chose, so the
/// `duration * 30` the Linux path uses would be a number this code invented —
/// indistinguishable, to a consumer of the manifest, from one it measured. The
/// duration and dimensions here *are* measured: they come out of the movie
/// container the capture wrote (see [`super::macos_capture::quicktime_properties`]).
pub fn build_video_artifact_measured(
    path: &std::path::Path,
    mime_type: &str,
    dimensions: [u32; 2],
    duration_secs: f64,
) -> Result<ArtifactEntry> {
    let meta =
        std::fs::metadata(path).map_err(|e| anyhow::anyhow!("cannot stat recording file: {e}"))?;
    Ok(ArtifactEntry {
        artifact_type: ArtifactType::Video,
        path: path.display().to_string(),
        mime_type: mime_type.to_string(),
        created_at: chrono::Utc::now().to_rfc3339(),
        dimensions: Some(dimensions),
        duration_secs: Some(duration_secs),
        frame_count: None,
        size_bytes: meta.len(),
    })
}

/// Create a single-artifact manifest.
pub fn single_artifact_manifest(entry: ArtifactEntry) -> ArtifactManifest {
    single_artifact_manifest_for_session(
        format!("capture-{}", chrono::Utc::now().format("%Y%m%dT%H%M%S")),
        entry,
    )
}

pub fn single_artifact_manifest_for_session(
    session_id: impl Into<String>,
    entry: ArtifactEntry,
) -> ArtifactManifest {
    let hostname = gethostname::gethostname().to_string_lossy().into_owned();
    let artifacts_dir = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| ".".into());
    ArtifactManifest {
        session_id: session_id.into(),
        host_id: hostname,
        artifacts_dir,
        artifacts: vec![entry],
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DesktopCaptureEnv {
    wayland_display: Option<String>,
    display: Option<String>,
    dbus_session_bus_address: Option<String>,
    from_session_metadata: bool,
}

#[cfg(target_os = "linux")]
impl DesktopCaptureEnv {
    pub(crate) fn for_target(target: &super::session::DesktopTargetSession) -> Result<Self> {
        if let Some(metadata) = super::session::load_metadata(&target.entity.id)? {
            return Ok(Self::from_metadata(&metadata));
        }
        Ok(Self::ambient())
    }

    pub(crate) fn ambient() -> Self {
        Self {
            wayland_display: std::env::var("WAYLAND_DISPLAY").ok(),
            display: std::env::var("DISPLAY").ok(),
            dbus_session_bus_address: std::env::var("DBUS_SESSION_BUS_ADDRESS").ok(),
            from_session_metadata: false,
        }
    }

    fn from_metadata(metadata: &DesktopSession) -> Self {
        // One classification rule for the whole desktop module — see
        // [`SessionDisplay::from_session_handle`](super::session::SessionDisplay::from_session_handle).
        // A screenshot taken against the wrong one of these is not a worse
        // screenshot, it is no screenshot at all.
        let (wayland_display, display) =
            match super::session::SessionDisplay::from_session_handle(&metadata.display_handle) {
                Some(super::session::SessionDisplay::Wayland(socket)) => (Some(socket), None),
                Some(super::session::SessionDisplay::X11(display)) => (None, Some(display)),
                None => (None, None),
            };

        let accessibility_handle = metadata.accessibility_handle.trim();
        let dbus_session_bus_address =
            if accessibility_handle.is_empty() || accessibility_handle == "unknown-dbus" {
                None
            } else {
                Some(accessibility_handle.to_string())
            };

        Self {
            wayland_display,
            display,
            dbus_session_bus_address,
            from_session_metadata: true,
        }
    }

    fn apply_to_command(&self, cmd: &mut std::process::Command) {
        if let Some(ref socket) = self.wayland_display {
            cmd.env("WAYLAND_DISPLAY", socket);
            cmd.env("XDG_SESSION_TYPE", "wayland");
            if self.display.is_none() {
                cmd.env_remove("DISPLAY");
            }
        }
        if let Some(ref display) = self.display {
            cmd.env("DISPLAY", display);
        }
        if let Some(ref address) = self.dbus_session_bus_address {
            cmd.env("DBUS_SESSION_BUS_ADDRESS", address);
        }
    }

    fn ffmpeg_x11_display(&self) -> Result<String> {
        if let Some(display) = &self.display {
            return Ok(display.clone());
        }

        if self.from_session_metadata {
            if let Some(wayland_display) = &self.wayland_display {
                anyhow::bail!(
                    "ffmpeg x11grab fallback requires an X11 DISPLAY, but desktop session metadata only provides Wayland display {wayland_display}"
                );
            }
            anyhow::bail!(
                "ffmpeg x11grab fallback requires an X11 DISPLAY, but desktop session metadata has no display handle"
            );
        }

        Ok(std::env::var("DISPLAY").unwrap_or_else(|_| ":0".to_string()))
    }
}

/// Detect screen dimensions from the Wayland compositor (swaymsg) or fall
/// back to a sensible default.
#[cfg(target_os = "linux")]
fn detect_screen_dimensions(capture_env: &DesktopCaptureEnv) -> Option<[u32; 2]> {
    // Try swaymsg first
    let mut command = std::process::Command::new("swaymsg");
    capture_env.apply_to_command(&mut command);
    if let Ok(output) = command.args(["-t", "get_outputs", "--raw"]).output() {
        if output.status.success() {
            if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&output.stdout) {
                if let Some(arr) = val.as_array() {
                    for display in arr {
                        if let (Some(w), Some(h)) = (
                            display["rect"]["width"].as_u64(),
                            display["rect"]["height"].as_u64(),
                        ) {
                            return Some([w as u32, h as u32]);
                        }
                    }
                }
            }
        }
    }
    None
}

/// PID file used by `record-start` / `record-stop` to track the background
/// wf-recorder process.
#[cfg(target_os = "linux")]
fn recorder_pid_path() -> std::path::PathBuf {
    std::env::temp_dir().join("ah-wf-recorder.pid")
}

/// Output file stashed alongside the PID so `record-stop` knows where the
/// recording went.
#[cfg(target_os = "linux")]
fn recorder_output_path_file() -> std::path::PathBuf {
    std::env::temp_dir().join("ah-wf-recorder.output")
}

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

impl ScreenshotArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = &self;
            anyhow::bail!("desktop screenshot is implemented for Linux and macOS");
        }

        #[cfg(target_os = "macos")]
        {
            return self.run_macos().await;
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
        }
    }

    /// macOS — Computer-Use **M3.d**.
    ///
    /// Two legs, exactly as the tree read has since M3.c. Outside the session,
    /// the capture is dispatched into `gui/<uid>` as a LaunchAgent and what
    /// comes back is the *manifest the inner leg produced*, re-parsed here
    /// through [`ArtifactManifest`]. That re-parse is not ceremony: it is what
    /// makes the schema the contract across the dispatch boundary, so an inner
    /// leg that emitted a macOS-shaped manifest would fail to deserialize
    /// rather than pass through — the same discipline M3.b1 applies to
    /// `SpeechEvent` and M3.c to `AccessibilityNode`.
    #[cfg(target_os = "macos")]
    async fn run_macos(&self) -> Result<()> {
        let region = self.region.as_deref().map(parse_region).transpose()?;

        let manifest = match super::macos_isolated::active()? {
            Some(isolated) if !isolated.running_inside() => {
                let output = super::macos_capture::dispatch_output_path(self.output.as_deref())?;
                isolated.screenshot(&output, self.region.as_deref()).await?
            }
            isolated => {
                // The in-session leg, or a current-user macOS caller. Either
                // way the capture happens right here, in this process, whose
                // code identity is what TCC will consult.
                let output = match &isolated {
                    Some(_) => super::macos_capture::dispatch_output_path(self.output.as_deref())?,
                    None => resolve_output(&self.output, "screenshot", "png"),
                };
                let session_id = isolated
                    .as_ref()
                    .map(|s| format!("macos-isolated-{}", s.account))
                    .unwrap_or_else(|| {
                        format!("capture-{}", chrono::Utc::now().format("%Y%m%dT%H%M%S"))
                    });
                let path = output.clone();
                let dimensions = tokio::task::spawn_blocking(move || {
                    super::macos_capture::capture_still(&path, region)
                })
                .await??;
                let entry = build_screenshot_artifact(&output, Some(dimensions))?;
                single_artifact_manifest_for_session(session_id, entry)
            }
        };

        manifest
            .validate()
            .map_err(|e| anyhow::anyhow!("the capture manifest is invalid: {e}"))?;
        print_capture_manifest(&manifest, self.json, "Screenshot");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    async fn run_linux(&self) -> Result<()> {
        let target = super::session::resolve_or_create_target_session(
            self.session.as_deref(),
            self.new_session,
            super::session::DEFAULT_APPIUM_ENDPOINT,
        )
        .await?;
        let output_path = resolve_output(&self.output, "screenshot", "png");

        if target.is_mock() {
            write_mock_png(&output_path)?;
            let entry = build_screenshot_artifact(&output_path, Some([1, 1]))?;
            let manifest = single_artifact_manifest_for_session(target.entity.id.clone(), entry);
            if self.json {
                println!("{}", serde_json::to_string_pretty(&manifest)?);
            } else {
                println!("Screenshot saved to {}", output_path.display());
            }
            return Ok(());
        }

        // Try grim first (Wayland-native), then fall back to ffmpeg. Some
        // nested/composited sessions expose WAYLAND_DISPLAY but do not support
        // the screencopy protocol grim requires.
        let capture_env = DesktopCaptureEnv::for_target(&target)?;
        let result = self.capture_with_available_backend(&output_path, &capture_env).map(|_| ());

        match result {
            Ok(()) => {
                let dims = detect_screen_dimensions(&capture_env);
                let entry = build_screenshot_artifact(&output_path, dims)?;
                let manifest =
                    single_artifact_manifest_for_session(target.entity.id.clone(), entry);

                if self.json {
                    println!("{}", serde_json::to_string_pretty(&manifest)?);
                } else {
                    println!("Screenshot saved to {}", output_path.display());
                    if let Some(d) = dims {
                        println!("Dimensions: {}x{}", d[0], d[1]);
                    }
                    println!("Size: {} bytes", manifest.artifacts[0].size_bytes);
                }
                Ok(())
            }
            Err(e) => {
                if self.json {
                    let err = serde_json::json!({
                        "error": e.to_string(),
                        "command": "desktop_screenshot",
                    });
                    println!("{}", serde_json::to_string_pretty(&err)?);
                    Ok(())
                } else {
                    Err(e)
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn capture_with_available_backend(
        &self,
        output: &std::path::Path,
        capture_env: &DesktopCaptureEnv,
    ) -> Result<ScreenshotCaptureBackend> {
        capture_with_backend_fallback(
            which::which("grim").is_ok(),
            which::which("ffmpeg").is_ok(),
            || self.capture_with_grim(output, capture_env),
            || self.capture_with_ffmpeg(output, capture_env),
        )
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn capture_with_grim(
        &self,
        output: &std::path::Path,
        capture_env: &DesktopCaptureEnv,
    ) -> Result<()> {
        let mut cmd = std::process::Command::new("grim");
        capture_env.apply_to_command(&mut cmd);
        if let Some(ref region) = self.region {
            let (x, y, w, h) = parse_region(region)?;
            cmd.args(["-g", &format!("{x},{y} {w}x{h}")]);
        }
        cmd.arg(output);
        let status = cmd.status().map_err(|e| anyhow::anyhow!("failed to run grim: {e}"))?;
        if !status.success() {
            anyhow::bail!("grim exited with status {status}");
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn capture_with_ffmpeg(
        &self,
        output: &std::path::Path,
        capture_env: &DesktopCaptureEnv,
    ) -> Result<()> {
        // Use ffmpeg to capture a single frame from the Wayland/X11 display.
        // With pipewire screen capture or x11grab as fallback.
        let mut cmd = std::process::Command::new("ffmpeg");
        capture_env.apply_to_command(&mut cmd);
        cmd.args(["-y", "-f", "x11grab"]);
        let display = capture_env.ffmpeg_x11_display()?;
        let input = if let Some(ref region) = self.region {
            let (x, y, w, h) = parse_region(region)?;
            cmd.args(["-video_size", &format!("{w}x{h}")]);
            format!("{display}+{x},{y}")
        } else {
            cmd.args(["-video_size", "1920x1080"]);
            display
        };
        cmd.args(["-i", &input]);
        cmd.args(["-frames:v", "1"]);
        cmd.arg(output);
        let status = cmd.status().map_err(|e| anyhow::anyhow!("failed to run ffmpeg: {e}"))?;
        if !status.success() {
            anyhow::bail!("ffmpeg exited with status {status}");
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScreenshotCaptureBackend {
    Grim,
    Ffmpeg,
}

#[cfg(target_os = "linux")]
fn capture_with_backend_fallback(
    grim_available: bool,
    ffmpeg_available: bool,
    capture_with_grim: impl FnOnce() -> Result<()>,
    capture_with_ffmpeg: impl FnOnce() -> Result<()>,
) -> Result<ScreenshotCaptureBackend> {
    let mut grim_error = None;
    if grim_available {
        match capture_with_grim() {
            Ok(()) => return Ok(ScreenshotCaptureBackend::Grim),
            Err(err) => grim_error = Some(err),
        }
    }

    if ffmpeg_available {
        return capture_with_ffmpeg().map(|()| ScreenshotCaptureBackend::Ffmpeg).map_err(
            |ffmpeg_err| match grim_error {
                Some(grim_err) => ffmpeg_err.context(format!(
                    "grim screenshot capture failed before ffmpeg fallback: {grim_err}"
                )),
                None => ffmpeg_err,
            },
        );
    }

    match grim_error {
        Some(grim_err) => Err(grim_err.context("ffmpeg screenshot fallback is unavailable")),
        None => anyhow::bail!(
            "Neither grim nor ffmpeg found on PATH. \
             Install grim (Wayland) or ffmpeg for screenshot support."
        ),
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn write_mock_png(path: &std::path::Path) -> Result<()> {
    const PNG_1X1_RGBA: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 248, 15, 4, 0, 9,
        251, 3, 253, 167, 166, 48, 98, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(path, PNG_1X1_RGBA)?;
    Ok(())
}

/// Render a capture manifest the way the rest of `ah desktop` renders results.
///
/// The human rendering reports the *measured* properties rather than what was
/// asked for, because those are the two numbers a caller checking "did this
/// work" actually needs.
fn print_capture_manifest(manifest: &ArtifactManifest, json: bool, noun: &str) {
    if json {
        match serde_json::to_string_pretty(manifest) {
            Ok(text) => println!("{text}"),
            Err(e) => eprintln!("could not render the capture manifest: {e}"),
        }
        return;
    }
    let Some(entry) = manifest.artifacts.first() else {
        println!("{noun} produced no artifact.");
        return;
    };
    println!("{noun} saved to {}", entry.path);
    if let Some(d) = entry.dimensions {
        println!("Dimensions: {}x{}", d[0], d[1]);
    }
    if let Some(duration) = entry.duration_secs {
        println!("Duration: {duration:.2}s");
    }
    println!("Size: {} bytes", entry.size_bytes);
}

impl RecordArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = &self;
            anyhow::bail!("desktop recording is implemented for Linux and macOS");
        }

        #[cfg(target_os = "macos")]
        {
            return self.run_macos().await;
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
        }
    }

    /// macOS — Computer-Use **M3.d**. Mirrors [`ScreenshotArgs::run_macos`].
    ///
    /// The duration and dimensions in the manifest are read back out of the
    /// movie that was written, never echoed from `--duration`. A capture that
    /// was cut short reports how long it really is, and one that produced a
    /// header with no movie in it fails instead of reporting success.
    #[cfg(target_os = "macos")]
    async fn run_macos(&self) -> Result<()> {
        let manifest = match super::macos_isolated::active()? {
            Some(isolated) if !isolated.running_inside() => {
                let output = super::macos_capture::dispatch_output_path(self.output.as_deref())?;
                isolated.record(&output, self.duration).await?
            }
            isolated => {
                let output = match &isolated {
                    Some(_) => super::macos_capture::dispatch_output_path(self.output.as_deref())?,
                    None => resolve_output(&self.output, "recording", "mov"),
                };
                let session_id = isolated
                    .as_ref()
                    .map(|s| format!("macos-isolated-{}", s.account))
                    .unwrap_or_else(|| {
                        format!("capture-{}", chrono::Utc::now().format("%Y%m%dT%H%M%S"))
                    });
                let path = output.clone();
                let duration = self.duration;
                let properties = tokio::task::spawn_blocking(move || {
                    super::macos_capture::capture_video(&path, duration)
                })
                .await??;
                let entry = build_video_artifact_measured(
                    &output,
                    super::macos_capture::video_mime_for(&output),
                    properties.dimensions,
                    properties.duration_secs,
                )?;
                single_artifact_manifest_for_session(session_id, entry)
            }
        };

        manifest
            .validate()
            .map_err(|e| anyhow::anyhow!("the capture manifest is invalid: {e}"))?;
        print_capture_manifest(&manifest, self.json, "Recording");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    async fn run_linux(&self) -> Result<()> {
        let output_path = resolve_output(&self.output, "recording", "mp4");

        if which::which("wf-recorder").is_err() {
            anyhow::bail!(
                "wf-recorder not found on PATH. \
                 Install wf-recorder for Wayland recording support."
            );
        }

        let mut child = std::process::Command::new("wf-recorder")
            .args(["-f", &output_path.display().to_string(), "-c", "h264_vaapi"])
            .spawn()
            .or_else(|_| {
                // Fallback: software encoding
                std::process::Command::new("wf-recorder")
                    .args(["-f", &output_path.display().to_string(), "-c", "libx264"])
                    .spawn()
            })
            .map_err(|e| anyhow::anyhow!("failed to start wf-recorder: {e}"))?;

        // Wait for the specified duration, then send SIGINT to stop recording.
        tokio::time::sleep(std::time::Duration::from_secs_f64(self.duration)).await;

        // Send SIGINT (graceful stop) to wf-recorder.
        #[cfg(unix)]
        {
            unsafe {
                libc::kill(child.id() as i32, libc::SIGINT);
            }
        }
        child.wait()?;

        let capture_env = DesktopCaptureEnv::ambient();
        let dims = detect_screen_dimensions(&capture_env);
        let entry = build_video_artifact(&output_path, dims, self.duration)?;
        let manifest = single_artifact_manifest(entry);

        if self.json {
            println!("{}", serde_json::to_string_pretty(&manifest)?);
        } else {
            println!(
                "Recording saved to {} ({:.1}s)",
                output_path.display(),
                self.duration
            );
            if let Some(d) = dims {
                println!("Dimensions: {}x{}", d[0], d[1]);
            }
            println!("Size: {} bytes", manifest.artifacts[0].size_bytes);
        }
        Ok(())
    }
}

impl RecordStartArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            // Deliberately not implemented for macOS. Each isolated-session
            // dispatch is a one-shot LaunchAgent that is booted out when it
            // exits, so a recorder started by one `ah` invocation has no
            // process for a later one to stop. M3.d implements the bounded
            // form — `ah desktop record --duration` — which is what the
            // milestone's three-second capture needs; an asynchronous pair
            // would need a resident agent in the session first.
            anyhow::bail!(
                "`ah desktop record-start`/`record-stop` are implemented for Linux only; \
                 on macOS use `ah desktop record --duration <seconds>`"
            );
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
        }
    }

    #[cfg(target_os = "linux")]
    async fn run_linux(&self) -> Result<()> {
        let pid_path = recorder_pid_path();
        if pid_path.exists() {
            anyhow::bail!(
                "A recording appears to be in progress (PID file exists at {}). \
                 Run `ah desktop record-stop` first.",
                pid_path.display()
            );
        }

        if which::which("wf-recorder").is_err() {
            anyhow::bail!(
                "wf-recorder not found on PATH. \
                 Install wf-recorder for Wayland recording support."
            );
        }

        let output_path = resolve_output(&self.output, "recording", "mp4");

        let child = std::process::Command::new("wf-recorder")
            .args(["-f", &output_path.display().to_string(), "-c", "h264_vaapi"])
            .spawn()
            .or_else(|_| {
                std::process::Command::new("wf-recorder")
                    .args(["-f", &output_path.display().to_string(), "-c", "libx264"])
                    .spawn()
            })
            .map_err(|e| anyhow::anyhow!("failed to start wf-recorder: {e}"))?;

        let pid = child.id();
        std::fs::write(&pid_path, pid.to_string())?;
        std::fs::write(
            recorder_output_path_file(),
            output_path.display().to_string(),
        )?;

        if self.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "status": "recording",
                    "pid": pid,
                    "output": output_path.display().to_string(),
                }))?
            );
        } else {
            println!(
                "Recording started (PID {pid}). Output: {}",
                output_path.display()
            );
            println!("Run `ah desktop record-stop` to finish.");
        }
        Ok(())
    }
}

impl RecordStopArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            // Deliberately not implemented for macOS. Each isolated-session
            // dispatch is a one-shot LaunchAgent that is booted out when it
            // exits, so a recorder started by one `ah` invocation has no
            // process for a later one to stop. M3.d implements the bounded
            // form — `ah desktop record --duration` — which is what the
            // milestone's three-second capture needs; an asynchronous pair
            // would need a resident agent in the session first.
            anyhow::bail!(
                "`ah desktop record-start`/`record-stop` are implemented for Linux only; \
                 on macOS use `ah desktop record --duration <seconds>`"
            );
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
        }
    }

    #[cfg(target_os = "linux")]
    async fn run_linux(&self) -> Result<()> {
        let pid_path = recorder_pid_path();
        if !pid_path.exists() {
            anyhow::bail!("No recording in progress (no PID file found).");
        }

        let pid_str = std::fs::read_to_string(&pid_path)?;
        let pid: i32 = pid_str.trim().parse()?;

        let output_path_file = recorder_output_path_file();
        let output_str =
            std::fs::read_to_string(&output_path_file).unwrap_or_else(|_| "recording.mp4".into());
        let output_path = std::path::PathBuf::from(output_str.trim());

        // Send SIGINT to gracefully stop wf-recorder.
        #[cfg(unix)]
        unsafe {
            libc::kill(pid, libc::SIGINT);
        }

        // Give it a moment to flush.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;

        // Clean up PID files.
        let _ = std::fs::remove_file(&pid_path);
        let _ = std::fs::remove_file(&output_path_file);

        if output_path.exists() {
            // We don't know exact duration for async recordings; use file
            // metadata as a best-effort estimate.
            let capture_env = DesktopCaptureEnv::ambient();
            let dims = detect_screen_dimensions(&capture_env);
            let entry = build_video_artifact(&output_path, dims, 0.0)?;
            let manifest = single_artifact_manifest(entry);

            if self.json {
                println!("{}", serde_json::to_string_pretty(&manifest)?);
            } else {
                println!("Recording stopped. File: {}", output_path.display());
                println!("Size: {} bytes", manifest.artifacts[0].size_bytes);
            }
        } else if self.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "status": "stopped",
                    "warning": "output file not found",
                    "expected_path": output_path.display().to_string(),
                }))?
            );
        } else {
            println!("Recording stopped but output file was not found.");
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static LOG_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn test_log_path(test_name: &str) -> std::path::PathBuf {
        let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-logs")
            .join("desktop-capture");
        std::fs::create_dir_all(&log_dir).expect("create log dir");
        log_dir.join(format!(
            "{}-{}-{}.log",
            test_name,
            std::process::id(),
            LOG_COUNTER.fetch_add(1, Ordering::SeqCst)
        ))
    }

    #[test]
    fn test_parse_region_valid() {
        let (x, y, w, h) = parse_region("100,200,500,600").unwrap();
        assert_eq!(x, 100);
        assert_eq!(y, 200);
        assert_eq!(w, 400);
        assert_eq!(h, 400);
    }

    #[test]
    fn test_parse_region_with_spaces() {
        let (x, y, w, h) = parse_region(" 0 , 0 , 1920 , 1080 ").unwrap();
        assert_eq!(x, 0);
        assert_eq!(y, 0);
        assert_eq!(w, 1920);
        assert_eq!(h, 1080);
    }

    #[test]
    fn test_parse_region_invalid() {
        assert!(parse_region("100,200").is_err());
        assert!(parse_region("a,b,c,d").is_err());
        assert!(parse_region("").is_err());
    }

    #[test]
    fn test_resolve_output_user_supplied() {
        let p = resolve_output(&Some("/tmp/test.png".into()), "screenshot", "png");
        assert_eq!(p, std::path::PathBuf::from("/tmp/test.png"));
    }

    #[test]
    fn test_resolve_output_generated() {
        let p = resolve_output(&None, "screenshot", "png");
        let name = p.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with("screenshot-"));
        assert!(name.ends_with(".png"));
    }

    #[test]
    fn test_default_filename_format() {
        let name = default_filename("recording", "mp4");
        assert!(name.starts_with("recording-"));
        assert!(name.ends_with(".mp4"));
        // Should contain a timestamp segment.
        assert!(name.contains('T'));
    }

    #[test]
    fn test_build_screenshot_artifact_fields() {
        // Create a temporary file so metadata works.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.png");
        std::fs::write(&path, b"fake png data").unwrap();

        let entry = build_screenshot_artifact(&path, Some([1920, 1080])).unwrap();
        assert_eq!(entry.artifact_type, ArtifactType::Screenshot);
        assert_eq!(entry.mime_type, "image/png");
        assert_eq!(entry.dimensions, Some([1920, 1080]));
        assert!(entry.duration_secs.is_none());
        assert!(entry.size_bytes > 0);
        entry.validate().unwrap();
    }

    #[test]
    fn test_build_video_artifact_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.mp4");
        std::fs::write(&path, b"fake video data").unwrap();

        let entry = build_video_artifact(&path, Some([1920, 1080]), 10.0).unwrap();
        assert_eq!(entry.artifact_type, ArtifactType::Video);
        assert_eq!(entry.mime_type, "video/mp4");
        assert_eq!(entry.dimensions, Some([1920, 1080]));
        assert_eq!(entry.duration_secs, Some(10.0));
        assert_eq!(entry.frame_count, Some(300)); // 10s * 30fps
        assert!(entry.size_bytes > 0);
        entry.validate().unwrap();
    }

    #[test]
    fn test_single_artifact_manifest_validates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.png");
        std::fs::write(&path, b"png data").unwrap();

        let entry = build_screenshot_artifact(&path, Some([800, 600])).unwrap();
        let manifest = single_artifact_manifest(entry);
        manifest.validate().unwrap();
        assert_eq!(manifest.artifacts.len(), 1);
        assert!(!manifest.session_id.is_empty());
        assert!(!manifest.host_id.is_empty());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn test_capture_backend_falls_back_to_ffmpeg_when_grim_fails() {
        let log_path = test_log_path("test_capture_backend_falls_back_to_ffmpeg_when_grim_fails");
        let calls = RefCell::new(Vec::new());

        let result = capture_with_backend_fallback(
            true,
            true,
            || {
                calls.borrow_mut().push("grim");
                Err(anyhow::anyhow!("grim lacks screencopy support"))
            },
            || {
                calls.borrow_mut().push("ffmpeg");
                Ok(())
            },
        );

        std::fs::write(
            &log_path,
            format!("result={result:?}\ncalls={:?}\n", calls.borrow().as_slice()),
        )
        .expect("write log");
        assert_eq!(result.unwrap(), ScreenshotCaptureBackend::Ffmpeg);
        assert_eq!(calls.into_inner(), vec!["grim", "ffmpeg"]);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn test_capture_backend_reports_grim_failure_when_no_fallback_exists() {
        let log_path =
            test_log_path("test_capture_backend_reports_grim_failure_when_no_fallback_exists");
        let result = capture_with_backend_fallback(
            true,
            false,
            || Err(anyhow::anyhow!("grim lacks screencopy support")),
            || unreachable!("ffmpeg must not be called when unavailable"),
        );

        let message = format!("{:#}", result.as_ref().unwrap_err());
        std::fs::write(&log_path, format!("{message}\n")).expect("write log");
        assert!(message.contains("ffmpeg screenshot fallback is unavailable"));
        assert!(message.contains("grim lacks screencopy support"));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn test_ffmpeg_refuses_wayland_only_session_metadata() {
        let log_path = test_log_path("test_ffmpeg_refuses_wayland_only_session_metadata");
        let dir = tempfile::tempdir().unwrap();
        let output_path = dir.path().join("screenshot.png");
        let args = ScreenshotArgs {
            app: None,
            region: None,
            session: None,
            new_session: false,
            output: None,
            json: false,
        };
        let capture_env = DesktopCaptureEnv {
            wayland_display: Some("wayland-ah-test".to_string()),
            display: None,
            dbus_session_bus_address: Some("unix:path=/tmp/ah-test-bus".to_string()),
            from_session_metadata: true,
        };

        let result = args.capture_with_ffmpeg(&output_path, &capture_env);
        let message = format!("{:#}", result.as_ref().unwrap_err());
        std::fs::write(&log_path, format!("{message}\n")).expect("write log");
        assert!(message.contains("ffmpeg x11grab fallback requires an X11 DISPLAY"));
        assert!(message.contains("wayland-ah-test"));
    }
}
