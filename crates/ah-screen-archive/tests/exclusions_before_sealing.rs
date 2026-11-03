// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS16 / SAA-AREQ5: exclusions are applied **before** anything is sealed —
//! a redacted secure field and an excluded (private) window never reach a
//! chunk.
//!
//! # Mock justification
//!
//! This test drives the **real** SDS15 capture building block
//! (`ah_screen_activity::snapshot::capture_focused`) through a scripted
//! `SnapshotSource`, exactly as the SDS15 snapshot unit tests do and for the
//! same reason: a secure field and a private-window title are states a real
//! desktop cannot be made to present deterministically on cue, and a real
//! desktop (Xvfb + GuiAssert) is exercised end to end by SDS15's own
//! `capture_building_blocks.rs`. The scripted source stands in only for the
//! platform; the exclusion engine, the snapshot assembly, the entry conversion
//! and the sealing are all the real code. No crypto, DB or filesystem is
//! mocked. The fixture text is invented (no real secret).

use ah_desktop_guiassert::contract::{Node, TreeData, Window};
use ah_screen_activity::exclusions::{ExclusionPolicy, PauseGate};
use ah_screen_activity::snapshot::{
    Snapshot, SnapshotOptions, SnapshotSource, SourceError, capture_focused,
};
use ah_screen_archive::{Archive, ScreenEntry, TrustMode, chunk};
use chrono::Utc;

const PASSPHRASE: &[u8] = b"sds16-exclusions-test-passphrase-not-a-real-secret";
/// The value typed into a password field. Invented.
const SECRET: &str = "secure-field-value-cobalt-5518";
/// A visible, non-secure label the capture is allowed to keep.
const VISIBLE: &str = "visible note body text";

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

fn window(app: &str, title: &str) -> Window {
    Window {
        id: "w1".into(),
        pid: 100,
        app: app.into(),
        app_id: Some(format!("org.example.{app}")),
        title: Some(title.into()),
        document: None,
        bounds: [0, 0, 200, 200],
        display: Some("0".into()),
        layer: 0,
        on_screen: true,
        focused: true,
        minimized: false,
    }
}

/// A scripted source that returns one focused window and a fixed tree on every
/// read. Pixels are never requested in this test, so the pixel verbs are
/// unreachable.
struct ScriptedSource {
    window: Window,
    tree: TreeData,
}

impl SnapshotSource for ScriptedSource {
    fn windows(&mut self) -> Result<Vec<Window>, SourceError> {
        Ok(vec![self.window.clone()])
    }
    fn window_tree(&mut self, _window: &Window, _max_nodes: u32) -> Result<TreeData, SourceError> {
        Ok(self.tree.clone())
    }
    fn capture_window(
        &mut self,
        _window: &Window,
    ) -> Result<ah_screen_activity::snapshot::CapturedFrame, SourceError> {
        Err(SourceError::Unsupported("pixels not requested".into()))
    }
    fn capture_display(
        &mut self,
    ) -> Result<ah_screen_activity::snapshot::CapturedFrame, SourceError> {
        Err(SourceError::Unsupported("pixels not requested".into()))
    }
    fn ocr(
        &mut self,
        _frame: &ah_screen_activity::snapshot::RedactedFrame,
    ) -> Result<ah_screen_activity::snapshot::OcrText, SourceError> {
        Err(SourceError::Unsupported("ocr not requested".into()))
    }
    fn capture_protected(&mut self, _window: &Window) -> Option<bool> {
        Some(false) // allowed, as the Linux GuiAssert reader reports
    }
}

/// A window with a label and a secure (password) field holding the secret.
fn source_with_secure_field() -> ScriptedSource {
    let root = node(
        "/app[1]/window[0]",
        "window",
        Some("Notes"),
        None,
        Some([0, 0, 200, 200]),
        &["visible"],
        vec![
            node(
                "/app[1]/window[0]/label[0]",
                "label",
                Some(VISIBLE),
                Some(VISIBLE),
                Some([10, 10, 180, 20]),
                &["visible"],
                vec![],
            ),
            node(
                "/app[1]/window[0]/entry[0]",
                "password text",
                None,
                Some(SECRET),
                Some([10, 40, 180, 20]),
                &["visible", "protected"],
                vec![],
            ),
        ],
    );
    ScriptedSource {
        window: window("Notes", "Notes"),
        tree: TreeData {
            root,
            node_count: 3,
            truncated: false,
        },
    }
}

/// A private browser window whose title ends in the "(Private)" marker.
fn source_private_window() -> ScriptedSource {
    let root = node(
        "/app[1]/window[0]",
        "window",
        Some("Mail (Private)"),
        None,
        Some([0, 0, 200, 200]),
        &["visible"],
        vec![node(
            "/app[1]/window[0]/label[0]",
            "label",
            Some("private banking balance"),
            Some("private banking balance"),
            Some([10, 10, 180, 20]),
            &["visible"],
            vec![],
        )],
    );
    ScriptedSource {
        window: window("Browser", "Mail (Private)"),
        tree: TreeData {
            root,
            node_count: 2,
            truncated: false,
        },
    }
}

#[test]
fn test_exclusions_applied_before_sealing() {
    let policy = ExclusionPolicy::always_on();
    let options = SnapshotOptions {
        pixels: false,
        ocr: false,
        ..SnapshotOptions::default()
    };
    let now = Utc::now();

    // 1. The real building block captures the Notes window with the secure
    //    field removed from the text.
    let captured = capture_focused(
        &mut source_with_secure_field(),
        &policy,
        &PauseGate::new(),
        &options,
    )
    .expect("capture");
    let Snapshot::Captured(ref window) = captured else {
        panic!("expected a captured snapshot, got {captured:?}");
    };
    assert!(
        window.text.contains("visible note body"),
        "the visible label should survive"
    );
    assert!(
        !window.text.contains(SECRET),
        "the secure field value leaked into the snapshot text"
    );
    assert!(
        window.redactions.secure_fields >= 1,
        "the secure field should be recorded as redacted"
    );

    // 2. The real building block excludes the private window entirely.
    let excluded = capture_focused(
        &mut source_private_window(),
        &policy,
        &PauseGate::new(),
        &options,
    )
    .expect("capture");
    assert!(
        matches!(excluded, Snapshot::Excluded { .. }),
        "the private window should be excluded, got {excluded:?}"
    );

    // 3. Convert both to entries: the captured one becomes an entry, the
    //    excluded one becomes nothing (no content reaches a chunk).
    let kept = ScreenEntry::from_snapshot(&captured, now, None, None, None);
    let dropped = ScreenEntry::from_snapshot(&excluded, now, None, None, None);
    assert!(kept.is_some(), "the allowed capture should become an entry");
    assert!(dropped.is_none(), "an excluded window must become no entry");

    // 4. Seal only the kept entry into a chunk and scan the chunk at rest.
    let base = tempfile::tempdir().unwrap();
    let archive = Archive::create(base.path(), TrustMode::Personal, PASSPHRASE).unwrap();
    let mut writer = archive.writer().unwrap();
    writer.append(&[kept.unwrap()], now, now).unwrap();
    let bytes = std::fs::read(archive.chunks_dir().join(chunk::chunk_file_name(0))).unwrap();

    // Neither the secret nor the private window's content is anywhere in the
    // chunk — ciphertext aside, they were excluded before sealing.
    assert!(
        !contains(&bytes, SECRET.as_bytes()),
        "secret in chunk bytes"
    );
    assert!(
        !contains(&bytes, b"private banking balance"),
        "private window content in chunk bytes"
    );

    // Positive control: after unlock the chunk holds exactly the allowed entry.
    let unlocked = archive.unlock(PASSPHRASE).unwrap();
    let (_h, entries) = chunk::open_chunk(&unlocked.recipient, &bytes).unwrap();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].text.contains("visible note body"));
    assert!(!entries[0].text.contains(SECRET));
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}
