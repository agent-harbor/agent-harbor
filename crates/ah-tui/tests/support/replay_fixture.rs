// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An `.ahr` replay viewer over a real recording, for the tests of its leader
//! and its version popup (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ9,
//! `specs/Session-Viewer-Status-Bar.md` § Version popup, "In a replay").
//!
//! The recording is written with the recorder's own writer (`AhrWriter`): the
//! agent's terminal output as `Data` records, the `session_metadata` event
//! the recorder writes for its launch (`ah_tui::record::session_metadata_event`
//! over parsed `RecordArgs`, encoded as the recorder's
//! `write_session_event_record` encodes it, an `EVENT_TAG_SESSION_INFO`
//! `AgentEvent` record), and usage records as `AgentEvent` records. It is read
//! back by `replay_ahr_file`, and the viewer is built by the same functions
//! `ah agent replay --viewer` runs (`ah_tui::replay::replay_view_model`,
//! `ah_tui::replay::configure_replay_viewer`). Nothing is mocked; the
//! terminal is ratatui's `TestBackend`.
//!
//! Included with `#[path]` by the binaries that need it.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use ah_recorder::format::{
    EVENT_TAG_SESSION_INFO, RecAgentEvent, RecData, Record, session_event_kind_tag,
};
use ah_recorder::writer::{AhrWriter, WriterConfig};
use ah_rest_api_contract::SessionEvent;
use ah_tui::ReplayViewer;
use ah_tui::settings::Settings;
use ah_tui::theme::Theme;
use ah_tui::view_model::version_popup::VersionSources;
use ah_tui::viewer::ViewerConfig;
use clap::Parser;

/// `ah --version`'s line after `ah ` for a development build: the version
/// handed to the viewer as `ah agent replay` hands it.
pub const DEV_LINE: &str =
    "0.6.17-dev+a1b2c3d.status-bar (debug, 2026-11-15, channel dev, checkout 0123456789ab)";

/// What the version item shows for [`DEV_LINE`]: the version without its
/// build metadata.
pub const DEV_ITEM: &str = "0.6.17-dev";

/// The `RecordArgs` of a launch of `agent` whose launcher probed `version`,
/// parsed as the launcher's command line hands them to the recorder.
pub fn record_args(agent: &str, version: Option<&str>) -> ah_tui::record::RecordArgs {
    let mut argv = vec!["record", "--agent-software", agent];
    if let Some(version) = version {
        argv.extend(["--agent-version", version]);
    }
    argv.extend(["--", agent]);
    ah_tui::record::RecordArgs::try_parse_from(argv).expect("the recorder's arguments parse")
}

/// What a recording holds.
#[derive(Default)]
pub struct Recording<'a> {
    /// Lines of terminal output.
    pub lines: usize,
    /// The launch whose `session_metadata` event the recording starts with;
    /// `None` writes no such event.
    pub launch: Option<&'a ah_tui::record::RecordArgs>,
    /// Further contract events (usage records), in order.
    pub events: &'a [SessionEvent],
}

/// Write `recording` at `path` with the recorder's writer.
pub fn write_recording(path: &Path, recording: &Recording<'_>) {
    let config = WriterConfig::default().with_brotli_quality(0);
    let mut writer = AhrWriter::create(path, config).expect("create the recording");
    let mut ts = 1u64;
    let mut index = 0u32;
    if let Some(args) = recording.launch {
        let event = ah_tui::record::session_metadata_event(args)
            .expect("a launch that names its agent has a session_metadata event");
        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                ts,
                index,
                EVENT_TAG_SESSION_INFO,
                serde_json::to_vec(&event).expect("event JSON"),
            )))
            .expect("session_metadata");
        ts += 1;
        index += 1;
    }
    let output: String = (0..recording.lines).map(|n| format!("recorded line {n}\r\n")).collect();
    writer
        .append_record(Record::Data(RecData::new(ts, 0, output.into_bytes())))
        .expect("data");
    ts += 1;
    for event in recording.events {
        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                ts,
                index,
                session_event_kind_tag(event),
                serde_json::to_vec(event).expect("event JSON"),
            )))
            .expect("agent event");
        ts += 1;
        index += 1;
    }
    writer.finalize().expect("finalize the recording");
}

/// A replay viewer over the recording at `path`, as `ah agent replay
/// --viewer` builds it with `settings` and the version line `ah_version`.
/// The version popup asks the daemon of `daemon_pid_file` for its hubs (a
/// path where no PID file is reads as no daemon), never this host's.
pub async fn replay_viewer(
    path: &Path,
    settings: &Settings,
    ah_version: Option<&str>,
    daemon_pid_file: PathBuf,
) -> (ReplayViewer, ViewerConfig) {
    let replayed = ah_recorder::replay_ahr_file(path).expect("replay the recording");
    let (view_model, config) = ah_tui::replay::replay_view_model(&replayed);
    let mut viewer = ReplayViewer::new(view_model, Theme::default());
    ah_tui::replay::configure_replay_viewer(&mut viewer, &replayed.events, settings, ah_version)
        .await;
    let sources = viewer.context().version_popup().sources().clone();
    viewer.set_version_sources(VersionSources {
        daemon_pid_file: Some(daemon_pid_file),
        ..sources
    });
    ah_tui::viewer::update_row_metadata_with_autofollow(viewer.view_model_mut(), &config);
    (viewer, config)
}

/// Close the instruction overlay the replay viewer opens with
/// (`SessionViewerMode::SessionReview`), with the keys a user presses: `Esc`
/// closes it and arms the exit confirmation, and a key the viewer does not
/// use (`x`) disarms it. The overlay takes the leader while it has the focus
/// (LRK-AREQ9; issues/2026-11-17-the-replay-viewer-opens-with-its-instruction-overlay-focused-so-its-leader-does-nothing-until-esc.org).
pub fn close_startup_overlay(viewer: &mut ReplayViewer) {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    assert!(
        viewer.view_model().task_entry_visible,
        "the replay viewer opens with its instruction overlay"
    );
    viewer.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    viewer.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    let view_model = viewer.view_model();
    assert!(!view_model.task_entry_visible, "Esc closed the overlay");
    assert!(!view_model.exit_confirmation_armed, "x disarmed the exit");
}
