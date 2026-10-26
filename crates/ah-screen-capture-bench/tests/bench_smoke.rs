// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS14 `just bench-screen-capture`, shortened: the benchmark binary the
//! recipe runs, end to end, over a 6-second replay of the fixture hour.
//!
//! # What is real (mock justification)
//!
//! Everything. The test runs the real benchmark binary, which starts real
//! GuiAssert headless sessions (a private Xvfb, D-Bus and AT-SPI bus each),
//! the real GTK 4 fixture app, the real `guiassert serve` and CLI, and real
//! ffmpeg encoders; nothing is stubbed. Only the duration is shortened — the
//! benchmark's own `--duration` flag, which the report records — so the test
//! checks that every pipeline produces a well-formed, measured report, not
//! what the numbers are.
//!
//! The run is also an isolation check: the test hands the benchmark a fake
//! operator desktop (`DISPLAY`, `DBUS_SESSION_BUS_ADDRESS` pointing nowhere)
//! and a sentinel `HOME`, and requires that the run succeeds without them
//! and leaves the sentinel home empty.
//!
//! When `guiassert`, `Xvfb`, `ffmpeg` or a python3 with GTK 4 is missing the
//! test records a skip through `ci-skip-tracker`, unless
//! `AH_REQUIRE_GUIASSERT_FIXTURE=1` (set by `just test-guiassert-binding`),
//! in which case it fails.

// Test-harness output (a skip notice, the log path) goes to the console by
// design (specs/Logging-Guidelines.md, test exceptions).
#![allow(clippy::disallowed_methods)]

#[cfg(target_os = "linux")]
mod linux {
    use std::path::Path;
    use std::process::Command;

    use ah_screen_capture_bench::fixture::{ActivityScript, expand};
    use ah_screen_capture_bench::report::{GpuUse, Outcome, Report};

    const DURATION_MS: u64 = 6_000;

    /// The benchmark's stderr, kept in a per-test log file (AGENTS.md: a
    /// unique log per test; its path and size are printed on failure).
    struct TestLog(std::path::PathBuf);

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.0).map(|m| m.len()).unwrap_or(0);
                eprintln!("test log: {} ({size} bytes)", self.0.display());
            }
        }
    }

    fn missing_prerequisite() -> Option<String> {
        for tool in ["guiassert", "Xvfb", "ffmpeg", "python3"] {
            let found = Command::new("sh")
                .args(["-c", &format!("command -v {tool}")])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            if !found {
                return Some(format!("`{tool}` is not on PATH (enter the Nix dev shell)"));
            }
        }
        let gtk = Command::new("python3")
            .args([
                "-c",
                "import gi; gi.require_version('Gtk', '4.0'); from gi.repository import Gtk",
            ])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        (!gtk).then(|| "python3 has no GTK 4 bindings (enter the Nix dev shell)".to_string())
    }

    fn measured<'a>(
        report: &'a Report,
        name: &str,
    ) -> &'a ah_screen_capture_bench::report::Measured {
        let pipe = report
            .pipelines
            .iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("{name} missing"));
        match &pipe.outcome {
            Outcome::Measured(m) => m,
            other => panic!("{name} was not measured: {other:?}"),
        }
    }

    #[test]
    fn bench_screen_capture_short_run_reports_every_pipeline() {
        let test = "bench_screen_capture_short_run_reports_every_pipeline";
        if let Some(reason) = missing_prerequisite() {
            if std::env::var("AH_REQUIRE_GUIASSERT_FIXTURE").as_deref() == Ok("1") {
                panic!("AH_REQUIRE_GUIASSERT_FIXTURE=1 but {reason}");
            }
            ci_skip_tracker::record_skipped_test(test, &reason);
            eprintln!("SKIP {test}: {reason}");
            return;
        }
        let dir = tempfile::Builder::new().prefix("ah-scb-smoke-").tempdir().unwrap();
        let out_dir = dir.path().join("out");
        let sentinel_home = dir.path().join("sentinel-home");
        std::fs::create_dir(&sentinel_home).unwrap();

        let output = Command::new(env!("CARGO_BIN_EXE_ah-screen-capture-bench"))
            .args([
                "--duration",
                "6s",
                "--probe-calls",
                "2",
                "--serve-max-requests",
                "3",
                "--out-dir",
            ])
            .arg(&out_dir)
            // A fake operator desktop and home: the benchmark must not use them.
            .env("DISPLAY", ":4242")
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                "unix:path=/nonexistent/ah-scb-smoke-bus",
            )
            .env("HOME", &sentinel_home)
            .env_remove("AH_SCREEN_CAPTURE_BENCH_ISOLATED")
            .output()
            .expect("run the benchmark");
        let log = TestLog(std::env::temp_dir().join(format!("ah-test-{test}.log")));
        std::fs::write(&log.0, &output.stderr).expect("write the test log");
        assert!(
            output.status.success(),
            "benchmark failed ({})",
            output.status
        );

        // stdout names the two report files.
        let stdout = String::from_utf8_lossy(&output.stdout);
        let paths: Vec<&Path> = stdout.lines().map(Path::new).collect();
        assert_eq!(paths.len(), 2, "{stdout}");
        assert!(paths.iter().all(|p| p.starts_with(&out_dir) && p.is_file()));
        let report: Report = serde_json::from_slice(&std::fs::read(paths[0]).unwrap()).unwrap();
        let md = std::fs::read_to_string(paths[1]).unwrap();

        // The replayed session is exactly the shortened checked-in hour.
        let script = ActivityScript::hour().unwrap();
        let timeline = expand(&script, DURATION_MS);
        assert_eq!(report.fixture.timeline_digest, timeline.digest());
        assert_eq!(report.fixture.measured_duration_s, 6.0);
        assert_eq!(report.fixture.extrapolation_factor, 600.0);
        assert!(report.baseline.as_ref().is_some_and(|b| b.cpu_s >= 0.0 && b.peak_pss_mib > 0.0));

        for name in ["a11y", "ssim", "video"] {
            let m = measured(&report, name);
            assert_eq!(m.errors, 0, "{name}: {:?}", m.first_error);
            assert!(m.bytes > 0, "{name} stored nothing");
            assert!(
                m.pipeline_cpu_s > 0.0 && m.peak_pss_mib > 0.0,
                "{name} measured no cost"
            );
            let replay = m.replay.as_ref().expect("replay summary");
            assert_eq!(
                replay.applied, replay.events,
                "{name}: the app missed events"
            );
            assert_eq!(replay.events, timeline.events.len());
        }
        let a11y = measured(&report, "a11y");
        assert!(a11y.keyframes.unwrap() >= 1 && a11y.latency_ms.contains_key("tree"));
        let ssim = measured(&report, "ssim");
        assert!(
            ssim.keyframes.unwrap() >= 1,
            "the first frame is a keyframe"
        );
        assert!(
            ssim.latency_ms.contains_key("screenshot")
                && ssim.latency_ms.contains_key("vision-compare")
        );
        assert!(!ssim.threshold_sweep.is_empty());
        // 12 SSIM requests through a daemon restarted every 3: the recycler ran.
        assert!(
            ssim.serve_restarts >= 2,
            "serve restarts: {}",
            ssim.serve_restarts
        );
        assert_eq!(
            measured(&report, "video").gpu,
            GpuUse::NotUsed,
            "libx264 runs on the CPU"
        );
        // The hardware pipeline either used the GPU or says why it could not.
        match &report.pipelines.iter().find(|p| p.name == "video-hw").unwrap().outcome {
            Outcome::Measured(m) => assert!(matches!(m.gpu, GpuUse::Used { .. }), "{:?}", m.gpu),
            Outcome::Unavailable { reason } => {
                assert!(!reason.starts_with("the run failed"), "{reason}")
            }
            other => panic!("video-hw: {other:?}"),
        }

        assert_eq!(report.transport.len(), 8, "four verbs over two transports");
        assert!(report.transport.iter().all(|t| t.calls == 2 && t.wall_ms.is_some()));
        // The daemon's memory growth is measured over serve, and only there.
        assert!(
            report
                .transport
                .iter()
                .all(|t| (t.transport == "serve") == t.serve_rss_growth_mib_per_call.is_some())
        );

        assert!(md.contains("## Cost per hour"));
        assert!(md.contains("- macos: pending measurement"));
        assert!(md.contains("- windows: pending measurement"));

        // Scratch is removed, and the operator's (sentinel) home was not used.
        let leftovers: Vec<_> = std::fs::read_dir(&out_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("work-"))
            .collect();
        assert!(leftovers.is_empty(), "work directory left behind");
        assert_eq!(
            std::fs::read_dir(&sentinel_home).unwrap().count(),
            0,
            "the real HOME was written"
        );
    }
}

#[cfg(not(target_os = "linux"))]
#[test]
fn bench_screen_capture_reports_pending_on_unmeasured_platforms() {
    use ah_screen_capture_bench::report::{Outcome, Report};

    let dir = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_ah-screen-capture-bench"))
        .args(["--duration", "2s", "--out-dir"])
        .arg(dir.path())
        .output()
        .expect("run the benchmark");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = stdout.lines().next().expect("report path");
    let report: Report = serde_json::from_slice(&std::fs::read(json).unwrap()).unwrap();
    assert_eq!(report.pipelines.len(), 4);
    assert!(
        report
            .pipelines
            .iter()
            .all(|p| matches!(p.outcome, Outcome::PendingPlatform { .. }))
    );
    assert!(
        report.baseline.is_none() && report.transport.is_empty(),
        "no numbers on a pending platform"
    );
}
