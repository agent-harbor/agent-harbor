// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GA4: the Screen Activity Archive's change detection and pixel window
//! detection, through the GuiAssert binding, against the **real, Nix-pinned
//! `guiassert-fixture` binary**.
//!
//! Spec: `specs/Screen-Activity-Archive.md` § "Layer 1: capture building
//! blocks"; milestone GA4 of
//! `milestones/2026-10-20-GuiAssert-Desktop-Substrate.milestones.org`.
//!
//! # What is real, and what stands in (mock justification)
//!
//! Nothing on the Agent Harbor side is faked, and every pixel computation is
//! GuiAssert's own (`vision-compare`, `vision-segment`, `vision-windows`, run
//! by the real CLI and `serve` daemon). The one stand-in is GuiAssert's
//! **own sanctioned fixture backend** (GuiAssert spec §9.2), which renders the
//! frames these tests capture: a deterministic desktop whose state composes
//! across processes (clicking the fixture form's Submit button draws a status
//! label on every later frame). It sits below GuiAssert's backend interface,
//! not in front of the contract under test, and needs no display.
//!
//! When `guiassert-fixture` is absent each test records a skip through
//! `ci-skip-tracker`, unless `AH_REQUIRE_GUIASSERT_FIXTURE=1` (set by
//! `just test-guiassert-binding`), in which case absence FAILS.
//!
//! Each test writes its step log to `$TMPDIR/ah-test-<test>.log`; on failure
//! the path and size are printed. Every scenario value is invented.

#![cfg(unix)]
// Test-harness output (a skip notice, the failing test's log path) goes to the
// console by design (specs/Logging-Guidelines.md, test exceptions).
#![allow(clippy::disallowed_methods)]

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use ah_desktop_guiassert::contract::ImageRef;
use ah_desktop_guiassert::requests::{CaptureTarget, ClickRequest, PointerButton, SegmentInput};
use ah_desktop_guiassert::{GuiAssert, GuiAssertConfig, TransportKind};
use ah_screen_activity::{
    ChangeDetector, ChangeVerdict, DEFAULT_CHANGE_THRESHOLD, ScreenActivityError, detect_windows,
    segment_states,
};

/// The built-in fixture-form scenario's Submit button (GuiAssert spec §9.2).
const SUBMIT_BUTTON: &str = "/app[4242]/window[0]/button[0]";

fn require_fixture(test: &str) -> Option<PathBuf> {
    let found = std::env::var_os("AH_GUIASSERT_FIXTURE_BIN")
        .map(PathBuf::from)
        .or_else(|| which::which("guiassert-fixture").ok())
        .and_then(|p| fs::canonicalize(p).ok())
        .filter(|p| p.is_file());
    if found.is_some() {
        return found;
    }
    let reason = "GuiAssert `guiassert-fixture` not found (enter the Nix dev shell, \
                  or set AH_GUIASSERT_FIXTURE_BIN)";
    if std::env::var("AH_REQUIRE_GUIASSERT_FIXTURE").as_deref() == Ok("1") {
        panic!("AH_REQUIRE_GUIASSERT_FIXTURE=1 but {reason}");
    }
    ci_skip_tracker::record_skipped_test(test, reason);
    eprintln!("SKIP {test}: {reason}");
    None
}

/// Per-test step log (AGENTS.md: a unique log file per test, its path and
/// size printed on failure).
struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ah-test-{test}.log"));
        let file = fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn step(&mut self, what: &str, outcome: &dyn std::fmt::Debug) {
        let _ = writeln!(self.file, "{what}: {outcome:#?}");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// A private 0700 scratch directory (GuiAssert keeps its state records 0600
/// in 0700 directories and refuses looser socket directories).
fn scratch() -> tempfile::TempDir {
    let dir = tempfile::Builder::new()
        .prefix("ah-screen-activity-")
        .tempdir()
        .expect("tempdir");
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    dir
}

fn binding(
    fixture: &Path,
    transport: TransportKind,
    state: &Path,
    env: &[(&str, &str)],
) -> GuiAssert {
    let mut config = GuiAssertConfig::new(fixture, transport);
    config.state_dir = Some(state.to_path_buf());
    config.timeout_ms = Some(20_000);
    config = config.with_child_env("GUIASSERT_BACKEND", "fixture");
    for (key, value) in env {
        config = config.with_child_env(*key, *value);
    }
    GuiAssert::new(config)
}

fn capture(ga: &GuiAssert, path: &Path, target: &CaptureTarget) -> ImageRef {
    ga.screenshot(path.to_str().unwrap(), target).expect("screenshot")
}

fn press_submit(ga: &GuiAssert) {
    let [x, y, w, h] = ga.element(SUBMIT_BUTTON).expect("element").bounds.expect("bounds");
    ga.click(&ClickRequest {
        at: [x + w / 2, y + h / 2],
        button: PointerButton::Left,
        count: 1,
        modifiers: Vec::new(),
    })
    .expect("click Submit");
}

/// Live change detection: the first frame and a resized frame are new
/// states; an identical frame is not; the Submit click's status label is,
/// at the default threshold; frames are compared with the last keyframe.
#[test]
fn test_ah_screen_activity_change_detection_via_guiassert() {
    let test = "test_ah_screen_activity_change_detection_via_guiassert";
    let Some(fixture) = require_fixture(test) else {
        return;
    };
    let mut log = TestLog::new(test);
    for transport in [TransportKind::Cli, TransportKind::Serve] {
        let state = scratch();
        let ga = binding(&fixture, transport, state.path(), &[]);
        let full = CaptureTarget::PrimaryDisplay;
        let mut detector = ChangeDetector::new(ga.with_session("host"), DEFAULT_CHANGE_THRESHOLD)
            .expect("detector");

        let first = capture(&ga, &state.path().join("f0.png"), &full);
        assert_eq!(
            detector.observe(&first).expect("first"),
            ChangeVerdict::First
        );

        let same = capture(&ga, &state.path().join("f1.png"), &full);
        let verdict = detector.observe(&same).expect("same");
        log.step(&format!("{transport:?} same"), &verdict);
        assert_eq!(
            verdict,
            ChangeVerdict::Compared {
                score: 0.0,
                changed: false
            }
        );
        assert_eq!(
            detector.keyframe().map(|k| k.path.as_str()),
            Some(first.path.as_str()),
            "an unchanged frame does not replace the keyframe"
        );

        press_submit(&ga);
        let label = capture(&ga, &state.path().join("f2.png"), &full);
        let verdict = detector.observe(&label).expect("label");
        log.step(&format!("{transport:?} label"), &verdict);
        let ChangeVerdict::Compared { score, changed } = verdict else {
            panic!("compared, not {verdict:?}");
        };
        assert!(changed, "the status label is a new state: {score}");
        assert!(score > DEFAULT_CHANGE_THRESHOLD && score < 1.0, "{score}");
        assert_eq!(
            detector.keyframe().map(|k| k.path.as_str()),
            Some(label.path.as_str())
        );

        // The same change under a coarser policy is not a new state: the
        // decision is the threshold's, over GuiAssert's score.
        let mut coarse = ChangeDetector::new(ga.clone(), 0.5).expect("coarse");
        coarse.observe(&first).expect("first");
        let verdict = coarse.observe(&label).expect("coarse label");
        assert!(!verdict.is_new_state(), "{verdict:?}");

        let region = capture(
            &ga,
            &state.path().join("f3.png"),
            &CaptureTarget::Region([0, 0, 400, 300]),
        );
        assert_eq!(
            detector.observe(&region).expect("resized"),
            ChangeVerdict::Resized
        );

        // A frame GuiAssert cannot read is its error, and the keyframe stays.
        let mut gone = region.clone();
        gone.path = state.path().join("never-written.png").to_str().unwrap().to_string();
        let err = detector.observe(&gone).expect_err("missing frame");
        assert!(matches!(err, ScreenActivityError::Vision(_)), "{err:?}");
        assert_eq!(
            detector.keyframe().map(|k| k.path.as_str()),
            Some(region.path.as_str())
        );
        ga.shutdown(true).expect("shutdown");
    }
    assert!(matches!(
        ChangeDetector::new(
            binding(&fixture, TransportKind::Cli, Path::new("/nonexistent"), &[]),
            1.5
        ),
        Err(ScreenActivityError::InvalidThreshold(_))
    ));
}

/// A recording's states under the same threshold as live detection: a
/// two-state frame sequence is two states at the default threshold.
#[test]
fn test_ah_screen_activity_segments_recordings_via_guiassert() {
    let test = "test_ah_screen_activity_segments_recordings_via_guiassert";
    let Some(fixture) = require_fixture(test) else {
        return;
    };
    let mut log = TestLog::new(test);
    let state = scratch();
    let ga = binding(&fixture, TransportKind::Cli, state.path(), &[]);
    let frames = state.path().join("frames");
    fs::create_dir(&frames).expect("frames dir");
    let full = CaptureTarget::PrimaryDisplay;
    for name in ["000.png", "001.png"] {
        capture(&ga, &frames.join(name), &full);
    }
    press_submit(&ga);
    for name in ["002.png", "003.png", "004.png"] {
        capture(&ga, &frames.join(name), &full);
    }
    let input = SegmentInput::Frames(frames.to_str().unwrap().to_string());
    let states =
        segment_states(&ga, input.clone(), Some(2.0), DEFAULT_CHANGE_THRESHOLD).expect("segment");
    log.step("states", &states);
    assert_eq!(states.params.threshold, DEFAULT_CHANGE_THRESHOLD);
    let starts: Vec<f64> = states.segments.iter().map(|s| s.t_start).collect();
    assert_eq!(
        starts,
        [0.0, 1.0],
        "the second state begins at frame 2, at 2 fps"
    );
    assert!(matches!(
        segment_states(&ga, input, None, -0.5),
        Err(ScreenActivityError::InvalidThreshold(_))
    ));
}

/// An invented scenario with two separate windows on a plain background.
const TWO_WINDOW_SCENARIO: &str = r#"{
  "schema": "guiassert/fixture-scenario/1",
  "name": "ah-archive-two-windows",
  "launchWindow": false,
  "displays": [
    {"id": "desk-1", "name": "Invented Desk", "bounds": [0, 0, 800, 600],
     "scale": 1.0, "primary": true, "virtual": false}
  ],
  "apps": [
    {"pid": 7101, "name": "Invented Atlas", "bundleId": null, "appId": null,
     "frontmost": true, "hidden": false, "accessible": true},
    {"pid": 7102, "name": "Invented Almanac", "bundleId": null, "appId": null,
     "frontmost": false, "hidden": false, "accessible": true}
  ],
  "windows": [
    {"id": "atlas-window", "pid": 7101, "app": "Invented Atlas", "appId": null,
     "title": "Atlas", "document": null, "bounds": [60, 80, 300, 220],
     "display": "desk-1", "layer": 0, "onScreen": true, "focused": true,
     "minimized": false},
    {"id": "almanac-window", "pid": 7102, "app": "Invented Almanac", "appId": null,
     "title": "Almanac", "document": null, "bounds": [420, 260, 320, 240],
     "display": "desk-1", "layer": 0, "onScreen": true, "focused": false,
     "minimized": false}
  ],
  "trees": [
    {"pid": 7101, "root": {"role": "application", "name": "Invented Atlas", "children": [
      {"role": "window", "name": "Atlas", "bounds": [60, 80, 300, 220], "states": ["visible"],
       "children": [{"role": "label", "name": "Harbors", "bounds": [80, 140, 120, 24],
                     "states": ["visible"]}]}]}},
    {"pid": 7102, "root": {"role": "application", "name": "Invented Almanac", "children": [
      {"role": "window", "name": "Almanac", "bounds": [420, 260, 320, 240], "states": ["visible"],
       "children": [{"role": "label", "name": "Tides", "bounds": [440, 320, 120, 24],
                     "states": ["visible"]}]}]}}
  ]
}"#;

/// Pixel-only window detection on a capture with a non-zero origin: the two
/// windows GuiAssert finds map back to their desktop bounds, with their
/// titles read by OCR.
#[test]
fn test_ah_screen_activity_window_detection_via_guiassert() {
    let test = "test_ah_screen_activity_window_detection_via_guiassert";
    let Some(fixture) = require_fixture(test) else {
        return;
    };
    let mut log = TestLog::new(test);
    let state = scratch();
    let scenario = state.path().join("two-windows.json");
    fs::write(&scenario, TWO_WINDOW_SCENARIO).expect("write scenario");
    let ga = binding(
        &fixture,
        TransportKind::Serve,
        state.path(),
        &[("GUIASSERT_FIXTURE_SCENARIO", scenario.to_str().unwrap())],
    );
    // A region capture: image pixel (0, 0) is desktop (20, 40).
    let frame = capture(
        &ga,
        &state.path().join("desk.png"),
        &CaptureTarget::Region([20, 40, 760, 520]),
    );
    assert_eq!(frame.origin, [20, 40]);
    let windows = detect_windows(&ga, &frame, true).expect("detect");
    log.step("windows", &windows);
    assert_eq!(windows.len(), 2, "{windows:?}");
    let near = |w: &[f64; 4], want: [f64; 4]| w.iter().zip(want).all(|(a, b)| (a - b).abs() <= 1.0);
    let atlas = windows.iter().find(|w| w.title.as_deref() == Some("Atlas")).expect("Atlas");
    let almanac = windows.iter().find(|w| w.title.as_deref() == Some("Almanac")).expect("Almanac");
    assert!(
        near(&atlas.desktop_bounds, [60.0, 80.0, 300.0, 220.0]),
        "{atlas:?}"
    );
    assert!(
        near(&almanac.desktop_bounds, [420.0, 260.0, 320.0, 240.0]),
        "{almanac:?}"
    );
    // Negative control: the image-pixel boxes are not desktop coordinates.
    assert!(
        !near(
            &atlas.image_bounds.map(|v| v as f64),
            [60.0, 80.0, 300.0, 220.0]
        ),
        "the capture's origin must be applied: {atlas:?}"
    );
    assert!(
        almanac.text.as_deref().is_some_and(|t| t.contains("Tides")),
        "{almanac:?}"
    );
    ga.shutdown(true).expect("shutdown");
}
