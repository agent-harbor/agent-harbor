// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop {screenshot,record,record-start,record-stop,capture-pass}`.
//!
//! Linux screenshot and recording use `grim`/`ffmpeg` (screenshot) and
//! `wf-recorder` (video). macOS uses `screencapture(1)`, Apple's own front-end
//! to ScreenCaptureKit, run inside the managed image's isolated Aqua session —
//! see [`super::macos_capture`] for why that combination and no other.
//!
//! Captured files are registered in an [`ArtifactManifest`] from
//! `ah_domain_types::desktop_artifacts` — the M1.c schema, unchanged, so a
//! macOS capture and a Linux one describe themselves in the same vocabulary.
//!
//! `capture-pass` (Design-First Product Development M3) builds on the same
//! capture backends to turn a running application into mockup source
//! material: every screen a plan's routes reach, with the routes recorded, in
//! the feedback content directory layout, and never a blank frame. See
//! [`run_capture_pass`].

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

use ah_core::desktop_input::DesktopOp;
use ah_domain_types::desktop_artifacts::{ArtifactEntry, ArtifactManifest, ArtifactType};
#[cfg(target_os = "linux")]
use ah_domain_types::desktop_session::DesktopSession;
use ah_process_output::ReliableOutput;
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

    /// Desktop session ID or friendly name to record (GuiAssert substrate;
    /// the native recorder records the ambient display)
    #[arg(long)]
    pub session: Option<String>,

    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,
}

/// Stop a previously started asynchronous recording.
#[derive(Args, Clone, Debug)]
pub struct RecordStopArgs {
    /// The recording to stop, as `record-start` printed it (GuiAssert
    /// substrate; default: the only recording in progress in the session)
    pub recording_id: Option<String>,

    /// Desktop session ID or friendly name whose recording to stop
    /// (GuiAssert substrate)
    #[arg(long)]
    pub session: Option<String>,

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
pub(crate) fn resolve_output(user: &Option<String>, prefix: &str, ext: &str) -> std::path::PathBuf {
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
    if let Ok(output) = command.args(["-t", "get_outputs", "--raw"]).reliable_output() {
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
        // GuiAssert desktop substrate (GA3): an explicit selection routes this
        // verb through the binding and never falls back to the native path.
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate::run_screenshot(&ga, &self).await;
        }
        // GA7 / DMI-AREQ1: the daemon captures the screen under its own grant.
        if super::daemon_input::routed() {
            return self.run_routed().await;
        }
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

    /// GA7 / DMI-AREQ1: the capture is made by the daemon, which holds the
    /// Screen Recording grant; this process only names the output file. The
    /// output path is made absolute here, because the daemon's working
    /// directory is not the caller's.
    async fn run_routed(&self) -> Result<()> {
        let output = super::daemon_input::absolute_output_path(&resolve_output(
            &self.output,
            "screenshot",
            "png",
        ))?;
        let manifest: ArtifactManifest = super::daemon_input::perform_data(
            DesktopOp::Screenshot {
                region: self.region.clone(),
                output: Some(output),
            },
            "the screenshot",
        )
        .await?;
        manifest
            .validate()
            .map_err(|e| anyhow::anyhow!("the capture manifest is invalid: {e}"))?;
        print_capture_manifest(&manifest, self.json, "Screenshot");
        Ok(())
    }

    /// macOS — Computer-Use **M3.d**; see [`macos_capture_still`].
    #[cfg(target_os = "macos")]
    async fn run_macos(&self) -> Result<()> {
        let manifest = macos_capture_still(self.output.as_deref(), self.region.as_deref()).await?;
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

/// Capture a still on macOS and describe it in an [`ArtifactManifest`] —
/// Computer-Use **M3.d**, shared by `ah desktop screenshot` and the capture
/// pass so the two cannot drift apart.
///
/// Two legs, exactly as the tree read has since M3.c. Outside the session,
/// the capture is dispatched into `gui/<uid>` as a LaunchAgent and what comes
/// back is the *manifest the inner leg produced*, re-parsed here through
/// [`ArtifactManifest`]. That re-parse is not ceremony: it is what makes the
/// schema the contract across the dispatch boundary, so an inner leg that
/// emitted a macOS-shaped manifest would fail to deserialize rather than pass
/// through — the same discipline M3.b1 applies to `SpeechEvent` and M3.c to
/// `AccessibilityNode`.
#[cfg(target_os = "macos")]
pub(crate) async fn macos_capture_still(
    output: Option<&str>,
    region: Option<&str>,
) -> Result<ArtifactManifest> {
    let parsed_region = region.map(parse_region).transpose()?;

    let manifest = match super::macos_isolated::active()? {
        Some(isolated) if !isolated.running_inside() => {
            let output = super::macos_capture::dispatch_output_path(output)?;
            isolated.screenshot(&output, region).await?
        }
        isolated => {
            // The in-session leg, or a current-user macOS caller. Either way
            // the capture happens right here, in this process, whose code
            // identity is what TCC will consult.
            let output_path = match &isolated {
                Some(_) => super::macos_capture::dispatch_output_path(output)?,
                None => resolve_output(&output.map(str::to_string), "screenshot", "png"),
            };
            let session_id = isolated
                .as_ref()
                .map(|s| format!("macos-isolated-{}", s.account))
                .unwrap_or_else(|| {
                    format!("capture-{}", chrono::Utc::now().format("%Y%m%dT%H%M%S"))
                });
            let path = output_path.clone();
            let dimensions = tokio::task::spawn_blocking(move || {
                super::macos_capture::capture_still(&path, parsed_region)
            })
            .await??;
            let entry = build_screenshot_artifact(&output_path, Some(dimensions))?;
            single_artifact_manifest_for_session(session_id, entry)
        }
    };

    manifest
        .validate()
        .map_err(|e| anyhow::anyhow!("the capture manifest is invalid: {e}"))?;
    Ok(manifest)
}

/// macOS — Computer-Use **M3.d**: make a recording and describe it as a manifest.
///
/// Both the CLI's direct path and the daemon's routed path (GA7) call this, so
/// the manifest is the same whichever process made the recording. The duration
/// and dimensions are read back out of the movie that was written.
#[cfg(target_os = "macos")]
pub(crate) async fn macos_record_manifest(
    output: Option<&str>,
    duration: f64,
) -> Result<ArtifactManifest> {
    let manifest = match super::macos_isolated::active()? {
        Some(isolated) if !isolated.running_inside() => {
            let output = super::macos_capture::dispatch_output_path(output)?;
            isolated.record(&output, duration).await?
        }
        isolated => {
            let output = match &isolated {
                Some(_) => super::macos_capture::dispatch_output_path(output)?,
                None => resolve_output(&output.map(str::to_string), "recording", "mov"),
            };
            let session_id = isolated
                .as_ref()
                .map(|s| format!("macos-isolated-{}", s.account))
                .unwrap_or_else(|| {
                    format!("capture-{}", chrono::Utc::now().format("%Y%m%dT%H%M%S"))
                });
            let path = output.clone();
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
    Ok(manifest)
}

/// Render a capture manifest the way the rest of `ah desktop` renders results.
///
/// The human rendering reports the *measured* properties rather than what was
/// asked for, because those are the two numbers a caller checking "did this
/// work" actually needs.
pub(crate) fn print_capture_manifest(manifest: &ArtifactManifest, json: bool, noun: &str) {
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
        // GuiAssert desktop substrate (GA3): an explicit selection routes this
        // verb through the binding and never falls back to the native path.
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate::run_record(&ga, &self).await;
        }
        // GA7 / DMI-AREQ1: the daemon records the screen under its own grant.
        if super::daemon_input::routed() {
            return self.run_routed().await;
        }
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
        let manifest = macos_record_manifest(self.output.as_deref(), self.duration).await?;
        print_capture_manifest(&manifest, self.json, "Recording");
        Ok(())
    }

    /// GA7 / DMI-AREQ1: the recording is made by the daemon. The output path is
    /// made absolute here, for the same reason as the screenshot's.
    async fn run_routed(&self) -> Result<()> {
        let output = super::daemon_input::absolute_output_path(&resolve_output(
            &self.output,
            "recording",
            "mov",
        ))?;
        let manifest: ArtifactManifest = super::daemon_input::perform_data(
            DesktopOp::Record {
                duration_secs: self.duration,
                output: Some(output),
            },
            "the recording",
        )
        .await?;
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
        // GuiAssert substrate (GA5a): a recording id in the targeted session.
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate_session::run_record_start(&ga, &self).await;
        }
        if self.session.is_some() {
            anyhow::bail!(
                "--session is honoured by the GuiAssert desktop substrate only; the native \
                 recorder records the ambient display"
            );
        }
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
        // GuiAssert substrate (GA5a): stop a recording by id.
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate_session::run_record_stop(&ga, &self).await;
        }
        if self.session.is_some() || self.recording_id.is_some() {
            anyhow::bail!(
                "a recording id and --session are honoured by the GuiAssert desktop substrate \
                 only; the native recorder keeps a single host-wide recording"
            );
        }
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
// Capture pass — Design-First Product Development M3
// ---------------------------------------------------------------------------
//
// `ah desktop capture-pass` walks a running application through the routes a
// plan names and keeps one capture per distinct screen, together with every
// route that reached it. It exists because a mockup of an existing product is
// only as good as its source material, and a screenshot without the
// navigation that produced it cannot be related back to the real product: an
// annotation on "the settings mockup" has to resolve to a screen a person can
// open.
//
// Three properties are the point, and each is enforced here rather than left
// to the caller:
//
// * Provenance. Every screen records the routes that reached it, and a screen
//   reached two ways records both. Screens are identified by what the
//   platform reports (the focused window's title), not by which route was
//   taken, so two routes landing on one screen are recognised as such.
// * Attachability. Captures are written in the feedback content directory
//   layout (`assets/captures/<screen>.png` plus `data/captures.json`), with a
//   ready-made attachment and source-capture pair per screen, so a mockup
//   built from them needs no bespoke plumbing (specs/Agent-Feedback.md
//   § "Captured screens").
// * No blank images. A display that cannot be captured is refused before the
//   first step with the reason named, and a frame that decodes to a single
//   color (or nothing visible) is rejected rather than stored: an agent
//   shown a black rectangle will believe it is looking at a sparse UI.

/// Schema tag written into every capture manifest.
pub const CAPTURE_MANIFEST_SCHEMA: &str = "ah.desktop.capture-pass/v1";

/// Longest settle delay a plan may ask for, in milliseconds.
const MAX_SETTLE_MS: u64 = 60_000;

/// Longest `wait` step a plan may contain, in milliseconds.
const MAX_WAIT_STEP_MS: u64 = 60_000;

/// Default delay after a route's last step before the screen is identified.
const DEFAULT_SETTLE_MS: u64 = 500;

/// How many consecutive probes, and how far apart, decide that a screen has
/// stopped changing (see [`identify_settled_screen`]).
const STABILITY_PROBES: usize = 12;
const STABILITY_INTERVAL_MS: u64 = 150;

/// Longest screen id derived from a window title.
const MAX_SCREEN_ID_CHARS: usize = 64;

/// One input step of a capture route, executed through the same `ah desktop`
/// verb an agent would use, so the pass drives the application exactly as the
/// rest of the desktop-automation capability does.
///
/// Serialized externally tagged: `{"key": "ctrl+p"}`, `{"type": "hello"}`,
/// `{"click": {"x": 10, "y": 20}}`, `{"action": {"path": "...", "action":
/// "click"}}`, `{"wait": 250}`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum CaptureStep {
    /// Press a key combination (`ah desktop key`).
    Key(String),
    /// Type text at the current focus (`ah desktop type`).
    Type(String),
    /// Click at screen coordinates (`ah desktop click`).
    Click {
        /// Horizontal screen coordinate.
        x: f64,
        /// Vertical screen coordinate.
        y: f64,
    },
    /// Invoke an accessibility action on an element (`ah desktop action`).
    #[serde(rename_all = "camelCase")]
    Action {
        /// Element path, as `ah desktop find` reports it.
        path: String,
        /// Action name, e.g. `click`, `activate`, `set_value`.
        action: String,
        /// Value for `set_value`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
    },
    /// Wait a number of milliseconds.
    Wait(u64),
}

impl CaptureStep {
    fn validate(&self) -> Result<()> {
        match self {
            CaptureStep::Key(key) if key.trim().is_empty() => {
                anyhow::bail!("a key step needs a key combination")
            }
            CaptureStep::Click { x, y } if !(x.is_finite() && y.is_finite()) => {
                anyhow::bail!("a click step needs finite coordinates")
            }
            CaptureStep::Action { path, action, .. }
                if path.trim().is_empty() || action.trim().is_empty() =>
            {
                anyhow::bail!("an action step needs an element path and an action name")
            }
            CaptureStep::Wait(ms) if *ms > MAX_WAIT_STEP_MS => {
                anyhow::bail!("a wait step may last at most {MAX_WAIT_STEP_MS} ms, got {ms}")
            }
            _ => Ok(()),
        }
    }

    /// The `ah desktop` argv that performs this step, or `None` for a step the
    /// pass performs itself (`wait`). Pure, so the mapping is asserted without
    /// a desktop.
    pub(crate) fn desktop_argv(&self, session: Option<&str>) -> Option<Vec<String>> {
        let mut argv = vec!["desktop".to_string()];
        let push_session = |argv: &mut Vec<String>| {
            if let Some(session) = session {
                argv.push("--session".to_string());
                argv.push(session.to_string());
            }
        };
        match self {
            CaptureStep::Key(key) => {
                argv.push("key".to_string());
                push_session(&mut argv);
                argv.push("--".to_string());
                argv.push(key.clone());
            }
            CaptureStep::Type(text) => {
                argv.push("type".to_string());
                push_session(&mut argv);
                argv.push("--".to_string());
                argv.push(text.clone());
            }
            CaptureStep::Click { x, y } => {
                argv.push("click".to_string());
                push_session(&mut argv);
                argv.push("--".to_string());
                argv.push(x.to_string());
                argv.push(y.to_string());
            }
            CaptureStep::Action {
                path,
                action,
                value,
            } => {
                argv.push("action".to_string());
                push_session(&mut argv);
                if let Some(value) = value {
                    argv.push("--value".to_string());
                    argv.push(value.clone());
                }
                argv.push("--".to_string());
                argv.push(path.clone());
                argv.push(action.clone());
            }
            CaptureStep::Wait(_) => return None,
        }
        Some(argv)
    }
}

/// One named route: the steps that lead from the start screen to a screen.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CaptureRoute {
    /// Unique name of the route within the plan.
    pub name: String,
    /// Steps from the start screen. Empty captures the start screen itself.
    #[serde(default)]
    pub steps: Vec<CaptureStep>,
    /// The screen this route reaches, when the caller knows it better than
    /// the platform can report it (an application whose window title never
    /// changes, or a display with no window manager to ask). Without it the
    /// screen is identified by the focused window's title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<String>,
}

/// A capture plan: how to return to the start screen, and how to reach every
/// screen worth capturing from there.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CapturePlan {
    /// Steps that return the application to its start screen. Run before every
    /// route, so each route is measured from the same place.
    #[serde(default)]
    pub reset: Vec<CaptureStep>,
    /// The routes to capture, in order.
    pub routes: Vec<CaptureRoute>,
    /// Delay after the last step of a reset or route before the screen is
    /// identified, in milliseconds (default 500).
    #[serde(default = "default_settle_ms")]
    pub settle_ms: u64,
}

fn default_settle_ms() -> u64 {
    DEFAULT_SETTLE_MS
}

impl CapturePlan {
    /// Read and validate a plan from a JSON file.
    pub fn load(path: &std::path::Path) -> Result<Self> {
        let bytes =
            std::fs::read(path).with_context(|| format!("read capture plan {}", path.display()))?;
        let plan: CapturePlan = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse capture plan {}", path.display()))?;
        plan.validate()?;
        Ok(plan)
    }

    /// Check the plan can be executed and its results attributed: at least one
    /// route, unique non-empty route names, valid steps, usable screen names.
    pub fn validate(&self) -> Result<()> {
        if self.routes.is_empty() {
            anyhow::bail!("a capture plan needs at least one route");
        }
        if self.settle_ms > MAX_SETTLE_MS {
            anyhow::bail!(
                "settleMs may be at most {MAX_SETTLE_MS} ms, got {}",
                self.settle_ms
            );
        }
        for step in &self.reset {
            step.validate().context("in the reset steps")?;
        }
        let mut names = std::collections::HashSet::new();
        for route in &self.routes {
            if route.name.trim().is_empty() {
                anyhow::bail!("every capture route needs a name");
            }
            if !names.insert(route.name.as_str()) {
                anyhow::bail!("route name '{}' is used twice", route.name);
            }
            if let Some(screen) = &route.screen {
                if screen_id_slug(screen).is_none() {
                    anyhow::bail!(
                        "route '{}' declares screen '{screen}', which has no letters or digits to name a file after",
                        route.name
                    );
                }
            }
            for step in &route.steps {
                step.validate().with_context(|| format!("in route '{}'", route.name))?;
            }
        }
        Ok(())
    }
}

/// A route as recorded in the manifest: its name and the steps it took.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedRoute {
    /// The route's name in the plan.
    pub name: String,
    /// The steps that led from the start screen to this screen.
    pub steps: Vec<CaptureStep>,
}

/// One distinct screen of the application and every route that reached it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapturedScreen {
    /// Stable screen id: the declared screen name or the window title,
    /// reduced to a file-name-safe slug.
    pub id: String,
    /// The focused window's title when the screen was first reached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The capture, relative to the feedback content directory.
    pub src: String,
    /// Width of the capture in pixels.
    pub width: u32,
    /// Height of the capture in pixels.
    pub height: u32,
    /// SHA-256 of the capture file, hex encoded.
    pub sha256: String,
    /// Every route that reached this screen, in the order they were run.
    pub routes: Vec<RecordedRoute>,
    /// The capture as a feedback attachment, ready to put on a request.
    pub attachment: ah_rest_api_contract::FeedbackAttachment,
    /// The value a mockup derived from this screen carries as its
    /// attachment's `sourceCapture`.
    pub source_capture: ah_rest_api_contract::SourceCapture,
}

/// What a capture pass wrote: `data/captures.json` in the content directory.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureManifest {
    /// Always [`CAPTURE_MANIFEST_SCHEMA`].
    pub schema: String,
    /// When the pass finished (RFC 3339).
    pub captured_at: String,
    /// The desktop session the application ran in, when there was one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The focused window's title at the start screen, when one was reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_title: Option<String>,
    /// The distinct screens, in the order they were first reached.
    pub screens: Vec<CapturedScreen>,
}

/// A rectangle in display coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenRect {
    /// Left edge.
    pub x: i64,
    /// Top edge.
    pub y: i64,
    /// Width (positive).
    pub width: i64,
    /// Height (positive).
    pub height: i64,
}

impl ScreenRect {
    /// The `x1,y1,x2,y2` spelling `ah desktop screenshot --region` takes.
    pub(crate) fn region_arg(&self) -> String {
        format!(
            "{},{},{},{}",
            self.x,
            self.y,
            self.x + self.width,
            self.y + self.height
        )
    }
}

/// What the platform reports about the screen currently showing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScreenProbe {
    /// The focused window's title, when there is a focused window.
    pub title: Option<String>,
    /// The focused window's bounds, when the platform reports them.
    pub rect: Option<ScreenRect>,
}

/// Why a capture cannot produce a real frame here. Each variant's message
/// names the reason and what would make capture possible, because the whole
/// point of refusing is that the caller learns why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureUnavailable {
    /// No display to capture from.
    NoDisplay {
        /// What is missing.
        detail: String,
    },
    /// The display the session names is gone: its server exited or crashed.
    DisplayGone {
        /// The display handle.
        display: String,
    },
    /// macOS: this process is not in a GUI (Aqua) session, and macOS has no
    /// headless capture.
    NoGuiSession {
        /// The session the process is in, as launchd names it.
        detail: String,
    },
    /// macOS: the responsible process holds no Screen Recording grant.
    ScreenRecordingDenied {
        /// What the capture tool reported.
        detail: String,
    },
    /// macOS: `screencapture` obtained no frame and does not say why.
    NoFrameObtained {
        /// What the capture tool reported.
        detail: String,
    },
    /// The frame decoded to one color: the display is not rendering.
    BlankFrame {
        /// The single color, as `#rrggbbaa`.
        color: String,
        /// Frame width in pixels.
        width: u32,
        /// Frame height in pixels.
        height: u32,
    },
    /// The frame is fully transparent: nothing visible was captured.
    TransparentFrame {
        /// Frame width in pixels.
        width: u32,
        /// Frame height in pixels.
        height: u32,
    },
    /// The capture tool wrote something that is not a decodable image.
    UndecodableFrame {
        /// The decoder's complaint.
        detail: String,
    },
}

impl CaptureUnavailable {
    /// Stable machine-readable reason code, for `--json` callers.
    pub fn code(&self) -> &'static str {
        match self {
            CaptureUnavailable::NoDisplay { .. } => "no-display",
            CaptureUnavailable::DisplayGone { .. } => "display-gone",
            CaptureUnavailable::NoGuiSession { .. } => "no-gui-session",
            CaptureUnavailable::ScreenRecordingDenied { .. } => "screen-recording-denied",
            CaptureUnavailable::NoFrameObtained { .. } => "no-frame-obtained",
            CaptureUnavailable::BlankFrame { .. } => "blank-frame",
            CaptureUnavailable::TransparentFrame { .. } => "transparent-frame",
            CaptureUnavailable::UndecodableFrame { .. } => "undecodable-frame",
        }
    }
}

impl std::fmt::Display for CaptureUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CaptureUnavailable::NoDisplay { detail } => write!(
                f,
                "capture is unavailable: no usable display ({detail}). On Linux, \
                 `ah desktop session new` starts a headless compositor that can be captured"
            ),
            CaptureUnavailable::DisplayGone { display } => write!(
                f,
                "capture is unavailable: the session's display {display} is gone (its server \
                 exited or crashed, and nothing is listening on its socket); start a new session \
                 with `ah desktop session new`"
            ),
            CaptureUnavailable::NoGuiSession { detail } => write!(
                f,
                "capture is unavailable: {detail}. macOS has no headless capture: \
                 ScreenCaptureKit needs a logged-in GUI (Aqua) session, so run the pass on a \
                 logged-in desktop or through the managed executor's isolated session \
                 (AH_DESKTOP_SESSION_BACKEND=macos-isolated)"
            ),
            CaptureUnavailable::ScreenRecordingDenied { detail } => write!(
                f,
                "capture is unavailable: the Screen Recording (TCC) permission is not granted to \
                 the process macOS holds responsible for this capture ({detail}); grant it, or \
                 capture through the managed executor's isolated session"
            ),
            CaptureUnavailable::NoFrameObtained { detail } => write!(
                f,
                "capture is unavailable: screencapture obtained no frame ({detail}). It prints \
                 this for a Screen Recording (TCC) refusal and for a missing Aqua session alike; \
                 it does not mean the machine has no display"
            ),
            CaptureUnavailable::BlankFrame {
                color,
                width,
                height,
            } => write!(
                f,
                "capture rejected: the {width}x{height} frame is a single color ({color}), \
                 which is what a display that is not rendering produces, not a screen of the \
                 application; nothing was stored"
            ),
            CaptureUnavailable::TransparentFrame { width, height } => write!(
                f,
                "capture rejected: the {width}x{height} frame is fully transparent, so nothing \
                 visible was captured; nothing was stored"
            ),
            CaptureUnavailable::UndecodableFrame { detail } => write!(
                f,
                "capture rejected: the capture tool wrote a file that does not decode as an \
                 image ({detail}); nothing was stored"
            ),
        }
    }
}

impl std::error::Error for CaptureUnavailable {}

/// The facts a usable frame establishes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameFacts {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// Decode a captured PNG and refuse it unless it shows something.
///
/// A frame is refused when it does not decode, when every pixel is the same
/// color (a compositor with nothing to draw, or a display that is not
/// rendering, produces exactly this), or when every pixel is fully
/// transparent. The check is exact rather than a threshold: a real screen of
/// an application is never one color, and a threshold would start rejecting
/// sparse but genuine screens.
pub fn inspect_captured_frame(bytes: &[u8]) -> Result<FrameFacts, CaptureUnavailable> {
    let undecodable = |detail: String| CaptureUnavailable::UndecodableFrame { detail };
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    // Expand palettes and low bit depths and strip 16-bit samples, so every
    // frame arrives as 8-bit gray, gray+alpha, RGB or RGBA.
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|e| undecodable(e.to_string()))?;
    let mut buffer = vec![
        0;
        reader.output_buffer_size().ok_or_else(|| {
            undecodable("the frame is too large to decode".to_string())
        })?
    ];
    let info = reader.next_frame(&mut buffer).map_err(|e| undecodable(e.to_string()))?;
    let (width, height) = (info.width, info.height);
    if width == 0 || height == 0 {
        return Err(undecodable(format!("zero dimensions ({width}x{height})")));
    }
    let channels = info.color_type.samples();
    let pixels = &buffer[..info.buffer_size()];

    // Rows may carry no padding after normalisation, but walk by line size to
    // stay correct if they ever do.
    let row_bytes = width as usize * channels;
    let rgba = |row: &[u8], x: usize| -> [u8; 4] {
        let p = &row[x * channels..x * channels + channels];
        match channels {
            1 => [p[0], p[0], p[0], 255],
            2 => [p[0], p[0], p[0], p[1]],
            3 => [p[0], p[1], p[2], 255],
            _ => [p[0], p[1], p[2], p[3]],
        }
    };
    let first = rgba(&pixels[..row_bytes], 0);
    let mut uniform = true;
    let mut any_visible = false;
    for row in pixels.chunks(info.line_size).take(height as usize) {
        let row = &row[..row_bytes];
        for x in 0..width as usize {
            let pixel = rgba(row, x);
            uniform &= pixel == first;
            any_visible |= pixel[3] != 0;
        }
        if !uniform && any_visible {
            return Ok(FrameFacts { width, height });
        }
    }
    if !any_visible {
        return Err(CaptureUnavailable::TransparentFrame { width, height });
    }
    Err(CaptureUnavailable::BlankFrame {
        color: format!(
            "#{:02x}{:02x}{:02x}{:02x}",
            first[0], first[1], first[2], first[3]
        ),
        width,
        height,
    })
}

/// Decide whether a Linux capture environment names a display that can be
/// captured, before any step runs.
///
/// `session_display` is the display the session's metadata names, read
/// *without* the liveness filter [`super::session::load_metadata`] applies, so
/// a display that died is reported as gone rather than as absent;
/// `from_session` says whether there was session metadata at all; `ambient`
/// is what `WAYLAND_DISPLAY`/`DISPLAY` name when there was not.
///
/// The ambient environment is never consulted for a session that has
/// metadata: a session whose compositor is gone must not be "captured" by
/// grabbing whatever desktop the caller happens to sit in.
pub(crate) fn linux_capture_display_verdict(
    session_display: Option<super::session::SessionDisplay>,
    from_session: bool,
    ambient: Option<super::session::SessionDisplay>,
    liveness: impl Fn(&super::session::SessionDisplay) -> super::session::DisplayLiveness,
) -> Result<super::session::SessionDisplay, CaptureUnavailable> {
    use super::session::{DisplayLiveness, SessionDisplay};
    let display = match (from_session, session_display, ambient) {
        (true, Some(display), _) => display,
        (true, None, _) => {
            return Err(CaptureUnavailable::NoDisplay {
                detail: "the desktop session's metadata names no display: it was created \
                         without a compositor, or its compositor never started"
                    .to_string(),
            });
        }
        (false, _, Some(display)) => display,
        (false, _, None) => {
            return Err(CaptureUnavailable::NoDisplay {
                detail: "no desktop session names a display, and neither WAYLAND_DISPLAY nor \
                         DISPLAY is set"
                    .to_string(),
            });
        }
    };
    match liveness(&display) {
        DisplayLiveness::Dead => Err(CaptureUnavailable::DisplayGone {
            display: match &display {
                SessionDisplay::Wayland(socket) => format!("Wayland socket {socket}"),
                SessionDisplay::X11(name) => format!("X11 display {name}"),
            },
        }),
        DisplayLiveness::Live | DisplayLiveness::Unknown => Ok(display),
    }
}

/// The focused application window in a `swaymsg -t get_tree` document.
///
/// A window is a `con` or `floating_con` with a client process (`pid`); a
/// focused workspace or split container is not one, and yields `None` — the
/// display then shows no application window to identify a screen by.
/// See sway-ipc(7), `GET_TREE`.
pub(crate) fn focused_window_in_sway_tree(tree: &serde_json::Value) -> Option<ScreenProbe> {
    fn walk(node: &serde_json::Value) -> Option<&serde_json::Value> {
        if node.get("focused").and_then(serde_json::Value::as_bool) == Some(true) {
            return Some(node);
        }
        ["nodes", "floating_nodes"]
            .iter()
            .filter_map(|key| node.get(*key).and_then(serde_json::Value::as_array))
            .flatten()
            .find_map(walk)
    }
    let node = walk(tree)?;
    let is_window =
        matches!(
            node.get("type").and_then(serde_json::Value::as_str),
            Some("con" | "floating_con")
        ) && node.get("pid").and_then(serde_json::Value::as_i64).is_some_and(|pid| pid > 0);
    if !is_window {
        return None;
    }
    let rect = node.get("rect").and_then(|rect| {
        let field = |name: &str| rect.get(name).and_then(serde_json::Value::as_i64);
        let (x, y, width, height) = (field("x")?, field("y")?, field("width")?, field("height")?);
        (width > 0 && height > 0).then_some(ScreenRect {
            x,
            y,
            width,
            height,
        })
    });
    Some(ScreenProbe {
        title: node
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .filter(|title| !title.trim().is_empty()),
        rect,
    })
}

/// Reduce a title or declared screen name to a file-name-safe screen id:
/// lowercase ASCII letters and digits, other runs collapsed to `-`. `None`
/// when nothing nameable is left.
pub(crate) fn screen_id_slug(name: &str) -> Option<String> {
    let mut slug = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= MAX_SCREEN_ID_CHARS {
            break;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    (!slug.is_empty()).then_some(slug)
}

/// The platform half of a capture pass: everything that touches the desktop.
///
/// [`run_capture_pass`] owns the bookkeeping — route order, resets, screen
/// identity, the content-directory layout, frame inspection, cleanup — and
/// talks to the desktop only through this trait, so the bookkeeping is the
/// same on every platform and is tested without one.
pub trait CaptureDriver {
    /// Refuse, with the reason, a display that cannot be captured.
    fn preflight(&mut self) -> Result<(), CaptureUnavailable>;
    /// Perform one input step.
    fn perform(&mut self, step: &CaptureStep) -> Result<()>;
    /// Report the screen currently showing.
    fn probe(&mut self) -> Result<ScreenProbe>;
    /// Capture the display (or `region` of it) as a PNG at `output`.
    fn capture(&mut self, output: &std::path::Path, region: Option<ScreenRect>) -> Result<()>;
    /// The desktop session the application runs in, if there is one.
    fn session_id(&self) -> Option<String>;
    /// Sleep; a test driver advances simulated time instead.
    fn sleep(&mut self, duration: std::time::Duration) {
        std::thread::sleep(duration);
    }
}

/// Options that change how a pass captures, not what it visits.
#[derive(Debug, Clone, Default)]
pub struct CapturePassOptions {
    /// Capture the whole display instead of the focused window.
    pub full_screen: bool,
}

/// Run `steps` and wait for the screen to settle, returning what it settled
/// on.
fn identify_settled_screen(
    driver: &mut dyn CaptureDriver,
    steps: &[CaptureStep],
    settle_ms: u64,
    what: &str,
) -> Result<ScreenProbe> {
    for step in steps {
        match step {
            CaptureStep::Wait(ms) => driver.sleep(std::time::Duration::from_millis(*ms)),
            other => driver.perform(other).with_context(|| format!("{what}: step {other:?}"))?,
        }
    }
    driver.sleep(std::time::Duration::from_millis(settle_ms));
    // A screen is identified only once two consecutive probes agree, so a
    // window that is still mapping or retitling is not attributed to the
    // route that is still producing it.
    let mut previous = driver.probe().with_context(|| format!("{what}: identify the screen"))?;
    for _ in 0..STABILITY_PROBES {
        driver.sleep(std::time::Duration::from_millis(STABILITY_INTERVAL_MS));
        let current = driver.probe().with_context(|| format!("{what}: identify the screen"))?;
        if current == previous {
            return Ok(current);
        }
        previous = current;
    }
    anyhow::bail!(
        "{what}: the focused window kept changing for {} ms after the last step, so the screen \
         it reached cannot be identified",
        STABILITY_PROBES as u64 * STABILITY_INTERVAL_MS
    )
}

/// Walk `plan` against the application `driver` reaches and write the
/// captures and their manifest into `content_dir`.
///
/// For every route: run the plan's reset steps and confirm the start screen
/// is showing again, run the route's steps, identify the screen they reached,
/// and either capture it (a screen not seen before) or add the route to the
/// screen already captured.
///
/// Captures are staged in a private directory beside their final names and
/// moved into place, followed by the manifest, only once every route has
/// succeeded. A failed pass therefore stores nothing and leaves an earlier
/// pass in the same content directory exactly as it was: a screen stored
/// before a later route failed would otherwise sit there with no manifest
/// naming the route that reached it, and an earlier manifest would name
/// captures this pass had replaced.
pub fn run_capture_pass(
    plan: &CapturePlan,
    content_dir: &std::path::Path,
    driver: &mut dyn CaptureDriver,
    options: &CapturePassOptions,
) -> Result<CaptureManifest> {
    use ah_rest_api_contract::{
        FEEDBACK_CAPTURE_MANIFEST_PATH, FEEDBACK_CAPTURES_DIR, FeedbackAttachment,
        FeedbackAttachmentType, SourceCapture,
    };
    use sha2::Digest;

    plan.validate()?;
    driver.preflight()?;

    let captures_dir = content_dir.join(FEEDBACK_CAPTURES_DIR);
    let manifest_path = content_dir.join(FEEDBACK_CAPTURE_MANIFEST_PATH);
    std::fs::create_dir_all(&captures_dir)
        .with_context(|| format!("create {}", captures_dir.display()))?;
    if let Some(parent) = manifest_path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }

    // Removed with everything in it when dropped, which is what a failed
    // pass relies on; on success it is empty by the time it is dropped.
    let staging = tempfile::Builder::new()
        .prefix(".capture-pass-")
        .tempdir_in(&captures_dir)
        .with_context(|| format!("create a staging directory in {}", captures_dir.display()))?;
    let mut staged: Vec<(std::path::PathBuf, std::path::PathBuf)> = Vec::new();
    let start = identify_settled_screen(driver, &plan.reset, plan.settle_ms, "the reset steps")?;

    // Screen identity key (declared name or observed title) -> index into
    // `screens`. Ids are allocated from the key's slug, disambiguated when two
    // different keys reduce to the same slug.
    let mut by_key: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut used_ids = std::collections::HashSet::new();
    let mut screens: Vec<CapturedScreen> = Vec::new();

    for route in &plan.routes {
        let what = format!("route '{}'", route.name);
        let at_start = identify_settled_screen(
            driver,
            &plan.reset,
            plan.settle_ms,
            &format!("{what}: reset"),
        )?;
        if start.title.is_some() && at_start.title != start.title {
            anyhow::bail!(
                "{what}: the reset steps did not return to the start screen (expected window \
                 '{}', found {}), so the route would not start where the plan says it does",
                start.title.as_deref().unwrap_or_default(),
                at_start
                    .title
                    .as_deref()
                    .map_or_else(|| "no focused window".to_string(), |t| format!("'{t}'"))
            );
        }

        let reached = identify_settled_screen(driver, &route.steps, plan.settle_ms, &what)?;
        let key = match (&route.screen, &reached.title) {
            (Some(declared), _) => format!("declared:{declared}"),
            (None, Some(title)) => format!("title:{title}"),
            (None, None) => anyhow::bail!(
                "{what}: no application window has focus, so the screen it reached cannot be \
                 identified; declare `screen` on the route if the platform cannot report it"
            ),
        };
        let recorded = RecordedRoute {
            name: route.name.clone(),
            steps: route.steps.clone(),
        };
        if let Some(&index) = by_key.get(&key) {
            screens[index].routes.push(recorded);
            continue;
        }

        let base = route
            .screen
            .as_deref()
            .or(reached.title.as_deref())
            .and_then(screen_id_slug)
            .unwrap_or_else(|| "screen".to_string());
        let mut id = base.clone();
        let mut suffix = 2;
        while !used_ids.insert(id.clone()) {
            id = format!("{base}-{suffix}");
            suffix += 1;
        }

        // Capture into the staging directory; a rejected frame is removed
        // there and never reaches its final name.
        let pending = staging.path().join(format!("{id}.png"));
        let final_path = captures_dir.join(format!("{id}.png"));
        let region = if options.full_screen {
            None
        } else {
            reached.rect
        };
        let captured = driver.capture(&pending, region);
        let bytes = captured.and_then(|()| {
            std::fs::read(&pending).with_context(|| {
                format!(
                    "the capture tool reported success but wrote nothing at {}",
                    pending.display()
                )
            })
        });
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(error) => {
                let _ = std::fs::remove_file(&pending);
                return Err(error.context(format!("{what}: capture screen '{id}'")));
            }
        };
        let facts = match inspect_captured_frame(&bytes) {
            Ok(facts) => facts,
            Err(reason) => {
                let _ = std::fs::remove_file(&pending);
                return Err(
                    anyhow::Error::new(reason).context(format!("{what}: capture screen '{id}'"))
                );
            }
        };
        staged.push((pending, final_path));

        let src = format!("{FEEDBACK_CAPTURES_DIR}/{id}.png");
        let title = reached.title.clone();
        screens.push(CapturedScreen {
            id: id.clone(),
            title: title.clone(),
            src: src.clone(),
            width: facts.width,
            height: facts.height,
            sha256: hex::encode(sha2::Sha256::digest(&bytes)),
            routes: vec![recorded],
            attachment: FeedbackAttachment {
                id: Some(format!("capture-{id}")),
                attachment_type: FeedbackAttachmentType::Image,
                src: src.clone(),
                width: Some(facts.width),
                height: Some(facts.height),
                caption: Some(match &title {
                    Some(title) => format!("Captured screen: {title}"),
                    None => format!("Captured screen: {id}"),
                }),
                source_capture: None,
                derived: None,
            },
            source_capture: SourceCapture {
                screen: id.clone(),
                src,
            },
        });
        by_key.insert(key, screens.len() - 1);
    }

    let manifest = CaptureManifest {
        schema: CAPTURE_MANIFEST_SCHEMA.to_string(),
        captured_at: chrono::Utc::now().to_rfc3339(),
        session_id: driver.session_id(),
        start_title: start.title,
        screens,
    };
    let rendered = serde_json::to_vec_pretty(&manifest).context("serialize capture manifest")?;
    let pending_manifest = staging.path().join("captures.json");
    std::fs::write(&pending_manifest, rendered)
        .with_context(|| format!("write {}", pending_manifest.display()))?;
    // Every route succeeded: move the captures into place, then the manifest
    // that names them, so a reader never finds a manifest ahead of its files.
    for (pending, final_path) in &staged {
        std::fs::rename(pending, final_path)
            .with_context(|| format!("store capture {}", final_path.display()))?;
    }
    std::fs::rename(&pending_manifest, &manifest_path)
        .with_context(|| format!("write {}", manifest_path.display()))?;
    staging
        .close()
        .with_context(|| format!("remove the staging directory in {}", captures_dir.display()))?;
    Ok(manifest)
}

/// Run an `ah desktop` verb for a capture step through this same executable,
/// so the step takes exactly the path an agent's own call would.
fn run_desktop_verb(argv: &[String]) -> Result<()> {
    let exe = std::env::current_exe().context("resolve the running ah executable")?;
    let output = std::process::Command::new(&exe)
        .args(argv)
        .stdin(std::process::Stdio::null())
        .reliable_output()
        .with_context(|| format!("run ah {}", argv.join(" ")))?;
    if output.status.success() {
        return Ok(());
    }
    anyhow::bail!(
        "ah {} exited with {}: {}{}",
        argv.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stdout).trim(),
        String::from_utf8_lossy(&output.stderr).trim()
    )
}

/// The production [`CaptureDriver`]: the running desktop session.
pub struct LiveCaptureDriver {
    #[cfg(target_os = "linux")]
    target: super::session::DesktopTargetSession,
    #[cfg(target_os = "linux")]
    capture_env: DesktopCaptureEnv,
    #[cfg(target_os = "macos")]
    runtime: tokio::runtime::Handle,
    session: Option<String>,
}

impl LiveCaptureDriver {
    /// Attach to the session the application runs in. `session` selects one
    /// explicitly; without it the session is resolved as every other
    /// `ah desktop` verb resolves it. A capture pass never creates a session:
    /// a new session has no application in it to capture.
    pub fn open(session: Option<&str>, runtime: tokio::runtime::Handle) -> Result<Self> {
        #[cfg(target_os = "linux")]
        {
            // Linux drives everything synchronously; only macOS calls back
            // into async providers.
            drop(runtime);
            let target = super::session::resolve_existing_target_session(
                session,
                super::session::DEFAULT_APPIUM_ENDPOINT,
            )?;
            if target.is_mock() {
                return Err(CaptureUnavailable::NoDisplay {
                    detail: format!(
                        "desktop session {} is a mock session, whose screenshots are 1x1 \
                         placeholders rather than captures",
                        target.entity.id
                    ),
                }
                .into());
            }
            let capture_env = DesktopCaptureEnv::for_target(&target)?;
            let session = Some(target.entity.id.clone());
            Ok(Self {
                target,
                capture_env,
                session,
            })
        }

        #[cfg(target_os = "macos")]
        {
            Ok(Self {
                runtime,
                session: session.map(str::to_string),
            })
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (session, runtime);
            Err(CaptureUnavailable::NoDisplay {
                detail: "desktop capture is implemented for Linux and macOS".to_string(),
            }
            .into())
        }
    }
}

impl CaptureDriver for LiveCaptureDriver {
    fn preflight(&mut self) -> Result<(), CaptureUnavailable> {
        #[cfg(target_os = "linux")]
        {
            use super::session::{DisplayProbe, SessionDisplay};
            let raw =
                super::session::load_metadata_raw(&self.target.entity.id).map_err(|error| {
                    CaptureUnavailable::NoDisplay {
                        detail: format!("the session's metadata cannot be read: {error:#}"),
                    }
                })?;
            let from_session = raw.is_some();
            let session_display = raw
                .as_ref()
                .and_then(|metadata| SessionDisplay::from_session_handle(&metadata.display_handle));
            let ambient = std::env::var("WAYLAND_DISPLAY")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .map(SessionDisplay::Wayland)
                .or_else(|| {
                    std::env::var("DISPLAY")
                        .ok()
                        .and_then(|value| SessionDisplay::from_session_handle(&value))
                });
            let probe = DisplayProbe::from_env();
            linux_capture_display_verdict(session_display, from_session, ambient, |display| {
                probe.liveness(display)
            })
            .map(|_| ())
        }

        #[cfg(target_os = "macos")]
        {
            let isolated_route = super::macos_isolated::active()
                .map_err(|error| CaptureUnavailable::NoGuiSession {
                    detail: format!("the isolated-session selection is unusable: {error:#}"),
                })?
                .is_some_and(|isolated| !isolated.running_inside());
            let manager = std::process::Command::new("/bin/launchctl")
                .arg("managername")
                .reliable_output()
                .ok()
                .filter(|output| output.status.success())
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string());
            super::macos_capture::gui_session_verdict(isolated_route, manager.as_deref())
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            Err(CaptureUnavailable::NoDisplay {
                detail: "desktop capture is implemented for Linux and macOS".to_string(),
            })
        }
    }

    fn perform(&mut self, step: &CaptureStep) -> Result<()> {
        match step.desktop_argv(self.session.as_deref()) {
            Some(argv) => run_desktop_verb(&argv),
            None => Ok(()),
        }
    }

    fn probe(&mut self) -> Result<ScreenProbe> {
        #[cfg(target_os = "linux")]
        {
            // Sway's IPC names the focused window, works headless, and needs
            // no accessibility bus. A session without one reports no window,
            // and routes there must declare their screens.
            let socket = super::session::sway_ipc_socket_for_entity(&self.target.entity)
                .or_else(|| std::env::var_os("SWAYSOCK").map(std::path::PathBuf::from));
            let Some(socket) = socket else {
                return Ok(ScreenProbe::default());
            };
            let mut command = std::process::Command::new("swaymsg");
            command.arg("-s").arg(&socket).args(["-t", "get_tree", "--raw"]);
            let output = super::linux_pointer::command_output_with_timeout(
                command,
                &format!("query the sway tree through {}", socket.display()),
            )?;
            if !output.status.success() {
                anyhow::bail!(
                    "swaymsg get_tree exited with {}: {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
            let tree: serde_json::Value =
                serde_json::from_slice(&output.stdout).context("parse the sway tree")?;
            Ok(focused_window_in_sway_tree(&tree).unwrap_or_default())
        }

        #[cfg(target_os = "macos")]
        {
            let windows = self.runtime.block_on(super::provider::list_windows(None, true, None))?;
            Ok(windows
                .into_iter()
                .next()
                .map(|window| ScreenProbe {
                    rect: window.bounds.and_then(|[x, y, width, height]| {
                        (width >= 1.0 && height >= 1.0).then(|| ScreenRect {
                            x: x.round() as i64,
                            y: y.round() as i64,
                            width: width.round() as i64,
                            height: height.round() as i64,
                        })
                    }),
                    title: Some(window.title).filter(|title| !title.trim().is_empty()),
                })
                .unwrap_or_default())
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            Ok(ScreenProbe::default())
        }
    }

    fn capture(&mut self, output: &std::path::Path, region: Option<ScreenRect>) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            let args = ScreenshotArgs {
                app: None,
                region: region.map(|rect| rect.region_arg()),
                session: self.session.clone(),
                new_session: false,
                output: Some(output.display().to_string()),
                json: false,
            };
            args.capture_with_available_backend(output, &self.capture_env).map(|_| ())
        }

        #[cfg(target_os = "macos")]
        {
            let output_arg = output.display().to_string();
            let region_arg = region.map(|rect| rect.region_arg());
            self.runtime
                .block_on(macos_capture_still(
                    Some(&output_arg),
                    region_arg.as_deref(),
                ))
                .map(|_| ())
                .map_err(|error| {
                    match super::macos_capture::classify_still_failure(&format!("{error:#}")) {
                        Some(reason) => anyhow::Error::new(reason),
                        None => error,
                    }
                })
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (output, region);
            anyhow::bail!("desktop capture is implemented for Linux and macOS")
        }
    }

    fn session_id(&self) -> Option<String> {
        self.session.clone()
    }
}

/// Walk a running application's screens and write them, with the navigation
/// that reached each one, into a feedback content directory.
///
/// The capture pass is how an existing product becomes mockup source
/// material: every screen lands at `assets/captures/<screen>.png` with the
/// routes that reached it recorded in `data/captures.json`, ready to attach to
/// a feedback request and to name as a mockup's `sourceCapture`.
#[derive(Args, Clone, Debug)]
pub struct CapturePassArgs {
    /// Capture plan (JSON): `reset` steps back to the start screen and the
    /// `routes` to every screen worth capturing.
    #[arg(long)]
    pub plan: std::path::PathBuf,

    /// Feedback content directory to write into, e.g.
    /// `.ah/feedback/<task>/<feedback>` (created if missing).
    #[arg(long)]
    pub content_dir: std::path::PathBuf,

    /// Existing desktop session ID or friendly name.
    #[arg(long)]
    pub session: Option<String>,

    /// Capture the whole display rather than the focused window.
    #[arg(long)]
    pub full_screen: bool,

    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,
}

impl CapturePassArgs {
    pub async fn run(self) -> Result<()> {
        // GuiAssert substrate (GA5a): the same pass, with GuiAssert's verbs as
        // its probe, steps and captures (super::substrate_runner).
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate_runner::run_capture_pass(&ga, &self).await;
        }
        let plan = CapturePlan::load(&self.plan)?;
        let content_dir = std::path::absolute(&self.content_dir)
            .with_context(|| format!("resolve content directory {}", self.content_dir.display()))?;
        let options = CapturePassOptions {
            full_screen: self.full_screen,
        };
        let session = self.session.clone();
        let runtime = tokio::runtime::Handle::current();
        // The pass drives child processes and sleeps between probes; it runs
        // off the async executor so it blocks nothing else.
        let result = tokio::task::spawn_blocking(move || {
            let mut driver = LiveCaptureDriver::open(session.as_deref(), runtime)?;
            run_capture_pass(&plan, &content_dir, &mut driver, &options)
        })
        .await
        .context("the capture pass task panicked")?;
        report_capture_pass(result, &self)
    }
}

/// Print a capture pass's outcome (its manifest, or its error with the
/// stable reason code under `--json`) and return the error, if any.
pub(crate) fn report_capture_pass(
    result: Result<CaptureManifest>,
    args: &CapturePassArgs,
) -> Result<()> {
    match result {
        Ok(manifest) => {
            if args.json {
                println!("{}", serde_json::to_string_pretty(&manifest)?);
            } else {
                for screen in &manifest.screens {
                    let routes: Vec<&str> =
                        screen.routes.iter().map(|route| route.name.as_str()).collect();
                    println!(
                        "{} ({}x{}) <- {}  [{}]",
                        screen.src,
                        screen.width,
                        screen.height,
                        routes.join(", "),
                        screen.title.as_deref().unwrap_or("untitled")
                    );
                }
                println!(
                    "{} screen(s) captured; manifest: {}",
                    manifest.screens.len(),
                    args.content_dir
                        .join(ah_rest_api_contract::FEEDBACK_CAPTURE_MANIFEST_PATH)
                        .display()
                );
            }
            Ok(())
        }
        Err(error) => {
            if args.json {
                let reason = error.chain().find_map(|cause| {
                    cause.downcast_ref::<CaptureUnavailable>().map(CaptureUnavailable::code)
                });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "command": "desktop_capture_pass",
                        "error": format!("{error:#}"),
                        "reason": reason,
                    }))?
                );
            }
            Err(error)
        }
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
    #[serial_test::parallel(env)]
    fn test_parse_region_valid() {
        let (x, y, w, h) = parse_region("100,200,500,600").unwrap();
        assert_eq!(x, 100);
        assert_eq!(y, 200);
        assert_eq!(w, 400);
        assert_eq!(h, 400);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_region_with_spaces() {
        let (x, y, w, h) = parse_region(" 0 , 0 , 1920 , 1080 ").unwrap();
        assert_eq!(x, 0);
        assert_eq!(y, 0);
        assert_eq!(w, 1920);
        assert_eq!(h, 1080);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_region_invalid() {
        assert!(parse_region("100,200").is_err());
        assert!(parse_region("a,b,c,d").is_err());
        assert!(parse_region("").is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_resolve_output_user_supplied() {
        let p = resolve_output(&Some("/tmp/test.png".into()), "screenshot", "png");
        assert_eq!(p, std::path::PathBuf::from("/tmp/test.png"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_resolve_output_generated() {
        let p = resolve_output(&None, "screenshot", "png");
        let name = p.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with("screenshot-"));
        assert!(name.ends_with(".png"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_default_filename_format() {
        let name = default_filename("recording", "mp4");
        assert!(name.starts_with("recording-"));
        assert!(name.ends_with(".mp4"));
        // Should contain a timestamp segment.
        assert!(name.contains('T'));
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    // -----------------------------------------------------------------------
    // Capture pass (Design-First Product Development M3)
    // -----------------------------------------------------------------------
    //
    // Why a simulated application here: these tests pin the pass's own
    // bookkeeping — which routes are grouped under which screen, where files
    // land, what is refused and what is left behind when it is — and each
    // failure mode has to be staged exactly (a blank frame on the third
    // screen, a reset that does not reset). `ScriptedApp` is a state machine
    // with the same three screens and key bindings as
    // `fixtures/computer-use/gtk/fixture.py`; it writes real PNGs, so the
    // frame inspection, the content-directory layout and the contract types
    // all run for real. The real application, display and capture tools are
    // exercised end to end by `test_a_capture_pass_records_screens_with_their_navigation`
    // and `test_capture_fails_loudly_rather_than_returning_blank_images` in
    // `crates/ah-cli/tests/desktop_session.rs`.

    const HOME: &str = "Agent Harbor Test Fixture";
    const SETTINGS: &str = "Fixture Settings";
    const ABOUT: &str = "About Fixture";

    /// Encode a `width` x `height` RGBA PNG whose pixels `paint` chooses.
    fn encode_png(width: u32, height: u32, paint: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().expect("png header");
            let mut data = Vec::with_capacity((width * height * 4) as usize);
            for y in 0..height {
                for x in 0..width {
                    data.extend_from_slice(&paint(x, y));
                }
            }
            writer.write_image_data(&data).expect("png data");
        }
        bytes
    }

    /// A screen image with a distinct banner color per screen, so captures of
    /// different screens differ and none is a single color.
    fn screen_png(title: &str) -> Vec<u8> {
        let banner = match title {
            SETTINGS => [242, 140, 38, 255],
            ABOUT => [51, 166, 89, 255],
            _ => [74, 143, 217, 255],
        };
        encode_png(
            48,
            32,
            move |_x, y| {
                if y < 8 { banner } else { [245, 244, 242, 255] }
            },
        )
    }

    /// The simulated application: the fixture's screens and key bindings.
    struct ScriptedApp {
        screen: String,
        /// Screens whose frames come back as one flat color.
        blank_screens: Vec<String>,
        /// When set, `Escape` stops working — a reset that does not reset.
        broken_escape: bool,
        preflight: Result<(), CaptureUnavailable>,
        performed: Vec<CaptureStep>,
        captures: Vec<(String, Option<ScreenRect>)>,
    }

    impl ScriptedApp {
        fn new() -> Self {
            Self {
                screen: HOME.to_string(),
                blank_screens: Vec::new(),
                broken_escape: false,
                preflight: Ok(()),
                performed: Vec::new(),
                captures: Vec::new(),
            }
        }
    }

    impl CaptureDriver for ScriptedApp {
        fn preflight(&mut self) -> Result<(), CaptureUnavailable> {
            self.preflight.clone()
        }

        fn perform(&mut self, step: &CaptureStep) -> Result<()> {
            self.performed.push(step.clone());
            let CaptureStep::Key(key) = step else {
                anyhow::bail!("the scripted fixture only takes keys, got {step:?}");
            };
            let next = match (self.screen.as_str(), key.as_str()) {
                (HOME, "ctrl+p") => SETTINGS,
                (HOME, "ctrl+i") => ABOUT,
                (ABOUT, "Return") => SETTINGS,
                (SETTINGS | ABOUT, "Escape") if !self.broken_escape => HOME,
                (current, _) => current,
            };
            self.screen = next.to_string();
            Ok(())
        }

        fn probe(&mut self) -> Result<ScreenProbe> {
            let rect = if self.screen == HOME {
                ScreenRect {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                }
            } else {
                ScreenRect {
                    x: 718,
                    y: 380,
                    width: 484,
                    height: 322,
                }
            };
            Ok(ScreenProbe {
                title: Some(self.screen.clone()),
                rect: Some(rect),
            })
        }

        fn capture(&mut self, output: &std::path::Path, region: Option<ScreenRect>) -> Result<()> {
            self.captures.push((self.screen.clone(), region));
            let bytes = if self.blank_screens.contains(&self.screen) {
                encode_png(48, 32, |_, _| [0, 0, 0, 255])
            } else {
                screen_png(&self.screen)
            };
            std::fs::write(output, bytes)?;
            Ok(())
        }

        fn session_id(&self) -> Option<String> {
            Some("d-scripted".to_string())
        }

        fn sleep(&mut self, _duration: std::time::Duration) {}
    }

    fn key(combo: &str) -> CaptureStep {
        CaptureStep::Key(combo.to_string())
    }

    fn route(name: &str, steps: Vec<CaptureStep>) -> CaptureRoute {
        CaptureRoute {
            name: name.to_string(),
            steps,
            screen: None,
        }
    }

    /// The plan the desktop-session test runs against the real fixture.
    fn fixture_plan() -> CapturePlan {
        CapturePlan {
            reset: vec![key("Escape")],
            routes: vec![
                route("home", vec![]),
                route("settings-by-shortcut", vec![key("ctrl+p")]),
                route("about", vec![key("ctrl+i")]),
                route("settings-via-about", vec![key("ctrl+i"), key("Return")]),
            ],
            settle_ms: 0,
        }
    }

    /// Every file under `dir`, relative and sorted.
    fn files_under(dir: &std::path::Path) -> Vec<String> {
        fn walk(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(root, &path, out);
                } else {
                    out.push(path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"));
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, dir, &mut out);
        out.sort();
        out
    }

    /// Each capture written by a pass carries the route that reached its
    /// screen, and a screen reached two ways records both.
    ///
    /// Screens are identified by what the platform reports (the focused
    /// window's title), so the two routes into Settings — the shortcut, and
    /// About's default button — land on one screen with two routes rather than
    /// on two screens with one route each. The manifest on disk says the same
    /// as the value returned. A route that reaches an unidentifiable screen,
    /// and a reset that does not return to the start screen, are refused:
    /// either would attribute a capture to a route that did not produce it.
    /// Fails if screens arrive without provenance, leaving an agent unable to
    /// say which screen a mockup or an annotation refers to.
    ///
    /// @tag ah-cli
    /// @tag computer-use
    /// @spec specs/Computer-Use/Skills/Desktop-Automation.md
    /// @spec specs/Design-First-Product-Development.md
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_capture_records_the_navigation_route_that_reached_it() {
        let log_path = test_log_path("test_a_capture_records_the_navigation_route_that_reached_it");
        let content = tempfile::tempdir().unwrap();
        let mut app = ScriptedApp::new();
        let manifest = run_capture_pass(
            &fixture_plan(),
            content.path(),
            &mut app,
            &CapturePassOptions::default(),
        )
        .expect("capture pass");
        std::fs::write(&log_path, serde_json::to_string_pretty(&manifest).unwrap()).unwrap();

        let ids: Vec<&str> = manifest.screens.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "agent-harbor-test-fixture",
                "fixture-settings",
                "about-fixture"
            ],
            "one screen per distinct window, in the order first reached; log={}",
            log_path.display()
        );
        let routes_of = |id: &str| -> Vec<(String, Vec<CaptureStep>)> {
            manifest
                .screens
                .iter()
                .find(|screen| screen.id == id)
                .unwrap()
                .routes
                .iter()
                .map(|route| (route.name.clone(), route.steps.clone()))
                .collect()
        };
        assert_eq!(
            routes_of("agent-harbor-test-fixture"),
            vec![("home".to_string(), vec![])]
        );
        assert_eq!(
            routes_of("fixture-settings"),
            vec![
                ("settings-by-shortcut".to_string(), vec![key("ctrl+p")]),
                (
                    "settings-via-about".to_string(),
                    vec![key("ctrl+i"), key("Return")]
                ),
            ],
            "a screen reached two ways records both routes"
        );
        assert_eq!(
            routes_of("about-fixture"),
            vec![("about".to_string(), vec![key("ctrl+i")])]
        );
        let settings = &manifest.screens[1];
        assert_eq!(settings.title.as_deref(), Some(SETTINGS));
        assert_eq!(manifest.start_title.as_deref(), Some(HOME));
        assert_eq!(manifest.session_id.as_deref(), Some("d-scripted"));
        assert_eq!(manifest.schema, CAPTURE_MANIFEST_SCHEMA);

        // One capture per screen — the second route into Settings adds a
        // route, not a second image — each of the focused window only.
        let captured: Vec<&str> = app.captures.iter().map(|(screen, _)| screen.as_str()).collect();
        assert_eq!(captured, vec![HOME, SETTINGS, ABOUT]);
        assert_eq!(
            app.captures[1].1,
            Some(ScreenRect {
                x: 718,
                y: 380,
                width: 484,
                height: 322
            })
        );
        // Every route started from the start screen: a reset ran before each.
        let escapes = app.performed.iter().filter(|step| **step == key("Escape")).count();
        assert_eq!(escapes, 1 + fixture_plan().routes.len());

        // The manifest on disk is the provenance record, not just the return value.
        let on_disk: CaptureManifest = serde_json::from_slice(
            &std::fs::read(
                content.path().join(ah_rest_api_contract::FEEDBACK_CAPTURE_MANIFEST_PATH),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(on_disk, manifest);

        // A declared screen groups by the declaration, even across titles.
        let mut declared = fixture_plan();
        declared.routes = vec![
            CaptureRoute {
                screen: Some("Preferences".into()),
                ..route("p", vec![key("ctrl+p")])
            },
            CaptureRoute {
                screen: Some("Preferences".into()),
                ..route("a", vec![key("ctrl+i")])
            },
        ];
        let declared_dir = tempfile::tempdir().unwrap();
        let grouped = run_capture_pass(
            &declared,
            declared_dir.path(),
            &mut ScriptedApp::new(),
            &CapturePassOptions::default(),
        )
        .unwrap();
        assert_eq!(grouped.screens.len(), 1);
        assert_eq!(grouped.screens[0].id, "preferences");
        assert_eq!(grouped.screens[0].routes.len(), 2);

        // A reset that does not reset is refused, and leaves nothing behind.
        let broken_dir = tempfile::tempdir().unwrap();
        let mut broken = ScriptedApp::new();
        broken.broken_escape = true;
        let error = run_capture_pass(
            &fixture_plan(),
            broken_dir.path(),
            &mut broken,
            &CapturePassOptions::default(),
        )
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("did not return to the start screen")
                && !message.contains("settings-via-about")
                && message.contains("route 'about'"),
            "the first route after a stuck screen fails by name: {message}"
        );
        assert!(
            files_under(broken_dir.path()).is_empty(),
            "a failed pass stores nothing: {:?}",
            files_under(broken_dir.path())
        );
    }

    /// A capture is written where the feedback content conventions put
    /// attachable files, so a mockup built from it needs no bespoke plumbing.
    ///
    /// The pass writes into a directory laid out as
    /// `.ah/feedback/<task>/<feedback>/`: images under `assets/captures/` and
    /// the manifest at `data/captures.json`. Every screen's `src` is a
    /// well-formed content path that names the file on disk, its
    /// ready-made attachment and source-capture pair go onto a feedback
    /// request that passes the contract's own validation unchanged, and no
    /// staging file survives. Fails if captures land in a private directory
    /// an attachment cannot name.
    ///
    /// @tag ah-cli
    /// @tag computer-use
    /// @spec specs/Computer-Use/Skills/Desktop-Automation.md
    /// @spec specs/Design-First-Product-Development.md
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_capture_lands_in_the_feedback_content_directory_layout() {
        use ah_rest_api_contract::{
            CreateFeedbackRequest, FEEDBACK_CAPTURE_MANIFEST_PATH, FEEDBACK_CAPTURES_DIR,
            FeedbackAttachment, FeedbackAttachmentType, FeedbackType,
            validate_feedback_content_path,
        };
        use sha2::Digest;

        let log_path =
            test_log_path("test_a_capture_lands_in_the_feedback_content_directory_layout");
        let workspace = tempfile::tempdir().unwrap();
        let content_dir = workspace.path().join(".ah/feedback/task-1/fb-1");
        let manifest = run_capture_pass(
            &fixture_plan(),
            &content_dir,
            &mut ScriptedApp::new(),
            &CapturePassOptions::default(),
        )
        .expect("capture pass");
        let files = files_under(&content_dir);
        std::fs::write(&log_path, format!("{files:#?}\n")).unwrap();

        let mut expected: Vec<String> = manifest
            .screens
            .iter()
            .map(|screen| format!("{FEEDBACK_CAPTURES_DIR}/{}.png", screen.id))
            .collect();
        expected.push(FEEDBACK_CAPTURE_MANIFEST_PATH.to_string());
        expected.sort();
        assert_eq!(
            files, expected,
            "only captures and the manifest, in the layout"
        );

        for screen in &manifest.screens {
            validate_feedback_content_path(&screen.src).expect("src is a content path");
            assert!(screen.src.starts_with(&format!("{FEEDBACK_CAPTURES_DIR}/")));
            let bytes = std::fs::read(content_dir.join(&screen.src)).expect("src names the file");
            assert_eq!(hex::encode(sha2::Sha256::digest(&bytes)), screen.sha256);
            let facts = inspect_captured_frame(&bytes).expect("a real frame");
            assert_eq!((facts.width, facts.height), (screen.width, screen.height));
            assert_eq!(screen.attachment.src, screen.src);
            assert_eq!(
                screen.attachment.attachment_type,
                FeedbackAttachmentType::Image
            );
            assert_eq!(screen.attachment.width, Some(screen.width));
            assert_eq!(screen.source_capture.screen, screen.id);
            assert_eq!(screen.source_capture.src, screen.src);
        }

        // Straight onto a request: the capture as-is, and a derived mockup
        // naming it, with nothing translated in between.
        let settings = &manifest.screens[1];
        let request = CreateFeedbackRequest {
            questions: None,
            feedback_type: FeedbackType::Question,
            question: "Is this the settings screen you want changed?".to_string(),
            options: None,
            attachments: Some(vec![
                settings.attachment.clone(),
                FeedbackAttachment {
                    id: Some("mockup-settings".to_string()),
                    attachment_type: FeedbackAttachmentType::Image,
                    src: "assets/mockup-settings.png".to_string(),
                    width: Some(settings.width),
                    height: Some(settings.height),
                    caption: Some("Proposed settings".to_string()),
                    source_capture: Some(settings.source_capture.clone()),
                    derived: None,
                },
            ]),
            context: None,
            session_id: Some("session-1".to_string()),
            content_dir: Some(".ah/feedback/task-1/fb-1".to_string()),
            timeout: None,
            expires_at: None,
            origin: None,
            reframes: None,
            tags: Vec::new(),
        };
        request.validate_contract().expect("captures attach without translation");
        let wire = serde_json::to_value(&request).unwrap();
        assert_eq!(
            wire["attachments"][1]["sourceCapture"],
            serde_json::json!({ "screen": "fixture-settings", "src": "assets/captures/fixture-settings.png" })
        );
    }

    /// With no usable display the capture path returns an error naming the
    /// reason, and a frame that decodes to a single color is rejected rather
    /// than stored.
    ///
    /// Three layers: the Linux display verdict (no display, a display that is
    /// gone, and a session with no display never falling back to whatever
    /// desktop the caller sits in); the frame inspection (one color, fully
    /// transparent, undecodable — and a real two-color frame accepted); and a
    /// whole pass whose third screen comes back black, which must fail naming
    /// the blank frame and leave neither that capture, the ones before it, nor
    /// a manifest. Fails if blank or black images reach the caller, which an
    /// agent will mistake for a sparse UI.
    ///
    /// @tag ah-cli
    /// @tag computer-use
    /// @spec specs/Computer-Use/Skills/Desktop-Automation.md
    #[test]
    #[serial_test::parallel(env)]
    fn test_an_unusable_display_is_an_error_rather_than_a_blank_image() {
        use super::super::session::{DisplayLiveness, SessionDisplay};
        let log_path =
            test_log_path("test_an_unusable_display_is_an_error_rather_than_a_blank_image");
        let mut log = String::new();
        let live = |_: &SessionDisplay| DisplayLiveness::Live;
        let wayland = || SessionDisplay::Wayland("/run/user/1/ah-desktop-x/wayland-1".to_string());

        // The display verdict.
        let no_session_display =
            linux_capture_display_verdict(None, true, Some(wayland()), live).unwrap_err();
        log.push_str(&format!("{no_session_display}\n"));
        assert_eq!(no_session_display.code(), "no-display");
        assert!(
            no_session_display.to_string().contains("names no display"),
            "a session without a display must not fall back to the caller's desktop"
        );
        let nothing = linux_capture_display_verdict(None, false, None, live).unwrap_err();
        log.push_str(&format!("{nothing}\n"));
        assert_eq!(nothing.code(), "no-display");
        assert!(nothing.to_string().contains("neither WAYLAND_DISPLAY nor DISPLAY"));
        let gone =
            linux_capture_display_verdict(Some(wayland()), true, None, |_| DisplayLiveness::Dead)
                .unwrap_err();
        log.push_str(&format!("{gone}\n"));
        assert_eq!(gone.code(), "display-gone");
        assert!(gone.to_string().contains("/run/user/1/ah-desktop-x/wayland-1"));
        assert_eq!(
            linux_capture_display_verdict(Some(wayland()), true, None, live),
            Ok(wayland())
        );
        assert_eq!(
            linux_capture_display_verdict(
                None,
                false,
                Some(SessionDisplay::X11(":5".into())),
                |_| { DisplayLiveness::Unknown }
            ),
            Ok(SessionDisplay::X11(":5".into())),
            "a display that cannot be probed is believed, as everywhere else"
        );

        // The frame inspection.
        let black = encode_png(64, 48, |_, _| [0, 0, 0, 255]);
        match inspect_captured_frame(&black) {
            Err(CaptureUnavailable::BlankFrame {
                color,
                width,
                height,
            }) => {
                assert_eq!((color.as_str(), width, height), ("#000000ff", 64, 48));
            }
            other => panic!("a black frame must be rejected as blank, got {other:?}"),
        }
        let grey = encode_png(8, 8, |_, _| [128, 128, 128, 255]);
        assert_eq!(
            inspect_captured_frame(&grey).unwrap_err().code(),
            "blank-frame"
        );
        let invisible = encode_png(8, 8, |x, _| [x as u8 * 20, 0, 0, 0]);
        assert_eq!(
            inspect_captured_frame(&invisible).unwrap_err().code(),
            "transparent-frame"
        );
        assert_eq!(
            inspect_captured_frame(b"\x89PNG\r\n\x1a\nnot really").unwrap_err().code(),
            "undecodable-frame"
        );
        assert_eq!(
            inspect_captured_frame(&[]).unwrap_err().code(),
            "undecodable-frame"
        );
        // One differing pixel in the last row is enough to be a real frame.
        let nearly_flat = encode_png(64, 48, |x, y| {
            if (x, y) == (63, 47) {
                [1, 0, 0, 255]
            } else {
                [0, 0, 0, 255]
            }
        });
        assert_eq!(
            inspect_captured_frame(&nearly_flat).unwrap(),
            FrameFacts {
                width: 64,
                height: 48
            }
        );

        // A refused display fails the pass before any step, naming the reason.
        let refused_dir = tempfile::tempdir().unwrap();
        let mut refused = ScriptedApp::new();
        refused.preflight = Err(CaptureUnavailable::DisplayGone {
            display: "Wayland socket /gone".to_string(),
        });
        let error = run_capture_pass(
            &fixture_plan(),
            refused_dir.path(),
            &mut refused,
            &CapturePassOptions::default(),
        )
        .unwrap_err();
        log.push_str(&format!("{error:#}\n"));
        assert_eq!(
            error.downcast_ref::<CaptureUnavailable>().map(CaptureUnavailable::code),
            Some("display-gone")
        );
        assert!(
            refused.performed.is_empty(),
            "no step runs against an unusable display"
        );
        assert!(refused.captures.is_empty());

        // A blank frame mid-pass fails it and stores nothing at all.
        let blank_dir = tempfile::tempdir().unwrap();
        let mut blank = ScriptedApp::new();
        blank.blank_screens = vec![ABOUT.to_string()];
        let error = run_capture_pass(
            &fixture_plan(),
            blank_dir.path(),
            &mut blank,
            &CapturePassOptions::default(),
        )
        .unwrap_err();
        let message = format!("{error:#}");
        log.push_str(&format!("{message}\n"));
        std::fs::write(&log_path, &log).unwrap();
        let reason = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<CaptureUnavailable>())
            .expect("the reason travels as a typed cause");
        assert_eq!(reason.code(), "blank-frame");
        assert!(message.contains("route 'about'") && message.contains("single color"));
        assert_eq!(
            blank.captures.len(),
            3,
            "home and settings captured before about"
        );
        assert!(
            files_under(blank_dir.path()).is_empty(),
            "neither the blank frame, the captures before it, nor a manifest may remain: {:?}; log={}",
            files_under(blank_dir.path()),
            log_path.display()
        );

        // A failed pass over a directory an earlier pass filled leaves that
        // pass exactly as it was: no capture replaced, no manifest naming a
        // file that is gone.
        let earlier_dir = tempfile::tempdir().unwrap();
        run_capture_pass(
            &fixture_plan(),
            earlier_dir.path(),
            &mut ScriptedApp::new(),
            &CapturePassOptions::default(),
        )
        .expect("the earlier pass");
        let snapshot = |dir: &std::path::Path| -> Vec<(String, Vec<u8>)> {
            files_under(dir)
                .into_iter()
                .map(|file| {
                    let bytes = std::fs::read(dir.join(&file)).unwrap();
                    (file, bytes)
                })
                .collect()
        };
        let before = snapshot(earlier_dir.path());
        let mut failing = ScriptedApp::new();
        failing.blank_screens = vec![ABOUT.to_string()];
        // The same plan reaches the same screen ids, and the repainted frames
        // differ from the earlier ones, so any overwrite would show.
        let error = run_capture_pass(
            &fixture_plan(),
            earlier_dir.path(),
            &mut RepaintedApp(failing),
            &CapturePassOptions::default(),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("single color"), "{error:#}");
        assert_eq!(
            snapshot(earlier_dir.path()),
            before,
            "a failed pass must leave an earlier pass's captures and manifest untouched"
        );
    }

    /// [`ScriptedApp`] whose frames differ from the original's pixels, so a
    /// capture that replaced an earlier one would be visible.
    struct RepaintedApp(ScriptedApp);

    impl CaptureDriver for RepaintedApp {
        fn preflight(&mut self) -> Result<(), CaptureUnavailable> {
            self.0.preflight()
        }
        fn perform(&mut self, step: &CaptureStep) -> Result<()> {
            self.0.perform(step)
        }
        fn probe(&mut self) -> Result<ScreenProbe> {
            self.0.probe()
        }
        fn capture(&mut self, output: &std::path::Path, region: Option<ScreenRect>) -> Result<()> {
            self.0.capture(output, region)?;
            if self.0.blank_screens.contains(&self.0.screen) {
                return Ok(());
            }
            std::fs::write(
                output,
                encode_png(48, 32, |x, _| {
                    if x < 4 {
                        [255, 0, 255, 255]
                    } else {
                        [9, 9, 9, 255]
                    }
                }),
            )?;
            Ok(())
        }
        fn session_id(&self) -> Option<String> {
            self.0.session_id()
        }
        fn sleep(&mut self, _duration: std::time::Duration) {}
    }

    /// The step vocabulary maps onto the `ah desktop` verbs an agent would
    /// call, with the session pinned and positional text guarded by `--`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_capture_steps_drive_the_desktop_verbs() {
        let session = Some("d-1");
        assert_eq!(
            key("ctrl+p").desktop_argv(session).unwrap(),
            vec!["desktop", "key", "--session", "d-1", "--", "ctrl+p"]
        );
        assert_eq!(
            CaptureStep::Type("-v".into()).desktop_argv(None).unwrap(),
            vec!["desktop", "type", "--", "-v"]
        );
        assert_eq!(
            CaptureStep::Click { x: 10.0, y: 20.5 }.desktop_argv(session).unwrap(),
            vec!["desktop", "click", "--session", "d-1", "--", "10", "20.5"]
        );
        assert_eq!(
            CaptureStep::Action {
                path: "/0/1".into(),
                action: "set_value".into(),
                value: Some("x".into()),
            }
            .desktop_argv(session)
            .unwrap(),
            vec![
                "desktop",
                "action",
                "--session",
                "d-1",
                "--value",
                "x",
                "--",
                "/0/1",
                "set_value"
            ]
        );
        assert_eq!(CaptureStep::Wait(10).desktop_argv(session), None);

        // The wire form a plan file uses.
        let plan: CapturePlan = serde_json::from_value(serde_json::json!({
            "reset": [{ "key": "Escape" }],
            "routes": [
                { "name": "settings", "steps": [{ "key": "ctrl+p" }, { "wait": 100 }] },
                { "name": "home" }
            ]
        }))
        .unwrap();
        assert_eq!(plan.settle_ms, DEFAULT_SETTLE_MS);
        assert_eq!(
            plan.routes[0].steps,
            vec![key("ctrl+p"), CaptureStep::Wait(100)]
        );
        plan.validate().unwrap();
        for invalid in [
            serde_json::json!({ "routes": [] }),
            serde_json::json!({ "routes": [{ "name": "a" }, { "name": "a" }] }),
            serde_json::json!({ "routes": [{ "name": "a", "screen": "!!" }] }),
            serde_json::json!({ "routes": [{ "name": "a", "steps": [{ "wait": 600000 }] }] }),
        ] {
            let plan: CapturePlan = serde_json::from_value(invalid.clone()).unwrap();
            assert!(plan.validate().is_err(), "{invalid} must be refused");
        }
        assert!(
            serde_json::from_value::<CapturePlan>(
                serde_json::json!({ "routes": [{ "name": "a", "steps": [{ "swipe": 1 }] }] })
            )
            .is_err(),
            "an unknown step is a parse error, not a skipped step"
        );
    }

    /// The focused window, its title and its bounds are read from sway's tree;
    /// a focused workspace with no window is not a screen.
    #[test]
    #[serial_test::parallel(env)]
    fn test_the_focused_window_is_read_from_the_sway_tree() {
        let tree = serde_json::json!({
            "type": "root", "focused": false, "nodes": [{
                "type": "output", "focused": false, "nodes": [{
                    "type": "workspace", "name": "1", "focused": false,
                    "nodes": [{ "type": "con", "name": HOME, "pid": 10, "focused": false,
                                "rect": { "x": 0, "y": 0, "width": 1920, "height": 1080 } }],
                    "floating_nodes": [{ "type": "floating_con", "name": SETTINGS, "pid": 10,
                                         "focused": true,
                                         "rect": { "x": 718, "y": 380, "width": 484, "height": 322 } }]
                }]
            }]
        });
        assert_eq!(
            focused_window_in_sway_tree(&tree),
            Some(ScreenProbe {
                title: Some(SETTINGS.to_string()),
                rect: Some(ScreenRect {
                    x: 718,
                    y: 380,
                    width: 484,
                    height: 322
                }),
            })
        );
        let empty = serde_json::json!({
            "type": "root", "nodes": [{ "type": "output", "nodes": [{
                "type": "workspace", "name": "1", "focused": true, "nodes": [] }] }]
        });
        assert_eq!(focused_window_in_sway_tree(&empty), None);
        assert_eq!(
            screen_id_slug("  Fixture Settings — Ünïcode!! "),
            Some("fixture-settings-n-code".into())
        );
        assert_eq!(screen_id_slug("---"), None);
        assert_eq!(
            ScreenRect {
                x: 1,
                y: 2,
                width: 3,
                height: 4
            }
            .region_arg(),
            "1,2,4,6"
        );
    }
}
