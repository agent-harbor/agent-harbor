// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The snapshot's ordering and redaction rules over a scripted source.
//!
//! # Mock justification
//!
//! These tests drive [`capture_focused`] and [`capture_display`] through a
//! scripted [`SnapshotSource`] because the cases they cover are races and
//! failures a real desktop cannot be made to produce on cue: focus moving
//! between the two reads of one snapshot, a field turning secure between
//! them, a pause landing while the pixels are taken, a truncated tree, a
//! secure field with no bounds. The real source (GuiAssert over AT-SPI in a
//! private Xvfb session) is exercised end to end, including a real AT-SPI
//! timeout, by `tests/capture_building_blocks.rs`; the scripted source
//! stands in only for the platform, never for the code under test.

use std::collections::{HashMap, VecDeque};

use ah_desktop_guiassert::contract::{Node, TreeData, Window};

use super::*;
use crate::exclusions::{ExclusionPolicy, ExclusionReason, PauseGate};
use crate::frame::{BLANK, Placement, RgbaFrame};

const PAGE: [u8; 3] = [200, 200, 120];

fn window(id: &str, app: &str, title: &str, bounds: [i64; 4], focused: bool) -> Window {
    Window {
        id: id.into(),
        pid: 100,
        app: app.into(),
        app_id: None,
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

fn node(
    path: &str,
    role: &str,
    name: Option<&str>,
    text: Option<&str>,
    bounds: Option<[i64; 4]>,
    states: &[&str],
    children: Vec<Node>,
) -> Node {
    Node {
        path: path.into(),
        role: role.into(),
        native_role: role.into(),
        name: name.map(Into::into),
        value: None,
        text: text.map(Into::into),
        description: None,
        bounds,
        states: states.iter().map(|s| s.to_string()).collect(),
        actions: Vec::new(),
        child_count: children.len() as i64,
        children,
    }
}

/// A window tree: the window node, a label, and an entry at `[10,40,60,20]`.
fn tree(title: &str, label: &str, entry_text: Option<&str>, entry_secure: bool) -> TreeData {
    let entry_states: &[&str] = if entry_secure {
        &["visible", "protected"]
    } else {
        &["visible"]
    };
    let root = node(
        "/app[1]/window[0]",
        "window",
        Some(title),
        None,
        Some([0, 0, 100, 100]),
        &["visible"],
        vec![
            node(
                "/app[1]/window[0]/label[0]",
                "label",
                Some(label),
                Some(label),
                Some([10, 10, 60, 20]),
                &["visible"],
                vec![],
            ),
            node(
                "/app[1]/window[0]/text-field[0]",
                "text-field",
                None,
                entry_text,
                Some([10, 40, 60, 20]),
                entry_states,
                vec![],
            ),
        ],
    );
    TreeData {
        root,
        node_count: 3,
        truncated: false,
    }
}

fn bare_tree(title: &str) -> TreeData {
    TreeData {
        root: node(
            "/app[1]/window[0]",
            "window",
            Some(title),
            None,
            Some([0, 0, 100, 100]),
            &["visible"],
            vec![],
        ),
        node_count: 1,
        truncated: false,
    }
}

fn solid(w: u32, h: u32, rgb: [u8; 3]) -> RgbaFrame {
    let mut f = RgbaFrame::new(w, h);
    for p in f.pixels.chunks_exact_mut(4) {
        p.copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
    }
    f
}

fn pixel(frame: &RgbaFrame, x: u32, y: u32) -> [u8; 4] {
    let o = frame.offset(x, y);
    frame.pixels[o..o + 4].try_into().unwrap()
}

type Hook = Box<dyn FnMut()>;

#[derive(Default)]
struct Calls {
    windows: usize,
    trees: usize,
    captures: usize,
    ocr: usize,
}

/// A scripted platform: each list is consumed call by call, its last entry
/// repeating.
struct Scripted {
    windows: VecDeque<Vec<Window>>,
    trees: HashMap<String, VecDeque<Result<TreeData, SourceError>>>,
    frame: RgbaFrame,
    on_capture: Option<Hook>,
    /// Runs on the first tree read only.
    on_tree: Option<Hook>,
    /// Runs on the first window list only.
    on_windows: Option<Hook>,
    /// The scale every capture reports.
    scale: f64,
    ocr_text: String,
    protected: Option<bool>,
    calls: Calls,
    ocr_saw_blank_at: Option<(u32, u32)>,
    ocr_saw_blank: Option<bool>,
}

impl Scripted {
    fn new(windows: Vec<Vec<Window>>) -> Self {
        Self {
            windows: windows.into(),
            trees: HashMap::new(),
            frame: solid(100, 100, PAGE),
            on_capture: None,
            on_tree: None,
            on_windows: None,
            scale: 1.0,
            ocr_text: "PAINTED WORDS".into(),
            protected: Some(false),
            calls: Calls::default(),
            ocr_saw_blank_at: None,
            ocr_saw_blank: None,
        }
    }

    fn tree(mut self, id: &str, trees: Vec<Result<TreeData, SourceError>>) -> Self {
        self.trees.insert(id.into(), trees.into());
        self
    }
}

fn next<T: Clone>(queue: &mut VecDeque<T>) -> T {
    if queue.len() > 1 {
        queue.pop_front().unwrap()
    } else {
        queue.front().cloned().expect("scripted")
    }
}

impl SnapshotSource for Scripted {
    fn windows(&mut self) -> Result<Vec<Window>, SourceError> {
        self.calls.windows += 1;
        if let Some(mut hook) = self.on_windows.take() {
            hook();
        }
        Ok(next(&mut self.windows))
    }

    fn window_tree(&mut self, window: &Window, _max_nodes: u32) -> Result<TreeData, SourceError> {
        self.calls.trees += 1;
        if let Some(mut hook) = self.on_tree.take() {
            hook();
        }
        let queue = self.trees.get_mut(&window.id).expect("a scripted tree");
        next(queue)
    }

    fn capture_window(&mut self, window: &Window) -> Result<CapturedFrame, SourceError> {
        self.calls.captures += 1;
        // One shot: the hook runs on the first capture only.
        if let Some(mut hook) = self.on_capture.take() {
            hook();
        }
        // The window's rectangle cropped from the desktop frame.
        let [x, y, w, h] = window.bounds;
        let mut crop = RgbaFrame::new(w as u32, h as u32);
        for row in 0..h as u32 {
            for col in 0..w as u32 {
                let s = self.frame.offset(x as u32 + col, y as u32 + row);
                let d = crop.offset(col, row);
                crop.pixels[d..d + 4].copy_from_slice(&self.frame.pixels[s..s + 4]);
            }
        }
        Ok(CapturedFrame {
            frame: crop,
            placement: Placement {
                origin: [x, y],
                scale: self.scale,
            },
        })
    }

    fn capture_display(&mut self) -> Result<CapturedFrame, SourceError> {
        self.calls.captures += 1;
        Ok(CapturedFrame {
            frame: self.frame.clone(),
            placement: Placement {
                origin: [0, 0],
                scale: self.scale,
            },
        })
    }

    fn ocr(&mut self, frame: &RedactedFrame) -> Result<OcrText, SourceError> {
        self.calls.ocr += 1;
        if let Some((x, y)) = self.ocr_saw_blank_at {
            self.ocr_saw_blank = Some(pixel(frame.frame(), x, y) == BLANK);
        }
        Ok(OcrText {
            text: self.ocr_text.clone(),
            words: Vec::new(),
        })
    }

    fn capture_protected(&mut self, _window: &Window) -> Option<bool> {
        self.protected
    }
}

fn captured(snapshot: Snapshot) -> WindowSnapshot {
    match snapshot {
        Snapshot::Captured(s) => *s,
        other => panic!("expected a capture, got {other:?}"),
    }
}

fn run(source: &mut Scripted, policy: &ExclusionPolicy) -> Snapshot {
    capture_focused(
        source,
        policy,
        &PauseGate::new(),
        &SnapshotOptions::default(),
    )
    .unwrap()
}

fn notes() -> Window {
    window("w1", "org.example.Notes", "Notes", [0, 0, 100, 100], true)
}

#[test]
fn accessible_text_comes_from_the_tree_without_ocr() {
    let mut source = Scripted::new(vec![vec![notes()]]).tree(
        "w1",
        vec![Ok(tree("Notes", "Shopping list", Some("eggs"), false))],
    );
    let snap = captured(run(&mut source, &ExclusionPolicy::always_on()));
    assert_eq!(snap.text_source, TextSource::Accessibility);
    assert_eq!(snap.text, "Shopping list\neggs");
    assert_eq!(source.calls.ocr, 0, "no OCR for an accessible window");
    assert!(snap.image.is_some());
}

#[test]
fn a_window_without_usable_text_is_read_by_ocr_after_redaction() {
    let mut source = Scripted::new(vec![vec![notes()]]).tree("w1", vec![Ok(bare_tree("Notes"))]);
    let snap = captured(run(&mut source, &ExclusionPolicy::always_on()));
    assert_eq!(snap.text_source, TextSource::Ocr);
    assert_eq!(snap.text, "PAINTED WORDS");
    assert_eq!(source.calls.ocr, 1);
}

#[test]
fn ocr_reads_the_redacted_frame() {
    // Only the window node and a secure field: no usable text, so OCR runs,
    // and it must see the field already blanked.
    let mut t = bare_tree("Notes");
    t.root.children.push(node(
        "/app[1]/window[0]/text-field[0]",
        "text-field",
        None,
        None,
        Some([10, 40, 60, 20]),
        &["visible", "protected"],
        vec![],
    ));
    let mut source = Scripted::new(vec![vec![notes()]]).tree("w1", vec![Ok(t)]);
    source.ocr_saw_blank_at = Some((30, 50));
    captured(run(&mut source, &ExclusionPolicy::always_on()));
    assert_eq!(source.ocr_saw_blank, Some(true));
}

#[test]
fn secure_fields_leave_no_text_and_no_pixels() {
    // A platform that leaked the field's text anyway: it still never leaves.
    let mut source = Scripted::new(vec![vec![notes()]]).tree(
        "w1",
        vec![Ok(tree("Notes", "Sign in", Some("QX7PLUMRIVER"), true))],
    );
    let snap = captured(run(&mut source, &ExclusionPolicy::always_on()));
    let json = serde_json::to_string(&snap).unwrap();
    assert!(!json.contains("QX7PLUMRIVER"), "{json}");
    assert!(!snap.nodes.iter().any(|n| n.role == "text-field"));
    assert_eq!(snap.redactions.secure_fields, 1);
    let image = snap.image.expect("pixels");
    assert_eq!(pixel(image.frame(), 40, 50), BLANK, "the field is blanked");
    assert_eq!(pixel(image.frame(), 8, 38), BLANK, "with a margin");
    assert_ne!(pixel(image.frame(), 7, 37), BLANK, "of two pixels");
    assert_ne!(pixel(image.frame(), 40, 15), BLANK, "the label is not");
}

#[test]
fn a_field_that_turns_secure_after_the_capture_starts_is_removed() {
    let mut source = Scripted::new(vec![vec![notes()]]).tree(
        "w1",
        vec![
            Ok(tree("Notes", "Sign in", Some("QX7PLUM"), false)),
            Ok(tree("Notes", "Sign in", None, true)),
        ],
    );
    let snap = captured(run(&mut source, &ExclusionPolicy::always_on()));
    assert!(!snap.text.contains("QX7PLUM"), "{}", snap.text);
    assert_eq!(snap.redactions.secure_fields, 1);
    assert_eq!(pixel(snap.image.unwrap().frame(), 40, 50), BLANK);
}

#[test]
fn focus_switching_mid_capture_discards_the_snapshot() {
    let other = window("w2", "org.example.Mail", "Mail", [0, 0, 100, 100], true);
    let mut unfocused = notes();
    unfocused.focused = false;
    let mut source = Scripted::new(vec![vec![notes()], vec![other, unfocused]])
        .tree("w1", vec![Ok(tree("Notes", "Sign in", Some("x"), false))]);
    match run(&mut source, &ExclusionPolicy::always_on()) {
        Snapshot::Discarded {
            reason: DiscardReason::FocusChanged,
        } => {}
        other => panic!("{other:?}"),
    }
    assert_eq!(source.calls.ocr, 0);
}

#[test]
fn a_window_moving_mid_capture_discards_the_snapshot() {
    let mut moved = notes();
    moved.bounds = [5, 0, 95, 100];
    let mut source = Scripted::new(vec![vec![notes()], vec![moved]])
        .tree("w1", vec![Ok(tree("Notes", "Sign in", None, true))]);
    assert!(matches!(
        run(&mut source, &ExclusionPolicy::always_on()),
        Snapshot::Discarded {
            reason: DiscardReason::WindowMoved
        }
    ));
}

#[test]
fn a_window_that_turns_private_mid_capture_is_excluded() {
    let mut became_private = notes();
    became_private.title = Some("Inbox - Chromium (Incognito)".into());
    let mut source = Scripted::new(vec![vec![notes()], vec![became_private]])
        .tree("w1", vec![Ok(tree("Notes", "Inbox", None, false))]);
    match run(&mut source, &ExclusionPolicy::always_on()) {
        Snapshot::Excluded {
            reason: ExclusionReason::PrivateWindow,
        } => {}
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_pause_racing_the_capture_discards_it() {
    let gate = PauseGate::new();
    let racing = gate.clone();
    let mut source = Scripted::new(vec![vec![notes()]])
        .tree("w1", vec![Ok(tree("Notes", "Sign in", Some("x"), false))]);
    // Paused and resumed while the pixels are taken.
    source.on_capture = Some(Box::new(move || {
        racing.pause();
        racing.resume();
    }));
    let outcome = capture_focused(
        &mut source,
        &ExclusionPolicy::always_on(),
        &gate,
        &SnapshotOptions::default(),
    )
    .unwrap();
    assert!(
        matches!(
            outcome,
            Snapshot::Excluded {
                reason: ExclusionReason::Paused
            }
        ),
        "{outcome:?}"
    );
    // The next capture, with no pause in between, goes through.
    assert!(matches!(
        capture_focused(
            &mut source,
            &ExclusionPolicy::always_on(),
            &gate,
            &SnapshotOptions::default()
        )
        .unwrap(),
        Snapshot::Captured(_)
    ));
}

/// SDS15 review: a pause that lands while the first tree is read must stop
/// the capture before a pixel is read, not only before the result leaves.
#[test]
fn a_pause_during_the_first_read_takes_no_pixel() {
    let gate = PauseGate::new();
    let racing = gate.clone();
    let mut source = Scripted::new(vec![vec![notes()]])
        .tree("w1", vec![Ok(tree("Notes", "Sign in", Some("x"), false))]);
    source.on_tree = Some(Box::new(move || racing.pause()));
    let outcome = capture_focused(
        &mut source,
        &ExclusionPolicy::always_on(),
        &gate,
        &SnapshotOptions::default(),
    )
    .unwrap();
    assert!(
        matches!(
            outcome,
            Snapshot::Excluded {
                reason: ExclusionReason::Paused
            }
        ),
        "{outcome:?}"
    );
    assert_eq!(source.calls.captures, 0, "no pixel after the pause");

    // The display frame: a pause while the windows are listed grabs nothing.
    let gate = PauseGate::new();
    let racing = gate.clone();
    let mut source = Scripted::new(vec![vec![notes()]])
        .tree("w1", vec![Ok(tree("Notes", "Sign in", None, false))]);
    source.on_windows = Some(Box::new(move || racing.pause()));
    let outcome = capture_display(
        &mut source,
        &ExclusionPolicy::always_on(),
        &gate,
        &SnapshotOptions::default(),
    )
    .unwrap();
    assert!(
        matches!(
            outcome,
            DisplayCapture::Excluded {
                reason: ExclusionReason::Paused
            }
        ),
        "{outcome:?}"
    );
    assert_eq!(source.calls.captures, 0, "no display grab after the pause");
}

/// SDS15 review: a field that turns secure while a node is inserted before
/// it is renumbered (`text-field[0]` becomes `text-field[1]`), so pruning
/// the first read by the second read's path removed nothing and the field's
/// plain text from the first read leaked into the snapshot.
#[test]
fn a_field_that_turns_secure_at_a_shifted_path_discards_the_snapshot() {
    let first = tree("Notes", "Sign in", Some("QX7PLUM"), false);
    let mut second = tree("Notes", "Sign in", None, false);
    // A new, empty field above the old one; the old one, now secure, is
    // renumbered and moved down.
    let mut moved = second.root.children[1].clone();
    moved.path = "/app[1]/window[0]/text-field[1]".into();
    moved.bounds = Some([10, 70, 60, 20]);
    moved.states = vec!["visible".into(), "protected".into()];
    second.root.children.push(moved);
    let mut source = Scripted::new(vec![vec![notes()]]).tree("w1", vec![Ok(first), Ok(second)]);
    let outcome = run(&mut source, &ExclusionPolicy::always_on());
    let json = serde_json::to_string(&outcome).unwrap();
    assert!(!json.contains("QX7PLUM"), "{json}");
    assert!(
        matches!(
            outcome,
            Snapshot::Discarded {
                reason: DiscardReason::TreeChanged
            }
        ),
        "{outcome:?}"
    );
}

/// SDS15 review: a capture whose scale is not a positive number cannot be
/// redacted (the rectangles would be placed at scale 1), so its pixels are
/// withheld rather than released under-redacted.
#[test]
fn a_capture_without_a_usable_scale_is_not_released() {
    for scale in [0.0, -2.0, f64::NAN, f64::INFINITY] {
        let mut source = Scripted::new(vec![vec![notes()]])
            .tree("w1", vec![Ok(tree("Notes", "Sign in", None, true))]);
        source.scale = scale;
        let snap = captured(run(&mut source, &ExclusionPolicy::always_on()));
        assert!(snap.image.is_none(), "scale {scale}");
        assert_eq!(
            snap.redactions.pixels_withheld,
            Some(PixelsWithheld::CaptureUnavailable),
            "scale {scale}"
        );
        let mut source = Scripted::new(vec![vec![notes()]])
            .tree("w1", vec![Ok(tree("Notes", "Sign in", None, true))]);
        source.scale = scale;
        assert!(
            capture_display(
                &mut source,
                &ExclusionPolicy::always_on(),
                &PauseGate::new(),
                &SnapshotOptions::default(),
            )
            .is_err(),
            "display at scale {scale}"
        );
    }
}

#[test]
fn a_paused_capture_reads_nothing() {
    let gate = PauseGate::new();
    gate.pause();
    let mut source = Scripted::new(vec![vec![notes()]]).tree("w1", vec![Ok(bare_tree("Notes"))]);
    let outcome = capture_focused(
        &mut source,
        &ExclusionPolicy::always_on(),
        &gate,
        &SnapshotOptions::default(),
    )
    .unwrap();
    assert!(matches!(
        outcome,
        Snapshot::Excluded {
            reason: ExclusionReason::Paused
        }
    ));
    let configured = ExclusionPolicy::new(true, &[], &[]).unwrap();
    assert!(matches!(
        run(&mut source, &configured),
        Snapshot::Excluded {
            reason: ExclusionReason::Paused
        }
    ));
    assert_eq!(
        source.calls.windows + source.calls.trees + source.calls.captures,
        0
    );
}

#[test]
fn an_accessibility_timeout_fails_closed_before_any_pixel() {
    let mut source = Scripted::new(vec![vec![notes()]]).tree(
        "w1",
        vec![Err(SourceError::Timeout("tree: deadline".into()))],
    );
    let outcome = run(&mut source, &ExclusionPolicy::always_on());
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
        source.calls.captures, 0,
        "no pixels of a window in an unknown state"
    );
    // A timeout on the second read excludes too, and the pixels go with it.
    let mut late = Scripted::new(vec![vec![notes()]]).tree(
        "w1",
        vec![
            Ok(tree("Notes", "Sign in", None, false)),
            Err(SourceError::Timeout("deadline".into())),
        ],
    );
    assert!(matches!(
        run(&mut late, &ExclusionPolicy::always_on()),
        Snapshot::Excluded {
            reason: ExclusionReason::UnknownState
        }
    ));
}

#[test]
fn a_missing_app_identity_fails_closed_with_a_deny_list() {
    let mut anonymous = notes();
    anonymous.app = String::new();
    anonymous.app_id = None;
    let policy = ExclusionPolicy::new(false, &["org.example.Vault".into()], &[]).unwrap();
    let mut source =
        Scripted::new(vec![vec![anonymous.clone()]]).tree("w1", vec![Ok(bare_tree("Notes"))]);
    assert!(matches!(
        run(&mut source, &policy),
        Snapshot::Excluded {
            reason: ExclusionReason::UnknownState
        }
    ));
    assert_eq!(source.calls.captures, 0);
    // The application name stands in for a missing application id.
    let mut named = notes();
    named.app = "org.example.vault".into();
    let mut source = Scripted::new(vec![vec![named]]).tree("w1", vec![Ok(bare_tree("Vault"))]);
    assert!(matches!(
        run(&mut source, &policy),
        Snapshot::Excluded {
            reason: ExclusionReason::DeniedApp
        }
    ));
}

#[test]
fn deny_listed_urls_are_read_from_the_address_bar() {
    let browser = window(
        "w1",
        "chromium",
        "Statements - Chromium",
        [0, 0, 100, 100],
        true,
    );
    let mut t = bare_tree("Statements - Chromium");
    t.root.children.push(node(
        "/app[1]/window[0]/text-field[0]",
        "text-field",
        Some("Address and search bar"),
        Some("https://www.Bank.example/statements"),
        Some([0, 0, 100, 10]),
        &["visible"],
        vec![],
    ));
    let policy = ExclusionPolicy::new(false, &[], &["bank.example".into()]).unwrap();
    let mut source = Scripted::new(vec![vec![browser.clone()]]).tree("w1", vec![Ok(t.clone())]);
    assert!(matches!(
        run(&mut source, &policy),
        Snapshot::Excluded {
            reason: ExclusionReason::DeniedUrl
        }
    ));
    // Another URL is captured, its address in the snapshot.
    t.root.children[0].text = Some("https://news.example/".into());
    let mut source = Scripted::new(vec![vec![browser.clone()]]).tree("w1", vec![Ok(t)]);
    assert_eq!(
        captured(run(&mut source, &policy)).url.as_deref(),
        Some("https://news.example/")
    );
    // A browser without a readable address bar is an unknown state.
    let mut source =
        Scripted::new(vec![vec![browser]]).tree("w1", vec![Ok(bare_tree("Statements - Chromium"))]);
    assert!(matches!(
        run(&mut source, &policy),
        Snapshot::Excluded {
            reason: ExclusionReason::UnknownState
        }
    ));
}

/// SDS15 review: a browser that reports only its Flatpak id was not taken
/// for a browser, so with URL patterns set its window, address bar
/// unreadable, was captured instead of excluded as an unknown state.
#[test]
fn a_flatpak_browser_without_a_readable_bar_fails_closed() {
    let policy = ExclusionPolicy::new(false, &[], &["bank.example".into()]).unwrap();
    for app in ["com.microsoft.Edge", "com.opera.Opera"] {
        let browser = window("w1", app, "Statements", [0, 0, 100, 100], true);
        let mut source =
            Scripted::new(vec![vec![browser]]).tree("w1", vec![Ok(bare_tree("Statements"))]);
        let outcome = run(&mut source, &policy);
        assert!(
            matches!(
                outcome,
                Snapshot::Excluded {
                    reason: ExclusionReason::UnknownState
                }
            ),
            "{app}: {outcome:?}"
        );
        assert_eq!(source.calls.captures, 0, "{app}");
    }
}

#[test]
fn capture_protection_excludes_and_unknown_protection_fails_closed() {
    for (protected, reason) in [
        (Some(true), ExclusionReason::CaptureProtected),
        (None, ExclusionReason::UnknownState),
    ] {
        let mut source =
            Scripted::new(vec![vec![notes()]]).tree("w1", vec![Ok(bare_tree("Notes"))]);
        source.protected = protected;
        match run(&mut source, &ExclusionPolicy::always_on()) {
            Snapshot::Excluded { reason: got } => assert_eq!(got, reason),
            other => panic!("{other:?}"),
        }
        assert_eq!(source.calls.captures, 0);
    }
}

#[test]
fn windows_in_front_are_blanked_out_of_the_crop() {
    // A window in front (listed first) covering the bottom-right corner.
    let cover = window("w9", "org.example.Vault", "Vault", [50, 50, 50, 50], false);
    let mut source = Scripted::new(vec![vec![cover, notes()]])
        .tree("w1", vec![Ok(tree("Notes", "Shopping", None, false))]);
    let snap = captured(run(&mut source, &ExclusionPolicy::always_on()));
    let image = snap.image.unwrap();
    assert_eq!(pixel(image.frame(), 75, 75), BLANK);
    assert_ne!(pixel(image.frame(), 20, 20), BLANK);
    assert_eq!(snap.redactions.covering_windows, 1);
    // A window behind is not.
    let behind = window("w9", "org.example.Vault", "Vault", [50, 50, 50, 50], false);
    let mut source = Scripted::new(vec![vec![notes(), behind]])
        .tree("w1", vec![Ok(tree("Notes", "Shopping", None, false))]);
    let snap = captured(run(&mut source, &ExclusionPolicy::always_on()));
    assert_ne!(pixel(snap.image.unwrap().frame(), 75, 75), BLANK);
}

#[test]
fn a_window_in_front_during_either_read_is_blanked() {
    // In front at the first read, closed by the second: the pixels, taken
    // in between, may still show it.
    let cover = window("w9", "org.example.Popup", "Popup", [0, 0, 30, 30], false);
    let mut source = Scripted::new(vec![vec![cover, notes()], vec![notes()]])
        .tree("w1", vec![Ok(tree("Notes", "Shopping", None, false))]);
    let snap = captured(run(&mut source, &ExclusionPolicy::always_on()));
    assert_eq!(pixel(snap.image.unwrap().frame(), 10, 10), BLANK);
    assert_eq!(snap.redactions.covering_windows, 1);
}

#[test]
fn pixels_are_withheld_when_a_secure_field_cannot_be_located() {
    let mut truncated = tree("Notes", "Sign in", None, false);
    truncated.truncated = true;
    let mut source = Scripted::new(vec![vec![notes()]]).tree("w1", vec![Ok(truncated)]);
    let snap = captured(run(&mut source, &ExclusionPolicy::always_on()));
    assert!(snap.image.is_none());
    assert_eq!(
        snap.redactions.pixels_withheld,
        Some(PixelsWithheld::TreeTruncated)
    );

    let mut unplaced = tree("Notes", "Sign in", None, true);
    unplaced.root.children[1].bounds = None;
    let mut source = Scripted::new(vec![vec![notes()]]).tree("w1", vec![Ok(unplaced)]);
    let snap = captured(run(&mut source, &ExclusionPolicy::always_on()));
    assert!(snap.image.is_none());
    assert_eq!(
        snap.redactions.pixels_withheld,
        Some(PixelsWithheld::SecureFieldWithoutBounds)
    );
    // An off-screen secure field has no bounds and needs none.
    let mut offscreen = tree("Notes", "Sign in", None, true);
    offscreen.root.children[1].bounds = None;
    offscreen.root.children[1].states = vec!["offscreen".into(), "protected".into()];
    let mut source = Scripted::new(vec![vec![notes()]]).tree("w1", vec![Ok(offscreen)]);
    assert!(captured(run(&mut source, &ExclusionPolicy::always_on())).image.is_some());
}

#[test]
fn an_excluded_snapshot_carries_only_its_reason() {
    let private = window(
        "w1",
        "chromium",
        "Inbox - Chromium (Incognito)",
        [0, 0, 100, 100],
        true,
    );
    let mut source = Scripted::new(vec![vec![private]])
        .tree("w1", vec![Ok(tree("Inbox", "PRIVATE PEONY", None, false))]);
    let json = serde_json::to_value(run(&mut source, &ExclusionPolicy::always_on())).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"status": "excluded", "reason": "private-window"})
    );
}

#[test]
fn the_display_frame_blanks_excluded_windows_and_secure_fields() {
    let vault = window("w2", "org.example.Vault", "Vault", [60, 0, 40, 40], false);
    let hung = window("w3", "org.example.Hung", "Hung", [60, 60, 40, 40], false);
    let policy = ExclusionPolicy::new(false, &["org.example.vault".into()], &[]).unwrap();
    let mut source = Scripted::new(vec![vec![vault, notes(), hung]])
        .tree("w1", vec![Ok(tree("Notes", "Sign in", None, true))])
        .tree("w2", vec![Ok(bare_tree("Vault"))])
        .tree("w3", vec![Err(SourceError::Timeout("deadline".into()))]);
    match capture_display(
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
            secure_fields,
        } => {
            assert_eq!((excluded_windows, secure_fields), (2, 1));
            let f = frame.frame();
            assert_eq!(pixel(f, 80, 20), BLANK, "deny-listed window");
            assert_eq!(pixel(f, 80, 80), BLANK, "unreadable window");
            assert_eq!(pixel(f, 30, 50), BLANK, "secure field");
            assert_ne!(pixel(f, 30, 15), BLANK, "allowed content");
        }
        other => panic!("{other:?}"),
    }
}

#[cfg(feature = "negative-control")]
#[test]
fn the_negative_control_policy_removes_nothing() {
    let mut source = Scripted::new(vec![vec![notes()]]).tree(
        "w1",
        vec![Ok(tree("Notes", "Sign in", Some("QX7PLUMRIVER"), true))],
    );
    let snap = captured(run(
        &mut source,
        &ExclusionPolicy::disabled_for_negative_control(),
    ));
    assert!(snap.text.contains("QX7PLUMRIVER"));
    assert_eq!(snap.redactions.secure_fields, 0);
    assert_ne!(pixel(snap.image.unwrap().frame(), 40, 50), BLANK);
}
