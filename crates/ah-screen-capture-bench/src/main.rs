// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-screen-capture-bench`: the SDS14 capture-cost benchmark
//! (`just bench-screen-capture`). See the library documentation for the
//! method; this file is only the command line.
//!
//! ```text
//! ah-screen-capture-bench [--duration 60m] [--pipelines a11y,ssim,video,video-hw]
//!                         [--out-dir DIR] [--sample-interval-ms 1000] …
//! ```
//!
//! Progress goes to stderr; the paths of the written report (JSON and
//! Markdown) go to stdout. The exit status is 0 when every requested
//! pipeline was measured or is unavailable on this host, 2 when a run
//! failed, 1 on any other error.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use ah_screen_capture_bench::pipelines::{Pipeline, VideoSettings, WorkerConfig, run_worker};
use ah_screen_capture_bench::report::Outcome;
use ah_screen_capture_bench::runner::{self, BenchOptions};
use clap::{Parser, Subcommand};

/// Set in the re-executed process once its environment is the benchmark's
/// own (see [`isolate`]).
const ISOLATED_ENV: &str = "AH_SCREEN_CAPTURE_BENCH_ISOLATED";

/// Variables that would point a child at the operator's own desktop. The
/// benchmark only ever talks to the private sessions it starts, so none of
/// them may reach any process it spawns.
const DESKTOP_ENV: &[&str] = &[
    "DISPLAY",
    "XAUTHORITY",
    "WAYLAND_DISPLAY",
    "WAYLAND_SOCKET",
    "SWAYSOCK",
    "I3SOCK",
    "DBUS_SESSION_BUS_ADDRESS",
    "AT_SPI_BUS_ADDRESS",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_TYPE",
    "XDG_SESSION_DESKTOP",
    "DESKTOP_SESSION",
];

#[derive(Debug, Parser)]
#[command(
    name = "ah-screen-capture-bench",
    about = "SDS14: the cost of screen capture pipelines over a scripted hour"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// How long each run replays: `60m` (the full hour, the default), `90s`,
    /// `2h`, or seconds. Shorter runs keep the hour's mix and are
    /// extrapolated linearly, which underestimates content-dependent costs
    /// (the report says so); they are for tests, not measurements.
    #[arg(long, default_value = "60m", value_parser = parse_duration_ms)]
    duration: u64,

    /// Pipelines to measure, comma-separated.
    #[arg(
        long,
        value_delimiter = ',',
        default_value = "a11y,ssim,video,video-hw"
    )]
    pipelines: Vec<String>,

    /// Report directory (default: `$CARGO_TARGET_DIR/screen-capture-bench`,
    /// else `target/screen-capture-bench`).
    #[arg(long)]
    out_dir: Option<PathBuf>,

    /// Keep the work directory (archives, videos, logs) after the run.
    #[arg(long)]
    keep_artifacts: bool,

    /// Accessibility and SSIM sampling period.
    #[arg(long, default_value_t = 1000)]
    sample_interval_ms: u64,

    /// SSIM gate: a frame is a new state when `1 - SSIM` of its most-changed
    /// tile exceeds this.
    #[arg(long, default_value_t = ah_screen_activity::DEFAULT_CHANGE_THRESHOLD)]
    ssim_threshold: f64,

    /// A pixel keyframe at least this often (seconds).
    #[arg(long, default_value_t = 300)]
    keyframe_interval_s: u64,

    /// A full accessibility snapshot at least this often (seconds).
    #[arg(long, default_value_t = 300)]
    a11y_full_interval_s: u64,

    /// Continuous video frame rate.
    #[arg(long, default_value_t = 2.0)]
    video_fps: f64,

    /// libx264 constant rate factor for `video`.
    #[arg(long, default_value_t = 30)]
    video_crf: u32,

    /// Constant QP for `video-hw`.
    #[arg(long, default_value_t = 30)]
    video_qp: u32,

    /// GuiAssert transport for the pipelines: `serve` or `cli`.
    #[arg(long, default_value = "serve")]
    transport: String,

    /// Restart `guiassert serve` after this many requests (0: never). GuiAssert
    /// 0.1.0's daemon keeps memory from every request, about 12 MiB per
    /// screenshot; see `pipelines::ServeRecycler`.
    #[arg(long, default_value_t = 20)]
    serve_max_requests: u64,

    /// Calls per verb and transport in the transport probe (0 skips it).
    #[arg(long, default_value_t = 50)]
    probe_calls: usize,

    /// The `guiassert` program (default: `AH_GUIASSERT_BIN`, else `PATH`).
    #[arg(long)]
    guiassert_bin: Option<PathBuf>,

    /// A python3 with GTK 4 for the fixture app.
    #[arg(long, default_value = "python3")]
    python: PathBuf,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Internal: run one pipeline worker (started by the benchmark itself).
    #[command(hide = true)]
    Worker {
        #[arg(long)]
        config: PathBuf,
    },
}

/// `90s`, `5m`, `1h`, or plain seconds, as milliseconds.
fn parse_duration_ms(value: &str) -> Result<u64, String> {
    let value = value.trim();
    let (number, unit) = match value.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((i, _)) => value.split_at(i),
        None => (value, "s"),
    };
    let n: u64 = number.parse().map_err(|_| format!("not a duration: {value:?}"))?;
    let scale = match unit {
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        other => {
            return Err(format!(
                "unknown duration unit {other:?} (use ms, s, m or h)"
            ));
        }
    };
    match n.checked_mul(scale) {
        Some(ms) if ms >= 1_000 => Ok(ms),
        _ => Err(format!("duration {value:?} must be at least 1 s")),
    }
}

/// Re-execute this program with the operator's desktop variables removed, a
/// fixture home and a private runtime directory (both under `work_dir`), so
/// that no process the benchmark starts can reach the operator's display,
/// buses or home. Returns only in the isolated process (or on platforms
/// without `exec`).
///
/// `XDG_RUNTIME_DIR` is replaced rather than kept: with no
/// `DBUS_SESSION_BUS_ADDRESS`, D-Bus clients (GLib's GDBus, sd-bus, zbus)
/// fall back to `$XDG_RUNTIME_DIR/bus`, the operator's session bus on a
/// systemd host (the user-bus convention of `sd_bus_open_user(3)`,
/// <https://www.freedesktop.org/software/systemd/man/latest/sd_bus_open_user.html>).
fn isolate(work_dir: &std::path::Path) -> std::io::Result<()> {
    if std::env::var_os(ISOLATED_ENV).is_some() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        use std::os::unix::process::CommandExt as _;
        let home = work_dir.join("home");
        let runtime = work_dir.join("runtime");
        std::fs::create_dir_all(&home)?;
        std::fs::create_dir_all(&runtime)?;
        // The XDG Base Directory spec requires the runtime directory to be
        // owned by the user with mode 0700.
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700))?;
        let mut command = std::process::Command::new(std::env::current_exe()?);
        command.args(std::env::args_os().skip(1));
        for key in DESKTOP_ENV {
            command.env_remove(key);
        }
        command
            .env(ISOLATED_ENV, "1")
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_STATE_HOME", home.join(".local/state"));
        Err(command.exec())
    }
    #[cfg(not(unix))]
    {
        let _ = work_dir;
        Ok(())
    }
}

fn default_out_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target"))
        .join("screen-capture-bench")
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut err = std::io::stderr().lock();
    if let Some(Command::Worker { config }) = &cli.command {
        let result = std::fs::read(config)
            .map_err(|e| e.to_string())
            .and_then(|b| serde_json::from_slice::<WorkerConfig>(&b).map_err(|e| e.to_string()))
            .and_then(|c| run_worker(&c).map_err(|e| e.to_string()));
        return match result {
            Ok(_) => ExitCode::SUCCESS,
            Err(e) => {
                let _ = writeln!(err, "worker: {e}");
                ExitCode::FAILURE
            }
        };
    }

    let mut pipelines = Vec::new();
    for name in &cli.pipelines {
        match Pipeline::parse(name.trim()) {
            Some(p) if !pipelines.contains(&p) => pipelines.push(p),
            Some(_) => {}
            None => {
                let _ = writeln!(
                    err,
                    "unknown pipeline {name:?} (a11y, ssim, video, video-hw)"
                );
                return ExitCode::FAILURE;
            }
        }
    }
    if !(0.0..=1.0).contains(&cli.ssim_threshold)
        || cli.sample_interval_ms == 0
        || cli.video_fps <= 0.0
    {
        let _ = writeln!(
            err,
            "--ssim-threshold must be in [0, 1], --sample-interval-ms and --video-fps positive"
        );
        return ExitCode::FAILURE;
    }
    let out_dir = std::path::absolute(cli.out_dir.clone().unwrap_or_else(default_out_dir))
        .unwrap_or_else(|_| default_out_dir());
    // One work directory per invocation, shared by the isolated re-exec
    // (which keeps the parent's pid as its own, so the name is stable).
    let work_dir = out_dir.join(format!("work-{}", std::process::id()));
    if let Err(e) = isolate(&work_dir) {
        let _ = writeln!(err, "could not isolate the environment: {e}");
        return ExitCode::FAILURE;
    }
    let guiassert_bin = cli
        .guiassert_bin
        .clone()
        .or_else(|| std::env::var_os("AH_GUIASSERT_BIN").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("guiassert"));
    let worker_exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(err, "cannot find this executable: {e}");
            return ExitCode::FAILURE;
        }
    };
    let options = BenchOptions {
        duration_ms: cli.duration,
        pipelines,
        out_dir: out_dir.clone(),
        work_dir,
        keep_artifacts: cli.keep_artifacts,
        guiassert_bin,
        python: cli.python.clone(),
        worker_exe,
        sample_interval_ms: cli.sample_interval_ms,
        ssim_threshold: cli.ssim_threshold,
        keyframe_interval_ms: cli.keyframe_interval_s * 1000,
        a11y_full_interval_ms: cli.a11y_full_interval_s * 1000,
        diff_block_px: ah_screen_capture_bench::keyframes::DEFAULT_BLOCK,
        video: VideoSettings {
            fps: cli.video_fps,
            crf: cli.video_crf,
            qp: cli.video_qp,
            ..VideoSettings::default()
        },
        transport: cli.transport.clone(),
        serve_max_requests: cli.serve_max_requests,
        probe_calls: cli.probe_calls,
        lead_ms: 2_000,
        sampler_period_ms: 1_000,
    };

    let report = match runner::run(&options, &mut err) {
        Ok(r) => r,
        Err(e) => {
            let _ = writeln!(err, "bench-screen-capture: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runner::write_report(&report, &out_dir) {
        Ok((json, md)) => {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{}", json.display());
            let _ = writeln!(out, "{}", md.display());
        }
        Err(e) => {
            let _ = writeln!(err, "could not write the report: {e}");
            return ExitCode::FAILURE;
        }
    }
    let failed = report
        .pipelines
        .iter()
        .any(|p| matches!(&p.outcome, Outcome::Unavailable { reason } if reason.starts_with("the run failed")));
    if failed {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_parse_with_units_and_refuse_nonsense() {
        assert_eq!(parse_duration_ms("60m"), Ok(3_600_000));
        assert_eq!(parse_duration_ms("90s"), Ok(90_000));
        assert_eq!(parse_duration_ms("1h"), Ok(3_600_000));
        assert_eq!(parse_duration_ms("45"), Ok(45_000));
        assert_eq!(parse_duration_ms("1500ms"), Ok(1_500));
        for bad in ["", "m", "10x", "500ms", "-5s", "0s"] {
            assert!(parse_duration_ms(bad).is_err(), "{bad} accepted");
        }
    }
}
