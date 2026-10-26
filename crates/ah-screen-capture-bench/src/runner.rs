// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **runner**: one fresh agent desktop session per measured run, the
//! fixture app replaying the timeline in it, and one pipeline worker
//! watching it.
//!
//! # Method
//!
//! 1. A **baseline** run replays the timeline with no capture at all. Its
//!    session-side CPU (the display server, the session's own D-Bus and
//!    accessibility buses, the window manager and the fixture app) is the
//!    reference every pipeline's session-side overhead is measured against.
//! 2. Each **pipeline** runs alone, in its own fresh session, over the same
//!    replay: sequentially, never concurrently, so the pipelines do not
//!    compete for the display server and a laptop's battery drain can be
//!    attributed to one pipeline at a time.
//! 3. The pipeline's own cost is its worker process tree: CPU from
//!    `getrusage(RUSAGE_CHILDREN)` around the worker's life (exact, including
//!    its reaped `guiassert serve` and `ffmpeg` children), memory (PSS) and
//!    GPU engine time from `/proc` once per sampling period
//!    ([`crate::measure`]). The session's cost is read at the replay's start
//!    and end instants.
//! 4. Bytes are what the worker stored (`pipelines.rs`).
//! 5. The **transport probe** repeats single GuiAssert verbs over the CLI and
//!    over `guiassert serve`, for the integration decision.
//!
//! # Isolation
//!
//! Every session is a GuiAssert `headless` session with its own display
//! server and buses (the `linux-xvfb` backend); the runner refuses to start
//! a worker against a session that does not report isolated pixels, and
//! programs that talk to the display directly get only the session's own
//! environment ([`crate::pipelines::session_command`]). The fixture app runs
//! with a fixture home under the work directory. Nothing touches the
//! operator's display, session bus or home.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::fixture::{ActivityScript, Timeline, expand};
use crate::measure::{self, BatteryReading};
use crate::pipelines::{Pipeline, STATS_FILE, VideoSettings, WorkerConfig, WorkerStats};
// Only the Linux capture runner reads the clock.
#[cfg(target_os = "linux")]
use crate::pipelines::now_ms;
use crate::report::{
    BatteryUse, FixtureInfo, GpuUse, LatencyStats, Measured, Outcome, Parameters, PipelineReport,
    PlatformInfo, REPORT_FORMAT, ReplayCheck, Report, ThresholdCount, per_hour,
};

/// The fixture app, embedded so the benchmark can run from any directory.
pub const APP_SOURCE: &str = include_str!("../fixtures/activity_app.py");

/// The thresholds the SSIM pipeline's scores are swept over in the report.
pub const SWEEP_THRESHOLDS: &[f64] = &[0.02, 0.05, 0.1, 0.15, 0.2, 0.3];

#[derive(Debug, thiserror::Error)]
pub enum BenchError {
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("fixture: {0}")]
    Fixture(#[from] crate::fixture::FixtureError),
    #[error("worker: {0}")]
    // Boxed: both carry GuiAssert's contract envelope.
    Worker(Box<crate::pipelines::WorkerError>),
    #[error("GuiAssert: {0}")]
    GuiAssert(Box<ah_desktop_guiassert::GuiAssertError>),
    #[error("{0}")]
    Refused(String),
    #[error("{0}")]
    Failed(String),
}

impl From<crate::pipelines::WorkerError> for BenchError {
    fn from(e: crate::pipelines::WorkerError) -> Self {
        Self::Worker(Box::new(e))
    }
}

impl From<ah_desktop_guiassert::GuiAssertError> for BenchError {
    fn from(e: ah_desktop_guiassert::GuiAssertError) -> Self {
        Self::GuiAssert(Box::new(e))
    }
}

/// What to run.
#[derive(Debug, Clone)]
pub struct BenchOptions {
    pub duration_ms: u64,
    pub pipelines: Vec<Pipeline>,
    /// Where the report goes.
    pub out_dir: PathBuf,
    /// Scratch (sessions' state, the timeline, archives, videos); removed at
    /// the end unless `keep_artifacts`.
    pub work_dir: PathBuf,
    pub keep_artifacts: bool,
    pub guiassert_bin: PathBuf,
    pub python: PathBuf,
    /// This binary, for the `worker` subcommand.
    pub worker_exe: PathBuf,
    pub sample_interval_ms: u64,
    pub ssim_threshold: f64,
    pub keyframe_interval_ms: u64,
    pub a11y_full_interval_ms: u64,
    pub diff_block_px: u32,
    pub video: VideoSettings,
    pub transport: String,
    /// Restart `guiassert serve` after this many requests (0: never); see
    /// [`crate::pipelines::ServeRecycler`].
    pub serve_max_requests: u64,
    /// Calls per verb and transport in the transport probe (0: no probe).
    pub probe_calls: usize,
    /// Time between starting a worker and the replay's start.
    pub lead_ms: u64,
    pub sampler_period_ms: u64,
}

/// The report's fixed parameters block.
fn parameters(o: &BenchOptions) -> Parameters {
    let (software, hardware) = o.video.describe();
    Parameters {
        sample_interval_ms: o.sample_interval_ms,
        ssim_threshold: o.ssim_threshold,
        change_grid: [
            ah_screen_activity::CHANGE_GRID.0,
            ah_screen_activity::CHANGE_GRID.1,
        ],
        keyframe_interval_ms: o.keyframe_interval_ms,
        diff_block_px: o.diff_block_px,
        a11y_full_interval_ms: o.a11y_full_interval_ms,
        video_fps: o.video.fps,
        video_software: software,
        video_hardware: hardware,
        guiassert_transport: o.transport.clone(),
        serve_max_requests: o.serve_max_requests,
    }
}

fn fixture_info(script: &ActivityScript, timeline: &Timeline) -> FixtureInfo {
    let measured = timeline.duration_ms as f64 / 1000.0;
    FixtureInfo {
        script: script.name.clone(),
        script_duration_s: script.duration_s,
        timeline_digest: timeline.digest(),
        measured_duration_s: measured,
        extrapolation_factor: per_hour(1.0, measured),
        events: timeline.events.len(),
        display: [timeline.display.width, timeline.display.height],
    }
}

fn read_trimmed(path: &str) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// What the host is (best effort; absent facts are `None`).
pub fn platform_info() -> PlatformInfo {
    let cpu_model = fs::read_to_string("/proc/cpuinfo").ok().and_then(|t| {
        t.lines().find_map(|l| {
            l.strip_prefix("model name")
                .and_then(|r| r.split_once(':'))
                .map(|(_, v)| v.trim().to_string())
        })
    });
    let memory_mib = fs::read_to_string("/proc/meminfo").ok().and_then(|t| {
        t.lines()
            .find_map(|l| l.strip_prefix("MemTotal:"))
            .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
            .map(|kib| kib / 1024)
    });
    let mut gpus = Vec::new();
    if let Ok(entries) = fs::read_dir("/sys/class/drm") {
        let mut cards: Vec<PathBuf> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("card") && !n.contains('-'))
            })
            .collect();
        cards.sort();
        for card in cards {
            let id = |f: &str| read_trimmed(&card.join("device").join(f).display().to_string());
            let driver = fs::read_link(card.join("device/driver"))
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
            if let (Some(vendor), Some(device)) = (id("vendor"), id("device")) {
                gpus.push(format!(
                    "{vendor}:{device} ({})",
                    driver.unwrap_or_else(|| "no driver".into())
                ));
            }
        }
    }
    PlatformInfo {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        kernel: read_trimmed("/proc/sys/kernel/osrelease"),
        cpu_model,
        logical_cpus: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1),
        memory_mib,
        gpus,
        battery: measure::read_battery(Path::new("/sys/class/power_supply")),
        session: None,
        guiassert_version: None,
    }
}

/// Method notes every report carries.
fn method_notes(o: &BenchOptions) -> Vec<String> {
    let mut notes = vec![
        "Each pipeline ran alone in a fresh GuiAssert headless session (its own Xvfb display, D-Bus and AT-SPI buses, window manager and fixture app), after a baseline run of the same replay with no capture.".to_string(),
        "Pipeline CPU is getrusage(RUSAGE_CHILDREN) of the reaped worker (it includes its guiassert serve and ffmpeg children, and their start-up before the replay); session-side CPU is /proc utime+stime+cutime+cstime of the session's process trees between the replay's start and end; the overhead column is that minus the baseline's, so it is noisy near zero.".to_string(),
        "Memory is the sum of PSS (smaps_rollup) over the worker's process tree, sampled once a second. GPU is the DRM fdinfo engine time of the worker's process tree (drm-usage-stats); 'not used' means no process of the pipeline had a GPU client with engine time.".to_string(),
        "Bytes are the stored records before encryption (archive file with 4-byte framing per entry) or the video file.".to_string(),
    ];
    if o.duration_ms < 3_600_000 {
        notes.push(format!(
            "Shortened run: each phase of the hour was compressed by {:.4} with its event rates unchanged; additive figures (CPU-s, bytes, entries, GPU-s, battery) are scaled linearly by {:.2} to an hour. The scaling is approximate: a compressed phase builds less content (a shorter chat, a shorter document), so costs that grow with what is on screen (accessibility tree reads, diff and video sizes) come out low, and the workers' start-up is scaled with the rest. Use a full-hour run for measurements.",
            o.duration_ms as f64 / 3_600_000.0,
            3_600_000.0 / o.duration_ms as f64
        ));
    }
    notes
}

/// Run the benchmark. On a platform it cannot measure, the report says so
/// for every pipeline instead of carrying numbers.
pub fn run(options: &BenchOptions, progress: &mut dyn Write) -> Result<Report, BenchError> {
    let script = ActivityScript::hour()?;
    let timeline = expand(&script, options.duration_ms);
    let mut report = Report {
        format: REPORT_FORMAT.to_string(),
        generated_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        platform: platform_info(),
        fixture: fixture_info(&script, &timeline),
        parameters: parameters(options),
        baseline: None,
        pipelines: Vec::new(),
        transport: Vec::new(),
        notes: method_notes(options),
    };
    #[cfg(target_os = "linux")]
    {
        linux::run(options, &timeline, &mut report, progress)?;
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = progress;
        let reason = format!(
            "the benchmark's fixture app (GTK 4), process sampler (/proc) and video input (x11grab) are Linux-only; {} needs its own",
            std::env::consts::OS
        );
        report.pipelines = options
            .pipelines
            .iter()
            .map(|p| PipelineReport {
                name: p.name().into(),
                description: p.description().into(),
                outcome: Outcome::PendingPlatform {
                    reason: reason.clone(),
                },
            })
            .collect();
    }
    Ok(report)
}

/// Write `report` as JSON and Markdown under `out_dir`; returns both paths.
pub fn write_report(report: &Report, out_dir: &Path) -> Result<(PathBuf, PathBuf), BenchError> {
    fs::create_dir_all(out_dir)?;
    let stem = report.file_stem();
    let json = out_dir.join(format!("{stem}.json"));
    let md = out_dir.join(format!("{stem}.md"));
    fs::write(
        &json,
        serde_json::to_vec_pretty(report).map_err(std::io::Error::other)?,
    )?;
    fs::write(&md, report.to_markdown())?;
    Ok((json, md))
}

/// Counts of compared samples above each sweep threshold.
pub fn threshold_sweep(scores: &[f64]) -> Vec<ThresholdCount> {
    SWEEP_THRESHOLDS
        .iter()
        .map(|t| ThresholdCount {
            threshold: *t,
            samples_above: scores.iter().filter(|s| **s > *t).count() as u64,
        })
        .collect()
}

/// Battery use of a run against the baseline's, from two energy readings
/// each (µWh at the start and end).
pub fn battery_use(
    host: &BatteryReading,
    run_drain_uwh: Option<i64>,
    baseline_drain_uwh: Option<i64>,
    measured_s: f64,
) -> BatteryUse {
    match host {
        BatteryReading::Absent => BatteryUse::NotApplicable {
            reason: "this host has no battery".into(),
        },
        BatteryReading::Present {
            discharging: false, ..
        } => BatteryUse::NotMeasured {
            reason: "the battery was not discharging (on external power)".into(),
        },
        BatteryReading::Present { .. } => match run_drain_uwh {
            Some(drain) => {
                let delta = drain - baseline_drain_uwh.unwrap_or(0);
                BatteryUse::Measured {
                    wh_per_hour: per_hour(delta as f64 / 1e6, measured_s),
                }
            }
            None => BatteryUse::NotMeasured {
                reason: "the battery could not be read at both ends of the run".into(),
            },
        },
    }
}

/// The measured row of one pipeline from what its run collected.
pub fn measured_row(
    run: &RunMeasurement,
    baseline: Option<&RunMeasurement>,
    stats: &WorkerStats,
    pipeline: Pipeline,
    host_battery: &BatteryReading,
) -> Measured {
    let d = run.duration_s;
    let overhead = baseline.map(|b| run.session_cpu_s - b.session_cpu_s);
    let total = run.worker_cpu_s + overhead.unwrap_or(0.0);
    let gpu_s = &run.worker_gpu_s;
    let gpu = if gpu_s.values().any(|s| *s > 0.0) {
        GpuUse::Used {
            busy_s_per_hour: gpu_s.iter().map(|(e, s)| (e.clone(), per_hour(*s, d))).collect(),
        }
    } else {
        GpuUse::NotUsed
    };
    let captures = matches!(pipeline, Pipeline::A11y | Pipeline::Ssim);
    let latency_ms = stats
        .latency_ms
        .iter()
        .filter_map(|(k, v)| LatencyStats::from_samples(v).map(|l| (k.clone(), l)))
        .collect();
    Measured {
        pipeline_cpu_s: run.worker_cpu_s,
        pipeline_cpu_sampled_s: run.worker_cpu_sampled_s,
        session_cpu_s: run.session_cpu_s,
        session_overhead_cpu_s: overhead,
        cpu_s_per_hour: per_hour(total, d),
        mean_core_percent: if d > 0.0 { total / d * 100.0 } else { f64::NAN },
        mean_pss_mib: run.worker_mean_pss_mib,
        peak_pss_mib: run.worker_peak_pss_mib,
        gpu,
        battery: battery_use(
            host_battery,
            run.battery_drain_uwh,
            baseline.and_then(|b| b.battery_drain_uwh),
            d,
        ),
        bytes: stats.bytes,
        bytes_per_hour: per_hour(stats.bytes as f64, d),
        entries: captures.then_some(stats.entries),
        entries_per_hour: captures.then(|| per_hour(stats.entries as f64, d)),
        keyframes: captures.then_some(stats.keyframes),
        diffs: captures.then_some(stats.diffs),
        samples: captures.then_some(stats.samples),
        overruns: captures.then_some(stats.overruns),
        serve_restarts: stats.serve_restarts,
        errors: stats.errors,
        first_error: stats.first_error.clone(),
        latency_ms,
        threshold_sweep: if pipeline == Pipeline::Ssim {
            threshold_sweep(&stats.scores)
        } else {
            Vec::new()
        },
        replay: run.replay.clone(),
    }
}

/// What one run measured.
#[derive(Debug, Clone, Default)]
pub struct RunMeasurement {
    pub duration_s: f64,
    pub worker_cpu_s: f64,
    pub worker_cpu_sampled_s: f64,
    pub worker_mean_pss_mib: f64,
    pub worker_peak_pss_mib: f64,
    pub worker_gpu_s: BTreeMap<String, f64>,
    pub session_cpu_s: f64,
    pub session_mean_pss_mib: f64,
    pub session_peak_pss_mib: f64,
    pub battery_drain_uwh: Option<i64>,
    pub replay: Option<ReplayCheck>,
}

/// Start a worker process for `config` (written next to its output).
pub fn spawn_worker(
    exe: &Path,
    config: &WorkerConfig,
    run_dir: &Path,
) -> Result<std::process::Child, BenchError> {
    let path = run_dir.join("worker.json");
    fs::write(
        &path,
        serde_json::to_vec_pretty(config).map_err(std::io::Error::other)?,
    )?;
    let log = fs::File::create(run_dir.join("worker.log"))?;
    Ok(Command::new(exe)
        .arg("worker")
        .arg("--config")
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log))
        .spawn()?)
}

/// Wait for `child` up to `deadline`, killing it after.
pub fn wait_with_deadline(
    child: &mut std::process::Child,
    deadline: Duration,
) -> Result<std::process::ExitStatus, BenchError> {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if started.elapsed() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(BenchError::Failed(
                "the worker did not finish in time and was killed".into(),
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The counters a worker left in `out_dir`.
pub fn read_stats(out_dir: &Path) -> Result<WorkerStats, BenchError> {
    let bytes = fs::read(out_dir.join(STATS_FILE))?;
    serde_json::from_slice(&bytes).map_err(|e| BenchError::Failed(format!("worker stats: {e}")))
}

/// Whether the hardware video encoder can run here, by encoding one
/// synthetic frame with it.
pub fn hardware_video_available(settings: &VideoSettings) -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Err(format!(
            "no hardware video pipeline for {} in the benchmark yet",
            std::env::consts::OS
        ));
    }
    if !settings.device.exists() {
        return Err(format!("no render node at {}", settings.device.display()));
    }
    let output = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-vaapi_device",
        ])
        .arg(&settings.device)
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=256x256:rate=1",
            "-frames:v",
            "1",
            "-vf",
            "format=nv12,hwupload",
            "-c:v",
            "h264_vaapi",
            "-f",
            "null",
            "-",
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("ffmpeg could not run: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&output.stderr);
        Err(format!(
            "VAAPI H.264 encoding failed: {}",
            err.lines().last().unwrap_or("").trim()
        ))
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;

    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::pipelines::{ProbeVerb, WorkerKind, sleep_until_ms};
    use crate::report::{SessionCost, TransportProbe};

    use ah_desktop_guiassert::contract::{Lifetime, Session, SessionKind};
    use ah_desktop_guiassert::requests::{
        AppLaunchRequest, CaptureTarget, SessionStartRequest, TreeScope,
    };
    use ah_desktop_guiassert::{GuiAssert, GuiAssertConfig, TransportKind};

    use crate::measure::{
        TreeStats, clock_ticks_per_second, read_tree, reaped_children_cpu_seconds,
    };

    /// GuiAssert's Linux backend for a headless session with its own X
    /// server (GuiAssert: `linux-xvfb starts headless sessions only`).
    const SESSION_BACKEND: (&str, &str) = ("GUIASSERT_SESSION_BACKEND", "linux-xvfb");

    struct Context<'a> {
        options: &'a BenchOptions,
        timeline_path: PathBuf,
        app_path: PathBuf,
        home: PathBuf,
        state_dir: PathBuf,
        runs_dir: PathBuf,
        ticks: f64,
        battery_dir: PathBuf,
        sessions: usize,
    }

    /// A running session with the fixture app in it; stopped on drop.
    struct LiveSession {
        ga: GuiAssert,
        name: String,
        session: Session,
        app_pid: i64,
        control_dir: PathBuf,
        stopped: bool,
    }

    impl LiveSession {
        fn roots(&self) -> Vec<i32> {
            let mut roots = vec![self.app_pid as i32];
            if let Some(host) = self.session.host_pid {
                roots.push(host as i32);
            }
            roots
        }

        fn stop(&mut self) {
            if self.stopped {
                return;
            }
            self.stopped = true;
            let gs = self.ga.with_session(self.name.clone());
            let _ = gs.app_quit(self.app_pid, true);
            if self.ga.session_stop(&self.name, false).is_err() {
                let _ = self.ga.session_stop(&self.name, true);
            }
        }
    }

    impl Drop for LiveSession {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn private_dir(path: &Path) -> Result<(), BenchError> {
        use std::os::unix::fs::PermissionsExt as _;
        fs::create_dir_all(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        Ok(())
    }

    /// Refuse anything but a private session: the benchmark must never
    /// capture the operator's own display.
    fn ensure_private(session: &Session) -> Result<(), BenchError> {
        if session.kind == SessionKind::Host
            || !session.isolation.pixels
            || !session.env.contains_key("DISPLAY")
        {
            return Err(BenchError::Refused(format!(
                "session {} is not a private display (kind {:?}, isolated pixels {}); refusing to capture it",
                session.id, session.kind, session.isolation.pixels
            )));
        }
        Ok(())
    }

    impl Context<'_> {
        fn binding(&self) -> GuiAssert {
            let mut config = GuiAssertConfig::new(&self.options.guiassert_bin, TransportKind::Cli);
            config.state_dir = Some(self.state_dir.clone());
            config.timeout_ms = Some(60_000);
            GuiAssert::new(config.with_child_env(SESSION_BACKEND.0, SESSION_BACKEND.1))
        }

        fn start_session(&mut self, label: &str) -> Result<LiveSession, BenchError> {
            self.sessions += 1;
            let name = format!("bench-{}-{}", std::process::id(), self.sessions);
            let ga = self.binding();
            let session = ga.session_start(&SessionStartRequest {
                kind: SessionKind::Headless,
                name: Some(name.clone()),
                size: Some(DISPLAY),
                scale: None,
                lifetime: Lifetime::Detached,
                vnc: false,
            })?;
            let mut live = LiveSession {
                ga: ga.clone(),
                name: name.clone(),
                session,
                app_pid: 0,
                control_dir: self.runs_dir.join(label).join("control"),
                stopped: false,
            };
            ensure_private(&live.session)?;
            private_dir(&live.control_dir)?;
            let home = self.home.display().to_string();
            let env = vec![
                ("HOME".to_string(), home.clone()),
                ("XDG_DATA_HOME".to_string(), format!("{home}/.local/share")),
                ("XDG_CACHE_HOME".to_string(), format!("{home}/.cache")),
                ("XDG_STATE_HOME".to_string(), format!("{home}/.local/state")),
                // The software renderer: the workload is the same on every
                // host, and no GPU time is attributed to the app.
                ("GSK_RENDERER".to_string(), "cairo".to_string()),
            ];
            let gs = ga.with_session(name.clone());
            let launch = gs.app_launch(&AppLaunchRequest {
                argv: vec![
                    self.options.python.display().to_string(),
                    self.app_path.display().to_string(),
                    "--timeline".into(),
                    self.timeline_path.display().to_string(),
                    "--control-dir".into(),
                    live.control_dir.display().to_string(),
                ],
                wait_window_ms: Some(30_000),
                env,
            })?;
            live.app_pid = launch.app.pid;
            // The app is ready when its tree is on the session's AT-SPI bus.
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                match gs.tree(&TreeScope::Pid(live.app_pid), Some(1), Some(10)) {
                    Ok(_) => break,
                    Err(e) if Instant::now() > deadline => {
                        return Err(BenchError::Failed(format!(
                            "the fixture app never became accessible: {e}"
                        )));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(200)),
                }
            }
            Ok(live)
        }

        fn worker_config(
            &self,
            live: &LiveSession,
            kind: WorkerKind,
            out_dir: PathBuf,
            start_at_ms: u64,
            transport: &str,
        ) -> WorkerConfig {
            let o = self.options;
            WorkerConfig {
                kind,
                guiassert_bin: o.guiassert_bin.clone(),
                transport: transport.to_string(),
                state_dir: self.state_dir.clone(),
                session: live.name.clone(),
                session_env: live.session.env.clone(),
                session_env_unset: live.session.env_unset.clone(),
                out_dir,
                start_at_ms,
                duration_ms: o.duration_ms,
                interval_ms: o.sample_interval_ms,
                ssim_threshold: o.ssim_threshold,
                keyframe_interval_ms: o.keyframe_interval_ms,
                a11y_full_interval_ms: o.a11y_full_interval_ms,
                diff_block_px: o.diff_block_px,
                video: o.video.clone(),
                serve_max_requests: o.serve_max_requests,
            }
        }

        /// One measured run: `pipeline` (or none, for the baseline) over a
        /// full replay in a fresh session.
        fn measure_run(
            &mut self,
            label: &str,
            pipeline: Option<Pipeline>,
        ) -> Result<(RunMeasurement, Option<WorkerStats>), BenchError> {
            let o = self.options;
            let mut live = self.start_session(label)?;
            let run_dir = self.runs_dir.join(label);
            let out_dir = run_dir.join("out");
            private_dir(&out_dir)?;

            let cpu_before = reaped_children_cpu_seconds();
            let start_at = now_ms() + o.lead_ms;
            let end_at = start_at + o.duration_ms;
            let mut worker = match pipeline {
                Some(p) => {
                    let config = self.worker_config(
                        &live,
                        WorkerKind::Capture { pipeline: p },
                        out_dir.clone(),
                        start_at,
                        &o.transport,
                    );
                    Some(spawn_worker(&o.worker_exe, &config, &run_dir)?)
                }
                None => None,
            };
            fs::write(live.control_dir.join("start-at.tmp"), start_at.to_string())?;
            fs::rename(
                live.control_dir.join("start-at.tmp"),
                live.control_dir.join("start-at"),
            )?;

            // Memory and GPU, once per period, on a thread of its own.
            let stop = Arc::new(AtomicBool::new(false));
            let worker_pid = worker.as_ref().map(|w| w.id() as i32);
            let session_roots = live.roots();
            let period = Duration::from_millis(o.sampler_period_ms.max(100));
            let sampler = {
                let stop = Arc::clone(&stop);
                std::thread::spawn(move || {
                    let (mut w, mut s) = (TreeStats::default(), TreeStats::default());
                    while !stop.load(Ordering::Relaxed) {
                        if let Some(pid) = worker_pid {
                            w.add(&read_tree(&[pid]));
                        }
                        let now = now_ms();
                        if (start_at..=end_at).contains(&now) {
                            s.add(&read_tree(&session_roots));
                        }
                        std::thread::sleep(period);
                    }
                    (w, s)
                })
            };

            let battery = |dir: &Path| match measure::read_battery(dir) {
                BatteryReading::Present { energy_uwh, .. } => Some(energy_uwh as i64),
                BatteryReading::Absent => None,
            };
            sleep_until_ms(start_at);
            let session_start = read_tree(&live.roots()).cpu_ticks;
            let battery_start = battery(&self.battery_dir);
            sleep_until_ms(end_at);
            let session_end = read_tree(&live.roots()).cpu_ticks;
            let battery_end = battery(&self.battery_dir);

            let status = match worker.as_mut() {
                Some(child) => Some(wait_with_deadline(child, Duration::from_secs(120))?),
                None => None,
            };
            let cpu_after = reaped_children_cpu_seconds();
            stop.store(true, Ordering::Relaxed);
            let (worker_stats, session_stats) = sampler
                .join()
                .map_err(|_| BenchError::Failed("sampler thread panicked".into()))?;

            // The app writes its replay summary at the end event.
            let replay_path = live.control_dir.join("replay.json");
            let deadline = Instant::now() + Duration::from_secs(15);
            while !replay_path.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
            }
            let replay = fs::read(&replay_path)
                .ok()
                .and_then(|b| serde_json::from_slice::<ReplayCheck>(&b).ok());
            live.stop();

            if let Some(status) = status {
                if !status.success() {
                    let log = fs::read_to_string(run_dir.join("worker.log")).unwrap_or_default();
                    return Err(BenchError::Failed(format!(
                        "worker exited {status}: {}",
                        log.lines().rev().take(3).collect::<Vec<_>>().join(" | ")
                    )));
                }
            }
            let stats = match pipeline {
                Some(_) => Some(read_stats(&out_dir)?),
                None => None,
            };
            let mib = |kib: f64| kib / 1024.0;
            Ok((
                RunMeasurement {
                    duration_s: o.duration_ms as f64 / 1000.0,
                    worker_cpu_s: cpu_after - cpu_before,
                    worker_cpu_sampled_s: worker_stats.last_cpu_ticks as f64 / self.ticks,
                    worker_mean_pss_mib: mib(worker_stats.mean_pss_kib()),
                    worker_peak_pss_mib: mib(worker_stats.pss_peak_kib as f64),
                    worker_gpu_s: worker_stats.gpu_seconds_by_engine(),
                    session_cpu_s: session_end.saturating_sub(session_start) as f64 / self.ticks,
                    session_mean_pss_mib: mib(session_stats.mean_pss_kib()),
                    session_peak_pss_mib: mib(session_stats.pss_peak_kib as f64),
                    battery_drain_uwh: battery_start.zip(battery_end).map(|(a, b)| a - b),
                    replay,
                },
                stats,
            ))
        }

        /// The transport probe: each verb over each transport, `calls`
        /// times, in one session.
        fn probe_transports(
            &mut self,
            progress: &mut dyn Write,
        ) -> Result<Vec<TransportProbe>, BenchError> {
            let o = self.options;
            let mut live = self.start_session("transport-probe")?;
            let run_dir = self.runs_dir.join("transport-probe");
            // Let the replay run so the two compared images differ.
            fs::write(live.control_dir.join("start-at"), now_ms().to_string())?;
            let gs = live.ga.with_session(live.name.clone());
            let images = [run_dir.join("a.png"), run_dir.join("b.png")];
            gs.screenshot(
                &images[0].display().to_string(),
                &CaptureTarget::PrimaryDisplay,
            )?;
            std::thread::sleep(Duration::from_millis(1500));
            gs.screenshot(
                &images[1].display().to_string(),
                &CaptureTarget::PrimaryDisplay,
            )?;
            let mut probes = Vec::new();
            for transport in ["cli", "serve"] {
                for verb in ProbeVerb::ALL {
                    let out_dir = run_dir.join(format!("{transport}-{}", verb.name()));
                    private_dir(&out_dir)?;
                    let kind = WorkerKind::Probe {
                        verb,
                        calls: o.probe_calls,
                        images: images.clone(),
                    };
                    let config =
                        self.worker_config(&live, kind, out_dir.clone(), now_ms(), transport);
                    let before = reaped_children_cpu_seconds();
                    let mut child = spawn_worker(&o.worker_exe, &config, &out_dir)?;
                    let status = wait_with_deadline(&mut child, Duration::from_secs(600))?;
                    let cpu = reaped_children_cpu_seconds() - before;
                    if !status.success() {
                        return Err(BenchError::Failed(format!(
                            "transport probe {transport}/{} exited {status}",
                            verb.name()
                        )));
                    }
                    let stats = read_stats(&out_dir)?;
                    let _ = writeln!(
                        progress,
                        "  probe {transport:5} {:14} {} calls, {} errors",
                        verb.name(),
                        stats.samples,
                        stats.errors
                    );
                    probes.push(TransportProbe {
                        transport: transport.into(),
                        verb: verb.name().into(),
                        calls: o.probe_calls,
                        wall_ms: stats
                            .latency_ms
                            .get(verb.name())
                            .and_then(|v| LatencyStats::from_samples(v)),
                        cpu_ms_per_call: cpu * 1000.0 / o.probe_calls.max(1) as f64,
                        serve_rss_growth_mib_per_call: stats
                            .serve_rss_growth_kib_per_call
                            .map(|kib| kib / 1024.0),
                    });
                }
            }
            live.stop();
            Ok(probes)
        }
    }

    /// The script's display (the checked-in hour is 1280x800).
    const DISPLAY: (u32, u32) = (1280, 800);

    pub(super) fn run(
        o: &BenchOptions,
        timeline: &Timeline,
        report: &mut Report,
        progress: &mut dyn Write,
    ) -> Result<(), BenchError> {
        if (timeline.display.width, timeline.display.height) != DISPLAY {
            return Err(BenchError::Failed(
                "the runner creates 1280x800 sessions; the script asks for another size".into(),
            ));
        }
        private_dir(&o.work_dir)?;
        let mut ctx = Context {
            options: o,
            timeline_path: o.work_dir.join("timeline.jsonl"),
            app_path: o.work_dir.join("activity_app.py"),
            home: o.work_dir.join("home"),
            state_dir: o.work_dir.join("guiassert-state"),
            runs_dir: o.work_dir.join("runs"),
            ticks: clock_ticks_per_second() as f64,
            battery_dir: PathBuf::from("/sys/class/power_supply"),
            sessions: 0,
        };
        fs::write(&ctx.timeline_path, timeline.to_jsonl())?;
        fs::write(&ctx.app_path, APP_SOURCE)?;
        private_dir(&ctx.home)?;
        private_dir(&ctx.state_dir)?;
        private_dir(&ctx.runs_dir)?;
        report.platform.guiassert_version = ctx.binding().version().ok().map(|v| v.guiassert);

        let _ = writeln!(
            progress,
            "baseline: replaying {} s with no capture",
            o.duration_ms / 1000
        );
        let (baseline, _) = ctx.measure_run("baseline", None)?;
        report.baseline = Some(SessionCost {
            cpu_s: baseline.session_cpu_s,
            mean_pss_mib: baseline.session_mean_pss_mib,
            peak_pss_mib: baseline.session_peak_pss_mib,
        });
        report.platform.session = Some(
            "GuiAssert headless session, linux-xvfb backend (Xvfb, private D-Bus and AT-SPI buses)"
                .into(),
        );
        if let Some(r) = &baseline.replay {
            if r.applied != r.events {
                return Err(BenchError::Failed(format!(
                    "the baseline replay applied {}/{} events",
                    r.applied, r.events
                )));
            }
        } else {
            return Err(BenchError::Failed(
                "the fixture app wrote no replay summary in the baseline run".into(),
            ));
        }

        let host_battery = report.platform.battery.clone();
        for pipeline in &o.pipelines {
            let _ = writeln!(
                progress,
                "{}: replaying {} s",
                pipeline.name(),
                o.duration_ms / 1000
            );
            let outcome = if *pipeline == Pipeline::VideoHw {
                hardware_video_available(&o.video).err()
            } else {
                None
            };
            let outcome = match outcome {
                Some(reason) => Outcome::Unavailable { reason },
                None => match ctx.measure_run(pipeline.name(), Some(*pipeline)) {
                    Ok((run, Some(stats))) => Outcome::Measured(Box::new(measured_row(
                        &run,
                        Some(&baseline),
                        &stats,
                        *pipeline,
                        &host_battery,
                    ))),
                    Ok((_, None)) => Outcome::Unavailable {
                        reason: "the run produced no worker stats".into(),
                    },
                    Err(e) => Outcome::Unavailable {
                        reason: format!("the run failed: {e}"),
                    },
                },
            };
            if let Outcome::Measured(m) = &outcome {
                let _ = writeln!(
                    progress,
                    "  {:.1} CPU-s/h, {:.1} MiB peak PSS, {:.0} bytes/h, {} errors",
                    m.cpu_s_per_hour, m.peak_pss_mib, m.bytes_per_hour, m.errors
                );
            } else {
                let _ = writeln!(progress, "  {outcome:?}");
            }
            report.pipelines.push(PipelineReport {
                name: pipeline.name().into(),
                description: pipeline.description().into(),
                outcome,
            });
        }

        if o.probe_calls > 0 {
            let _ = writeln!(
                progress,
                "transport probe: {} calls per verb and transport",
                o.probe_calls
            );
            report.transport = ctx.probe_transports(progress)?;
        }
        if !o.keep_artifacts {
            let _ = fs::remove_dir_all(&o.work_dir);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweep_counts_strictly_above_each_threshold() {
        let sweep = threshold_sweep(&[0.0, 0.05, 0.1, 0.11, 0.5]);
        let get = |t: f64| sweep.iter().find(|c| c.threshold == t).unwrap().samples_above;
        assert_eq!(get(0.02), 4);
        assert_eq!(get(0.05), 3);
        assert_eq!(get(0.1), 2);
        assert_eq!(get(0.3), 1);
    }

    #[test]
    fn battery_is_attributed_against_the_baseline_only_when_discharging() {
        let absent = BatteryReading::Absent;
        assert!(matches!(
            battery_use(&absent, Some(1), Some(0), 60.0),
            BatteryUse::NotApplicable { .. }
        ));
        let plugged = BatteryReading::Present {
            name: "BAT0".into(),
            energy_uwh: 1,
            discharging: false,
        };
        assert!(matches!(
            battery_use(&plugged, Some(1), Some(0), 60.0),
            BatteryUse::NotMeasured { .. }
        ));
        let unplugged = BatteryReading::Present {
            name: "BAT0".into(),
            energy_uwh: 1,
            discharging: true,
        };
        // 0.3 Wh in 6 minutes against a 0.1 Wh baseline: 2 Wh per hour.
        match battery_use(&unplugged, Some(300_000), Some(100_000), 360.0) {
            BatteryUse::Measured { wh_per_hour } => assert!((wh_per_hour - 2.0).abs() < 1e-9),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn measured_row_scales_and_attributes_session_overhead() {
        let run = RunMeasurement {
            duration_s: 360.0,
            worker_cpu_s: 6.0,
            session_cpu_s: 5.0,
            worker_gpu_s: BTreeMap::from([("video".to_string(), 0.5), ("render".to_string(), 0.0)]),
            ..Default::default()
        };
        let baseline = RunMeasurement {
            duration_s: 360.0,
            session_cpu_s: 3.0,
            ..Default::default()
        };
        let stats = WorkerStats {
            entries: 12,
            keyframes: 2,
            diffs: 10,
            bytes: 1000,
            scores: vec![0.5, 0.01],
            ..Default::default()
        };
        let m = measured_row(
            &run,
            Some(&baseline),
            &stats,
            Pipeline::Ssim,
            &BatteryReading::Absent,
        );
        assert_eq!(m.session_overhead_cpu_s, Some(2.0));
        assert_eq!(m.cpu_s_per_hour, 80.0, "(6 + 2) CPU-s in 6 min");
        assert!((m.mean_core_percent - 8.0 / 360.0 * 100.0).abs() < 1e-9);
        assert_eq!(m.bytes_per_hour, 10_000.0);
        assert_eq!(m.entries_per_hour, Some(120.0));
        match m.gpu {
            GpuUse::Used { busy_s_per_hour } => assert_eq!(busy_s_per_hour["video"], 5.0),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            m.threshold_sweep.iter().find(|t| t.threshold == 0.1).unwrap().samples_above,
            1
        );
        // A video pipeline has no entries and no sweep; no GPU time is "not used".
        let video = measured_row(
            &RunMeasurement {
                duration_s: 360.0,
                ..Default::default()
            },
            None,
            &stats,
            Pipeline::Video,
            &BatteryReading::Absent,
        );
        assert_eq!(video.entries, None);
        assert!(video.threshold_sweep.is_empty());
        assert_eq!(video.gpu, GpuUse::NotUsed);
        assert_eq!(video.session_overhead_cpu_s, None);
    }
}
