// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS15: the capture building blocks end to end, in a private headless
//! desktop.
//!
//! Spec: `specs/Screen-Activity-Archive.md` § "Capture building blocks as
//! implemented (SDS15)"; milestone SDS15 of
//! `milestones/2026-10-16-Sensitive-Data-Sources.milestones.org`.
//!
//! # What is real (mock justification)
//!
//! Everything. Each test starts a real GuiAssert `headless` session (its own
//! Xvfb, D-Bus and AT-SPI bus, `linux-xvfb`), launches real GTK 4 fixture
//! windows into it (`ah_private_desktop::scene`), types through GuiAssert's real
//! input, and captures through the production [`GuiAssertSource`]: real
//! AT-SPI trees, real X11 captures, real Tesseract OCR. The fixtures stand in
//! for real applications in one way only: the private browser window is a
//! GTK window that marks itself private the way Chromium does (" (Incognito)"
//! after the title) and names its address bar the way Chromium does
//! ("Address and search bar"), because a real browser cannot be run
//! hermetically here. The negative controls use the
//! `negative-control`-only policy that excludes nothing, over the same scene.
//!
//! # Isolation
//!
//! No test touches the operator's display, session bus, accessibility bus or
//! runtime directory. Each test re-runs itself (`--exact`) as a child with a
//! fake operator desktop (`ah_private_desktop::fake_desktop`: listening
//! sockets the test owns as the session and accessibility bus, a fake
//! `DISPLAY` and `WAYLAND_DISPLAY`, sentinel `HOME` and `XDG_RUNTIME_DIR`);
//! the child re-executes itself without them
//! (`ah_private_desktop::isolation`), and runs the scene. While it runs, the
//! parent reads the environment of every process under it, and afterwards
//! requires that none carried the fake desktop, nothing connected to the fake
//! buses, and nothing was written to the sentinel directories, exactly as the
//! SDS14 smoke test does.
//!
//! When `guiassert`, `Xvfb`, `tesseract` or a python3 with GTK 4 is missing,
//! a test records a skip through `ci-skip-tracker`, unless
//! `AH_REQUIRE_GUIASSERT_FIXTURE=1` (set by `just test-guiassert-binding`), in
//! which case it fails. Every scenario value is invented.

#![cfg(target_os = "linux")]
// Test-harness output (a skip notice) goes to the console by design
// (specs/Logging-Guidelines.md, test exceptions).
#![allow(clippy::disallowed_methods)]

use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_desktop_guiassert::GuiAssert;
use ah_desktop_guiassert::contract::Window;
use ah_private_desktop::harness;
use ah_private_desktop::scene::{self, SceneWindow};
use ah_screen_activity::exclusions::{ExclusionPolicy, ExclusionReason, PauseGate};
use ah_screen_activity::guiassert_source::GuiAssertSource;
use ah_screen_activity::snapshot::{
    DisplayCapture, RedactedFrame, Snapshot, SnapshotOptions, SnapshotSource, TextSource,
    capture_display, capture_focused,
};
use ah_screen_activity::staging::MemoryStaging;
use ah_screen_activity::{ChangeVerdict, DEFAULT_CHANGE_THRESHOLD, RedactedChangeDetector};

/// Set in the isolated re-execution.
const ISOLATED: &str = "AH_SDS15_TEST_ISOLATED";

/// The password typed into the secure field (letters only, so OCR of the
/// negative control reads it reliably).
const PASSWORD: &str = "PLUMRIVERQX";
/// Flat colours the pixel searches look for.
const SECURE_COLOUR: (&str, [u8; 3]) = ("#ffd0ff", [0xff, 0xd0, 0xff]);
const PRIVATE_COLOUR: (&str, [u8; 3]) = ("#80e0e0", [0x80, 0xe0, 0xe0]);
const VAULT_COLOUR: (&str, [u8; 3]) = ("#ffb060", [0xff, 0xb0, 0x60]);
const NOTES_COLOUR: (&str, [u8; 3]) = ("#fff0a0", [0xff, 0xf0, 0xa0]);
const LOGIN_COLOUR: (&str, [u8; 3]) = ("#e0e0ff", [0xe0, 0xe0, 0xff]);
const CANVAS_COLOUR: (&str, [u8; 3]) = ("#ffffff", [0xff, 0xff, 0xff]);

const VAULT_APP: &str = "org.example.SecretVault";
const PRIVATE_URL: &str = "https://private.example.test/inbox";

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// Run `scene` in an isolated re-execution of this test, with the isolation
/// checked from outside (`ah_private_desktop::harness`; see the module
/// documentation).
fn in_private_desktop(test: &str, scene: fn(&mut Scene)) {
    harness::in_private_desktop(test, ISOLATED, scene::missing_prerequisite, |work| {
        let mut live = Scene {
            inner: scene::Scene::start(work),
            staging: Arc::new(MemoryStaging::create().expect("memory-backed staging")),
        };
        scene(&mut live);
    });
}

/// One fixture window (its secure field, if any, painted [`SECURE_COLOUR`]).
struct Fixture<'a> {
    kind: &'a str,
    app_id: &'a str,
    title: &'a str,
    marker: &'a str,
    colour: &'a str,
    extra: Vec<String>,
}

/// The shared fixture scene, and the staging every source of the test uses.
struct Scene {
    inner: scene::Scene,
    staging: Arc<MemoryStaging>,
}

impl Scene {
    /// The production source over this session.
    fn source(&self) -> GuiAssertSource {
        GuiAssertSource::new(
            self.inner.config(),
            Some(self.inner.session_name().to_string()),
            Some(Arc::clone(&self.staging)),
        )
    }

    fn ga(&self) -> GuiAssert {
        self.inner.ga()
    }

    fn launch(&mut self, f: Fixture<'_>) -> (Window, i64) {
        let mut extra = vec!["--secure-colour".to_string(), SECURE_COLOUR.0.to_string()];
        extra.extend(f.extra);
        self.inner.launch(SceneWindow {
            kind: f.kind,
            app_id: f.app_id,
            title: f.title,
            marker: f.marker,
            colour: f.colour,
            extra,
        })
    }

    fn focus(&self, window: &Window) {
        self.inner.focus(window);
    }
}

fn snapshot(source: &mut GuiAssertSource, policy: &ExclusionPolicy) -> Snapshot {
    capture_focused(
        source,
        policy,
        &PauseGate::new(),
        &SnapshotOptions::default(),
    )
    .expect("a snapshot")
}

/// The OCR text of a frame, read through the production source.
fn ocr_text(source: &mut GuiAssertSource, frame: &RedactedFrame) -> String {
    source.ocr(frame).map(|t| t.text).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// SAA-AREQ3: text first. An accessible window's text comes from its
/// accessibility tree and no OCR runs; a window that paints its text (no
/// usable accessible text) is read by OCR.
#[test]
fn test_snapshot_uses_accessibility_text_before_ocr() {
    in_private_desktop(
        "test_snapshot_uses_accessibility_text_before_ocr",
        |scene| {
            let (notes, _) = scene.launch(Fixture {
                kind: "notes",
                app_id: "org.example.Notes",
                title: "Fixture Notes",
                marker: "ACCESSIBLE LIGHTHOUSE",
                colour: NOTES_COLOUR.0,
                extra: Vec::new(),
            });
            let (canvas, _) = scene.launch(Fixture {
                kind: "canvas",
                app_id: "org.example.Canvas",
                title: "Fixture Canvas",
                marker: "CANVAS TULIP",
                colour: CANVAS_COLOUR.0,
                extra: Vec::new(),
            });
            let policy = ExclusionPolicy::always_on();

            scene.focus(&notes);
            let mut source = scene.source();
            let Snapshot::Captured(snap) = snapshot(&mut source, &policy) else {
                panic!("the notes window was not captured");
            };
            assert_eq!(snap.window_id, notes.id);
            assert_eq!(snap.text_source, TextSource::Accessibility);
            assert!(snap.text.contains("ACCESSIBLE LIGHTHOUSE"), "{}", snap.text);
            assert!(snap.nodes.iter().any(|n| n.role == "label" && n.bounds.is_some()));
            assert_eq!(snap.title.as_deref(), Some("Fixture Notes"));
            assert!(snap.image.is_some(), "pixels were captured");
            assert_eq!(source.ocr_calls(), 0, "OCR ran for an accessible window");

            scene.focus(&canvas);
            let mut source = scene.source();
            let Snapshot::Captured(snap) = snapshot(&mut source, &policy) else {
                panic!("the canvas window was not captured");
            };
            assert_eq!(snap.window_id, canvas.id);
            assert_eq!(snap.text_source, TextSource::Ocr, "{snap:?}");
            assert_eq!(source.ocr_calls(), 1);
            assert!(snap.text.contains("TULIP"), "OCR read {:?}", snap.text);
            let word =
                snap.ocr_words.iter().find(|w| w.text.contains("TULIP")).expect("a word box");
            // Boxes are desktop coordinates, inside the window.
            let [x, y, ..] = word.bounds;
            let [wx, wy, ww, wh] = canvas.bounds;
            assert!(
                x >= wx as f64 && y >= wy as f64 && x < (wx + ww) as f64 && y < (wy + wh) as f64,
                "{:?} outside {:?}",
                word.bounds,
                canvas.bounds
            );
        },
    );
}

/// The pass of the exclusion test: focus each window in turn and snapshot
/// it, then capture the redacted display. Returns every snapshot's JSON, the
/// OCR of every image, and the images.
fn capture_pass(
    scene: &Scene,
    windows: &[&Window],
    policy: &ExclusionPolicy,
) -> (String, Vec<RedactedFrame>, Vec<Snapshot>) {
    let mut corpus = String::new();
    let mut images = Vec::new();
    let mut snapshots = Vec::new();
    for window in windows {
        scene.focus(window);
        let mut source = scene.source();
        let snap = snapshot(&mut source, policy);
        corpus.push_str(&serde_json::to_string(&snap).unwrap());
        corpus.push('\n');
        if let Snapshot::Captured(s) = &snap {
            if let Some(image) = &s.image {
                corpus.push_str(&ocr_text(&mut source, image));
                corpus.push('\n');
                images.push(image.clone());
            }
        }
        snapshots.push(snap);
    }
    let mut source = scene.source();
    match capture_display(
        &mut source,
        policy,
        &PauseGate::new(),
        &SnapshotOptions::default(),
    )
    .expect("a display capture")
    {
        DisplayCapture::Captured { frame, .. } => {
            corpus.push_str(&ocr_text(&mut source, &frame));
            images.push(frame);
        }
        DisplayCapture::Excluded { reason } => panic!("display excluded: {reason:?}"),
    }
    (corpus.to_uppercase(), images, snapshots)
}

fn colour_count(images: &[RedactedFrame], rgb: [u8; 3]) -> usize {
    images.iter().map(|i| i.frame().count_colour(rgb)).sum()
}

/// SAA-AREQ5: a capture of a scene with a password typed into a secure
/// field, a private browser window and a deny-listed app contains none of
/// them, as text or pixels; the same scene with exclusions disabled contains
/// all three (the negative control).
#[test]
fn test_exclusions_remove_password_and_private_window() {
    in_private_desktop(
        "test_exclusions_remove_password_and_private_window",
        |scene| {
            let (login, _) = scene.launch(Fixture {
                kind: "login",
                app_id: "org.example.Login",
                title: "Fixture Login",
                marker: "SIGN IN TO MARIGOLD",
                colour: LOGIN_COLOUR.0,
                extra: vec!["--reveal".into()],
            });
            // The password goes into the focused secure field.
            scene.focus(&login);
            scene.ga().type_text(PASSWORD, None).expect("type the password");
            let (private, _) = scene.launch(Fixture {
                kind: "browser",
                app_id: "org.example.FixtureBrowser",
                title: "Example Inbox - Fixture Browser (Incognito)",
                marker: "PRIVATE PEONY",
                colour: PRIVATE_COLOUR.0,
                extra: vec!["--url".into(), PRIVATE_URL.into()],
            });
            let (vault, _) = scene.launch(Fixture {
                kind: "notes",
                app_id: VAULT_APP,
                title: "Fixture Vault",
                marker: "VAULT ORCHID",
                colour: VAULT_COLOUR.0,
                extra: Vec::new(),
            });
            let (notes, _) = scene.launch(Fixture {
                kind: "notes",
                app_id: "org.example.Notes",
                title: "Fixture Notes",
                marker: "ALLOWED LIGHTHOUSE",
                colour: NOTES_COLOUR.0,
                extra: Vec::new(),
            });
            let order = [&login, &private, &vault, &notes];
            let secrets = [PASSWORD, "PEONY", "PRIVATE.EXAMPLE.TEST", "ORCHID"];

            // With the exclusions.
            let policy = ExclusionPolicy::new(false, &[VAULT_APP.to_string()], &[]).unwrap();
            let (corpus, images, snapshots) = capture_pass(scene, &order, &policy);
            for secret in secrets {
                assert!(
                    !corpus.contains(secret),
                    "{secret} leaked as text:\n{corpus}"
                );
            }
            for (name, rgb) in [
                ("secure field", SECURE_COLOUR.1),
                ("private window", PRIVATE_COLOUR.1),
                ("deny-listed app", VAULT_COLOUR.1),
            ] {
                assert_eq!(colour_count(&images, rgb), 0, "{name} pixels leaked");
            }
            // What was excluded, and why; and what was not (anti-vacuity).
            match &snapshots[0] {
                Snapshot::Captured(s) => {
                    assert_eq!(s.redactions.secure_fields, 1, "{s:?}");
                    assert!(s.text.contains("MARIGOLD"));
                    assert!(s.image.is_some());
                }
                other => panic!("login: {other:?}"),
            }
            assert!(
                matches!(
                    snapshots[1],
                    Snapshot::Excluded {
                        reason: ExclusionReason::PrivateWindow
                    }
                ),
                "{:?}",
                snapshots[1]
            );
            assert!(
                matches!(
                    snapshots[2],
                    Snapshot::Excluded {
                        reason: ExclusionReason::DeniedApp
                    }
                ),
                "{:?}",
                snapshots[2]
            );
            assert!(
                matches!(snapshots[3], Snapshot::Captured(_)),
                "{:?}",
                snapshots[3]
            );
            assert!(
                corpus.contains("LIGHTHOUSE") && corpus.contains("MARIGOLD"),
                "{corpus}"
            );
            assert!(
                colour_count(&images, NOTES_COLOUR.1) > 0,
                "the allowed window's pixels"
            );
            assert!(
                colour_count(&images, LOGIN_COLOUR.1) > 0,
                "the login window's own pixels"
            );

            // Negative control: the same scene, nothing excluded.
            let control = ExclusionPolicy::disabled_for_negative_control();
            let (corpus, images, _) = capture_pass(scene, &order, &control);
            for secret in secrets {
                assert!(
                    corpus.contains(secret),
                    "the control lacks {secret}:\n{corpus}"
                );
            }
            for (name, rgb) in [
                ("secure field", SECURE_COLOUR.1),
                ("private window", PRIVATE_COLOUR.1),
                ("deny-listed app", VAULT_COLOUR.1),
            ] {
                assert!(
                    colour_count(&images, rgb) > 0,
                    "the control has no {name} pixels"
                );
            }
        },
    );
}

/// Edge case: an application that stops answering accessibility calls (an
/// AT-SPI timeout) is an unknown state: excluded, with no pixel taken. Once
/// it answers again it is captured.
#[test]
fn test_atspi_timeout_fails_closed() {
    in_private_desktop("test_atspi_timeout_fails_closed", |scene| {
        let (notes, pid) = scene.launch(Fixture {
            kind: "notes",
            app_id: "org.example.Notes",
            title: "Fixture Notes",
            marker: "FROZEN LIGHTHOUSE",
            colour: NOTES_COLOUR.0,
            extra: vec!["--freeze-s".into(), "6".into()],
        });
        scene.focus(&notes);
        let status = Command::new("kill").args(["-USR1", &pid.to_string()]).status().unwrap();
        assert!(status.success());
        std::thread::sleep(Duration::from_millis(300));
        let mut source = scene.source().with_tree_timeout_ms(1_500);
        let outcome = snapshot(&mut source, &ExclusionPolicy::always_on());
        assert!(
            matches!(
                outcome,
                Snapshot::Excluded {
                    reason: ExclusionReason::UnknownState
                }
            ),
            "{outcome:?}"
        );
        assert_eq!(
            source.capture_calls(),
            0,
            "no pixels of a window in an unknown state"
        );
        // Anti-vacuity: the same window, answering again, is captured.
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let mut source = scene.source();
            if let Snapshot::Captured(s) = snapshot(&mut source, &ExclusionPolicy::always_on()) {
                assert!(s.text.contains("FROZEN LIGHTHOUSE"));
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the window never became capturable again"
            );
            std::thread::sleep(Duration::from_millis(500));
        }
    });
}

/// Deliverable 2 over a live, redacted display: SSIM change detection
/// ([`RedactedChangeDetector`]) and pixel-only window detection
/// (`detect_windows_redacted`) see the display with the private window
/// already blanked.
#[test]
fn test_change_and_window_detection_see_only_redacted_frames() {
    in_private_desktop(
        "test_change_and_window_detection_see_only_redacted_frames",
        |scene| {
            let (_notes, _) = scene.launch(Fixture {
                kind: "notes",
                app_id: "org.example.Notes",
                title: "Fixture Notes",
                marker: "ALLOWED LIGHTHOUSE",
                colour: NOTES_COLOUR.0,
                extra: Vec::new(),
            });
            let (_private, private_pid) = scene.launch(Fixture {
                kind: "browser",
                app_id: "org.example.FixtureBrowser",
                title: "Example Inbox - Fixture Browser (Incognito)",
                marker: "PRIVATE PEONY",
                colour: PRIVATE_COLOUR.0,
                extra: vec!["--url".into(), PRIVATE_URL.into()],
            });
            let policy = ExclusionPolicy::always_on();
            let mut source = scene.source();
            let mut grab = || match capture_display(
                &mut source,
                &policy,
                &PauseGate::new(),
                &SnapshotOptions::default(),
            )
            .unwrap()
            {
                DisplayCapture::Captured {
                    frame,
                    excluded_windows,
                    ..
                } => (frame, excluded_windows),
                DisplayCapture::Excluded { reason } => panic!("{reason:?}"),
            };
            let (first, excluded) = grab();
            assert_eq!(excluded, 1, "the private window is blanked whole");
            assert_eq!(first.frame().count_colour(PRIVATE_COLOUR.1), 0);
            assert!(first.frame().count_colour(NOTES_COLOUR.1) > 0);

            let source = scene.source();
            let mut detector = RedactedChangeDetector::new(
                source.binding().clone(),
                DEFAULT_CHANGE_THRESHOLD,
                Arc::clone(&scene.staging),
            )
            .unwrap();
            assert_eq!(detector.observe(&first).unwrap(), ChangeVerdict::First);
            let (same, _) = grab();
            assert!(
                !detector.observe(&same).unwrap().is_new_state(),
                "an unchanged screen is not a new state"
            );
            // Closing the private window uncovers what was behind its blanked
            // rectangle: a new state. (Raising a window over it would not be:
            // an excluded window is blanked whole, over-redacting what covers
            // it.)
            scene.ga().app_quit(private_pid, true).expect("quit the private window");
            let deadline = Instant::now() + Duration::from_secs(10);
            let changed = loop {
                let (frame, excluded) = grab();
                if excluded == 0 {
                    break frame;
                }
                assert!(Instant::now() < deadline, "the private window never closed");
                std::thread::sleep(Duration::from_millis(200));
            };
            assert!(
                detector.observe(&changed).unwrap().is_new_state(),
                "an uncovered area is a new state"
            );
            // Window detection on the frame with the private window in it.
            let windows = ah_screen_activity::detect_windows_redacted(
                source.binding(),
                &first,
                &scene.staging,
                true,
            )
            .expect("window detection");
            assert!(!windows.is_empty(), "windows found from pixels");
            let text: String = windows
                .iter()
                .filter_map(|w| w.text.clone())
                .collect::<Vec<_>>()
                .join(" ")
                .to_uppercase();
            assert!(
                !text.contains("PEONY"),
                "the private window's text reached window detection: {text}"
            );
        },
    );
}
