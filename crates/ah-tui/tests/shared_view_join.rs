// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TUI-level tests for joining a **shared session** read-only from the terminal
//! (`ah session join <permalink>` — Session-Sharing "ah session join" S3).
//!
//! A shared *view* join renders the joined session's structured `SessionEvent`
//! stream (from the auth-free `/s/{id}?st=` SSE route) in the Agent Activity
//! timeline, read-only, with **no native PTY-passthrough view** and a passive
//! "shared session" banner in the footer. These exercise the two seams the
//! launch path relies on, headlessly:
//!
//! 1. **Deps shape.** `build_shared_view_session_deps` produces read-only,
//!    no-native, banner-carrying dependencies.
//! 2. **Event ingestion → render.** `SessionEvent`s fed via
//!    `SwitchableSession::feed_session_event` (the exact call the loop's new
//!    shared-event select arm makes) land as Activity rows and render through the
//!    `TestBackend`; `has_native_view()` stays `false` (no switch affordance) and
//!    the passive banner is drawn.
//!
//! @tag session-sharing tui

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use ah_core::{SessionEvent, ToolStatus};
use ah_recorder::TerminalState;
use ah_rest_api_contract::sharing::{ShareMode, ShareScope, SharedViewDescriptor};
use ah_tui::agent_session_loop::{
    build_shared_view_session_deps, shared_input_banner_label, shared_view_banner_label,
};
use ah_tui::session_viewer_deps::AgentSessionUiMode;
use ah_tui::settings::Settings;
use ah_tui::switchable::{ActiveUi, SwitchableSession};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{
    GutterConfig, SessionViewerMode, SessionViewerViewModel,
};
use ah_tui::view_model::task_execution::AgentActivityRow;
use chrono::Utc;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn view_descriptor(mode: ShareMode, redacted: bool) -> SharedViewDescriptor {
    SharedViewDescriptor {
        session_id: "01ABCSHAREDSESSION".to_string(),
        mode,
        scope: if redacted {
            ShareScope::AnyoneWithLink
        } else {
            ShareScope::OrgMembers
        },
        live: true,
        redacted,
    }
}

fn native_config() -> TerminalConfig {
    TerminalConfig {
        alternate_screen: true,
        mouse_capture: true,
        bracketed_paste: true,
        ..TerminalConfig::minimal()
    }
}

fn activity_config() -> TerminalConfig {
    TerminalConfig {
        alternate_screen: false,
        mouse_capture: false,
        bracketed_paste: true,
        ..TerminalConfig::minimal()
    }
}

fn make_native(width: u16, height: u16) -> SessionViewerViewModel {
    use ah_core::WorkspaceFilesEnumerator;
    use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};

    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(ah_repo::VcsRepo::new(std::path::PathBuf::from(".")).unwrap());
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
    let workspace_terms: Arc<dyn ah_core::WorkspaceTermsEnumerator> = Arc::new(
        ah_core::DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let autocomplete_deps = Arc::new(AutocompleteDependencies {
        workspace_files,
        workspace_workflows,
        workspace_terms,
        settings: Settings::default(),
    });
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &autocomplete_deps,
        "shared-native",
        None,
        &Theme::default(),
    );
    let terminal_state = TerminalState::new_with_scrollback(height, width, 100_000);
    let mut vm = SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal_state)),
        GutterConfig::default(),
        width,
        height,
        autocomplete_deps,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    );
    vm.hide_task_entry();
    vm
}

/// Build a switchable session with `has_native_view = false` (exactly what the
/// shared-view deps produce) and the Activity UI active — the state the shared
/// join loop runs in.
fn make_shared_session(banner: &str) -> SwitchableSession {
    let native = make_native(100, 30);
    let activity = AgentSessionViewModel::new(
        "shared-session",
        Vec::new(),
        24,
        Settings::default(),
        None,
        Theme::default(),
    );
    let mut session = SwitchableSession::new(
        ActiveUi::Activity,
        native,
        activity,
        native_config(),
        activity_config(),
        Settings::default(),
        Theme::default(),
        // No native view for a shared view join.
        false,
    );
    // The loop sets the passive banner via the Activity model's passive label
    // slot (the same slot the ACP label uses); mirror that here.
    session.activity_mut().set_acp_info_label(banner.to_string());
    session
}

fn buffer_text(backend: &TestBackend) -> String {
    let buf = backend.buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf.cell((x, y)).unwrap().symbol());
        }
        out.push('\n');
    }
    out
}

fn thought(text: &str) -> SessionEvent {
    SessionEvent::Thought {
        thought: text.to_string(),
        reasoning: None,
        ts: Utc::now(),
    }
}

fn tool_use(name: &str, exec_id: &str) -> SessionEvent {
    SessionEvent::ToolUse {
        tool_name: name.to_string(),
        tool_args: serde_json::json!({ "path": "/tmp/x" }),
        tool_execution_id: exec_id.to_string(),
        status: ToolStatus::Started,
        ts: Utc::now(),
    }
}

/// Seam 1: the shared-view deps builder produces read-only, no-native,
/// banner-carrying dependencies.
#[test]
fn shared_view_deps_are_read_only_no_native_with_banner() {
    let descriptor = view_descriptor(ShareMode::View, false);
    let (_tx, rx) = crossbeam_channel::unbounded::<SessionEvent>();
    // A `view` join supplies no input sink (`None`) → read-only.
    let deps = build_shared_view_session_deps(
        &descriptor,
        rx,
        Settings::default(),
        Theme::default(),
        None,
    );

    // Starts in the Agent Activity timeline (there is no native view to switch to).
    assert_eq!(deps.ui_mode, AgentSessionUiMode::AgentActivity);
    // Read-only: no prompt sink, no task-entry composer, no keystroke sink, no
    // native PTY stream (S4 re-enables input for suggest/drive).
    assert!(deps.prompt_tx.is_none(), "a view join is read-only");
    assert!(
        !deps.show_task_entry,
        "task-entry composer is hidden for view"
    );
    assert!(deps.keystroke_tx.is_none());
    assert!(deps.live_pty_rx.is_none());
    // The joined event stream is the sole data source.
    assert!(deps.live_session_event_rx.is_some());
    // Bound to the shared session id but with no live Share-popup seam.
    assert_eq!(deps.session_id.as_deref(), Some("01ABCSHAREDSESSION"));
    assert!(deps.session_share_api.is_none());
    // The passive banner names the mode.
    assert_eq!(
        deps.shared_view_banner.as_deref(),
        Some(" viewing shared session · view · live ")
    );
}

/// S4 — a `suggest`/`drive` join re-enables the composer: the deps builder, given
/// an input sink, sets `show_task_entry = true`, wires `prompt_tx` to that sink
/// (so a composed submit reaches the network), and shows the interactive banner.
/// A composed submit (what the loop's TaskEntry handler does — `prompt_tx.send`)
/// arrives on the CLI's input channel.
#[test]
fn shared_suggest_and_drive_deps_enable_composer_and_route_input() {
    for mode in [ShareMode::Suggest, ShareMode::Drive] {
        let descriptor = view_descriptor(mode, false);
        let (_evt_tx, evt_rx) = crossbeam_channel::unbounded::<SessionEvent>();
        // The CLI's composer-submit sink (drained by the input-dispatch thread).
        let (input_tx, mut input_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let deps = build_shared_view_session_deps(
            &descriptor,
            evt_rx,
            Settings::default(),
            Theme::default(),
            Some(input_tx),
        );

        // Composer enabled and its submit sink wired.
        assert!(
            deps.show_task_entry,
            "{mode:?}: the composer is shown for an interactive join"
        );
        let prompt_tx = deps
            .prompt_tx
            .as_ref()
            .unwrap_or_else(|| panic!("{mode:?}: prompt_tx must be wired for an interactive join"));

        // A composed submit (exactly `prompt_tx.send(text)` as the loop does) lands
        // on the CLI's input channel for network dispatch.
        prompt_tx.send("REMOTE_INPUT_TOKEN".to_string()).expect("send composed prompt");
        assert_eq!(
            input_rx.try_recv().ok(),
            Some("REMOTE_INPUT_TOKEN".to_string()),
            "{mode:?}: the composed submit must arrive on the shared-input channel"
        );

        // The interactive banner names the action (driving / suggesting).
        let banner = deps.shared_view_banner.as_deref().unwrap_or("");
        assert!(
            banner.contains(mode.as_str()),
            "{mode:?}: banner names the mode: {banner}"
        );
        let expected_verb = match mode {
            ShareMode::Drive => "driving",
            ShareMode::Suggest => "suggesting",
            ShareMode::View => unreachable!(),
        };
        assert!(
            banner.contains(expected_verb),
            "{mode:?}: interactive banner names the action ({expected_verb}): {banner}"
        );
        // Still no native view / keystroke passthrough — the composer is the input.
        assert!(deps.keystroke_tx.is_none());
        assert!(deps.live_pty_rx.is_none());
    }
}

/// Regression guard: a `drive` descriptor rendered read-only (the CLI's
/// `--read-only` downgrade path supplies no input sink) stays read-only — the
/// composer is hidden and `prompt_tx` is `None` even though the grant is drive.
#[test]
fn read_only_downgrade_keeps_drive_composer_disabled() {
    let descriptor = view_descriptor(ShareMode::Drive, false);
    let (_evt_tx, evt_rx) = crossbeam_channel::unbounded::<SessionEvent>();
    let deps = build_shared_view_session_deps(
        &descriptor,
        evt_rx,
        Settings::default(),
        Theme::default(),
        None,
    );
    assert!(
        deps.prompt_tx.is_none(),
        "--read-only downgrade must not wire the composer sink"
    );
    assert!(
        !deps.show_task_entry,
        "--read-only downgrade must hide the composer"
    );
    // With no input sink the banner is the passive viewing label, not "driving".
    let banner = deps.shared_view_banner.as_deref().unwrap_or("");
    assert!(
        banner.contains("viewing"),
        "read-only banner is the passive viewing label: {banner}"
    );
}

/// The interactive banner names the action + mode, and flags redaction.
#[test]
fn interactive_banner_names_action_mode_and_redaction() {
    let driving = shared_input_banner_label(&view_descriptor(ShareMode::Drive, false));
    assert!(
        driving.contains("driving") && driving.contains("drive"),
        "{driving}"
    );

    let suggesting = shared_input_banner_label(&view_descriptor(ShareMode::Suggest, true));
    assert!(
        suggesting.contains("suggesting") && suggesting.contains("suggest"),
        "{suggesting}"
    );
    assert!(
        suggesting.contains("redacted"),
        "redacted grantee stream is flagged: {suggesting}"
    );
}

/// The banner label notes redaction when the grantee stream is redaction-filtered.
#[test]
fn shared_view_banner_notes_redaction_and_mode() {
    let plain = shared_view_banner_label(&view_descriptor(ShareMode::View, false));
    assert_eq!(plain, " viewing shared session · view · live ");

    let redacted = shared_view_banner_label(&view_descriptor(ShareMode::Drive, true));
    assert!(
        redacted.contains("drive"),
        "banner names the mode: {redacted}"
    );
    assert!(
        redacted.contains("redacted"),
        "external/redacted stream is flagged: {redacted}"
    );
}

/// Seam 2: contract `SessionEvent`s fed into the viewer (the exact
/// `feed_session_event` call the loop's shared-event select arm makes) render as
/// Activity rows; the native switch affordance is NOT drawn and the passive
/// shared-session banner IS present.
#[test]
fn fed_session_events_render_with_banner_and_no_switch_affordance() {
    let descriptor = view_descriptor(ShareMode::View, false);
    let banner = shared_view_banner_label(&descriptor);
    let mut session = make_shared_session(&banner);

    assert!(
        !session.has_native_view(),
        "a shared view join has no native view (switch affordance suppressed)"
    );

    // Feed a Thought + a ToolUse, exactly as the loop's select arm does for each
    // event decoded from the shared SSE stream.
    assert!(session.feed_session_event(&thought("REMOTE_THOUGHT_TOKEN")));
    assert!(session.feed_session_event(&tool_use("grep_search", "exec-1")));

    // (a) The events became Activity rows.
    let rows = session.activity_rows();
    assert!(
        rows.iter().any(|r| matches!(
            r,
            AgentActivityRow::AgentThought { thought } if thought.contains("REMOTE_THOUGHT_TOKEN")
        )),
        "the fed Thought must appear as an AgentThought row; rows: {rows:?}"
    );
    assert!(
        rows.iter()
            .any(|r| matches!(r, AgentActivityRow::ToolUse { tool_execution_id, .. } if tool_execution_id == "exec-1")),
        "the fed ToolUse must appear as a ToolUse row; rows: {rows:?}"
    );

    // Render the Activity view.
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    session.render(&mut terminal).unwrap();
    let text = buffer_text(terminal.backend());

    // (a, rendered) the fed thought text is visible.
    assert!(
        text.contains("REMOTE_THOUGHT_TOKEN"),
        "the shared session's thought should render; got:\n{text}"
    );
    // (b) NO native switch affordance is drawn (has_native_view = false).
    assert!(
        !text.contains("Switch to"),
        "no runtime switch affordance for a no-native shared view; got:\n{text}"
    );
    // (c) The passive shared-session banner is present.
    assert!(
        text.contains("viewing shared session"),
        "the passive shared-session banner should render in the footer; got:\n{text}"
    );
}
