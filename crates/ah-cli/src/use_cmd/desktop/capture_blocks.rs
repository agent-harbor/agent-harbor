// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop snapshot`, `ah desktop detect-changes` and `ah desktop
//! detect-windows`: thin CLIs over the Screen Activity Archive's capture
//! building blocks (`ah_screen_activity`, milestone SDS15).
//!
//! Spec: `specs/Screen-Activity-Archive.md` § "Capture building blocks as
//! implemented (SDS15)"; CLI: `specs/CLI/desktop.md` § "ah desktop
//! snapshot".
//!
//! Every exclusion (secure fields, private windows, capture-protected
//! surfaces, the `[screen-activity]` deny lists and pause) is applied inside
//! the building block; this module only resolves the configuration, picks
//! the reader, and prints. A configuration it cannot resolve refuses the
//! capture rather than run without the deny lists.
//!
//! Readers: on the GuiAssert substrate (the Linux default) GuiAssert reads
//! the session (AT-SPI on Linux). On the native substrate, macOS (AX API)
//! and Windows (UI Automation) have native readers behind the
//! `native-desktop-snapshot` feature, which is off until they have been
//! verified on those platforms; elsewhere the native substrate is refused.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_config_types::screen_activity::CaptureExclusionConfig;
use ah_desktop_guiassert::contract::{ImageRef, ImageSource, ImageSourceKind};
use ah_desktop_guiassert::{GuiAssert, GuiAssertConfig, TransportKind};
use ah_screen_activity::exclusions::{ExclusionPolicy, PauseGate};
use ah_screen_activity::guiassert_source::GuiAssertSource;
use ah_screen_activity::snapshot::{
    DisplayCapture, Snapshot, SnapshotOptions, SnapshotSource, capture_display, capture_focused,
};
use ah_screen_activity::staging::MemoryStaging;
use ah_screen_activity::{
    ChangeDetector, ChangeVerdict, DEFAULT_CHANGE_THRESHOLD, detect_windows,
    detect_windows_redacted,
};
use anyhow::{Context, Result, bail};
use clap::Args;

/// `ah desktop snapshot`.
#[derive(Args, Clone, Debug)]
pub struct SnapshotArgs {
    /// Desktop session ID or friendly name (default: the session this
    /// process belongs to, else GuiAssert's `host` session).
    #[arg(long)]
    pub session: Option<String>,

    /// Write the window's redacted pixels to this PNG file (only when the
    /// window was captured with pixels).
    #[arg(long, value_name = "PATH")]
    pub image: Option<PathBuf>,

    /// Read only the accessibility tree: no pixels, and so no OCR fallback.
    #[arg(long)]
    pub no_pixels: bool,

    /// Never run OCR, even for a window without usable accessible text.
    #[arg(long)]
    pub no_ocr: bool,

    /// The most accessibility nodes read.
    #[arg(long, default_value_t = ah_screen_activity::snapshot::DEFAULT_MAX_NODES)]
    pub max_nodes: u32,

    /// How long the accessibility tree may take before the window counts as
    /// an unknown state (and is excluded).
    #[arg(long, default_value_t = ah_screen_activity::guiassert_source::DEFAULT_TREE_TIMEOUT_MS)]
    pub tree_timeout_ms: u64,

    /// Output the snapshot as JSON.
    #[arg(long)]
    pub json: bool,
}

/// `ah desktop detect-changes`.
#[derive(Args, Clone, Debug)]
pub struct DetectChangesArgs {
    /// PNG frames, in capture order.
    #[arg(required = true, value_name = "FRAME")]
    pub frames: Vec<PathBuf>,

    /// A frame is a new state when `1 - SSIM` of its most-changed 4x4 tile,
    /// against the last new state, exceeds this.
    #[arg(long, default_value_t = DEFAULT_CHANGE_THRESHOLD)]
    pub threshold: f64,

    /// Output JSON.
    #[arg(long)]
    pub json: bool,
}

/// `ah desktop detect-windows`.
#[derive(Args, Clone, Debug)]
pub struct DetectWindowsArgs {
    /// A PNG to read. Without one, the session's display is captured with
    /// every exclusion applied.
    #[arg(value_name = "IMAGE")]
    pub image: Option<PathBuf>,

    /// Desktop session ID or friendly name (live capture only).
    #[arg(long)]
    pub session: Option<String>,

    /// Read each window's title and text with OCR.
    #[arg(long)]
    pub ocr: bool,

    /// Output JSON.
    #[arg(long)]
    pub json: bool,
}

// ---------------------------------------------------------------------------
// Configuration and readers
// ---------------------------------------------------------------------------

/// The exclusion policy of the current configuration, repository and
/// workspace layers only narrowing. A configuration that cannot be loaded
/// or resolved, or a malformed deny-list entry, is an error: capture is
/// refused rather than run without the deny lists.
pub fn configured_exclusion_policy() -> Result<ExclusionPolicy> {
    // The repository of the working directory, discovered as the TPWI launch
    // gate and `ah config --explain-security` do: `load_config(None, ..)`
    // reads no repository layer at all (`config_core::paths::discover_paths`
    // does no upward walk), which silently dropped a repository's pause or
    // deny-list additions (SDS15 review).
    let repo = config_core::paths::discover_repo_root_from_cwd()
        .map(|root| root.to_string_lossy().into_owned());
    let config = crate::config::load_config(repo.as_deref(), None, None)
        .context("loading the configuration; screen capture is refused until it loads")?;
    let layers = config.effective.layers();
    let resolved = CaptureExclusionConfig::from_layers(
        layers
            .iter()
            .map(|layer| (layer.scope.tag.as_str(), layer.scope.tier, &layer.document)),
    )
    .map_err(|e| anyhow::anyhow!("{e}; screen capture is refused until it is fixed"))?;
    for ignored in resolved.ignored_relaxations() {
        tracing::warn!(target: "ah_audit", "{ignored}");
    }
    ExclusionPolicy::new(resolved.paused, &resolved.deny_apps, &resolved.deny_urls)
        .map_err(|e| anyhow::anyhow!("[screen-activity.exclusions] {e}; screen capture is refused"))
}

/// The GuiAssert configuration this command runs with: the substrate's
/// binding when GuiAssert is selected, else one from the `AH_GUIASSERT_*`
/// variables (the vision verbs need GuiAssert whichever substrate `ah
/// desktop` is set to; they touch no session).
fn guiassert_config() -> Result<GuiAssertConfig> {
    if let Some(binding) = super::substrate::binding()? {
        return Ok(binding.config().clone());
    }
    let default_state_dir = super::session::metadata_dir().join("guiassert");
    Ok(GuiAssertConfig::from_env(
        TransportKind::Cli,
        Some(default_state_dir),
    )?)
}

/// A memory-backed staging directory, or `None` (text only) where the host
/// has none.
fn staging() -> Option<Arc<MemoryStaging>> {
    match MemoryStaging::create() {
        Ok(staging) => Some(Arc::new(staging)),
        Err(error) => {
            tracing::warn!(%error, "no memory-backed staging directory; capturing text only");
            None
        }
    }
}

/// The reader for `session` on the selected substrate, with a tree deadline
/// of `tree_timeout_ms` where the reader has one (GuiAssert's).
fn reader(session: Option<&str>, tree_timeout_ms: u64) -> Result<Box<dyn SnapshotSource>> {
    if super::substrate::binding()?.is_some() {
        let config = guiassert_config()?;
        let session = super::substrate::target_session(session);
        return Ok(Box::new(
            GuiAssertSource::new(config, session, staging()).with_tree_timeout_ms(tree_timeout_ms),
        ));
    }
    native_reader(session)
}

#[cfg(all(target_os = "macos", feature = "native-desktop-snapshot"))]
fn native_reader(_session: Option<&str>) -> Result<Box<dyn SnapshotSource>> {
    Ok(Box::new(
        super::capture_native_macos::MacSnapshotSource::new()?,
    ))
}

#[cfg(all(target_os = "windows", feature = "native-desktop-snapshot"))]
fn native_reader(_session: Option<&str>) -> Result<Box<dyn SnapshotSource>> {
    Ok(Box::new(
        super::capture_native_windows::UiaSnapshotSource::new()?,
    ))
}

#[cfg(not(all(
    any(target_os = "macos", target_os = "windows"),
    feature = "native-desktop-snapshot"
)))]
fn native_reader(_session: Option<&str>) -> Result<Box<dyn SnapshotSource>> {
    bail!(
        "the native desktop substrate has no accessibility snapshot reader in this build: on \
         Linux use `--substrate guiassert` (the default); the macOS (AX) and Windows (UI \
         Automation) readers are behind the `native-desktop-snapshot` feature until they are \
         verified (specs/Screen-Activity-Archive.md § \"Capture building blocks as implemented \
         (SDS15)\")"
    )
}

/// Write `png` to `path` (mode 0600 on Unix), replacing a file there.
fn write_private(path: &Path, png: &[u8]) -> Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options
        .open(path)
        .and_then(|mut f| f.write_all(png))
        .with_context(|| format!("writing {}", path.display()))
}

/// A file image for the vision verbs: its size is read from the PNG.
fn file_image(path: &Path) -> Result<ImageRef> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let frame = ah_screen_activity::frame::RgbaFrame::decode_png(&bytes)
        .with_context(|| format!("{} is not a PNG this command can read", path.display()))?;
    let absolute = std::path::absolute(path)?;
    Ok(ImageRef {
        path: absolute.display().to_string(),
        format: "png".into(),
        width: i64::from(frame.width),
        height: i64::from(frame.height),
        scale: 1.0,
        origin: [0, 0],
        sha256: String::new(),
        captured_at: String::new(),
        source: ImageSource {
            kind: ImageSourceKind::File,
            id: None,
            session: None,
        },
    })
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

impl SnapshotArgs {
    pub async fn run(self) -> Result<()> {
        let policy = configured_exclusion_policy()?;
        let options = SnapshotOptions {
            pixels: !self.no_pixels,
            ocr: !self.no_ocr,
            max_nodes: self.max_nodes,
            ..SnapshotOptions::default()
        };
        let session = self.session.clone();
        let tree_timeout_ms = self.tree_timeout_ms;
        let snapshot = tokio::task::spawn_blocking(move || -> Result<Snapshot> {
            let mut source = reader(session.as_deref(), tree_timeout_ms)?;
            Ok(capture_focused(
                source.as_mut(),
                &policy,
                &PauseGate::new(),
                &options,
            )?)
        })
        .await
        .context("the snapshot task panicked")??;

        if let (Some(path), Snapshot::Captured(window)) = (&self.image, &snapshot) {
            match &window.image {
                Some(image) => write_private(path, &image.encode_png()?)?,
                None => tracing::info!("no pixels to write; see redactions.pixelsWithheld"),
            }
        }
        if self.json {
            println!("{}", serde_json::to_string_pretty(&snapshot)?);
            return Ok(());
        }
        match &snapshot {
            Snapshot::Captured(window) => {
                println!(
                    "{} ({}){}",
                    window.title.as_deref().unwrap_or("(untitled)"),
                    window.app_id.as_deref().unwrap_or(&window.app_name),
                    window.url.as_deref().map(|u| format!(" <{u}>")).unwrap_or_default()
                );
                println!("text from: {:?}", window.text_source);
                if window.redactions.secure_fields > 0 {
                    println!("secure fields removed: {}", window.redactions.secure_fields);
                }
                println!();
                println!("{}", window.text);
            }
            Snapshot::Excluded { reason } => println!("excluded: {reason:?}"),
            Snapshot::Discarded { reason } => println!("discarded: {reason:?}"),
            Snapshot::NoFocusedWindow => println!("no focused window"),
        }
        Ok(())
    }
}

impl DetectChangesArgs {
    pub async fn run(self) -> Result<()> {
        let config = guiassert_config()?;
        let threshold = self.threshold;
        let frames = self.frames.clone();
        let verdicts =
            tokio::task::spawn_blocking(move || -> Result<Vec<(PathBuf, ChangeVerdict)>> {
                let mut detector = ChangeDetector::new(GuiAssert::new(config), threshold)?;
                let mut out = Vec::new();
                for path in frames {
                    let image = file_image(&path)?;
                    let verdict = detector.observe(&image)?;
                    out.push((path, verdict));
                }
                Ok(out)
            })
            .await
            .context("the comparison task panicked")??;
        if self.json {
            let rows: Vec<serde_json::Value> = verdicts
                .iter()
                .map(|(path, verdict)| {
                    let (kind, score) = match verdict {
                        ChangeVerdict::First => ("first", None),
                        ChangeVerdict::Resized => ("resized", None),
                        ChangeVerdict::Compared { score, .. } => ("compared", Some(*score)),
                    };
                    serde_json::json!({
                        "frame": path.display().to_string(),
                        "newState": verdict.is_new_state(),
                        "verdict": kind,
                        "score": score,
                    })
                })
                .collect();
            println!("{}", serde_json::to_string_pretty(&rows)?);
        } else {
            for (path, verdict) in &verdicts {
                let mark = if verdict.is_new_state() {
                    "new state"
                } else {
                    "unchanged"
                };
                let score = match verdict {
                    ChangeVerdict::Compared { score, .. } => format!(" (score {score:.3})"),
                    _ => String::new(),
                };
                println!("{}: {mark}{score}", path.display());
            }
        }
        Ok(())
    }
}

impl DetectWindowsArgs {
    pub async fn run(self) -> Result<()> {
        let config = guiassert_config()?;
        let args = self.clone();
        let windows = tokio::task::spawn_blocking(move || -> Result<_> {
            match &args.image {
                Some(path) => {
                    let image = file_image(path)?;
                    Ok(detect_windows(&GuiAssert::new(config), &image, args.ocr)?)
                }
                None => {
                    if super::substrate::binding()?.is_none() {
                        bail!(
                            "a live `detect-windows` needs the GuiAssert substrate \
                             (`--substrate guiassert`); pass an IMAGE to read a file"
                        );
                    }
                    let policy = configured_exclusion_policy()?;
                    let staging = staging().ok_or_else(|| {
                        anyhow::anyhow!(
                            "no memory-backed directory to stage the display frame in; a live \
                             capture is refused rather than written to disk"
                        )
                    })?;
                    let session = super::substrate::target_session(args.session.as_deref());
                    let mut source =
                        GuiAssertSource::new(config, session, Some(Arc::clone(&staging)));
                    match capture_display(
                        &mut source,
                        &policy,
                        &PauseGate::new(),
                        &SnapshotOptions::default(),
                    )? {
                        DisplayCapture::Captured { frame, .. } => Ok(detect_windows_redacted(
                            source.binding(),
                            &frame,
                            &staging,
                            args.ocr,
                        )?),
                        DisplayCapture::Excluded { reason } => {
                            bail!("the display was not captured: {reason:?}")
                        }
                    }
                }
            }
        })
        .await
        .context("the detection task panicked")??;
        if self.json {
            let rows: Vec<serde_json::Value> = windows
                .iter()
                .map(|w| {
                    serde_json::json!({
                        "bounds": w.desktop_bounds,
                        "imageBounds": w.image_bounds,
                        "confidence": w.confidence,
                        "title": w.title,
                        "text": w.text,
                    })
                })
                .collect();
            println!("{}", serde_json::to_string_pretty(&rows)?);
        } else {
            for w in &windows {
                let [x, y, width, height] = w.desktop_bounds;
                println!(
                    "{x:.0},{y:.0} {width:.0}x{height:.0} ({:.0}%){}",
                    w.confidence * 100.0,
                    w.title.as_deref().map(|t| format!(" {t}")).unwrap_or_default()
                );
            }
            println!("\n{} window(s) found.", windows.len());
        }
        Ok(())
    }
}
