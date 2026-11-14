// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! APR-AREQ3 of `specs/Interactive-Login-Requests.md`: the live surface an
//! approval request carries "does not record the surface". Milestone AQ4 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`.
//!
//! A recording frame, in Agent Harbor, is what the screen-activity capture
//! building blocks release: a window snapshot (text and pixels) or a redacted
//! display frame. These tests drive both through the production exclusion
//! policy over a scripted desktop on which the approval surface's window is
//! open, and require that nothing of it leaves: no snapshot, no pixel of its
//! window in a display frame, no read of its pixels at all.
//!
//! # Mock justification
//!
//! The desktop is scripted ([`Desktop`] implements `SnapshotSource`) because
//! the real private-desktop harness records a skip when GuiAssert, Xvfb or
//! tesseract is missing, and a skip reads as a pass. The scripted source
//! stands in for the platform only, never for the code under test: the window
//! facts it reports are the ones the platform reports for a Chromium window
//! launched with `--class=ah-approval-surface-<id>` (the identity Agent Harbor
//! gives the window, `ah_screen_activity::exclusions::approval_surface_app_id`,
//! which `ah desktop login-session --approval-surface` passes to Chromium).
//! The card number is a public test number.
//!
//! @tag screen-activity
//! @spec specs/Interactive-Login-Requests.md

#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

use std::fmt::Write as _;

use ah_desktop_guiassert::contract::{Node, TreeData, Window};
use ah_screen_activity::exclusions::{
    ExclusionPolicy, ExclusionReason, PauseGate, approval_surface_app_id,
};
use ah_screen_activity::frame::{Placement, RgbaFrame};
use ah_screen_activity::snapshot::{
    CapturedFrame, DisplayCapture, OcrText, RedactedFrame, Snapshot, SnapshotOptions,
    SnapshotSource, SourceError, capture_display, capture_focused,
};

const CARD: &str = "4242424242424242";
const NOTES_COLOUR: [u8; 3] = [255, 240, 160];
const SURFACE_COLOUR: [u8; 3] = [255, 176, 96];
const REQUEST_ID: &str = "4711";

/// A per-test log, so a failure names a file instead of flooding the console.
struct Log {
    path: std::path::PathBuf,
    text: String,
}

impl Log {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-approval-surface-tests");
        std::fs::create_dir_all(&dir).expect("log directory");
        Self {
            path: dir.join(format!("{test}-{}.log", std::process::id())),
            text: String::new(),
        }
    }

    fn line(&mut self, line: impl AsRef<str>) {
        writeln!(self.text, "{}", line.as_ref()).unwrap();
        std::fs::write(&self.path, &self.text).expect("write log");
    }

    fn fail(&self, what: &str) -> String {
        format!(
            "{what} (log: {}, {} bytes)",
            self.path.display(),
            self.text.len()
        )
    }
}

fn window(
    id: &str,
    app: &str,
    app_id: Option<&str>,
    title: &str,
    bounds: [i64; 4],
    focused: bool,
) -> Window {
    Window {
        id: id.into(),
        pid: 100,
        app: app.into(),
        app_id: app_id.map(Into::into),
        title: Some(title.into()),
        document: None,
        bounds,
        display: Some("0".into()),
        layer: 0,
        on_screen: true,
        focused,
        minimized: false,
    }
}

fn node(path: &str, role: &str, text: Option<&str>, bounds: [i64; 4], children: Vec<Node>) -> Node {
    Node {
        path: path.into(),
        role: role.into(),
        native_role: role.into(),
        name: None,
        value: None,
        text: text.map(Into::into),
        description: None,
        bounds: Some(bounds),
        states: vec!["visible".into()],
        actions: Vec::new(),
        child_count: children.len() as i64,
        children,
    }
}

/// A window tree with one text field holding `text`.
fn tree(text: &str) -> TreeData {
    TreeData {
        root: node(
            "/app[1]/window[0]",
            "window",
            None,
            [0, 0, 100, 100],
            vec![node(
                "/app[1]/window[0]/text-field[0]",
                "text-field",
                Some(text),
                [10, 40, 60, 20],
                vec![],
            )],
        ),
        node_count: 2,
        truncated: false,
    }
}

fn solid(width: u32, height: u32, rgb: [u8; 3]) -> RgbaFrame {
    let mut frame = RgbaFrame::new(width, height);
    for pixel in frame.pixels.chunks_exact_mut(4) {
        pixel.copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
    }
    frame
}

/// A 200 x 100 desktop: a notes window on the left half, the approval surface's
/// window on the right half showing the card number in a field.
struct Desktop {
    windows: Vec<Window>,
    desktop: RgbaFrame,
    /// How many times the pixels of a window or of the display were read.
    pixel_reads: usize,
}

impl Desktop {
    /// `focused` is the id of the window with the focus.
    fn new(focused: &str) -> Self {
        let mut desktop = solid(200, 100, NOTES_COLOUR);
        for y in 0..100u32 {
            for x in 100..200u32 {
                let at = desktop.offset(x, y);
                desktop.pixels[at..at + 4].copy_from_slice(&[
                    SURFACE_COLOUR[0],
                    SURFACE_COLOUR[1],
                    SURFACE_COLOUR[2],
                    255,
                ]);
            }
        }
        Self {
            windows: vec![
                window(
                    "surface",
                    "chromium",
                    Some(&approval_surface_app_id(REQUEST_ID)),
                    "Checkout",
                    [100, 0, 100, 100],
                    focused == "surface",
                ),
                window(
                    "notes",
                    "editor",
                    None,
                    "Notes",
                    [0, 0, 100, 100],
                    focused == "notes",
                ),
            ],
            desktop,
            pixel_reads: 0,
        }
    }
}

impl SnapshotSource for Desktop {
    fn windows(&mut self) -> Result<Vec<Window>, SourceError> {
        Ok(self.windows.clone())
    }

    fn window_tree(&mut self, window: &Window, _max_nodes: u32) -> Result<TreeData, SourceError> {
        Ok(if window.id == "surface" {
            tree(CARD)
        } else {
            tree("shopping list")
        })
    }

    fn capture_window(&mut self, window: &Window) -> Result<CapturedFrame, SourceError> {
        self.pixel_reads += 1;
        let [x, y, w, h] = window.bounds;
        let mut crop = RgbaFrame::new(w as u32, h as u32);
        for row in 0..h as u32 {
            for col in 0..w as u32 {
                let from = self.desktop.offset(x as u32 + col, y as u32 + row);
                let to = crop.offset(col, row);
                crop.pixels[to..to + 4].copy_from_slice(&self.desktop.pixels[from..from + 4]);
            }
        }
        Ok(CapturedFrame {
            frame: crop,
            placement: Placement {
                origin: [x, y],
                scale: 1.0,
            },
        })
    }

    fn capture_display(&mut self) -> Result<CapturedFrame, SourceError> {
        self.pixel_reads += 1;
        Ok(CapturedFrame {
            frame: self.desktop.clone(),
            placement: Placement {
                origin: [0, 0],
                scale: 1.0,
            },
        })
    }

    fn ocr(&mut self, _frame: &RedactedFrame) -> Result<OcrText, SourceError> {
        Ok(OcrText::default())
    }

    fn capture_protected(&mut self, _window: &Window) -> Option<bool> {
        Some(false)
    }
}

/// With the approval surface focused, no snapshot is released and the pixels
/// of its window are never even read; with the notes window focused the same
/// desktop is captured normally (so the exclusion is the surface's, not a
/// blanket refusal).
#[test]
fn approval_surface_not_recorded() {
    let mut log = Log::new("approval_surface_not_recorded");
    let policy = ExclusionPolicy::always_on();
    let pause = PauseGate::new();
    let options = SnapshotOptions::default();

    // The surface's own window has the focus.
    let mut desktop = Desktop::new("surface");
    let snapshot = capture_focused(&mut desktop, &policy, &pause, &options).expect("snapshot");
    log.line(format!(
        "focused surface: {}",
        serde_json::to_string(&snapshot).unwrap()
    ));
    assert!(
        matches!(
            snapshot,
            Snapshot::Excluded {
                reason: ExclusionReason::ApprovalSurface
            }
        ),
        "{}",
        log.fail("a focused approval surface must be excluded as ApprovalSurface")
    );
    assert_eq!(
        desktop.pixel_reads,
        0,
        "{}",
        log.fail("the pixels of an approval surface must not be read at all")
    );
    assert!(
        !serde_json::to_string(&snapshot).unwrap().contains(CARD),
        "{}",
        log.fail("the excluded snapshot must carry nothing of the page")
    );

    // The surface is open but the focus is elsewhere: the notes window is
    // captured, and the surface's rectangle, which a display frame includes,
    // is blanked whole.
    let mut desktop = Desktop::new("notes");
    let display = capture_display(&mut desktop, &policy, &pause, &options).expect("display");
    let DisplayCapture::Captured {
        frame,
        excluded_windows,
        ..
    } = display
    else {
        panic!("{}", log.fail("the display frame was withheld whole"));
    };
    let frame = frame.frame();
    log.line(format!(
        "display: {} surface pixels, {} notes pixels, {excluded_windows} windows blanked",
        frame.count_colour(SURFACE_COLOUR),
        frame.count_colour(NOTES_COLOUR)
    ));
    assert_eq!(
        frame.count_colour(SURFACE_COLOUR),
        0,
        "{}",
        log.fail("no pixel of the approval surface's window may be in a display frame")
    );
    assert!(
        frame.count_colour(NOTES_COLOUR) > 0,
        "{}",
        log.fail("the other window must still be recorded")
    );
    assert_eq!(
        excluded_windows,
        1,
        "{}",
        log.fail("exactly the surface was blanked")
    );

    // Notes focused, snapshot: captured, and nothing of the surface in it.
    let mut desktop = Desktop::new("notes");
    let snapshot = capture_focused(&mut desktop, &policy, &pause, &options).expect("snapshot");
    let Snapshot::Captured(captured) = snapshot else {
        panic!("{}", log.fail("the notes window must be captured"));
    };
    let image = captured.image.as_ref().expect("pixels");
    assert_eq!(
        image.frame().count_colour(SURFACE_COLOUR),
        0,
        "{}",
        log.fail("surface pixels in a notes snapshot")
    );
    assert!(
        !captured.text.contains(CARD),
        "{}",
        log.fail("the card number in a notes snapshot")
    );
}

/// No configuration lets a frame of the surface out: not a deny list that
/// names something else, not the archive-Agent-Harbor opt-in, and an identity
/// that only partly matches the surface's is a different application.
#[test]
fn approval_surface_exclusion_cannot_be_configured_away() {
    let mut log = Log::new("approval_surface_exclusion_cannot_be_configured_away");
    let pause = PauseGate::new();
    let options = SnapshotOptions::default();
    let policies = [
        ("always on", ExclusionPolicy::always_on()),
        (
            "unrelated deny lists",
            ExclusionPolicy::new(
                false,
                &["some-other-app".into()],
                &["bank.example.test".into()],
            )
            .unwrap(),
        ),
        (
            "archiving Agent Harbor's windows",
            ExclusionPolicy::always_on().archiving_agent_harbor_windows(),
        ),
    ];
    for (name, policy) in policies {
        let mut desktop = Desktop::new("surface");
        let snapshot = capture_focused(&mut desktop, &policy, &pause, &options).expect("snapshot");
        log.line(format!("{name}: {snapshot:?}"));
        assert!(
            matches!(
                snapshot,
                Snapshot::Excluded {
                    reason: ExclusionReason::ApprovalSurface
                }
            ),
            "{}",
            log.fail(&format!(
                "policy '{name}' released a frame of the approval surface"
            ))
        );
        assert_eq!(
            desktop.pixel_reads,
            0,
            "{}",
            log.fail(&format!("policy '{name}' read its pixels"))
        );
    }

    // Identity matching is by the whole prefix: these are other applications.
    let policy = ExclusionPolicy::always_on();
    for other in [
        "ah-approval-surfaces",
        "ah-approval",
        "my-ah-approval-surface-1",
    ] {
        assert!(
            !policy.is_approval_surface(&[other]),
            "{}",
            log.fail(&format!("'{other}' is not an approval surface"))
        );
    }
    assert!(policy.is_approval_surface(&[approval_surface_app_id("9").as_str()]));
}

/// Negative control: with the exclusion rules off, the same scene does release
/// the page's text, so the assertions above are about the rule and not an
/// artefact of the scene.
#[test]
fn approval_surface_scene_is_recorded_without_the_rules() {
    let mut log = Log::new("approval_surface_scene_is_recorded_without_the_rules");
    let policy = ExclusionPolicy::disabled_for_negative_control();
    let mut desktop = Desktop::new("surface");
    let snapshot = capture_focused(
        &mut desktop,
        &policy,
        &PauseGate::new(),
        &SnapshotOptions::default(),
    )
    .expect("snapshot");
    let Snapshot::Captured(captured) = snapshot else {
        panic!("{}", log.fail("with the rules off the surface is captured"));
    };
    log.line(format!("text: {}", captured.text));
    assert!(
        captured.text.contains(CARD),
        "{}",
        log.fail("the scene must show the card number")
    );
    assert!(desktop.pixel_reads > 0);
}
