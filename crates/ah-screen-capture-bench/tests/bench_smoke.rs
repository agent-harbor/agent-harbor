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
//! The run is also an isolation check. The test hands the benchmark a fake
//! operator desktop: `DISPLAY` and `WAYLAND_DISPLAY` naming no server, a
//! `DBUS_SESSION_BUS_ADDRESS` and an `XDG_RUNTIME_DIR/bus` that are real
//! listening sockets the test owns, and a sentinel `HOME`. While the run
//! lasts it reads the environment of every process the benchmark starts
//! (`/proc/<pid>/environ`) and requires that none of them carries any of
//! those values; afterwards it requires that nothing connected to either
//! fake bus and that the sentinel home is still empty. A benchmark that
//! passed the operator's desktop on to its workers, GuiAssert or ffmpeg
//! fails the first check even where the program would never use it.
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
    use std::collections::BTreeSet;
    use std::io::Read as _;
    use std::os::unix::net::UnixListener;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::Duration;

    use ah_screen_capture_bench::fixture::{ActivityScript, expand};
    use ah_screen_capture_bench::measure::{descendants, parse_stat};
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

    /// The operator desktop the test pretends to have.
    struct FakeDesktop {
        home: PathBuf,
        runtime: PathBuf,
        /// `DBUS_SESSION_BUS_ADDRESS`'s socket and `$XDG_RUNTIME_DIR/bus`.
        buses: Vec<(PathBuf, UnixListener)>,
    }

    impl FakeDesktop {
        const DISPLAY: &str = ":4242";
        const WAYLAND_DISPLAY: &str = "ah-scb-smoke-wayland";
        const BENCH_ISOLATED: &str = "AH_SCREEN_CAPTURE_BENCH_ISOLATED=1";

        fn new(dir: &Path) -> Self {
            let home = dir.join("sentinel-home");
            let runtime = dir.join("sentinel-runtime");
            std::fs::create_dir(&home).unwrap();
            std::fs::create_dir(&runtime).unwrap();
            let buses = [dir.join("sentinel-bus"), runtime.join("bus")]
                .into_iter()
                .map(|path| {
                    let listener = UnixListener::bind(&path).expect("bind a fake bus");
                    listener.set_nonblocking(true).unwrap();
                    (path, listener)
                })
                .collect();
            Self {
                home,
                runtime,
                buses,
            }
        }

        fn apply(&self, command: &mut Command) {
            command
                .env("DISPLAY", Self::DISPLAY)
                .env("WAYLAND_DISPLAY", Self::WAYLAND_DISPLAY)
                .env(
                    "DBUS_SESSION_BUS_ADDRESS",
                    format!("unix:path={}", self.buses[0].0.display()),
                )
                .env("XDG_RUNTIME_DIR", &self.runtime)
                .env("HOME", &self.home)
                .env_remove("AH_SCREEN_CAPTURE_BENCH_ISOLATED");
        }

        /// The fake-desktop variables in one `environ` block.
        fn leaks(&self, environ: &[u8]) -> Vec<String> {
            let bus = self.buses[0].0.display().to_string();
            let runtime = self.runtime.display().to_string();
            let home = self.home.display().to_string();
            environ
                .split(|b| *b == 0)
                .filter_map(|var| std::str::from_utf8(var).ok())
                .filter(|var| {
                    *var == format!("DISPLAY={}", Self::DISPLAY)
                        || *var == format!("WAYLAND_DISPLAY={}", Self::WAYLAND_DISPLAY)
                        || var.contains(&bus)
                        || var.contains(&runtime)
                        || var.contains(&home)
                })
                .map(str::to_string)
                .collect()
        }

        /// Every process under `root` whose environment carries the fake
        /// desktop, as `pid comm: VAR=value`. The root itself is skipped
        /// until it has re-executed into its isolated environment, since
        /// it starts with the test's environment by construction.
        fn scan(&self, root: i32) -> BTreeSet<String> {
            let parents: Vec<(i32, i32)> = std::fs::read_dir("/proc")
                .into_iter()
                .flatten()
                .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<i32>().ok())
                .filter_map(|pid| {
                    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
                    Some((pid, parse_stat(&stat)?.0))
                })
                .collect();
            let mut found = BTreeSet::new();
            for pid in descendants(&[root], &parents) {
                let Ok(environ) = std::fs::read(format!("/proc/{pid}/environ")) else {
                    continue;
                };
                let isolated =
                    environ.split(|b| *b == 0).any(|v| v == Self::BENCH_ISOLATED.as_bytes());
                if pid == root && !isolated {
                    continue;
                }
                let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
                for leak in self.leaks(&environ) {
                    found.insert(format!("{pid} {}: {leak}", comm.trim()));
                }
            }
            found
        }

        /// The fake buses that something connected to.
        fn connected_buses(&self) -> Vec<PathBuf> {
            self.buses
                .iter()
                .filter(|(_, l)| l.accept().is_ok())
                .map(|(p, _)| p.clone())
                .collect()
        }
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
        let desktop = FakeDesktop::new(dir.path());
        let log = TestLog(std::env::temp_dir().join(format!("ah-test-{test}.log")));

        let mut command = Command::new(env!("CARGO_BIN_EXE_ah-screen-capture-bench"));
        command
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
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(std::fs::File::create(&log.0).expect("create the test log"));
        // A fake operator desktop and home: the benchmark must not pass them on.
        desktop.apply(&mut command);
        let mut child = command.spawn().expect("run the benchmark");
        let root = child.id() as i32;
        let mut leaks = BTreeSet::new();
        let status = loop {
            leaks.extend(desktop.scan(root));
            if let Some(status) = child.try_wait().expect("wait for the benchmark") {
                break status;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let mut stdout = String::new();
        child.stdout.take().unwrap().read_to_string(&mut stdout).unwrap();
        assert!(status.success(), "benchmark failed ({status})");
        assert!(
            leaks.is_empty(),
            "processes the benchmark started carry the operator's desktop: {leaks:#?}"
        );
        assert!(
            desktop.connected_buses().is_empty(),
            "something connected to the operator's session bus"
        );

        // stdout names the two report files.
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
            std::fs::read_dir(&desktop.home).unwrap().count(),
            0,
            "the real HOME was written"
        );
        assert_eq!(
            std::fs::read_dir(&desktop.runtime).unwrap().count(),
            1,
            "the real XDG_RUNTIME_DIR was written (only the fake bus belongs there)"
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
