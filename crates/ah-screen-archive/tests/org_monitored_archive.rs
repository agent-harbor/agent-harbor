// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS19: organization-monitored capture is encrypted to an organization key
//! the vendor never holds, the organization and personal archives on the same
//! machine are mutually unreadable, and capture is gated on a persistent,
//! non-covert indicator — removing the indicator stops capture.
//!
//! # Mock justification
//!
//! None of the security-relevant code is mocked. The tests drive the **real**
//! SDS15 capture building block (`ah_screen_activity::snapshot::capture_focused`)
//! through a scripted `SnapshotSource` — the same stand-in the SDS15, SDS16 and
//! SDS18 tests use, and for the same reason: a desktop cannot be made to
//! present a scripted sequence of windows deterministically on cue, and a real
//! desktop (Xvfb + GuiAssert) is exercised end to end by SDS15's own
//! `capture_building_blocks.rs`. The exclusion engine, the snapshot assembly,
//! the entry conversion, the real `ah-vault-crypto` sealing and the chained
//! chunk writer are all the real code, and the per-trust-mode X25519 keypairs
//! and sealed-box envelopes are the real crypto — the mutual-unreadability
//! assertions are a genuine cross-key negative control, not a comparison of
//! structs.
//!
//! The **only** thing abstracted is the on-screen indicator's liveness: the
//! actual persistent overlay widget on every physical display is GUI/platform
//! work (outstanding), so the indicator is driven through the real
//! `LivenessToken` seam the archiver consults — a genuine shared flag the
//! overlay would raise while it paints. The test lowers the token to model the
//! indicator being removed; the gate the token feeds is the real production
//! code path.
//!
//! Every account, passphrase, secret and captured text is an invented fixture
//! (no real credential). The archives live in a `TempDir`, never the real
//! `$HOME`/XDG state, and no real daemon, keyring, display or session bus is
//! touched. Secrets are checked by substring/absence over bytes; no key
//! material or passphrase is printed.

use ah_desktop_guiassert::contract::{Node, TreeData, Window};
use ah_screen_activity::exclusions::{ExclusionPolicy, PauseGate};
use ah_screen_activity::snapshot::{
    Snapshot, SnapshotOptions, SnapshotSource, SourceError, capture_focused,
};
use ah_screen_archive::{
    Archive, ChunkWriter, LivenessToken, MonitoredOutcome, OrgMonitorOptions, OrgMonitoredArchiver,
    ScreenEntry, TrustMode, chunk,
};
use ah_vault_crypto::wrap::RecipientKeypair;
use chrono::{DateTime, Duration, Utc};

/// The organization's archive passphrase (stands for the admin-held key
/// custody). Invented; not a real credential.
const ORG_PASSPHRASE: &[u8] = b"sds19-organization-archive-passphrase";
/// The monitored user's personal archive passphrase. Invented.
const PERSONAL_PASSPHRASE: &[u8] = b"sds19-personal-archive-passphrase";

/// A fixed epoch instant `secs` seconds after the UNIX epoch.
fn at(secs: i64) -> DateTime<Utc> {
    DateTime::<Utc>::UNIX_EPOCH + Duration::seconds(secs)
}

/// A scripted source presenting one focused window whose single label carries
/// `body`. Pixels and OCR are never requested in these tests.
struct ScriptedSource {
    window: Window,
    tree: TreeData,
}

impl ScriptedSource {
    fn showing(app: &str, title: &str, body: &str) -> Self {
        let label = Node {
            path: "/app[1]/window[0]/label[0]".into(),
            role: "label".into(),
            native_role: "label".into(),
            name: Some(body.into()),
            value: None,
            text: Some(body.into()),
            description: None,
            bounds: Some([10, 10, 380, 24]),
            states: vec!["visible".to_string()],
            actions: Vec::new(),
            child_count: 0,
            children: Vec::new(),
        };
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
            children: vec![label],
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

/// Seal one captured change straight into an archive through the raw SDS16
/// chunk writer (the personal archive has no dedicated archiver — SDS16 writes
/// it with `Archive::writer`). Returns the written chunk's bytes on disk.
fn seal_one(archive: &Archive, captured_at: DateTime<Utc>, snapshot: &Snapshot) -> Vec<u8> {
    let entry = ScreenEntry::from_snapshot(snapshot, captured_at, None, None, None)
        .expect("a captured snapshot becomes an entry");
    let mut writer: ChunkWriter = archive.writer().expect("writer");
    let chunk_ref = writer.append(&[entry], captured_at, captured_at).expect("append");
    std::fs::read(&chunk_ref.path).expect("read sealed chunk")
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

/// A naive substring search over bytes.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

// ===========================================================================
// The org-monitored archive is encrypted to the organization key, and the
// organization and personal archives on the same machine are mutually
// unreadable.
// ===========================================================================

#[test]
fn test_org_and_personal_archives_are_mutually_unreadable() {
    // One machine root holds both the organization's archive and the user's
    // personal archive (distinct sub-directories, distinct X25519 keys).
    let base = tempfile::tempdir().unwrap();
    let org = Archive::create(base.path(), TrustMode::OrgMonitored, ORG_PASSPHRASE).unwrap();
    let personal = Archive::create(base.path(), TrustMode::Personal, PERSONAL_PASSPHRASE).unwrap();

    // The two archives have genuinely different recipient keys.
    assert_ne!(
        org.recipient_public_bytes(),
        personal.recipient_public_bytes(),
        "the organization and personal archives must not share a key"
    );

    const ORG_SECRET: &str = "org-monitored-secret-cobalt-7731";
    const PERSONAL_SECRET: &str = "personal-secret-amber-4409";

    // Seal an org-monitored capture (through the gated archiver, indicator up)
    // and a personal capture (through the raw SDS16 writer).
    let indicator = LivenessToken::raised();
    let mut org_archiver = OrgMonitoredArchiver::new(
        &org,
        indicator,
        OrgMonitorOptions {
            max_entries_per_chunk: 1,
            ..OrgMonitorOptions::default()
        },
    )
    .unwrap();
    let org_snapshot = capture(
        "Monitor",
        "work",
        &format!("an org note holding {ORG_SECRET}"),
    );
    let outcome = org_archiver.record_snapshot(&org_snapshot, at(100)).unwrap();
    assert!(
        matches!(
            outcome,
            MonitoredOutcome::Recorded {
                flushed: Some(_),
                ..
            }
        ),
        "the org capture should have sealed a chunk with the indicator present"
    );
    let org_bytes = std::fs::read(org.chunks_dir().join(chunk::chunk_file_name(0))).unwrap();

    let personal_snapshot = capture(
        "Personal",
        "diary",
        &format!("a private note holding {PERSONAL_SECRET}"),
    );
    let personal_bytes = seal_one(&personal, at(100), &personal_snapshot);

    // Ciphertext at rest: neither secret is in either chunk's bytes.
    assert!(!contains(&org_bytes, ORG_SECRET.as_bytes()));
    assert!(!contains(&personal_bytes, PERSONAL_SECRET.as_bytes()));

    // Recover the private keys the way their holders would.
    let org_keys = org.unlock(ORG_PASSPHRASE).unwrap();
    let personal_keys = personal.unlock(PERSONAL_PASSPHRASE).unwrap();

    // Positive controls: each key opens its own archive and recovers its own
    // secret — so the negative controls below are not vacuous.
    let (_h, org_entries) = chunk::open_chunk(&org_keys.recipient, &org_bytes).unwrap();
    assert_eq!(org_entries.len(), 1);
    assert!(
        org_entries[0].text.contains(ORG_SECRET),
        "the organization recovers its own entry"
    );
    let (_h, personal_entries) =
        chunk::open_chunk(&personal_keys.recipient, &personal_bytes).unwrap();
    assert_eq!(personal_entries.len(), 1);
    assert!(
        personal_entries[0].text.contains(PERSONAL_SECRET),
        "the user recovers their own entry"
    );

    // The negative control: crossing the keys fails to open either chunk.
    assert!(
        chunk::open_chunk(&org_keys.recipient, &personal_bytes).is_err(),
        "the organization key opened the user's personal archive"
    );
    assert!(
        chunk::open_chunk(&personal_keys.recipient, &org_bytes).is_err(),
        "the user's personal key opened the organization archive"
    );
    // And an unrelated key opens neither.
    assert!(chunk::open_chunk(&RecipientKeypair::generate(), &org_bytes).is_err());
    assert!(chunk::open_chunk(&RecipientKeypair::generate(), &personal_bytes).is_err());
}

// ===========================================================================
// Capture is gated on the persistent indicator: present → a capture seals a
// chunk; removed → a subsequent capture seals nothing, and the stop is
// observable.
// ===========================================================================

#[test]
fn test_org_monitoring_indicator_required() {
    // An org-monitored archiver refuses a non-org archive: a monitored capture
    // is always encrypted to the organization key.
    let base = tempfile::tempdir().unwrap();
    let personal = Archive::create(base.path(), TrustMode::Personal, PERSONAL_PASSPHRASE).unwrap();
    assert!(
        OrgMonitoredArchiver::new(
            &personal,
            LivenessToken::raised(),
            OrgMonitorOptions::default()
        )
        .is_err(),
        "an org-monitored archiver must refuse a personal archive"
    );

    let org = Archive::create(base.path(), TrustMode::OrgMonitored, ORG_PASSPHRASE).unwrap();
    // One entry per chunk, so a recorded capture seals a chunk immediately and
    // a halted capture is plainly visible as "no new chunk".
    let options = OrgMonitorOptions {
        max_entries_per_chunk: 1,
        ..OrgMonitorOptions::default()
    };
    let indicator = LivenessToken::raised();
    let mut archiver = OrgMonitoredArchiver::new(&org, indicator.clone(), options).unwrap();

    // Indicator present: the capture is recorded and seals a chunk.
    let first = capture("Monitor", "work", "the first monitored change");
    let outcome = archiver.record_snapshot(&first, at(10)).unwrap();
    assert!(
        matches!(
            outcome,
            MonitoredOutcome::Recorded {
                flushed: Some(_),
                ..
            }
        ),
        "with the indicator present a capture seals a chunk, got {outcome:?}"
    );
    assert_eq!(chunk_count(&org), 1, "one chunk after the first capture");
    assert!(!archiver.halted());

    // Remove the indicator (the overlay process is gone / its handle dropped).
    indicator.lower();

    // A subsequent capture produces NO new chunk — capture has stopped — and
    // the stop is observable (a distinct Halted outcome, not a silent no-op).
    let second = capture(
        "Monitor",
        "work",
        "a change after the indicator was removed",
    );
    let outcome = archiver.record_snapshot(&second, at(20)).unwrap();
    assert_eq!(
        outcome,
        MonitoredOutcome::Halted,
        "removing the indicator must halt capture observably"
    );
    assert!(archiver.halted(), "the halt latches");
    assert_eq!(
        chunk_count(&org),
        1,
        "no new chunk is sealed once the indicator is gone"
    );

    // The halt latches: even if the indicator is raised again, the ended
    // monitoring session does not quietly resume.
    indicator.raise();
    let third = capture("Monitor", "work", "a change after the indicator came back");
    assert_eq!(
        archiver.record_snapshot(&third, at(30)).unwrap(),
        MonitoredOutcome::Halted,
        "a re-raised indicator does not silently resume a halted session"
    );
    assert_eq!(chunk_count(&org), 1, "still no new chunk after re-raise");

    // Non-vacuous control: the identical second capture, on a fresh archiver
    // whose indicator stays present, DOES seal a chunk — so the stop above was
    // caused by the removed indicator, not by anything about the snapshot.
    let control_base = tempfile::tempdir().unwrap();
    let control =
        Archive::create(control_base.path(), TrustMode::OrgMonitored, ORG_PASSPHRASE).unwrap();
    let mut control_archiver = OrgMonitoredArchiver::new(
        &control,
        LivenessToken::raised(),
        OrgMonitorOptions {
            max_entries_per_chunk: 1,
            ..OrgMonitorOptions::default()
        },
    )
    .unwrap();
    control_archiver.record_snapshot(&first, at(10)).unwrap();
    let control_outcome = control_archiver.record_snapshot(&second, at(20)).unwrap();
    assert!(
        matches!(
            control_outcome,
            MonitoredOutcome::Recorded {
                flushed: Some(_),
                ..
            }
        ),
        "with the indicator kept present the same second capture seals a chunk"
    );
    assert_eq!(
        chunk_count(&control),
        2,
        "the control sealed both captures — the gate, not the snapshot, stopped capture"
    );

    // What was sealed before the halt is the organization's, and recoverable
    // with the organization key only.
    let org_bytes = std::fs::read(org.chunks_dir().join(chunk::chunk_file_name(0))).unwrap();
    let org_keys = org.unlock(ORG_PASSPHRASE).unwrap();
    let (_h, entries) = chunk::open_chunk(&org_keys.recipient, &org_bytes).unwrap();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].text.contains("the first monitored change"));
    // Agent-session metadata belongs to another trust mode, never here.
    assert_eq!(entries[0].session, None);
    assert_eq!(entries[0].preceding_action, None);
}

// ===========================================================================
// `for_policy`: a machine the organization does not monitor builds no archiver
// and writes nothing; one it does seals under the gate.
// ===========================================================================

#[test]
fn org_monitoring_is_built_only_when_policy_enables_it() {
    let base = tempfile::tempdir().unwrap();
    let org = Archive::create(base.path(), TrustMode::OrgMonitored, ORG_PASSPHRASE).unwrap();
    let snapshot = capture("Monitor", "work", "a policy-gated change");

    // Policy off: no archiver, so nothing is sealed.
    let off = OrgMonitoredArchiver::for_policy(
        false,
        &org,
        LivenessToken::raised(),
        OrgMonitorOptions::default(),
    )
    .unwrap();
    assert!(
        off.is_none(),
        "a machine with monitoring off builds no archiver"
    );
    assert_eq!(chunk_count(&org), 0);

    // Policy on: the archiver seals under the indicator gate.
    let mut on = OrgMonitoredArchiver::for_policy(
        true,
        &org,
        LivenessToken::raised(),
        OrgMonitorOptions {
            max_entries_per_chunk: 1,
            ..OrgMonitorOptions::default()
        },
    )
    .unwrap()
    .expect("monitoring on builds an archiver");
    on.record_snapshot(&snapshot, at(10)).unwrap();
    assert_eq!(chunk_count(&org), 1);
}
