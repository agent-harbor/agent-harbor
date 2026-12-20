// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah replay canvas` CLI subcommands (`build`, `validate`, `serve`, `export`)
//! implementing `specs/Infinite-Canvas-Session-Replay.md` §2 (`ICSR-AREQ11`)
//! and §7.2.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write as _};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_canvas_replay::{
    AhrcReader, BuildOptions, ChoreographyDocument, CompressionKind, ContainerMode, CurationConfig,
    RedactionConfig, ReplayManifest, VtIndexConfig, build_replay_bundle_with_jobs,
    load_and_validate_choreography, serialize_choreography_json, validate_bundle,
};
use ah_vault_crypto::wrap::RecipientKeypair;
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use clap::{Args, Subcommand, ValueEnum};
use serde::Serialize;

use crate::replay_canvas_export::{
    CanvasStaticServer, ExportCodec, ExportJobConfig, ExportRendererMode, StaticServerConfig,
    resolve_viewer_source, run_deterministic_export,
};

/// Top-level `ah replay` subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum ReplayCommands {
    /// Infinite-canvas multi-session replay tools (`build`, `validate`, `serve`, `export`).
    Canvas {
        #[command(subcommand)]
        subcommand: CanvasReplayCommands,
    },
}

/// Subcommands under `ah replay canvas`.
#[derive(Debug, Clone, Subcommand)]
pub enum CanvasReplayCommands {
    /// Index one or more `.ahr` recordings / session directories into a static
    /// replay directory or portable single-file `.ahrc` bundle.
    Build(CanvasBuildArgs),
    /// Validate `replay-manifest.json`, chunk SHA-256 checksums, `AHCF` frame
    /// integrity, and an optional choreography file.
    Validate(CanvasValidateArgs),
    /// Start a zero-config local HTTP server (with `Accept-Ranges: bytes`
    /// support) serving the interactive canvas replay viewer and bundle.
    Serve(CanvasServeArgs),
    /// Deterministically render a choreographed replay bundle to video (4K60
    /// or custom resolution) via headless Chromium CDP + `ffmpeg` stdin pipe.
    Export(CanvasExportArgs),
}

/// Output container mode for `ah replay canvas build`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BundleModeArg {
    /// Unpacked static directory (`replay-manifest.json` + `chunks/...`).
    Dir,
    /// Portable single-file 4 KiB-aligned `.ahrc` (`AHCR` v1) container.
    Ahrc,
}

/// Binary `AHCF` chunk compression codec for `ah replay canvas build`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CompressionArg {
    Zstd,
    Gzip,
    None,
}

impl From<CompressionArg> for CompressionKind {
    fn from(value: CompressionArg) -> Self {
        match value {
            CompressionArg::Zstd => Self::Zstd,
            CompressionArg::Gzip => Self::Gzip,
            CompressionArg::None => Self::None,
        }
    }
}

/// Video codec selection for `ah replay canvas export`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CodecArg {
    H264,
    Hevc,
    Prores,
    Raw,
}

impl From<CodecArg> for ExportCodec {
    fn from(value: CodecArg) -> Self {
        match value {
            CodecArg::H264 => Self::H264,
            CodecArg::Hevc => Self::Hevc,
            CodecArg::Prores => Self::Prores,
            CodecArg::Raw => Self::Raw,
        }
    }
}

/// Renderer backend selection for `ah replay canvas export` / `serve`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RendererArg {
    Auto,
    Webgl2,
    Canvas2d,
}

impl From<RendererArg> for ExportRendererMode {
    fn from(value: RendererArg) -> Self {
        match value {
            RendererArg::Auto => Self::Auto,
            RendererArg::Webgl2 => Self::Webgl2,
            RendererArg::Canvas2d => Self::Canvas2d,
        }
    }
}

/// Arguments for `ah replay canvas build`.
#[derive(Debug, Clone, Args)]
pub struct CanvasBuildArgs {
    /// Output directory (for `--bundle-mode dir`) or `.ahrc` file path (for `--bundle-mode ahrc`).
    #[arg(long, short = 'o')]
    pub out: PathBuf,

    /// Input `.ahr` / `.ahre` files, split session directories, or fleet recording roots.
    #[arg(required = true)]
    pub inputs: Vec<PathBuf>,

    /// Optional `fleet-sessions.json` sidecar metadata file.
    #[arg(long = "sessions-meta")]
    pub sessions_meta: Option<PathBuf>,

    /// Container packaging mode: `dir` (unpacked static directory) or `ahrc` (single-file).
    /// Defaults to `ahrc` when `--out` ends with `.ahrc`, otherwise `dir`.
    #[arg(long = "bundle-mode", value_enum)]
    pub bundle_mode: Option<BundleModeArg>,

    /// Binary `AHCF` frame chunk compression codec.
    #[arg(long, value_enum, default_value_t = CompressionArg::Zstd)]
    pub compression: CompressionArg,

    /// Keyframe time interval in milliseconds.
    #[arg(long = "keyframe-ms", default_value_t = 2_000)]
    pub keyframe_ms: u64,

    /// Keyframe raw PTY byte interval.
    #[arg(long = "keyframe-bytes", default_value_t = 65_536)]
    pub keyframe_bytes: u64,

    /// Sparse delta coalescing quantum in milliseconds (16 ms = 60 Hz).
    #[arg(long = "frame-quantum-ms", default_value_t = 16)]
    pub frame_quantum_ms: u64,

    /// Target span of each binary `AHCF` chunk in milliseconds.
    #[arg(long = "chunk-duration-ms", default_value_t = 30_000)]
    pub chunk_duration_ms: u64,

    /// Redaction / curation mode: `default`, `none`, or path to a `curation.toml` file.
    #[arg(long, default_value = "default")]
    pub redact: String,

    /// Optional JSON file mapping fleet `host -> clock_skew_ms` (e.g. `{"fleet-02": -420}`).
    #[arg(long = "clock-skew-map")]
    pub clock_skew_map: Option<PathBuf>,

    /// Optional recipient private key file (raw 32 bytes, hex, or base64) for `AHRE` unsealing.
    #[arg(long = "key-file")]
    pub key_file: Option<PathBuf>,

    /// Optional explicit bundle identifier recorded in `replay-manifest.json`.
    #[arg(long = "bundle-id")]
    pub bundle_id: Option<String>,

    /// Optional explicit human-readable bundle title.
    #[arg(long)]
    pub title: Option<String>,

    /// Parallel indexing worker threads (defaults to CPU count).
    #[arg(long)]
    pub jobs: Option<usize>,
}

/// Arguments for `ah replay canvas validate`.
#[derive(Debug, Clone, Args)]
pub struct CanvasValidateArgs {
    /// Path to an unpacked replay bundle directory or a single-file `.ahrc` container.
    #[arg(long)]
    pub bundle: PathBuf,

    /// Optional `choreography.json` / `.yaml` file to validate against the bundle manifest.
    #[arg(long)]
    pub choreography: Option<PathBuf>,
}

/// Arguments for `ah replay canvas serve`.
#[derive(Debug, Clone, Args)]
pub struct CanvasServeArgs {
    /// Path to an unpacked replay bundle directory or a single-file `.ahrc` container.
    #[arg(long)]
    pub bundle: PathBuf,

    /// Optional `choreography.json` / `.yaml` file served alongside the bundle.
    #[arg(long)]
    pub choreography: Option<PathBuf>,

    /// Bind host address (default: loopback `127.0.0.1`).
    #[arg(long, default_value = "127.0.0.1")]
    pub host: IpAddr,

    /// Local HTTP port (use `0` for an OS-assigned ephemeral port).
    #[arg(long, default_value_t = 4173)]
    pub port: u16,

    /// Open the interactive canvas viewer in the default web browser.
    #[arg(long)]
    pub open: bool,

    /// Optional renderer override (`auto`, `webgl2`, `canvas2d`).
    #[arg(long, value_enum, default_value_t = RendererArg::Auto)]
    pub renderer: RendererArg,

    /// Optional path to a built static viewer directory (`webui/canvas-replay/dist`).
    #[arg(long = "viewer-dir")]
    pub viewer_dir: Option<PathBuf>,
}

/// Arguments for `ah replay canvas export`.
#[derive(Debug, Clone, Args)]
pub struct CanvasExportArgs {
    /// Path to an unpacked replay bundle directory or a single-file `.ahrc` container.
    #[arg(long)]
    pub bundle: PathBuf,

    /// Declarative `choreography.json` / `.yaml` script driving time-warp and camera.
    /// If omitted, synthesizes a linear `fit_all` choreography spanning the bundle.
    #[arg(long)]
    pub choreography: Option<PathBuf>,

    /// Output video file path (e.g. `launch-cut.mp4`, `master.mov`, `frames.mkv`).
    #[arg(long, short = 'o')]
    pub out: PathBuf,

    /// Shorthand for `--width 3840 --height 2160 --fps 60`.
    #[arg(long = "export-4k60")]
    pub export_4k60: bool,

    /// Output viewport width in logical pixels (default: `1920`, or `3840` with `--export-4k60`).
    #[arg(long)]
    pub width: Option<u32>,

    /// Output viewport height in logical pixels (default: `1080`, or `2160` with `--export-4k60`).
    #[arg(long)]
    pub height: Option<u32>,

    /// Output frame rate (default: `60`, or choreography `fps` when not overridden).
    #[arg(long)]
    pub fps: Option<u32>,

    /// Device pixel ratio (default: `1.0`; use `1.0` at native `3840x2160`).
    #[arg(long, default_value_t = 1.0)]
    pub dpr: f64,

    /// Output video codec (`h264`, `hevc`, `prores`, `raw`).
    #[arg(long, value_enum, default_value_t = CodecArg::H264)]
    pub codec: CodecArg,

    /// FFmpeg CRF quality (lower is higher quality; default: `14`).
    #[arg(long, default_value_t = 14)]
    pub crf: u8,

    /// FFmpeg encoder preset (e.g. `ultrafast`, `fast`, `medium`, `slow`).
    #[arg(long, default_value = "slow")]
    pub preset: String,

    /// FFmpeg output pixel format (default: `yuv420p`).
    #[arg(long = "pix-fmt", default_value = "yuv420p")]
    pub pix_fmt: String,

    /// Optional render window start time in presentation seconds.
    #[arg(long = "start-s")]
    pub start_s: Option<f64>,

    /// Optional render window end time in presentation seconds.
    #[arg(long = "end-s")]
    pub end_s: Option<f64>,

    /// Render a second independent verification pass and fail if any frame SHA-256 differs.
    #[arg(long = "verify-determinism")]
    pub verify_determinism: bool,

    /// Write per-frame SHA-256 manifest JSON for regression / determinism checks.
    #[arg(long = "frame-hashes-out")]
    pub frame_hashes_out: Option<PathBuf>,

    /// Renderer backend override (`auto`, `webgl2`, `canvas2d`).
    #[arg(long, value_enum, default_value_t = RendererArg::Auto)]
    pub renderer: RendererArg,

    /// Optional explicit path to a Chromium / Google Chrome executable.
    #[arg(long = "browser-bin")]
    pub browser_bin: Option<PathBuf>,

    /// Optional explicit path to `ffmpeg`.
    #[arg(long = "ffmpeg-bin")]
    pub ffmpeg_bin: Option<PathBuf>,

    /// Optional path to a built static viewer directory (`webui/canvas-replay/dist`).
    #[arg(long = "viewer-dir")]
    pub viewer_dir: Option<PathBuf>,
}

/// Dispatch `ah replay ...`.
pub async fn run(subcommand: &ReplayCommands, json_output: bool) -> Result<()> {
    match subcommand {
        ReplayCommands::Canvas { subcommand } => run_canvas(subcommand, json_output).await,
    }
}

async fn run_canvas(cmd: &CanvasReplayCommands, json_output: bool) -> Result<()> {
    match cmd {
        CanvasReplayCommands::Build(args) => run_build(args, json_output),
        CanvasReplayCommands::Validate(args) => run_validate(args, json_output),
        CanvasReplayCommands::Serve(args) => run_serve(args, json_output).await,
        CanvasReplayCommands::Export(args) => run_export(args, json_output).await,
    }
}

fn resolve_container_mode(out: &Path, explicit: Option<BundleModeArg>) -> ContainerMode {
    match explicit {
        Some(BundleModeArg::Dir) => ContainerMode::Directory,
        Some(BundleModeArg::Ahrc) => ContainerMode::SingleFile,
        None => {
            if out
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("ahrc"))
            {
                ContainerMode::SingleFile
            } else {
                ContainerMode::Directory
            }
        }
    }
}

fn load_curation_config(redact_arg: &str) -> Result<CurationConfig> {
    match redact_arg.trim() {
        "" | "default" => Ok(CurationConfig::default()),
        "none" | "off" | "false" => Ok(CurationConfig {
            redaction: RedactionConfig::none(),
            ..CurationConfig::default()
        }),
        path_str => {
            let p = Path::new(path_str);
            CurationConfig::from_toml_file(p).with_context(|| {
                format!(
                    "failed to load curation/redaction config from `{}`",
                    p.display()
                )
            })
        }
    }
}

fn load_clock_skew_map(path: &Path) -> Result<BTreeMap<String, i64>> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("failed reading --clock-skew-map `{}`", path.display()))?;
    serde_json::from_str(&text)
        .with_context(|| format!("failed parsing --clock-skew-map JSON `{}`", path.display()))
}

fn load_recipient_key(path: &Path) -> Result<RecipientKeypair> {
    let raw = fs::read(path)
        .with_context(|| format!("failed reading --key-file `{}`", path.display()))?;
    if raw.len() == 32 {
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(&raw);
        return Ok(RecipientKeypair::from_secret_bytes(bytes));
    }
    let trimmed = String::from_utf8(raw).map_err(|_| {
        anyhow!(
            "key file `{}` must be 32 raw bytes, 64 hex chars, or base64",
            path.display()
        )
    })?;
    let s = trimmed.trim();
    if s.len() == 64 {
        let decoded =
            hex::decode(s).with_context(|| format!("invalid hex key in `{}`", path.display()))?;
        if decoded.len() == 32 {
            let mut bytes = [0u8; 32];
            bytes.copy_from_slice(&decoded);
            return Ok(RecipientKeypair::from_secret_bytes(bytes));
        }
    }
    let decoded = base64::engine::general_purpose::STANDARD.decode(s).with_context(|| {
        format!(
            "key file `{}` must be 32 raw bytes, 64 hex chars, or base64-encoded 32 bytes",
            path.display()
        )
    })?;
    if decoded.len() != 32 {
        bail!(
            "decoded key in `{}` is {} bytes, expected 32 bytes",
            path.display(),
            decoded.len()
        );
    }
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&decoded);
    Ok(RecipientKeypair::from_secret_bytes(bytes))
}

fn load_bundle_manifest(bundle_path: &Path) -> Result<(ReplayManifest, bool)> {
    if bundle_path.is_dir() {
        let manifest_path = bundle_path.join("replay-manifest.json");
        let bytes = fs::read(&manifest_path)
            .with_context(|| format!("failed to read `{}`", manifest_path.display()))?;
        let manifest: ReplayManifest = serde_json::from_slice(&bytes)
            .with_context(|| format!("failed to parse `{}`", manifest_path.display()))?;
        Ok((manifest, false))
    } else if bundle_path.is_file() {
        let reader = AhrcReader::open_file(bundle_path).with_context(|| {
            format!("failed to open `.ahrc` bundle `{}`", bundle_path.display())
        })?;
        Ok((reader.manifest().clone(), true))
    } else {
        bail!("bundle path not found: {}", bundle_path.display())
    }
}

#[derive(Serialize)]
struct BuildJsonSummary {
    out: PathBuf,
    mode: ContainerMode,
    compression: CompressionKind,
    bundle_id: String,
    session_count: usize,
    host_count: usize,
    milestone_count: usize,
    bookmark_count: usize,
    dead_air_span_count: usize,
    redaction_applied: bool,
    redaction_rules_sha256: String,
    duration_ms: u64,
}

fn run_build(args: &CanvasBuildArgs, json_output: bool) -> Result<()> {
    let mode = resolve_container_mode(&args.out, args.bundle_mode);
    let curation = load_curation_config(&args.redact)?;
    let explicit_clock_skew_ms = match &args.clock_skew_map {
        Some(path) => load_clock_skew_map(path)?,
        None => BTreeMap::new(),
    };
    let recipient_key = match &args.key_file {
        Some(path) => Some(load_recipient_key(path)?),
        None => None,
    };

    let options = BuildOptions {
        bundle_id: args.bundle_id.clone(),
        title: args.title.clone(),
        created_at_override: None,
        mode,
        index: VtIndexConfig {
            keyframe_interval_ms: args.keyframe_ms,
            keyframe_interval_bytes: args.keyframe_bytes,
            frame_quantum_ms: args.frame_quantum_ms,
            chunk_duration_ms: args.chunk_duration_ms,
            compression: args.compression.into(),
            ..VtIndexConfig::default()
        },
        curation,
        explicit_clock_skew_ms,
        sidecar_path: args.sessions_meta.clone(),
        recipient_key,
    };

    let manifest = build_replay_bundle_with_jobs(&args.inputs, &args.out, &options, args.jobs)
        .with_context(|| {
            format!(
                "failed building replay canvas bundle at `{}`",
                args.out.display()
            )
        })?;

    let mut stdout = io::stdout().lock();
    if json_output {
        let summary = BuildJsonSummary {
            out: args.out.clone(),
            mode: manifest.container.mode,
            compression: manifest.container.compression,
            bundle_id: manifest.bundle_id,
            session_count: manifest.sessions.len(),
            host_count: manifest.hosts.len(),
            milestone_count: manifest.milestones.len(),
            bookmark_count: manifest.bookmarks.len(),
            dead_air_span_count: manifest.dead_air_spans.len(),
            redaction_applied: manifest.redaction.applied,
            redaction_rules_sha256: manifest.redaction.rules_sha256,
            duration_ms: manifest.time_range.duration_ms,
        };
        writeln!(stdout, "{}", serde_json::to_string_pretty(&summary)?)?;
    } else {
        writeln!(
            stdout,
            "Built replay bundle `{}` ({:?}, {} sessions, {} hosts, {} milestones, duration={}ms, redaction={})",
            args.out.display(),
            manifest.container.mode,
            manifest.sessions.len(),
            manifest.hosts.len(),
            manifest.milestones.len(),
            manifest.time_range.duration_ms,
            if manifest.redaction.applied {
                "enabled"
            } else {
                "disabled"
            }
        )?;
    }

    Ok(())
}

#[derive(Serialize)]
struct ValidateJsonSummary {
    valid: bool,
    bundle: PathBuf,
    mode: ContainerMode,
    session_count: usize,
    frame_chunk_count: usize,
    throughput_series_count: usize,
    total_keyframes: u64,
    total_deltas: u64,
    manifest_sha256: String,
    choreography_validated: bool,
}

fn run_validate(args: &CanvasValidateArgs, json_output: bool) -> Result<()> {
    let report = validate_bundle(&args.bundle).with_context(|| {
        format!(
            "replay bundle validation failed for `{}`",
            args.bundle.display()
        )
    })?;

    let mut choreography_validated = false;
    if let Some(ref choreo_path) = args.choreography {
        let (manifest, _) = load_bundle_manifest(&args.bundle)?;
        let _doc =
            load_and_validate_choreography(choreo_path, Some(&manifest)).with_context(|| {
                format!(
                    "choreography validation failed for `{}`",
                    choreo_path.display()
                )
            })?;
        choreography_validated = true;
    }

    let mut stdout = io::stdout().lock();
    if json_output {
        let summary = ValidateJsonSummary {
            valid: true,
            bundle: args.bundle.clone(),
            mode: report.mode,
            session_count: report.session_count,
            frame_chunk_count: report.frame_chunk_count,
            throughput_series_count: report.throughput_series_count,
            total_keyframes: report.total_keyframes,
            total_deltas: report.total_deltas,
            manifest_sha256: report.manifest_sha256,
            choreography_validated,
        };
        writeln!(stdout, "{}", serde_json::to_string_pretty(&summary)?)?;
    } else {
        writeln!(
            stdout,
            "Valid replay bundle `{}` ({:?}: {} sessions, {} chunks, {} keyframes, {} deltas, manifest_sha256={}{})",
            args.bundle.display(),
            report.mode,
            report.session_count,
            report.frame_chunk_count,
            report.total_keyframes,
            report.total_deltas,
            &report.manifest_sha256[..16.min(report.manifest_sha256.len())],
            if choreography_validated {
                ", choreography=OK"
            } else {
                ""
            }
        )?;
    }

    Ok(())
}

async fn run_serve(args: &CanvasServeArgs, json_output: bool) -> Result<()> {
    let _report = validate_bundle(&args.bundle).with_context(|| {
        format!(
            "cannot serve invalid replay bundle `{}`",
            args.bundle.display()
        )
    })?;
    let (manifest, is_ahrc_file) = load_bundle_manifest(&args.bundle)?;

    let choreography_json = if let Some(ref choreo_path) = args.choreography {
        let doc = load_and_validate_choreography(choreo_path, Some(&manifest))?;
        Some(serialize_choreography_json(&doc)?)
    } else {
        None
    };

    let viewer = resolve_viewer_source(args.viewer_dir.as_deref());
    let viewer_label = viewer.label();
    let server = CanvasStaticServer::start(
        SocketAddr::new(args.host, args.port),
        StaticServerConfig {
            bundle_path: args.bundle.clone(),
            is_ahrc_file,
            choreography_json,
            viewer,
        },
    )
    .await?;

    let url = server.viewer_url(false, args.renderer.into());
    {
        let mut stdout = io::stdout().lock();
        if json_output {
            writeln!(
                stdout,
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "url": url,
                    "addr": server.addr().to_string(),
                    "bundle": args.bundle,
                    "viewer": viewer_label,
                    "sessions": manifest.sessions.len(),
                }))?
            )?;
        } else {
            writeln!(stdout, "Serving canvas replay at {url}")?;
            writeln!(
                stdout,
                "  Bundle: {} ({} sessions)",
                args.bundle.display(),
                manifest.sessions.len()
            )?;
            writeln!(stdout, "  Viewer: {viewer_label}")?;
            writeln!(stdout, "Press Ctrl+C to stop.")?;
        }
    }

    if args.open {
        open_in_browser(&url);
    }

    tokio::signal::ctrl_c().await?;
    server.shutdown().await;
    Ok(())
}

fn open_in_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(url).spawn();
    #[cfg(target_os = "linux")]
    let _ = Command::new("xdg-open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let _ = Command::new("cmd").args(["/C", "start", "", url]).spawn();
}

async fn run_export(args: &CanvasExportArgs, json_output: bool) -> Result<()> {
    let _report = validate_bundle(&args.bundle).with_context(|| {
        format!(
            "cannot export invalid replay bundle `{}`",
            args.bundle.display()
        )
    })?;
    let (manifest, is_ahrc_file) = load_bundle_manifest(&args.bundle)?;

    let width = args.width.unwrap_or(if args.export_4k60 { 3840 } else { 1920 });
    let height = args.height.unwrap_or(if args.export_4k60 { 2160 } else { 1080 });

    let choreography = if let Some(ref choreo_path) = args.choreography {
        load_and_validate_choreography(choreo_path, Some(&manifest))?
    } else {
        let default_fps = args.fps.unwrap_or(60);
        let default_dur = (manifest.time_range.duration_ms as f64 / 1000.0).clamp(1.0, 30.0);
        ChoreographyDocument::default_for_manifest(&manifest, default_dur, default_fps)
    };

    let fps = args.fps.unwrap_or(if args.export_4k60 {
        60
    } else {
        choreography.fps
    });

    let report = run_deterministic_export(ExportJobConfig {
        bundle_path: args.bundle.clone(),
        is_ahrc_file,
        choreography,
        out_path: args.out.clone(),
        width,
        height,
        fps,
        dpr: args.dpr,
        codec: args.codec.into(),
        crf: args.crf,
        preset: args.preset.clone(),
        pix_fmt: args.pix_fmt.clone(),
        start_s: args.start_s,
        end_s: args.end_s,
        verify_determinism: args.verify_determinism,
        frame_hashes_out: args.frame_hashes_out.clone(),
        renderer: args.renderer.into(),
        browser_bin: args.browser_bin.clone(),
        ffmpeg_bin: args.ffmpeg_bin.clone(),
        viewer_dir: args.viewer_dir.clone(),
    })
    .await?;

    let mut stdout = io::stdout().lock();
    if json_output {
        writeln!(stdout, "{}", serde_json::to_string_pretty(&report)?)?;
    } else {
        writeln!(
            stdout,
            "Exported {} ({}x{} @ {}fps, {} frames, codec={}, backend={}, determinism={}, {:.2}s)",
            report.out_path.display(),
            report.width,
            report.height,
            report.fps,
            report.total_frames,
            report.codec.as_str(),
            report.renderer_backend,
            if report.verified_determinism {
                "verified"
            } else {
                "single-pass"
            },
            report.elapsed_secs
        )?;
    }

    Ok(())
}
