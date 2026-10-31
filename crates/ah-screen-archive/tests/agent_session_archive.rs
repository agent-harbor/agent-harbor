// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS18: an agent desktop session is archived into the `agent-session`
//! archive (encrypted to the launching user), each entry linked to the agent
//! action that preceded it, and the whole thing is opt-in.
//!
//! # Mock justification
//!
//! None of the security-relevant code is mocked. The tests drive the **real**
//! SDS15 capture building block (`ah_screen_activity::snapshot::capture_focused`)
//! through a scripted `SnapshotSource` — the same stand-in the SDS15 and SDS16
//! tests use, and for the same reason: a desktop cannot be made to present a
//! scripted sequence of windows deterministically on cue, and a real desktop
//! (Xvfb + GuiAssert) is exercised end to end by SDS15's own
//! `capture_building_blocks.rs`. The exclusion engine, the snapshot assembly,
//! the entry conversion, the real `ah-vault-crypto` sealing, the chained chunk
//! writer and the page-encrypted SQLCipher index are all the real code.
//!
//! The "preceding action" is looked up from a real
//! `ah_core::observed_events::ObservedEventTimeline` (the recorded agent action
//! stream), adapted into an `ActionTimeline` from each `ObservedEvent`'s real
//! `id` and `started_at` — the linkage is to the production action record, not
//! an invented log.
//!
//! Every account, session id, secret and captured text is an invented fixture
//! (no real credential). The archives live in a `TempDir`, never the real
//! `$HOME`/XDG state, and no real daemon, keyring, display or session bus is
//! touched.

use std::path::PathBuf;

use ah_core::observed_events::{
    AgentType, ObservedEvent, ObservedEventKind, ObservedEventTimeline, SessionMetadata, ToolResult,
};
use ah_desktop_guiassert::contract::{Node, TreeData, Window};
use ah_screen_activity::exclusions::{ExclusionPolicy, PauseGate};
use ah_screen_activity::snapshot::{
    Snapshot, SnapshotOptions, SnapshotSource, SourceError, capture_focused,
};
use ah_screen_archive::{
    ActionTimeline, AgentActionLog, AgentSessionArchiveOptions, AgentSessionArchiver, Archive,
    RecordOutcome, ScreenEntry, TrustMode, chunk,
};
use ah_vault_crypto::wrap::RecipientKeypair;
use chrono::{DateTime, Duration, Utc};

/// The launching user's archive passphrase. Invented; not a real credential.
const USER_PASSPHRASE: &[u8] = b"sds18-launching-user-archive-passphrase";
/// A different user's passphrase, for the mutual-unreadability control.
const OTHER_USER_PASSPHRASE: &[u8] = b"sds18-other-user-archive-passphrase";
/// The scripted agent session's id.
const SESSION_ID: &str = "agent-session-sds18-fixture";

/// A fixed epoch instant `secs` seconds after the UNIX epoch, so capture and
/// action times line up deterministically.
fn at(secs: i64) -> DateTime<Utc> {
    DateTime::<Utc>::UNIX_EPOCH + Duration::seconds(secs)
}

fn node(path: &str, role: &str, name: Option<&str>, text: Option<&str>, bounds: [i64; 4]) -> Node {
    Node {
        path: path.into(),
        role: role.into(),
        native_role: role.into(),
        name: name.map(Into::into),
        value: None,
        text: text.map(Into::into),
        description: None,
        bounds: Some(bounds),
        states: vec!["visible".to_string()],
        actions: Vec::new(),
        child_count: 0,
        children: Vec::new(),
    }
}

/// A scripted source presenting one focused window whose single label carries
/// `body`. Pixels and OCR are never requested in these tests.
struct ScriptedSource {
    window: Window,
    tree: TreeData,
}

impl ScriptedSource {
    fn showing(app: &str, title: &str, body: &str) -> Self {
        let root = Node {
            path: "/app[1]/window[0]".into(),
            role: "window".into(),
            native_role: "window".into(),
            name: Some(title.into()),
            value: None,
            text: None,
            description: None,
            bounds: Some([0, 0, 400, 300]),
            states: vec!["visible".to_string()],
            actions: Vec::new(),
            child_count: 1,
            children: vec![node(
                "/app[1]/window[0]/label[0]",
                "label",
                Some(body),
                Some(body),
                [10, 10, 380, 24],
            )],
        };
        Self {
            window: Window {
                id: "w1".into(),
                pid: 100,
                app: app.into(),
                app_id: Some(format!("org.example.{app}")),
                title: Some(title.into()),
                document: None,
                bounds: [0, 0, 400, 300],
                display: Some("0".into()),
                layer: 0,
                on_screen: true,
                focused: true,
                minimized: false,
            },
            tree: TreeData {
                root,
                node_count: 2,
                truncated: false,
            },
        }
    }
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
        Some(false)
    }
}

/// Capture one focused window showing `body` through the real building block.
fn capture(app: &str, title: &str, body: &str) -> Snapshot {
    let options = SnapshotOptions {
        pixels: false,
        ocr: false,
        ..SnapshotOptions::default()
    };
    capture_focused(
        &mut ScriptedSource::showing(app, title, body),
        &ExclusionPolicy::always_on(),
        &PauseGate::new(),
        &options,
    )
    .expect("capture")
}

/// A tool-execution agent action with an explicit start/end, as the recorder
/// writes into the observed-event timeline.
fn action(id: &str, tool: &str, started: i64) -> ObservedEvent {
    ObservedEvent::with_timestamps(
        id.to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: tool.to_string(),
            args: serde_json::json!({ "fixture": id }),
            result: ToolResult::success("ok"),
            duration_ms: 5,
        },
        at(started),
        Some(at(started + 1)),
        0,
    )
}

/// The scripted session's recorded agent action stream.
fn scripted_timeline() -> ObservedEventTimeline {
    let meta = SessionMetadata::new(
        SESSION_ID.to_string(),
        PathBuf::from("/tmp/sds18-workspace"),
    );
    let mut timeline = ObservedEventTimeline::new(AgentType::MockAgent, meta);
    timeline.push_event(action("act-open-editor", "open_file", 10));
    timeline.push_event(action("act-run-build", "bash", 20));
    timeline.push_event(action("act-open-browser", "open_url", 30));
    timeline
}

/// Open every sealed entry of an archive (after unlock, in chunk/batch order).
fn sealed_entries(archive: &Archive, passphrase: &[u8]) -> Vec<ScreenEntry> {
    let unlocked = archive.unlock(passphrase).expect("unlock");
    let mut out = Vec::new();
    let mut seq = 0u64;
    loop {
        let path = archive.chunks_dir().join(chunk::chunk_file_name(seq));
        let Ok(bytes) = std::fs::read(&path) else {
            break;
        };
        let (_header, entries) =
            chunk::open_chunk(&unlocked.recipient, &bytes).expect("open chunk");
        out.extend(entries);
        seq += 1;
    }
    out
}

/// Count the `.chunk` files an archive has sealed.
fn chunk_count(archive: &Archive) -> usize {
    std::fs::read_dir(archive.chunks_dir())
        .map(|dir| {
            dir.filter_map(std::result::Result::ok)
                .filter(|e| e.file_name().to_str().is_some_and(|n| n.ends_with(".chunk")))
                .count()
        })
        .unwrap_or(0)
}

// ===========================================================================
// The plan's test: a scripted agent session produces archive entries whose
// preceding-action field matches the automation log.
// ===========================================================================

#[test]
fn test_agent_session_archive_links_actions_to_changes() {
    let timeline = scripted_timeline();
    let actions =
        ActionTimeline::from_actions(timeline.iter().map(|e| (e.started_at, e.id.clone())));

    let base = tempfile::tempdir().unwrap();
    let archive = Archive::create(base.path(), TrustMode::AgentSession, USER_PASSPHRASE).unwrap();
    let mut archiver =
        AgentSessionArchiver::new(&archive, SESSION_ID, AgentSessionArchiveOptions::default())
            .unwrap();

    // Three desktop changes, each just after a corresponding agent action:
    // the editor opens (after act-open-editor), the build output appears
    // (after act-run-build), the browser opens (after act-open-browser).
    let changes = [
        (
            15,
            "Editor",
            "main.rs",
            "editor opened file alpha",
            "act-open-editor",
        ),
        (
            25,
            "Terminal",
            "Build",
            "build output bravo appeared",
            "act-run-build",
        ),
        (
            35,
            "Firefox",
            "Docs",
            "browser navigated charlie",
            "act-open-browser",
        ),
    ];
    for (secs, app, title, body, expected) in changes {
        let snapshot = capture(app, title, body);
        let outcome = archiver.record_snapshot(&snapshot, at(secs), &actions).unwrap();
        match outcome {
            RecordOutcome::Recorded {
                preceding_action, ..
            } => assert_eq!(
                preceding_action.as_deref(),
                Some(expected),
                "capture at {secs}s links to the preceding action"
            ),
            RecordOutcome::Skipped(reason) => {
                panic!("the capture should have been recorded: {reason:?}")
            }
        }
    }
    archiver.flush().unwrap();

    // Read the sealed entries back as the launching user and verify the links.
    let entries = sealed_entries(&archive, USER_PASSPHRASE);
    assert_eq!(entries.len(), 3, "one entry per captured change");
    for entry in &entries {
        assert_eq!(
            entry.session.as_deref(),
            Some(SESSION_ID),
            "every entry belongs to the session"
        );
        // The stored link equals the automation log's own answer for the
        // entry's capture instant — the entries carry the real correlation.
        let expected = actions.preceding_action(entry.captured_at);
        assert_eq!(
            entry.preceding_action, expected,
            "the stored preceding-action matches the automation log"
        );
        assert!(expected.is_some(), "each change had a preceding action");
    }
    // Spelt out: the three entries link to the three actions, in order.
    let links: Vec<Option<&str>> = entries.iter().map(|e| e.preceding_action.as_deref()).collect();
    assert_eq!(
        links,
        [
            Some("act-open-editor"),
            Some("act-run-build"),
            Some("act-open-browser")
        ]
    );

    // Non-vacuous negative control: the same captures, correlated against a
    // timeline whose actions all start *after* every capture, link to nothing.
    // So the field reflects a real time-ordered correlation, not a constant: a
    // deliberately mismatched action does not match.
    let mismatched = ActionTimeline::from_actions(
        timeline.iter().map(|e| (e.started_at + Duration::seconds(1_000), e.id.clone())),
    );
    let mismatched_base = tempfile::tempdir().unwrap();
    let mismatched_archive = Archive::create(
        mismatched_base.path(),
        TrustMode::AgentSession,
        USER_PASSPHRASE,
    )
    .unwrap();
    let mut mismatched_archiver = AgentSessionArchiver::new(
        &mismatched_archive,
        SESSION_ID,
        AgentSessionArchiveOptions::default(),
    )
    .unwrap();
    let snapshot = capture("Editor", "main.rs", "editor opened file alpha");
    let outcome = mismatched_archiver.record_snapshot(&snapshot, at(15), &mismatched).unwrap();
    let RecordOutcome::Recorded {
        preceding_action, ..
    } = outcome
    else {
        panic!("recorded");
    };
    assert_eq!(
        preceding_action, None,
        "a capture before every (shifted) action links to nothing — the link is not vacuous"
    );
}

// ===========================================================================
// The agent-session archive is encrypted to the launching user.
// ===========================================================================

#[test]
fn test_agent_session_archive_is_encrypted_to_the_launching_user() {
    // A fresh agent-session archive needs an agent-session key, not a personal
    // one: the archiver refuses the wrong trust mode.
    let base = tempfile::tempdir().unwrap();
    let personal = Archive::create(base.path(), TrustMode::Personal, USER_PASSPHRASE).unwrap();
    assert!(
        AgentSessionArchiver::new(&personal, SESSION_ID, AgentSessionArchiveOptions::default())
            .is_err(),
        "an agent-session archiver must refuse a personal archive"
    );

    let archive = Archive::create(base.path(), TrustMode::AgentSession, USER_PASSPHRASE).unwrap();
    let mut archiver =
        AgentSessionArchiver::new(&archive, SESSION_ID, AgentSessionArchiveOptions::default())
            .unwrap();

    const SECRET: &str = "agent-session-secret-vermilion-6142";
    let actions = ActionTimeline::from_actions([(at(10), "act-1".to_string())]);
    let snapshot = capture(
        "Editor",
        "notes",
        &format!("a note holding {SECRET} inline"),
    );
    archiver.record_snapshot(&snapshot, at(15), &actions).unwrap();
    archiver.flush().unwrap();

    // Ciphertext at rest: the invented secret appears nowhere in the chunk's
    // bytes (neither the sealed body nor the plaintext header).
    let bytes = std::fs::read(archive.chunks_dir().join(chunk::chunk_file_name(0))).unwrap();
    assert!(
        !contains(&bytes, SECRET.as_bytes()),
        "the fixture secret is in the agent-session chunk at rest"
    );

    // A different user's key cannot open the agent-session chunk — the archive
    // is encrypted to the launching user, not shared across users or modes.
    let other_base = tempfile::tempdir().unwrap();
    let other_user = Archive::create(
        other_base.path(),
        TrustMode::AgentSession,
        OTHER_USER_PASSPHRASE,
    )
    .unwrap();
    let other_keys = other_user.unlock(OTHER_USER_PASSPHRASE).unwrap();
    assert!(
        chunk::open_chunk(&other_keys.recipient, &bytes).is_err(),
        "another user's key opened the agent-session chunk"
    );
    assert!(
        chunk::open_chunk(&RecipientKeypair::generate(), &bytes).is_err(),
        "an unrelated keypair opened the agent-session chunk"
    );
    // The personal archive's own key on the same host does not open it either.
    let personal_keys = personal.unlock(USER_PASSPHRASE).unwrap();
    assert!(
        chunk::open_chunk(&personal_keys.recipient, &bytes).is_err(),
        "the personal-mode key opened the agent-session chunk"
    );

    // Non-vacuous: the launching user, after unlock, recovers the secret.
    let entries = sealed_entries(&archive, USER_PASSPHRASE);
    assert_eq!(entries.len(), 1);
    assert!(
        entries[0].text.contains(SECRET),
        "the launching user must recover the entry's content"
    );
    assert_eq!(entries[0].session.as_deref(), Some(SESSION_ID));
}

// ===========================================================================
// Opt-in: a session that did not opt in produces no agent-session entries;
// one that did produces them.
// ===========================================================================

#[test]
fn test_agent_session_archiving_is_opt_in() {
    let actions = ActionTimeline::from_actions([(at(10), "act-1".to_string())]);
    let snapshot = capture("Editor", "main.rs", "an opt-in fixture change");

    // OFF (the default): `for_launch` builds no archiver, so the session seals
    // nothing — the agent-session archive has no entries.
    let off_base = tempfile::tempdir().unwrap();
    let off_archive =
        Archive::create(off_base.path(), TrustMode::AgentSession, USER_PASSPHRASE).unwrap();
    let mut off_archiver = AgentSessionArchiver::for_launch(
        false,
        &off_archive,
        SESSION_ID,
        AgentSessionArchiveOptions::default(),
    )
    .unwrap();
    assert!(
        off_archiver.is_none(),
        "a disabled launch builds no archiver"
    );
    if let Some(archiver) = off_archiver.as_mut() {
        archiver.record_snapshot(&snapshot, at(15), &actions).unwrap();
        archiver.flush().unwrap();
    }
    assert_eq!(
        chunk_count(&off_archive),
        0,
        "archiving off: the session seals no chunks"
    );
    assert!(
        sealed_entries(&off_archive, USER_PASSPHRASE).is_empty(),
        "archiving off: no agent-session entries"
    );

    // ON: the same session seals an entry.
    let on_base = tempfile::tempdir().unwrap();
    let on_archive =
        Archive::create(on_base.path(), TrustMode::AgentSession, USER_PASSPHRASE).unwrap();
    let mut on_archiver = AgentSessionArchiver::for_launch(
        true,
        &on_archive,
        SESSION_ID,
        AgentSessionArchiveOptions::default(),
    )
    .unwrap()
    .expect("an enabled launch builds an archiver");
    on_archiver.record_snapshot(&snapshot, at(15), &actions).unwrap();
    on_archiver.flush().unwrap();
    let entries = sealed_entries(&on_archive, USER_PASSPHRASE);
    assert_eq!(entries.len(), 1, "archiving on: the change is sealed");
    assert_eq!(entries[0].session.as_deref(), Some(SESSION_ID));
    assert_eq!(entries[0].preceding_action.as_deref(), Some("act-1"));
}

/// A naive substring search over bytes.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}
