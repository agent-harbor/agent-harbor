// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **pipeline workers**: one process per measured pipeline, so its CPU
//! time, memory and GPU use are its own and nothing else's.
//!
//! The runner writes a [`WorkerConfig`] and starts this binary's hidden
//! `worker` subcommand with it. The worker waits until the shared start
//! instant (the moment the fixture app starts its replay), captures for the
//! run's duration, writes what it stored to its output directory and its
//! counters to [`STATS_FILE`], and exits; the runner then reads its exact CPU
//! time from `getrusage(RUSAGE_CHILDREN)`.
//!
//! | Pipeline | Each sample | Stored |
//! |----------|-------------|--------|
//! | `a11y`   | `guiassert tree --focused` | on change: full snapshot or delta ([`crate::a11y`]) |
//! | `ssim`   | `guiassert screenshot`, then `vision-compare --tiles 4x4` against the last state ([`ChangeDetector`]) | on change: keyframe or block diff ([`crate::keyframes`]) |
//! | `video`, `video-hw` | — (a continuous encoder) | the video file |
//!
//! Archive records are appended to one file per pipeline, each framed by a
//! 4-byte little-endian length, standing in for the sealed chunks of SDS16:
//! the byte count is the payload plus its framing, before encryption (which
//! adds a fixed per-chunk overhead, not a per-entry one).

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_desktop_guiassert::contract::ImageRef;
use ah_desktop_guiassert::requests::{CaptureTarget, TreeScope};
use ah_desktop_guiassert::{GuiAssert, GuiAssertConfig, TransportKind};
use ah_screen_activity::{CHANGE_GRID, ChangeDetector, ChangeVerdict};
use serde::{Deserialize, Serialize};

use crate::a11y::SnapshotDiffer;
use crate::keyframes::{self, RgbaFrame, StoreKind};

/// Where a worker leaves its counters.
pub const STATS_FILE: &str = "worker-stats.json";
/// The archive records of the `a11y` and `ssim` workers.
pub const ARCHIVE_FILE: &str = "archive.bin";
/// The `video` workers' output.
pub const VIDEO_FILE: &str = "video.mkv";

/// The most nodes a tree read may return: far above the fixture's, low enough
/// that a runaway tree cannot stall a sample.
const TREE_MAX_NODES: u32 = 5_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Pipeline {
    A11y,
    Ssim,
    Video,
    VideoHw,
}

impl Pipeline {
    pub const ALL: [Self; 4] = [Self::A11y, Self::Ssim, Self::Video, Self::VideoHw];

    pub fn name(self) -> &'static str {
        match self {
            Self::A11y => "a11y",
            Self::Ssim => "ssim",
            Self::Video => "video",
            Self::VideoHw => "video-hw",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.name() == name)
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::A11y => {
                "Accessibility snapshots on change: the focused window's tree (GuiAssert `tree --focused`, AT-SPI) \
                 polled every sample interval, reduced to roles, names, text and bounds, stored as a full snapshot \
                 or a delta when it changed (JSON + zstd)."
            }
            Self::Ssim => {
                "SSIM-gated keyframes plus diffs: a screenshot every sample interval (GuiAssert `screenshot`), \
                 compared with the last state through `vision-compare --tiles 4x4` (ah-screen-activity \
                 ChangeDetector); a new state is stored as a PNG keyframe or as a PNG atlas of the changed \
                 32-px blocks against the last keyframe."
            }
            Self::Video => {
                "Continuous video, software encoder: the session's display encoded continuously by ffmpeg \
                 (H.264, libx264)."
            }
            Self::VideoHw => {
                "Continuous video, hardware encoder: as `video`, encoded on the GPU (VAAPI H.264 on Linux)."
            }
        }
    }
}

/// A GuiAssert verb the transport probe repeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProbeVerb {
    Version,
    Tree,
    Screenshot,
    VisionCompare,
}

impl ProbeVerb {
    pub const ALL: [Self; 4] = [
        Self::Version,
        Self::Tree,
        Self::Screenshot,
        Self::VisionCompare,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Version => "version",
            Self::Tree => "tree",
            Self::Screenshot => "screenshot",
            Self::VisionCompare => "vision-compare",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum WorkerKind {
    Capture {
        pipeline: Pipeline,
    },
    Probe {
        verb: ProbeVerb,
        calls: usize,
        images: [PathBuf; 2],
    },
}

/// Video encoder settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoSettings {
    pub fps: f64,
    /// x264 constant rate factor for `video`.
    pub crf: u32,
    pub preset: String,
    /// Constant QP for `video-hw` (VAAPI has no CRF).
    pub qp: u32,
    /// The render node for `video-hw`.
    pub device: PathBuf,
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self {
            fps: 2.0,
            crf: 30,
            preset: "veryfast".into(),
            qp: 30,
            device: PathBuf::from("/dev/dri/renderD128"),
        }
    }
}

impl VideoSettings {
    /// A short human description of the software and hardware encoders.
    pub fn describe(&self) -> (String, String) {
        (
            format!(
                "libx264 -preset {} -crf {} (GOP 60 s)",
                self.preset, self.crf
            ),
            format!(
                "h264_vaapi -qp {} on {} (GOP 60 s)",
                self.qp,
                self.device.display()
            ),
        )
    }

    fn gop(&self) -> u64 {
        ((self.fps * 60.0).round() as u64).max(1)
    }
}

/// Everything a worker needs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerConfig {
    pub kind: WorkerKind,
    pub guiassert_bin: PathBuf,
    pub transport: String,
    pub state_dir: PathBuf,
    pub session: String,
    /// The session's environment (`Session.env`), for programs that talk to
    /// its display directly (the video encoder).
    pub session_env: BTreeMap<String, String>,
    pub session_env_unset: Vec<String>,
    pub out_dir: PathBuf,
    /// Unix epoch ms at which capture starts (the replay's start).
    pub start_at_ms: u64,
    pub duration_ms: u64,
    pub interval_ms: u64,
    pub ssim_threshold: f64,
    pub keyframe_interval_ms: u64,
    pub a11y_full_interval_ms: u64,
    pub diff_block_px: u32,
    pub video: VideoSettings,
    /// Restart `guiassert serve` after this many requests (0: never); see
    /// [`ServeRecycler`].
    #[serde(default)]
    pub serve_max_requests: u64,
}

/// What a worker counted.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkerStats {
    pub samples: u64,
    pub overruns: u64,
    pub entries: u64,
    pub keyframes: u64,
    pub diffs: u64,
    pub bytes: u64,
    pub errors: u64,
    pub first_error: Option<String>,
    /// Per verb or step, every duration in ms.
    pub latency_ms: BTreeMap<String, Vec<f64>>,
    /// `ssim`: `1 - SSIM` of the most-changed tile of every compared sample.
    pub scores: Vec<f64>,
    /// How many times the worker restarted `guiassert serve`.
    #[serde(default)]
    pub serve_restarts: u64,
    /// Probe over serve: how much the daemon's resident memory grew per
    /// call (KiB), from its first call to its last.
    #[serde(default)]
    pub serve_rss_growth_kib_per_call: Option<f64>,
}

impl WorkerStats {
    fn time(&mut self, what: &str, since: Instant) {
        self.latency_ms
            .entry(what.to_string())
            .or_default()
            .push(since.elapsed().as_secs_f64() * 1000.0);
    }

    fn error(&mut self, what: impl std::fmt::Display) {
        self.errors += 1;
        if self.first_error.is_none() {
            self.first_error = Some(what.to_string());
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error("worker I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("worker config: {0}")]
    Config(String),
    #[error("GuiAssert: {0}")]
    // Boxed: the GuiAssert error carries the whole contract envelope.
    GuiAssert(Box<ah_desktop_guiassert::GuiAssertError>),
    #[error("change detection: {0}")]
    Change(Box<ah_screen_activity::ScreenActivityError>),
    #[error("{0}")]
    Unsupported(String),
}

impl From<ah_desktop_guiassert::GuiAssertError> for WorkerError {
    fn from(e: ah_desktop_guiassert::GuiAssertError) -> Self {
        Self::GuiAssert(Box::new(e))
    }
}

impl From<ah_screen_activity::ScreenActivityError> for WorkerError {
    fn from(e: ah_screen_activity::ScreenActivityError) -> Self {
        Self::Change(Box::new(e))
    }
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Sleep until the Unix epoch instant `at_ms` (no-op when it has passed).
pub fn sleep_until_ms(at_ms: u64) {
    let now = now_ms();
    if at_ms > now {
        std::thread::sleep(Duration::from_millis(at_ms - now));
    }
}

/// The GuiAssert binding a worker or the runner uses.
pub fn binding(bin: &Path, transport: &str, state_dir: &Path) -> Result<GuiAssert, WorkerError> {
    let kind = TransportKind::parse(transport)
        .ok_or_else(|| WorkerError::Config(format!("unknown GuiAssert transport {transport:?}")))?;
    let mut config = GuiAssertConfig::new(bin, kind);
    config.state_dir = Some(state_dir.to_path_buf());
    config.timeout_ms = Some(30_000);
    Ok(GuiAssert::new(config))
}

/// The schedule of a sampling loop: sample `k` is due at `k * interval`
/// after the start, until `duration`. A sample that finishes late skips the
/// samples it overran (counted), rather than running them back to back.
#[derive(Debug, Clone, Copy)]
pub struct Schedule {
    pub interval_ms: u64,
    pub duration_ms: u64,
}

impl Schedule {
    /// The next sample index due at or after `elapsed_ms`, and how many due
    /// samples between `done + 1` and it were skipped.
    pub fn next_after(&self, done: u64, elapsed_ms: u64) -> (u64, u64) {
        let interval = self.interval_ms.max(1);
        let next = (done + 1).max(elapsed_ms.div_ceil(interval));
        (next, next - (done + 1))
    }

    pub fn samples(&self) -> u64 {
        self.duration_ms.div_ceil(self.interval_ms.max(1))
    }
}

/// Run `sample(t_ms)` on `schedule` from `start_at_ms`.
fn run_schedule(
    start_at_ms: u64,
    schedule: Schedule,
    stats: &mut WorkerStats,
    mut sample: impl FnMut(u64, &mut WorkerStats),
) {
    let total = schedule.samples();
    let mut k = 0u64;
    while k < total {
        sleep_until_ms(start_at_ms + k * schedule.interval_ms);
        let t_ms = now_ms().saturating_sub(start_at_ms);
        sample(t_ms, stats);
        stats.samples += 1;
        let (next, skipped) = schedule.next_after(k, now_ms().saturating_sub(start_at_ms));
        stats.overruns += skipped.min(total.saturating_sub(k + 1));
        k = next;
    }
}

/// Restarts `guiassert serve` after a bounded number of requests.
///
/// GuiAssert 0.1.0's serve daemon keeps memory from every request it has
/// answered: measured on Linux, about 12 MiB per `screenshot` or
/// `vision-compare` of a 1280x800 frame and over 1 MiB per `version`
/// (`issues/2026-10-26-guiassert-serve-keeps-memory-from-every-request.org`;
/// the transport probe reports the growth per verb). A capture loop at one
/// sample a second would grow it by tens of gigabytes an hour, so a worker
/// shuts the daemon down every `max` requests; the binding starts a fresh one
/// on the next verb, and that start-up is charged to the sample that pays it.
/// The CLI transport starts a process per verb and needs no recycling.
pub struct ServeRecycler {
    ga: GuiAssert,
    max: u64,
    since: u64,
    pub restarts: u64,
}

impl ServeRecycler {
    pub fn new(ga: &GuiAssert, max: u64) -> Self {
        let max = if ga.config().transport == TransportKind::Serve {
            max
        } else {
            0
        };
        Self {
            ga: ga.clone(),
            max,
            since: 0,
            restarts: 0,
        }
    }

    /// Call before sending `requests`: restarts the daemon first when they
    /// would take it past `max`, so no daemon answers more than `max`.
    pub fn before(&mut self, requests: u64) {
        if self.max == 0 {
            return;
        }
        if self.since > 0 && self.since + requests > self.max {
            let _ = self.ga.shutdown(true);
            self.since = 0;
            self.restarts += 1;
        }
        self.since += requests;
    }
}

/// Append-only, length-framed record file.
struct Ledger {
    file: fs::File,
    bytes: u64,
}

impl Ledger {
    fn create(path: &Path) -> std::io::Result<Self> {
        Ok(Self {
            file: fs::File::create(path)?,
            bytes: 0,
        })
    }

    fn append(&mut self, payload: &[u8]) -> std::io::Result<()> {
        self.file.write_all(&(payload.len() as u32).to_le_bytes())?;
        self.file.write_all(payload)?;
        self.bytes += 4 + payload.len() as u64;
        Ok(())
    }
}

/// Run the worker `config` describes; its stats go to `out_dir/STATS_FILE`.
pub fn run_worker(config: &WorkerConfig) -> Result<WorkerStats, WorkerError> {
    fs::create_dir_all(&config.out_dir)?;
    let stats = match &config.kind {
        WorkerKind::Capture { pipeline } => match pipeline {
            Pipeline::A11y => run_a11y(config)?,
            Pipeline::Ssim => run_ssim(config)?,
            Pipeline::Video | Pipeline::VideoHw => run_video(config, *pipeline)?,
        },
        WorkerKind::Probe {
            verb,
            calls,
            images,
        } => run_probe(config, *verb, *calls, images)?,
    };
    let json = serde_json::to_vec(&stats).map_err(std::io::Error::other)?;
    fs::write(config.out_dir.join(STATS_FILE), json)?;
    Ok(stats)
}

fn schedule(config: &WorkerConfig) -> Schedule {
    Schedule {
        interval_ms: config.interval_ms,
        duration_ms: config.duration_ms,
    }
}

fn run_a11y(config: &WorkerConfig) -> Result<WorkerStats, WorkerError> {
    let ga = binding(&config.guiassert_bin, &config.transport, &config.state_dir)?
        .with_session(config.session.clone());
    let mut ledger = Ledger::create(&config.out_dir.join(ARCHIVE_FILE))?;
    let mut differ = SnapshotDiffer::new(config.a11y_full_interval_ms);
    let mut stats = WorkerStats::default();
    let mut recycler = ServeRecycler::new(&ga, config.serve_max_requests);
    // Start the transport (the serve daemon) before the clock starts, as a
    // long-running capture tool would have it running already.
    let _ = ga.version();
    run_schedule(
        config.start_at_ms,
        schedule(config),
        &mut stats,
        |t_ms, stats| {
            recycler.before(1);
            let read = Instant::now();
            let tree = match ga.tree(&TreeScope::Focused, None, Some(TREE_MAX_NODES)) {
                Ok(tree) => tree,
                Err(e) => return stats.error(format!("tree at {t_ms} ms: {e}")),
            };
            stats.time("tree", read);
            let encode = Instant::now();
            if let Some(record) = differ.observe(t_ms, &tree.root) {
                match record.encode().and_then(|b| ledger.append(&b)) {
                    Ok(()) => {
                        stats.entries += 1;
                        if record.is_full() {
                            stats.keyframes += 1;
                        } else {
                            stats.diffs += 1;
                        }
                    }
                    Err(e) => stats.error(format!("store at {t_ms} ms: {e}")),
                }
                stats.time("store", encode);
            }
        },
    );
    let _ = ga.shutdown(true);
    stats.serve_restarts = recycler.restarts;
    stats.bytes = ledger.bytes;
    Ok(stats)
}

/// The SSIM pipeline's state between samples.
struct SsimState {
    detector: ChangeDetector,
    /// Which of the two capture slots holds the detector's keyframe, so the
    /// next capture never overwrites it.
    key_slot: Option<usize>,
    /// The last stored keyframe: when, and its pixels.
    reference: Option<(u64, RgbaFrame)>,
}

fn run_ssim(config: &WorkerConfig) -> Result<WorkerStats, WorkerError> {
    let ga = binding(&config.guiassert_bin, &config.transport, &config.state_dir)?
        .with_session(config.session.clone());
    let frames = config.out_dir.join("frames");
    fs::create_dir_all(&frames)?;
    let slots = [frames.join("slot-0.png"), frames.join("slot-1.png")];
    let mut ledger = Ledger::create(&config.out_dir.join(ARCHIVE_FILE))?;
    let mut state = SsimState {
        detector: ChangeDetector::new(ga.clone(), config.ssim_threshold)?,
        key_slot: None,
        reference: None,
    };
    let mut stats = WorkerStats::default();
    let mut recycler = ServeRecycler::new(&ga, config.serve_max_requests);
    let _ = ga.version();
    run_schedule(
        config.start_at_ms,
        schedule(config),
        &mut stats,
        |t_ms, stats| {
            // A screenshot and, after the first, a comparison.
            recycler.before(2);
            let slot = if state.key_slot == Some(0) { 1 } else { 0 };
            let shot = Instant::now();
            let image = match ga.screenshot(
                &slots[slot].display().to_string(),
                &CaptureTarget::PrimaryDisplay,
            ) {
                Ok(image) => image,
                Err(e) => return stats.error(format!("screenshot at {t_ms} ms: {e}")),
            };
            stats.time("screenshot", shot);
            let compare = Instant::now();
            let verdict = match state.detector.observe(&image) {
                Ok(v) => v,
                Err(e) => return stats.error(format!("vision-compare at {t_ms} ms: {e}")),
            };
            if let ChangeVerdict::Compared { score, .. } = verdict {
                stats.time("vision-compare", compare);
                stats.scores.push(score);
            }
            if !verdict.is_new_state() {
                return;
            }
            state.key_slot = Some(slot);
            let store = Instant::now();
            match store_state(config, &mut state, &image, t_ms, &mut ledger) {
                Ok(StoreKind::Keyframe) => stats.keyframes += 1,
                Ok(StoreKind::Diff) => stats.diffs += 1,
                Err(e) => return stats.error(format!("store at {t_ms} ms: {e}")),
            }
            stats.entries += 1;
            stats.time("store", store);
        },
    );
    let _ = ga.shutdown(true);
    stats.serve_restarts = recycler.restarts;
    // The two capture slots are scratch, not archive.
    let _ = fs::remove_dir_all(&frames);
    stats.bytes = ledger.bytes;
    Ok(stats)
}

/// Store a new state as a keyframe or a diff against the last keyframe.
fn store_state(
    config: &WorkerConfig,
    state: &mut SsimState,
    image: &ImageRef,
    t_ms: u64,
    ledger: &mut Ledger,
) -> Result<StoreKind, String> {
    let png = fs::read(&image.path).map_err(|e| e.to_string())?;
    let frame = RgbaFrame::decode_png(&png).map_err(|e| e.to_string())?;
    let candidate = keyframes::candidate_kind(
        state.reference.as_ref().map(|(at, f)| (*at, (f.width, f.height))),
        t_ms,
        (frame.width, frame.height),
        config.keyframe_interval_ms,
    );
    if candidate == StoreKind::Diff {
        if let Some((_, reference)) = &state.reference {
            let blocks = keyframes::changed_blocks(reference, &frame, config.diff_block_px)
                .map_err(|e| e.to_string())?;
            let diff = keyframes::encode_diff(&frame, &blocks, config.diff_block_px)
                .map_err(|e| e.to_string())?;
            if keyframes::final_kind(diff.len(), png.len()) == StoreKind::Diff {
                ledger.append(&diff).map_err(|e| e.to_string())?;
                return Ok(StoreKind::Diff);
            }
        }
    }
    ledger.append(&png).map_err(|e| e.to_string())?;
    state.reference = Some((t_ms, frame));
    Ok(StoreKind::Keyframe)
}

/// The ffmpeg input arguments that capture the session's display, per
/// platform. Only the X11 grab is implemented: the macOS (`avfoundation`)
/// and Windows (`ddagrab`) inputs need a capture of an agent desktop
/// session there, which the benchmark does not drive yet.
pub fn video_input_args(
    session_env: &BTreeMap<String, String>,
    fps: f64,
) -> Result<Vec<String>, WorkerError> {
    if cfg!(target_os = "linux") {
        let display = session_env.get("DISPLAY").ok_or_else(|| {
            WorkerError::Unsupported(
                "the session has no X11 DISPLAY to grab (a Wayland session needs PipeWire)".into(),
            )
        })?;
        Ok(vec![
            "-f".into(),
            "x11grab".into(),
            "-draw_mouse".into(),
            "0".into(),
            "-framerate".into(),
            format!("{fps}"),
            "-i".into(),
            display.clone(),
        ])
    } else {
        Err(WorkerError::Unsupported(format!(
            "no video capture input for {} in the benchmark yet",
            std::env::consts::OS
        )))
    }
}

/// The full ffmpeg argv (without the program) for a video pipeline.
pub fn video_argv(
    pipeline: Pipeline,
    settings: &VideoSettings,
    session_env: &BTreeMap<String, String>,
    duration_ms: u64,
    out: &Path,
) -> Result<Vec<String>, WorkerError> {
    let mut argv: Vec<String> = ["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]
        .into_iter()
        .map(String::from)
        .collect();
    if pipeline == Pipeline::VideoHw {
        argv.extend([
            "-vaapi_device".into(),
            settings.device.display().to_string(),
        ]);
    }
    argv.extend(video_input_args(session_env, settings.fps)?);
    argv.extend(["-t".into(), format!("{:.3}", duration_ms as f64 / 1000.0)]);
    let gop = settings.gop().to_string();
    match pipeline {
        Pipeline::Video => argv.extend(
            [
                "-c:v",
                "libx264",
                "-preset",
                &settings.preset,
                "-crf",
                &settings.crf.to_string(),
                "-pix_fmt",
                "yuv420p",
                "-g",
                &gop,
            ]
            .map(String::from),
        ),
        Pipeline::VideoHw => argv.extend(
            [
                "-vf",
                "format=nv12,hwupload",
                "-c:v",
                "h264_vaapi",
                "-qp",
                &settings.qp.to_string(),
                "-g",
                &gop,
            ]
            .map(String::from),
        ),
        other => {
            return Err(WorkerError::Config(format!(
                "{} is not a video pipeline",
                other.name()
            )));
        }
    }
    argv.push(out.display().to_string());
    Ok(argv)
}

/// An environment for a program that talks to the session directly: ours,
/// minus what the session says must not be inherited, plus its own.
pub fn session_command(program: &str, config: &WorkerConfig) -> Command {
    let mut command = Command::new(program);
    for key in &config.session_env_unset {
        command.env_remove(key);
    }
    command.envs(&config.session_env);
    command
}

fn run_video(config: &WorkerConfig, pipeline: Pipeline) -> Result<WorkerStats, WorkerError> {
    let out = config.out_dir.join(VIDEO_FILE);
    let argv = video_argv(
        pipeline,
        &config.video,
        &config.session_env,
        config.duration_ms,
        &out,
    )?;
    let log = fs::File::create(config.out_dir.join("ffmpeg.log"))?;
    let mut stats = WorkerStats::default();
    sleep_until_ms(config.start_at_ms);
    let started = Instant::now();
    let mut child = session_command("ffmpeg", config)
        .args(&argv)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log))
        .spawn()?;
    // ffmpeg stops itself after `-t`; the deadline only guards a hang.
    let deadline = Duration::from_millis(config.duration_ms) + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > deadline {
            let _ = child.kill();
            break child.wait()?;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    if !status.success() {
        let log = fs::read_to_string(config.out_dir.join("ffmpeg.log")).unwrap_or_default();
        stats.error(format!(
            "ffmpeg exited {status}: {}",
            log.lines().last().unwrap_or("")
        ));
    }
    stats.bytes = fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
    Ok(stats)
}

fn run_probe(
    config: &WorkerConfig,
    verb: ProbeVerb,
    calls: usize,
    images: &[PathBuf; 2],
) -> Result<WorkerStats, WorkerError> {
    let ga = binding(&config.guiassert_bin, &config.transport, &config.state_dir)?
        .with_session(config.session.clone());
    let out = config.out_dir.join("probe.png").display().to_string();
    let (a, b) = (
        images[0].display().to_string(),
        images[1].display().to_string(),
    );
    let mut stats = WorkerStats::default();
    // Over serve, the daemon's resident memory after the first call and
    // after the last: how much each call leaves behind (see ServeRecycler).
    // The probe never recycles, so the growth is visible.
    let serve_rss = || -> Option<u64> {
        if ga.config().transport != TransportKind::Serve {
            return None;
        }
        let pid = i32::try_from(ga.serve_ready().ok()?.pid).ok()?;
        crate::measure::process_rss_kib(pid)
    };
    let mut first_rss = None;
    for i in 0..calls {
        if i == 1 {
            first_rss = serve_rss();
        }
        let start = Instant::now();
        let result = match verb {
            ProbeVerb::Version => ga.version().map(drop),
            ProbeVerb::Tree => ga.tree(&TreeScope::Focused, None, Some(TREE_MAX_NODES)).map(drop),
            ProbeVerb::Screenshot => ga.screenshot(&out, &CaptureTarget::PrimaryDisplay).map(drop),
            ProbeVerb::VisionCompare => ga.vision_compare(&a, &b, Some(CHANGE_GRID)).map(drop),
        };
        match result {
            Ok(()) => stats.time(verb.name(), start),
            Err(e) => stats.error(e),
        }
        stats.samples += 1;
    }
    if let (Some(first), Some(last)) = (first_rss, serve_rss()) {
        // Between the first call and the last: calls - 1 calls.
        stats.serve_rss_growth_kib_per_call =
            Some((last as f64 - first as f64) / (calls.saturating_sub(1).max(1)) as f64);
    }
    let _ = ga.shutdown(true);
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_skips_overrun_samples() {
        let s = Schedule {
            interval_ms: 1000,
            duration_ms: 10_000,
        };
        assert_eq!(s.samples(), 10);
        // On time: the next sample, nothing skipped.
        assert_eq!(s.next_after(0, 400), (1, 0));
        // Sample 2 ran until 4.5 s: samples 3 and 4 are skipped, 5 is next.
        assert_eq!(s.next_after(2, 4_500), (5, 2));
        // Exactly on the boundary of the next sample: no skip.
        assert_eq!(s.next_after(2, 3_000), (3, 0));
    }

    #[test]
    fn ledger_counts_payload_and_framing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        let mut ledger = Ledger::create(&path).unwrap();
        ledger.append(b"abc").unwrap();
        ledger.append(&[0u8; 100]).unwrap();
        drop(ledger.file.flush());
        assert_eq!(ledger.bytes, 4 + 3 + 4 + 100);
        assert_eq!(fs::metadata(&path).unwrap().len(), ledger.bytes);
    }

    #[test]
    fn pipeline_names_round_trip() {
        for p in Pipeline::ALL {
            assert_eq!(Pipeline::parse(p.name()), Some(p));
        }
        assert_eq!(Pipeline::parse("nope"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn video_argv_grabs_only_the_session_display() {
        let env = BTreeMap::from([("DISPLAY".to_string(), ":42".to_string())]);
        let settings = VideoSettings::default();
        let argv = video_argv(
            Pipeline::Video,
            &settings,
            &env,
            5_000,
            Path::new("/x/v.mkv"),
        )
        .unwrap();
        let joined = argv.join(" ");
        assert!(
            joined.contains("-f x11grab -draw_mouse 0 -framerate 2 -i :42"),
            "{joined}"
        );
        assert!(joined.contains("-t 5.000"));
        assert!(joined.contains("-c:v libx264 -preset veryfast -crf 30"));
        assert!(joined.contains("-g 120"), "a keyframe a minute at 2 fps");
        assert!(joined.ends_with("/x/v.mkv"));
        let hw = video_argv(
            Pipeline::VideoHw,
            &settings,
            &env,
            5_000,
            Path::new("/x/v.mkv"),
        )
        .unwrap();
        assert!(hw.join(" ").contains("-vaapi_device /dev/dri/renderD128"));
        assert!(hw.join(" ").contains("h264_vaapi -qp 30"));
        // No DISPLAY in the session: refuse rather than fall back to ours.
        assert!(
            video_argv(
                Pipeline::Video,
                &settings,
                &BTreeMap::new(),
                1,
                Path::new("v")
            )
            .is_err()
        );
    }
}
