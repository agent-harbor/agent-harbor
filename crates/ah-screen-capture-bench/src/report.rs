// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **per-platform report**: what each pipeline cost during the measured
//! run, extrapolated to an hour, as JSON (for tools and later comparison) and
//! Markdown (for the spec and for people).
//!
//! # Extrapolation
//!
//! A run of `d` seconds replays the script's mix compressed by `d / 3600`
//! (see `fixture.rs`). Every additive quantity — CPU seconds, GPU busy
//! seconds, bytes, entries, battery energy — is scaled by `3600 / d` to give
//! its per-hour figure; averages and peaks (CPU %, memory) are reported as
//! measured. A full-hour run has factor 1. The factor is in every report, so
//! a shortened run is never mistaken for a full one.
//!
//! # What is never in a report
//!
//! A number that was not measured. A pipeline or platform that could not run
//! is reported as `unavailable` or `pending-platform` with the reason, and
//! the Markdown shows "pending measurement" instead of a value.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::measure::BatteryReading;

pub const REPORT_FORMAT: &str = "ah-screen-capture-bench/report/1";

/// The platforms a complete set of reports covers.
pub const PLATFORMS: &[&str] = &["linux", "macos", "windows"];

/// Terms of the Markdown report that a spell checker does not know.
const SPELLING: &str = "SSIM ssim veryfast guiassert cutime cstime stime utime libx264 vaapi VAAPI fdinfo smaps rollup PSS Xvfb keyframe keyframes x11grab";

/// Seconds in the hour every per-hour figure refers to.
pub const HOUR_S: f64 = 3600.0;

/// Scale an additive quantity measured over `measured_s` to an hour.
pub fn per_hour(value: f64, measured_s: f64) -> f64 {
    if measured_s > 0.0 {
        value * HOUR_S / measured_s
    } else {
        f64::NAN
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub format: String,
    pub generated_at: String,
    pub platform: PlatformInfo,
    pub fixture: FixtureInfo,
    pub parameters: Parameters,
    /// The session (display server, accessibility bus, fixture app) with no
    /// capture running: what every pipeline's session-side overhead is
    /// measured against.
    pub baseline: Option<SessionCost>,
    pub pipelines: Vec<PipelineReport>,
    pub transport: Vec<TransportProbe>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlatformInfo {
    pub os: String,
    pub arch: String,
    pub kernel: Option<String>,
    pub cpu_model: Option<String>,
    pub logical_cpus: usize,
    pub memory_mib: Option<u64>,
    /// Display/render devices present (vendor:device and driver).
    pub gpus: Vec<String>,
    pub battery: BatteryReading,
    /// The desktop session the fixture ran in (GuiAssert kind and backends).
    pub session: Option<String>,
    pub guiassert_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FixtureInfo {
    pub script: String,
    pub script_duration_s: u64,
    /// SHA-256 of the replayed timeline: reports are comparable only when
    /// this matches.
    pub timeline_digest: String,
    pub measured_duration_s: f64,
    /// `3600 / measured_duration_s`.
    pub extrapolation_factor: f64,
    pub events: usize,
    pub display: [u32; 2],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Parameters {
    pub sample_interval_ms: u64,
    pub ssim_threshold: f64,
    pub change_grid: [u32; 2],
    pub keyframe_interval_ms: u64,
    pub diff_block_px: u32,
    pub a11y_full_interval_ms: u64,
    pub video_fps: f64,
    pub video_software: String,
    pub video_hardware: String,
    pub guiassert_transport: String,
    /// `guiassert serve` is restarted after this many requests (0: never).
    #[serde(default)]
    pub serve_max_requests: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionCost {
    pub cpu_s: f64,
    pub mean_pss_mib: f64,
    pub peak_pss_mib: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PipelineReport {
    pub name: String,
    pub description: String,
    #[serde(flatten)]
    pub outcome: Outcome,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum Outcome {
    Measured(Box<Measured>),
    /// The pipeline cannot run on this host (no hardware encoder, …).
    Unavailable {
        reason: String,
    },
    /// The benchmark has no implementation for this platform yet.
    PendingPlatform {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Measured {
    /// The pipeline's own processes (exact, from `getrusage`).
    pub pipeline_cpu_s: f64,
    /// The same, from the last `/proc` reading (a cross-check; lower by at
    /// most one sampling period).
    pub pipeline_cpu_sampled_s: f64,
    /// The session's processes during the run.
    pub session_cpu_s: f64,
    /// `session_cpu_s` minus the baseline's: work the display server, the
    /// accessibility bus and the app did *because* of the capture (answering
    /// tree queries, serving image grabs). Can be slightly negative from
    /// noise when the true overhead is near zero.
    pub session_overhead_cpu_s: Option<f64>,
    /// Pipeline + session overhead, per hour.
    pub cpu_s_per_hour: f64,
    /// Pipeline + session overhead, as a percentage of one core.
    pub mean_core_percent: f64,
    pub mean_pss_mib: f64,
    pub peak_pss_mib: f64,
    pub gpu: GpuUse,
    pub battery: BatteryUse,
    pub bytes: u64,
    pub bytes_per_hour: f64,
    pub entries: Option<u64>,
    pub entries_per_hour: Option<f64>,
    pub keyframes: Option<u64>,
    pub diffs: Option<u64>,
    pub samples: Option<u64>,
    pub overruns: Option<u64>,
    /// How many times the worker restarted `guiassert serve` (see
    /// `pipelines::ServeRecycler`).
    #[serde(default)]
    pub serve_restarts: u64,
    pub errors: u64,
    pub first_error: Option<String>,
    pub latency_ms: BTreeMap<String, LatencyStats>,
    /// SSIM pipeline only: how many compared samples scored above each
    /// candidate threshold (`1 - SSIM` of the most-changed tile against the
    /// keyframe in effect), to choose the default threshold from.
    pub threshold_sweep: Vec<ThresholdCount>,
    pub replay: Option<ReplayCheck>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThresholdCount {
    pub threshold: f64,
    pub samples_above: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "use", rename_all = "kebab-case")]
pub enum GpuUse {
    /// No process of the pipeline opened a GPU client with engine time.
    NotUsed,
    Used {
        busy_s_per_hour: BTreeMap<String, f64>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "battery", rename_all = "kebab-case")]
pub enum BatteryUse {
    NotApplicable { reason: String },
    NotMeasured { reason: String },
    Measured { wh_per_hour: f64 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LatencyStats {
    pub count: usize,
    pub mean_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
}

impl LatencyStats {
    /// Summarize samples (ms). `None` for no samples.
    pub fn from_samples(samples: &[f64]) -> Option<Self> {
        if samples.is_empty() {
            return None;
        }
        let mut sorted: Vec<f64> = samples.iter().copied().filter(|v| v.is_finite()).collect();
        if sorted.is_empty() {
            return None;
        }
        sorted.sort_by(f64::total_cmp);
        // Nearest-rank percentile.
        let rank =
            |p: f64| sorted[((p * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len()) - 1];
        Some(Self {
            count: sorted.len(),
            mean_ms: sorted.iter().sum::<f64>() / sorted.len() as f64,
            p50_ms: rank(0.50),
            p95_ms: rank(0.95),
            max_ms: *sorted.last().unwrap_or(&0.0),
        })
    }
}

/// The fixture app's own account of the replay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayCheck {
    pub events: usize,
    pub applied: usize,
    pub max_lateness_ms: f64,
    pub mean_lateness_ms: f64,
}

/// One GuiAssert verb through one transport, called repeatedly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransportProbe {
    pub transport: String,
    pub verb: String,
    pub calls: usize,
    pub wall_ms: Option<LatencyStats>,
    /// CPU of the probe process and everything it spawned, per call.
    pub cpu_ms_per_call: f64,
    /// Over serve: growth of the daemon's resident memory per call.
    #[serde(default)]
    pub serve_rss_growth_mib_per_call: Option<f64>,
}

fn mib(v: f64) -> String {
    format!("{v:.1} MiB")
}

fn bytes_human(v: f64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB"];
    let mut v = v;
    let mut unit = 0;
    while v >= 1024.0 && unit + 1 < UNITS.len() {
        v /= 1024.0;
        unit += 1;
    }
    format!("{v:.1} {}", UNITS[unit])
}

impl Report {
    /// The file stem for this platform's report (`report-linux-x86_64`).
    pub fn file_stem(&self) -> String {
        format!("report-{}-{}", self.platform.os, self.platform.arch)
    }

    /// The Markdown rendering.
    pub fn to_markdown(&self) -> String {
        let mut md = String::new();
        let p = &self.platform;
        let f = &self.fixture;
        // The report is kept in the repository and spell-checked there.
        let _ = writeln!(md, "<!-- cspell:words {SPELLING} -->\n");
        let _ = writeln!(md, "# Screen capture cost: {} {}\n", p.os, p.arch);
        let _ = writeln!(
            md,
            "Generated {} by `just bench-screen-capture`.\n",
            self.generated_at
        );
        let _ = writeln!(md, "## Host\n");
        let _ = writeln!(
            md,
            "- CPU: {} ({} logical)",
            p.cpu_model.as_deref().unwrap_or("unknown"),
            p.logical_cpus
        );
        if let Some(m) = p.memory_mib {
            let _ = writeln!(md, "- Memory: {m} MiB");
        }
        if let Some(k) = &p.kernel {
            let _ = writeln!(md, "- Kernel: {k}");
        }
        let gpus = if p.gpus.is_empty() {
            "none found".to_string()
        } else {
            p.gpus.join(", ")
        };
        let _ = writeln!(md, "- GPU devices: {gpus}");
        let battery = match &p.battery {
            BatteryReading::Absent => "none (not applicable)".to_string(),
            BatteryReading::Present {
                name, discharging, ..
            } => {
                format!(
                    "{name} ({})",
                    if *discharging {
                        "discharging"
                    } else {
                        "on external power"
                    }
                )
            }
        };
        let _ = writeln!(md, "- Battery: {battery}");
        if let Some(s) = &p.session {
            let _ = writeln!(md, "- Desktop session: {s}");
        }
        if let Some(v) = &p.guiassert_version {
            let _ = writeln!(md, "- GuiAssert: {v}");
        }
        let _ = writeln!(md, "\n## Fixture session\n");
        let _ = writeln!(
            md,
            "- Script `{}` ({} s), timeline SHA-256 `{}` ({} events, {}x{})",
            f.script, f.script_duration_s, f.timeline_digest, f.events, f.display[0], f.display[1]
        );
        let _ = writeln!(
            md,
            "- Measured {:.0} s per pipeline; per-hour figures are scaled by {:.2}",
            f.measured_duration_s, f.extrapolation_factor
        );
        let q = &self.parameters;
        let _ = writeln!(md, "\n## Parameters\n");
        let _ = writeln!(
            md,
            "- Sample interval {} ms (accessibility and SSIM pipelines)",
            q.sample_interval_ms
        );
        let _ = writeln!(
            md,
            "- SSIM gate: `1 - SSIM` of the most-changed tile of a {}x{} grid > {}; keyframe at least every {} s; diff blocks {} px",
            q.change_grid[0],
            q.change_grid[1],
            q.ssim_threshold,
            q.keyframe_interval_ms / 1000,
            q.diff_block_px
        );
        let _ = writeln!(
            md,
            "- Accessibility: full snapshot at least every {} s, deltas otherwise",
            q.a11y_full_interval_ms / 1000
        );
        let _ = writeln!(
            md,
            "- Video: {} fps; software `{}`; hardware `{}`",
            q.video_fps, q.video_software, q.video_hardware
        );
        let recycle = match q.serve_max_requests {
            0 => "never restarted".to_string(),
            n => format!("serve restarted every {n} requests"),
        };
        let _ = writeln!(
            md,
            "- GuiAssert transport: {} ({recycle})",
            q.guiassert_transport
        );
        if let Some(b) = &self.baseline {
            let _ = writeln!(
                md,
                "- Baseline (session, no capture): {:.1} CPU-s, {} mean / {} peak PSS",
                b.cpu_s,
                mib(b.mean_pss_mib),
                mib(b.peak_pss_mib)
            );
        }

        let _ = writeln!(md, "\n## Cost per hour\n");
        let _ = writeln!(
            md,
            "| Pipeline | CPU-s/h | % of a core | of which session-side | Mean PSS | Peak PSS | GPU | Battery | Bytes/h | Entries/h |"
        );
        let _ = writeln!(md, "|---|---|---|---|---|---|---|---|---|---|");
        for pipe in &self.pipelines {
            match &pipe.outcome {
                Outcome::Measured(m) => {
                    let gpu = match &m.gpu {
                        GpuUse::NotUsed => "not used".to_string(),
                        GpuUse::Used { busy_s_per_hour } => busy_s_per_hour
                            .iter()
                            .filter(|(_, s)| **s > 0.0)
                            .map(|(e, s)| format!("{e} {s:.1} s/h"))
                            .collect::<Vec<_>>()
                            .join(", "),
                    };
                    let battery = match &m.battery {
                        BatteryUse::NotApplicable { .. } => "n/a".to_string(),
                        BatteryUse::NotMeasured { .. } => "not measured".to_string(),
                        BatteryUse::Measured { wh_per_hour } => format!("{wh_per_hour:.2} Wh/h"),
                    };
                    let overhead = m
                        .session_overhead_cpu_s
                        .map(|o| format!("{:.1}", per_hour(o, f.measured_duration_s)))
                        .unwrap_or_else(|| "no baseline".into());
                    let entries =
                        m.entries_per_hour.map(|e| format!("{e:.0}")).unwrap_or_else(|| "-".into());
                    let _ = writeln!(
                        md,
                        "| {} | {:.1} | {:.2} % | {} | {} | {} | {} | {} | {} | {} |",
                        pipe.name,
                        m.cpu_s_per_hour,
                        m.mean_core_percent,
                        overhead,
                        mib(m.mean_pss_mib),
                        mib(m.peak_pss_mib),
                        gpu,
                        battery,
                        bytes_human(m.bytes_per_hour),
                        entries
                    );
                }
                Outcome::Unavailable { reason } => {
                    let _ = writeln!(md, "| {} | unavailable: {reason} |||||||||", pipe.name);
                }
                Outcome::PendingPlatform { reason } => {
                    let _ = writeln!(
                        md,
                        "| {} | pending measurement: {reason} |||||||||",
                        pipe.name
                    );
                }
            }
        }

        let _ = writeln!(md, "\n## Pipelines\n");
        for pipe in &self.pipelines {
            let _ = writeln!(md, "### {}\n\n{}\n", pipe.name, pipe.description);
            let Outcome::Measured(m) = &pipe.outcome else {
                continue;
            };
            let _ = writeln!(
                md,
                "- CPU: {:.2} s own (sampled {:.2} s), {:.2} s in the session processes",
                m.pipeline_cpu_s, m.pipeline_cpu_sampled_s, m.session_cpu_s
            );
            let _ = writeln!(
                md,
                "- Stored: {} in the run ({})",
                bytes_human(m.bytes as f64),
                bytes_human(m.bytes_per_hour) + "/h"
            );
            if let (Some(e), Some(k), Some(d)) = (m.entries, m.keyframes, m.diffs) {
                let _ = writeln!(md, "- Entries: {e} ({k} full, {d} diffs)");
            }
            if let (Some(s), Some(o)) = (m.samples, m.overruns) {
                let _ = writeln!(md, "- Samples: {s} ({o} overran their interval)");
            }
            if m.serve_restarts > 0 {
                let _ = writeln!(md, "- GuiAssert serve restarted {} times", m.serve_restarts);
            }
            if m.errors > 0 {
                let _ = writeln!(
                    md,
                    "- Errors: {} (first: {})",
                    m.errors,
                    m.first_error.as_deref().unwrap_or("?")
                );
            }
            for (verb, l) in &m.latency_ms {
                let _ = writeln!(
                    md,
                    "- `{verb}`: {} calls, mean {:.1} ms, p50 {:.1} ms, p95 {:.1} ms, max {:.1} ms",
                    l.count, l.mean_ms, l.p50_ms, l.p95_ms, l.max_ms
                );
            }
            if !m.threshold_sweep.is_empty() {
                let sweep: Vec<String> = m
                    .threshold_sweep
                    .iter()
                    .map(|t| format!("> {}: {}", t.threshold, t.samples_above))
                    .collect();
                let _ = writeln!(
                    md,
                    "- Compared samples above each threshold: {}",
                    sweep.join(", ")
                );
            }
            if let Some(r) = &m.replay {
                let _ = writeln!(
                    md,
                    "- Replay: {}/{} events applied, lateness mean {:.1} ms, max {:.1} ms",
                    r.applied, r.events, r.mean_lateness_ms, r.max_lateness_ms
                );
            }
            let _ = writeln!(md);
        }

        if !self.transport.is_empty() {
            let _ = writeln!(md, "## GuiAssert transport\n");
            let _ = writeln!(
                md,
                "| Verb | Transport | Calls | Mean wall | p95 wall | CPU per call | Daemon memory growth per call |"
            );
            let _ = writeln!(md, "|---|---|---|---|---|---|---|");
            for t in &self.transport {
                let growth = t
                    .serve_rss_growth_mib_per_call
                    .map(|g| format!("{g:.2} MiB"))
                    .unwrap_or_else(|| "-".into());
                let (mean, p95) = t
                    .wall_ms
                    .as_ref()
                    .map(|l| {
                        (
                            format!("{:.1} ms", l.mean_ms),
                            format!("{:.1} ms", l.p95_ms),
                        )
                    })
                    .unwrap_or_else(|| ("-".into(), "-".into()));
                let _ = writeln!(
                    md,
                    "| `{}` | {} | {} | {mean} | {p95} | {:.1} ms | {growth} |",
                    t.verb, t.transport, t.calls, t.cpu_ms_per_call
                );
            }
            let _ = writeln!(md);
        }

        let _ = writeln!(md, "## Other platforms\n");
        for other in PLATFORMS.iter().filter(|o| **o != p.os) {
            let _ = writeln!(
                md,
                "- {other}: pending measurement (run `just bench-screen-capture` there)"
            );
        }
        if !self.notes.is_empty() {
            let _ = writeln!(md, "\n## Notes\n");
            for n in &self.notes {
                let _ = writeln!(md, "- {n}");
            }
        }
        md
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measured() -> Measured {
        Measured {
            pipeline_cpu_s: 12.0,
            pipeline_cpu_sampled_s: 11.5,
            session_cpu_s: 3.0,
            session_overhead_cpu_s: Some(1.0),
            cpu_s_per_hour: 156.0,
            mean_core_percent: 4.33,
            mean_pss_mib: 40.0,
            peak_pss_mib: 55.0,
            gpu: GpuUse::NotUsed,
            battery: BatteryUse::NotApplicable {
                reason: "no battery".into(),
            },
            bytes: 1_048_576,
            bytes_per_hour: 12.0 * 1_048_576.0,
            entries: Some(30),
            entries_per_hour: Some(360.0),
            keyframes: Some(3),
            diffs: Some(27),
            samples: Some(300),
            overruns: Some(0),
            serve_restarts: 3,
            errors: 0,
            first_error: None,
            latency_ms: BTreeMap::from([(
                "screenshot".to_string(),
                LatencyStats::from_samples(&[10.0, 20.0, 30.0]).unwrap(),
            )]),
            threshold_sweep: vec![ThresholdCount {
                threshold: 0.1,
                samples_above: 30,
            }],
            replay: Some(ReplayCheck {
                events: 100,
                applied: 100,
                max_lateness_ms: 3.0,
                mean_lateness_ms: 1.0,
            }),
        }
    }

    fn report() -> Report {
        Report {
            format: REPORT_FORMAT.into(),
            generated_at: "2026-10-26T00:00:00Z".into(),
            platform: PlatformInfo {
                os: "linux".into(),
                arch: "x86_64".into(),
                kernel: Some("6.18".into()),
                cpu_model: Some("Example CPU".into()),
                logical_cpus: 8,
                memory_mib: Some(16_000),
                gpus: vec![],
                battery: BatteryReading::Absent,
                session: Some("headless linux-xvfb".into()),
                guiassert_version: Some("0.1.0".into()),
            },
            fixture: FixtureInfo {
                script: "agent-desktop-hour".into(),
                script_duration_s: 3600,
                timeline_digest: "ab".repeat(32),
                measured_duration_s: 300.0,
                extrapolation_factor: 12.0,
                events: 100,
                display: [1280, 800],
            },
            parameters: Parameters {
                sample_interval_ms: 1000,
                ssim_threshold: 0.1,
                change_grid: [4, 4],
                keyframe_interval_ms: 300_000,
                diff_block_px: 32,
                a11y_full_interval_ms: 300_000,
                video_fps: 2.0,
                video_software: "libx264".into(),
                video_hardware: "h264_vaapi".into(),
                guiassert_transport: "serve".into(),
                serve_max_requests: 20,
            },
            baseline: Some(SessionCost {
                cpu_s: 2.0,
                mean_pss_mib: 100.0,
                peak_pss_mib: 120.0,
            }),
            pipelines: vec![
                PipelineReport {
                    name: "ssim".into(),
                    description: "SSIM-gated keyframes plus diffs".into(),
                    outcome: Outcome::Measured(Box::new(measured())),
                },
                PipelineReport {
                    name: "video-hw".into(),
                    description: "Continuous video, hardware encoder".into(),
                    outcome: Outcome::Unavailable {
                        reason: "no VAAPI device".into(),
                    },
                },
            ],
            transport: vec![TransportProbe {
                transport: "cli".into(),
                verb: "version".into(),
                calls: 10,
                wall_ms: LatencyStats::from_samples(&[5.0; 10]),
                cpu_ms_per_call: 4.0,
                serve_rss_growth_mib_per_call: None,
            }],
            notes: vec!["a note".into()],
        }
    }

    #[test]
    fn per_hour_scales_additive_quantities() {
        assert_eq!(per_hour(10.0, 360.0), 100.0);
        assert_eq!(per_hour(10.0, 3600.0), 10.0);
        assert!(per_hour(1.0, 0.0).is_nan());
    }

    #[test]
    fn latency_percentiles_are_nearest_rank() {
        let samples: Vec<f64> = (1..=100).map(f64::from).collect();
        let l = LatencyStats::from_samples(&samples).unwrap();
        assert_eq!(
            (l.count, l.p50_ms, l.p95_ms, l.max_ms),
            (100, 50.0, 95.0, 100.0)
        );
        assert_eq!(l.mean_ms, 50.5);
        assert!(LatencyStats::from_samples(&[]).is_none());
        assert_eq!(LatencyStats::from_samples(&[7.0]).unwrap().p95_ms, 7.0);
    }

    #[test]
    fn json_round_trips_with_tagged_outcomes() {
        let r = report();
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["pipelines"][0]["status"], "measured");
        assert_eq!(json["pipelines"][1]["status"], "unavailable");
        assert_eq!(json["pipelines"][0]["gpu"]["use"], "not-used");
        let back: Report = serde_json::from_value(json).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn markdown_shows_measured_rows_and_never_invents_numbers() {
        let md = report().to_markdown();
        assert!(
            md.starts_with("<!-- cspell:words "),
            "spell-check terms first"
        );
        assert!(md.contains("| ssim | 156.0 | 4.33 % | 12.0 | 40.0 MiB | 55.0 MiB | not used | n/a | 12.0 MiB | 360 |"), "{md}");
        assert!(md.contains("| video-hw | unavailable: no VAAPI device |"));
        assert!(md.contains("- macos: pending measurement"));
        assert!(md.contains("- windows: pending measurement"));
        assert!(
            !md.contains("- linux: pending"),
            "the measured platform is not pending"
        );
        assert!(md.contains("Battery: none (not applicable)"));
        assert!(md.contains("scaled by 12.00"));
        assert!(md.contains("GuiAssert transport: serve (serve restarted every 20 requests)"));
        assert!(md.contains("- GuiAssert serve restarted 3 times"));
        assert!(md.contains("| `version` | cli | 10 | 5.0 ms | 5.0 ms | 4.0 ms | - |"));
    }

    #[test]
    fn pending_platform_rows_carry_no_values() {
        let mut r = report();
        r.pipelines = vec![PipelineReport {
            name: "a11y".into(),
            description: "Accessibility snapshots".into(),
            outcome: Outcome::PendingPlatform {
                reason: "no macOS sampler".into(),
            },
        }];
        let md = r.to_markdown();
        assert!(md.contains("| a11y | pending measurement: no macOS sampler |"));
        assert!(!md.contains(
            "CPU-s/h | % of a core |\n|---|---|---|---|---|---|---|---|---|---|\n| a11y | 0"
        ));
    }
}
