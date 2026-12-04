// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Viewer-UI-Extensions M2 — runtime switch between the native
//! SessionViewer TUI and the Agent Activity UI.
//!
//! Layers exercised (per `docs/contributors/Designing-Automated-Tests.md`):
//! - **Lowest-layer unit** — the pure resolution / terminal-reconfiguration
//!   algorithms (`initial_active_ui`, `reconfigure_terminal` +
//!   `TerminalModes`), driven with a recording terminal-switch double so no TTY
//!   is required (`test_initial_view_resolves_from_ui_style_flag_and_config`,
//!   `test_runtime_switch_is_idempotent_and_terminal_safe`).
//! - **Higher layer** — the real `SwitchableSession` co-owning both view models:
//!   toggling via the bound keyboard operation and a rendered footer hit-zone
//!   click, and driving a scenario mid-session (feed PTY bytes + SessionEvents,
//!   toggle both ways, assert both views stay correct)
//!   (`test_runtime_switch_preserves_both_models_hydrated`,
//!   `test_toggle_keyboard_and_footer_click_switch_active_ui`,
//!   `e2e_runtime_switch_mid_session_keeps_views_correct`).
//! - **Live recorder** — the session the live `ah agent record` viewer builds
//!   (`SwitchableSession::for_live_recording`) offers the switch (a click
//!   target; its key follows the leader, whose caption the status row shows,
//!   `specs/ah-agent-record.md` §6.0.5), names the recorded agent, stays
//!   hydrated while hidden and never changes the live terminal modes
//!   (`live_record_session_offers_switch_and_keeps_live_terminal_modes`,
//!   `live_record_session_honours_toggle_key_override`,
//!   `live_record_session_status_row_names_the_leader`; the leader key itself
//!   is in `live_recorder_leader_key.rs`). The real binary in a
//!   real terminal is covered by `ah-cli`'s
//!   `recorder_live_view_switches_to_agent_activity_and_back`.
//!
//! The `e2e_*` test drives the **real** `SwitchableSession` render/input/toggle
//! machinery — the exact code the production `run_session_viewer` loop runs —
//! with injected keys/events and a computed footer-click cell, rendering to a
//! `TestBackend`. A real-PTY `tui-testing` spawn is intentionally *not* used
//! here: the mock-agent session that `tui-testing` would launch produces only a
//! structured event stream (no recorded native PTY), so the native half of the
//! switch would be empty and the assertion would be vacuous. Driving the loop
//! core directly gives a deterministic, non-vacuous end-to-end assertion that
//! both views stay correct across a mid-session toggle via **both** the keyboard
//! shortcut and a footer click.

use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::sync::Arc;

use ah_domain_types::AgentUiStyle;
use ah_recorder::{InMemoryLineIndex, TerminalState};
use ah_tui::settings::Settings;
use ah_tui::switchable::{
    ActiveUi, SwitchKeyOutcome, SwitchMouseOutcome, SwitchableSession, TerminalModeSwitch,
    TerminalModes, WriterModeSwitch, initial_active_ui, reconfigure_terminal,
};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use ah_tui::view_model::task_execution::AgentActivityRow;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

// ---------------------------------------------------------------------------
// Test doubles / helpers
// ---------------------------------------------------------------------------

/// A [`TerminalModeSwitch`] that records every mode change instead of touching a
/// real terminal, so idempotent + leak-free reconfiguration can be asserted
/// headlessly.
#[derive(Default)]
struct RecordingSwitch {
    ops: Vec<(&'static str, bool)>,
}

impl TerminalModeSwitch for RecordingSwitch {
    fn set_alternate_screen(&mut self, on: bool) -> io::Result<()> {
        self.ops.push(("alt", on));
        Ok(())
    }
    fn set_mouse_capture(&mut self, on: bool) -> io::Result<()> {
        self.ops.push(("mouse", on));
        Ok(())
    }
    fn set_bracketed_paste(&mut self, on: bool) -> io::Result<()> {
        self.ops.push(("paste", on));
        Ok(())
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
    let settings = Settings::default();
    let workspace_terms: Arc<dyn ah_core::WorkspaceTermsEnumerator> = Arc::new(
        ah_core::DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let autocomplete_deps = Arc::new(AutocompleteDependencies {
        workspace_files,
        workspace_workflows,
        workspace_terms,
        settings,
    });
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &autocomplete_deps,
        "switch-native",
        None,
        &Theme::default(),
    );
    let terminal_state = TerminalState::new_with_scrollback(height, width, 100_000);
    SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal_state)),
        width,
        height,
        autocomplete_deps,
        SessionViewerMode::SessionReview,
        Theme::default(),
    )
}

fn make_session(active: ActiveUi) -> SwitchableSession {
    make_session_with_native_view(active, true)
}

/// Build a switchable session, choosing whether it advertises a native
/// third-party TUI. `has_native_view == false` models a structured-only session
/// (e.g. the ACP interactive path) that seeds no recorded PTY: the runtime switch
/// affordance must be suppressed and the toggle inert.
fn make_session_with_native_view(active: ActiveUi, has_native_view: bool) -> SwitchableSession {
    let native = make_native(100, 30);
    let activity = AgentSessionViewModel::new(
        "switch-session",
        Vec::new(),
        20,
        Settings::default(),
        None,
        Theme::default(),
    );
    SwitchableSession::new(
        active,
        native,
        activity,
        native_config(),
        activity_config(),
        Settings::default(),
        Theme::default(),
        has_native_view,
    )
}

fn thought(text: &str) -> ah_core::SessionEvent {
    ah_core::SessionEvent::Thought {
        thought: text.to_string(),
        reasoning: None,
        ts: chrono::Utc::now(),
    }
}

fn f4() -> KeyEvent {
    KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE)
}

/// A main request's usage record (LRC-AREQ1) of `tokens` uncached input
/// tokens on a 200K-window model: the live feed `N% ctx` is built from.
fn main_request(id: &str, tokens: u64) -> ah_rest_api_contract::SessionEvent {
    ah_rest_api_contract::SessionEvent::LlmUsage(ah_rest_api_contract::SessionLlmUsageEvent {
        request_id: id.as_bytes().to_vec(),
        role: b"main".to_vec(),
        model: b"claude-sonnet-4-5".to_vec(),
        usage: Some(std::sync::Arc::new(ah_rest_api_contract::TokenUsage {
            input_tokens: Some(tokens),
            output_tokens: Some(0),
            ..ah_rest_api_contract::TokenUsage::default()
        })),
        source: b"local-proxy".to_vec(),
        completed_at_ms: 1,
        ..Default::default()
    })
}

fn rows_contain(rows: &[AgentActivityRow], needle: &str) -> bool {
    rows.iter().any(|r| format!("{r:?}").contains(needle))
}

fn native_dump(session: &SwitchableSession) -> String {
    let ts = session.native().recording_terminal_state.borrow();
    let total = ts.total_output_lines_in_memory();
    (0..total)
        .map(|i| ts.line_content(InMemoryLineIndex(i)))
        .collect::<Vec<_>>()
        .join("\n")
}

fn buffer_string(terminal: &Terminal<TestBackend>) -> String {
    let buffer = terminal.backend().buffer();
    let area = buffer.area();
    let mut out = String::new();
    for y in 0..area.height {
        for x in 0..area.width {
            out.push(buffer.cell((x, y)).unwrap().symbol().chars().next().unwrap_or(' '));
        }
        out.push('\n');
    }
    out
}

// ---------------------------------------------------------------------------
// test_initial_view_resolves_from_ui_style_flag_and_config
// ---------------------------------------------------------------------------

#[test]
fn test_initial_view_resolves_from_ui_style_flag_and_config() {
    // 1. The explicit `--agent-activity-ui` flag wins over everything.
    assert_eq!(
        initial_active_ui(true, Some(AgentUiStyle::Native), Some("native")),
        ActiveUi::Activity,
        "activity flag selects the Activity UI regardless of style/config"
    );

    // 2. With no flag, `--agent-ui-style` decides and beats config.
    assert_eq!(
        initial_active_ui(false, Some(AgentUiStyle::Ah), Some("native")),
        ActiveUi::Activity,
        "ui-style=ah selects Activity even when config says native"
    );
    assert_eq!(
        initial_active_ui(false, Some(AgentUiStyle::Native), Some("ah")),
        ActiveUi::Native,
        "ui-style=native selects Native even when config says ah"
    );

    // 3. With neither flag nor style, the config string decides.
    assert_eq!(
        initial_active_ui(false, None, Some("ah")),
        ActiveUi::Activity,
        "config agent-ui-style=ah selects Activity"
    );
    assert_eq!(
        initial_active_ui(false, None, Some("agent-harbor")),
        ActiveUi::Activity,
        "config agent-ui-style=agent-harbor alias selects Activity"
    );
    assert_eq!(
        initial_active_ui(false, None, Some("native")),
        ActiveUi::Native,
        "config agent-ui-style=native selects Native"
    );

    // 4. Nothing configured / unrecognized config → native default.
    assert_eq!(initial_active_ui(false, None, None), ActiveUi::Native);
    assert_eq!(
        initial_active_ui(false, None, Some("bogus")),
        ActiveUi::Native,
        "an unparseable config value falls back to the native default"
    );

    // The other UI is still reachable at runtime from whatever starts active:
    // a single toggle flips to the other view, and two toggles return.
    for start in [ActiveUi::Native, ActiveUi::Activity] {
        assert_ne!(start, start.toggled(), "toggle must reach the other view");
        assert_eq!(
            start.toggled().toggled(),
            start,
            "double toggle is identity"
        );
    }
}

// ---------------------------------------------------------------------------
// test_runtime_switch_is_idempotent_and_terminal_safe
// ---------------------------------------------------------------------------

#[test]
fn test_runtime_switch_is_idempotent_and_terminal_safe() {
    let native = TerminalModes::from_config(&native_config());
    let activity = TerminalModes::from_config(&activity_config());

    // Start from a clean terminal and apply the initial (activity) setup so the
    // recording double sees every enable, mirroring `setup_terminal`.
    let mut switch = RecordingSwitch::default();
    let mut current = TerminalModes::all_off();
    reconfigure_terminal(&mut switch, &mut current, &activity).unwrap();
    assert_eq!(current, activity);

    // Toggle native<->activity many times. Each reconfiguration applies only the
    // diff, so after an even number of toggles we are back at the activity modes
    // with nothing drifting.
    for i in 0..8 {
        let target = if i % 2 == 0 { native } else { activity };
        reconfigure_terminal(&mut switch, &mut current, &target).unwrap();
    }
    assert_eq!(
        current, activity,
        "even number of toggles returns to the starting modes"
    );

    // Idempotency: re-applying the same target performs no further ops.
    let ops_before = switch.ops.len();
    reconfigure_terminal(&mut switch, &mut current, &activity).unwrap();
    assert_eq!(
        switch.ops.len(),
        ops_before,
        "re-applying identical modes must be a no-op"
    );

    // Terminal-safe teardown: after the final cleanup to all-off, no mode leaks,
    // and every enable was matched by exactly one disable (no dangling
    // alternate-screen / mouse-capture / bracketed-paste state).
    reconfigure_terminal(&mut switch, &mut current, &TerminalModes::all_off()).unwrap();
    assert!(
        !current.any_on(),
        "no leaked alternate-screen/mouse-capture/bracketed-paste mode after cleanup"
    );
    for mode in ["alt", "mouse", "paste"] {
        let enables = switch.ops.iter().filter(|(m, on)| *m == mode && *on).count();
        let disables = switch.ops.iter().filter(|(m, on)| *m == mode && !*on).count();
        assert_eq!(
            enables, disables,
            "mode `{mode}` enable/disable counts must balance (no leak)"
        );
    }

    // The same guarantees hold when driving the real `SwitchableSession::toggle`
    // path: repeated toggles flip the active view and never leave the modes in an
    // inconsistent state.
    let mut session = make_session(ActiveUi::Activity);
    let mut sw = RecordingSwitch::default();
    for _ in 0..4 {
        session.toggle(&mut sw).unwrap();
    }
    assert_eq!(
        session.active(),
        ActiveUi::Activity,
        "even toggles return to the initial active view"
    );
    assert_eq!(
        session.modes(),
        TerminalModes::from_config(&activity_config()),
        "modes restored to the active UI's config after even toggles"
    );
    session.toggle(&mut sw).unwrap();
    assert_eq!(session.active(), ActiveUi::Native);
    assert_eq!(
        session.modes(),
        TerminalModes::from_config(&native_config())
    );
}

// ---------------------------------------------------------------------------
// test_runtime_switch_preserves_both_models_hydrated
// ---------------------------------------------------------------------------

/// The live recorder's switch (`WriterModeSwitch`) writes the mode changes to
/// the writer it is given — the live relay's queued terminal output — rather
/// than to stdout, so they stay in order with the frames and never wait for a
/// terminal that stops draining (`specs/ah-agent-record.md` § "Relay
/// guarantees").
#[test]
fn writer_mode_switch_writes_the_mode_changes_to_its_writer() {
    let native = TerminalModes::from_config(&native_config());
    let activity = TerminalModes::from_config(&activity_config());
    let mut output = Vec::new();
    let mut current = native;
    reconfigure_terminal(&mut WriterModeSwitch(&mut output), &mut current, &activity).unwrap();
    assert_eq!(current, activity);
    let written = String::from_utf8(output).expect("escape sequences");
    assert!(
        written.contains("\x1b[?1049l"),
        "leaves the alternate screen: {written:?}"
    );
    assert!(
        written.contains("\x1b[?1000l"),
        "releases the mouse: {written:?}"
    );
    assert!(
        !written.contains("2004"),
        "bracketed paste is unchanged: {written:?}"
    );
}

#[test]
fn test_runtime_switch_preserves_both_models_hydrated() {
    let mut session = make_session(ActiveUi::Native);
    let mut sw = RecordingSwitch::default();

    // Native is active. Feed PTY bytes (native source) AND a SessionEvent — the
    // hidden Agent Activity model must ingest the event even though it is not
    // rendered.
    session.feed_pty_bytes(b"alpha line one\r\n");
    session.feed_session_event(&thought("thinking ALPHA"));
    assert!(
        rows_contain(session.activity_rows(), "thinking ALPHA"),
        "hidden Activity model ingested the event while Native was active"
    );

    // Switch to Activity.
    session.toggle(&mut sw).unwrap();
    assert_eq!(session.active(), ActiveUi::Activity);

    // Activity is active. Feed more PTY bytes (now the native model is hidden)
    // and another event.
    session.feed_pty_bytes(b"beta line two\r\n");
    session.feed_session_event(&thought("thinking BETA"));
    assert!(
        session.native_total_rows() >= 2,
        "hidden Native model kept ingesting PTY bytes while Activity was active"
    );

    // Switch back to Native.
    session.toggle(&mut sw).unwrap();
    assert_eq!(session.active(), ActiveUi::Native);

    // Both models now reflect ALL events observed across the whole run — nothing
    // was lost during either hidden interval.
    assert!(rows_contain(session.activity_rows(), "thinking ALPHA"));
    assert!(rows_contain(session.activity_rows(), "thinking BETA"));
    let dump = native_dump(&session);
    assert!(dump.contains("alpha line one"), "native dump: {dump:?}");
    assert!(dump.contains("beta line two"), "native dump: {dump:?}");
}

// ---------------------------------------------------------------------------
// test_toggle_keyboard_and_footer_click_switch_active_ui
// ---------------------------------------------------------------------------

#[test]
fn test_toggle_keyboard_and_footer_click_switch_active_ui() {
    let mut session = make_session(ActiveUi::Native);
    let mut sw = RecordingSwitch::default();
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

    // --- Keyboard: the bound KeyboardOperation flips the active UI both ways ---
    assert!(session.active().is_native());
    assert!(
        matches!(
            session.handle_key(f4(), &mut sw).unwrap(),
            SwitchKeyOutcome::Toggled
        ),
        "F4 toggles from the native SessionViewer"
    );
    assert!(session.active().is_activity());

    assert!(
        matches!(
            session.handle_key(f4(), &mut sw).unwrap(),
            SwitchKeyOutcome::Toggled
        ),
        "F4 toggles back from the Agent Activity UI"
    );
    assert!(session.active().is_native());

    // --- Footer click: render to populate the hit registry, then click the
    // registered switch zone. Native SessionViewer status bar first. ---
    session.render(&mut terminal).unwrap();
    let (col, row) = session.switch_zone_cell().expect("native footer switch hit-zone registered");
    assert!(
        matches!(
            session.handle_mouse_click(col, row, &mut sw).unwrap(),
            SwitchMouseOutcome::Toggled
        ),
        "clicking the native footer switch affordance toggles to Activity"
    );
    assert!(session.active().is_activity());

    // Agent Activity footer next.
    session.render(&mut terminal).unwrap();
    let (col, row) =
        session.switch_zone_cell().expect("activity footer switch hit-zone registered");
    assert!(
        matches!(
            session.handle_mouse_click(col, row, &mut sw).unwrap(),
            SwitchMouseOutcome::Toggled
        ),
        "clicking the Activity footer switch affordance toggles to Native"
    );
    assert!(session.active().is_native());
}

// ---------------------------------------------------------------------------
// e2e_runtime_switch_mid_session_keeps_views_correct
// ---------------------------------------------------------------------------

#[test]
fn e2e_runtime_switch_mid_session_keeps_views_correct() {
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    let mut session = make_session(ActiveUi::Activity);
    let mut sw = RecordingSwitch::default();

    // Mid-session: both sources produce output. The native recording gets PTY
    // bytes; the Agent Activity stream gets a structured event.
    session.feed_pty_bytes(b"native output ONE\r\n");
    session.feed_session_event(&thought("activity ALPHA"));

    // Activity is the active view — render and confirm its content is shown.
    session.render(&mut terminal).unwrap();
    assert!(
        buffer_string(&terminal).contains("ALPHA"),
        "Activity view renders the activity content while active"
    );

    // Toggle to native via the KEYBOARD shortcut, mid-session.
    assert!(matches!(
        session.handle_key(f4(), &mut sw).unwrap(),
        SwitchKeyOutcome::Toggled
    ));
    assert!(session.active().is_native());
    session.render(&mut terminal).unwrap();
    assert!(
        buffer_string(&terminal).contains("native output ONE"),
        "native view renders the recorded PTY content after switching to it"
    );

    // More output arrives while native is active — the hidden Activity model must
    // keep ingesting it, and the native recording keeps growing.
    session.feed_session_event(&thought("activity BETA"));
    session.feed_pty_bytes(b"native output TWO\r\n");
    session.render(&mut terminal).unwrap();
    assert!(
        buffer_string(&terminal).contains("native output TWO"),
        "native view reflects PTY bytes produced mid-session"
    );

    // Toggle back to Activity via a FOOTER CLICK (coordinate-based, computed from
    // the rendered hit-zone — the M2-feasible substitute for the content-
    // addressed click primitives that arrive in M5).
    let (col, row) = session.switch_zone_cell().expect("native footer switch hit-zone registered");
    assert!(matches!(
        session.handle_mouse_click(col, row, &mut sw).unwrap(),
        SwitchMouseOutcome::Toggled
    ));
    assert!(session.active().is_activity());

    // The Activity view is correct: it shows BOTH events, including the one that
    // arrived while it was hidden.
    session.render(&mut terminal).unwrap();
    let rendered = buffer_string(&terminal);
    assert!(
        rendered.contains("ALPHA"),
        "activity ALPHA visible after switch back"
    );
    assert!(
        rendered.contains("BETA"),
        "activity BETA (arrived while hidden) visible"
    );

    // And both models remain internally consistent — no loss on either side.
    assert!(rows_contain(session.activity_rows(), "activity ALPHA"));
    assert!(rows_contain(session.activity_rows(), "activity BETA"));
    let dump = native_dump(&session);
    assert!(dump.contains("native output ONE"));
    assert!(dump.contains("native output TWO"));
}

// ---------------------------------------------------------------------------
// Structured-only session (no native view) — switch affordance suppressed and
// toggle inert. Models the ACP interactive path (`native_terminal_seed: None`).
// ---------------------------------------------------------------------------

#[test]
fn test_no_native_view_hides_switch_affordance_and_toggle_is_inert() {
    let mut session = make_session_with_native_view(ActiveUi::Activity, false);
    let mut sw = RecordingSwitch::default();
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

    assert!(!session.has_native_view());
    assert!(session.active().is_activity());

    // Render the (active) Activity UI: no footer switch label is drawn and no
    // `SwitchUi` hit zone is registered (so a click can never reach the toggle).
    session.render(&mut terminal).unwrap();
    let rendered = buffer_string(&terminal);
    assert!(
        !rendered.contains("Switch to"),
        "structured-only session must not draw the footer switch affordance: {rendered:?}"
    );
    assert!(
        session.switch_zone_cell().is_none(),
        "no SwitchUi hit zone must be registered when there is no native view"
    );

    // The F4 toggle binding is inert: the active view stays Activity and NO
    // terminal-mode reconfiguration happens (the switch double records nothing).
    let outcome = session.handle_key(f4(), &mut sw).unwrap();
    assert!(
        session.active().is_activity(),
        "F4 must not land on the empty native view (outcome was {outcome:?})"
    );
    assert!(
        sw.ops.is_empty(),
        "an inert toggle must not reconfigure the terminal: {:?}",
        sw.ops
    );

    // Calling `toggle` directly is equally inert (the single gate point).
    session.toggle(&mut sw).unwrap();
    assert!(session.active().is_activity());
    assert!(sw.ops.is_empty());

    // The status-bar view switcher offers only the Activity view — the empty
    // native view is not a selectable entry, so the F6 cycle can never reach it.
    assert_eq!(
        session.switcher().len(),
        1,
        "only the Activity entry is present"
    );
    assert_eq!(
        session.switcher().current_view(),
        Some(&ah_tui::compositor::ViewRef::PrimaryActivity)
    );
    assert!(
        !session
            .switcher()
            .entries()
            .iter()
            .any(|e| e.view == ah_tui::compositor::ViewRef::PrimaryNative),
        "the native entry must be absent from the switcher"
    );

    // Driving the F6 view-switcher cycle keeps us on Activity (single entry wraps
    // to itself) — it can never land on the empty native view.
    let f6 = KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE);
    session.handle_key(f6, &mut sw).unwrap();
    assert!(session.active().is_activity());
    assert_eq!(
        session.switcher().current_view(),
        Some(&ah_tui::compositor::ViewRef::PrimaryActivity)
    );
}

#[test]
fn test_acp_session_shows_passive_agent_label_without_hit_zone() {
    // A structured-only ACP session (no native view) with a bridged agent name
    // set: the Activity footer's right slot shows the passive ` <Agent> (ACP) `
    // label in place of the switch affordance, registers NO hit zone, and the
    // toggle stays inert.
    let mut session = make_session_with_native_view(ActiveUi::Activity, false);
    session.set_acp_agent_name(Some("Codex".to_string()));
    let mut sw = RecordingSwitch::default();
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

    assert!(!session.has_native_view());
    assert!(session.active().is_activity());

    // The passive label text is drawn, but no interactive "Switch to" affordance.
    session.render(&mut terminal).unwrap();
    let rendered = buffer_string(&terminal);
    assert!(
        rendered.contains("Codex (ACP)"),
        "ACP session must draw the passive agent label: {rendered:?}"
    );
    assert!(
        !rendered.contains("Switch to"),
        "ACP session must not draw the switch affordance: {rendered:?}"
    );
    // No `SwitchUi` hit zone is registered for the passive label.
    assert!(
        session.switch_zone_cell().is_none(),
        "the passive ACP label must not register a SwitchUi hit zone"
    );

    // A click anywhere over the label's row does nothing switch-related, and the
    // F4 / direct-toggle paths remain inert: the view stays on Activity and no
    // terminal reconfiguration happens.
    let f4_outcome = session.handle_key(f4(), &mut sw).unwrap();
    assert!(
        session.active().is_activity(),
        "F4 must stay on Activity in an ACP session (outcome {f4_outcome:?})"
    );
    session.toggle(&mut sw).unwrap();
    assert!(session.active().is_activity());
    assert!(
        sw.ops.is_empty(),
        "an inert toggle must not reconfigure the terminal: {:?}",
        sw.ops
    );

    // A footer-row click on the far-right slot (where the passive label sits) is
    // not routed to a switch action.
    let outcome = session.handle_mouse_click(95, 29, &mut sw).unwrap();
    assert!(
        !matches!(outcome, SwitchMouseOutcome::Toggled),
        "clicking the passive ACP label must not toggle the UI (outcome {outcome:?})"
    );
    assert!(session.active().is_activity());
}

// ---------------------------------------------------------------------------
// footer_states_golden — a golden "screenshot" pinning the runtime UI-switch
// footer affordance in ALL FOUR states so the four labels stay reviewable.
// ---------------------------------------------------------------------------

/// Render `session` into a fresh `width`x`height` `TestBackend` and return the
/// verbatim text of the bottom status row (the footer), with trailing padding
/// trimmed so the docked-right affordance is the visible tail.
fn render_footer_row(session: &mut SwitchableSession, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    session.render(&mut terminal).unwrap();
    let buffer = terminal.backend().buffer();
    let y = height - 1;
    let mut row = String::new();
    for x in 0..width {
        row.push(buffer.cell((x, y)).unwrap().symbol().chars().next().unwrap_or(' '));
    }
    row.trim_end().to_string()
}

/// Golden "screenshot" of the runtime UI-switch footer across its four states.
///
/// Each state builds a real [`SwitchableSession`], renders the active view into
/// a `TestBackend`, and captures the bottom status row (footer). The four rows
/// are concatenated into one labeled combined golden so the switch affordances
/// are visually pinned and reviewable side by side:
///
/// 1. Native view (seeded session)  → interactive `F4 Switch to AH TUI`.
/// 2. Activity, known agent (Codex) → interactive `F4 Switch to Codex TUI`.
/// 3. Activity, unrecognized agent  → interactive `F4 Switch to Native TUI`.
/// 4. ACP session (no native view)  → passive `Codex (ACP)` label.
///
/// Generate/refresh with `UPDATE_GOLDENS=1`; a plain run compares byte-for-byte
/// against the committed `__goldens__/footer_states/all_four.golden`.
#[test]
fn footer_states_golden() {
    const WIDTH: u16 = 120;
    const HEIGHT: u16 = 30;

    // State 1 — native SessionViewer of a seeded (record/replay) session.
    let mut s1 = make_session_with_native_view(ActiveUi::Native, true);
    assert!(s1.active().is_native());
    let footer1 = render_footer_row(&mut s1, WIDTH, HEIGHT);

    // State 2 — Activity UI, known agent name ("Codex").
    let mut s2 = make_session_with_native_view(ActiveUi::Activity, true);
    s2.set_agent_display_name(Some("Codex".to_string()));
    let footer2 = render_footer_row(&mut s2, WIDTH, HEIGHT);

    // State 3 — Activity UI, native terminal exists but no known agent name
    // (unrecognized agent) → the affordance falls back to "Switch to Native TUI".
    let mut s3 = make_session_with_native_view(ActiveUi::Activity, true);
    s3.set_agent_display_name(None);
    let footer3 = render_footer_row(&mut s3, WIDTH, HEIGHT);

    // State 4 — structured-only ACP session (no native view): the right slot
    // shows the passive ` <Agent> (ACP) ` label, not an interactive affordance.
    let mut s4 = make_session_with_native_view(ActiveUi::Activity, false);
    s4.set_acp_agent_name(Some("Codex".to_string()));
    let footer4 = render_footer_row(&mut s4, WIDTH, HEIGHT);

    let combined = format!(
        "# Runtime UI-switch footer — four states (width={WIDTH})\n\
         #\n\
         # State 1: native view (seeded session) -> Switch to AH TUI\n\
         {footer1}\n\
         #\n\
         # State 2: activity view, known agent (Codex) -> Switch to Codex TUI\n\
         {footer2}\n\
         #\n\
         # State 3: activity view, unrecognized agent -> Switch to Native TUI\n\
         {footer3}\n\
         #\n\
         # State 4: ACP session (no native view) -> passive Codex (ACP) label\n\
         {footer4}\n"
    );

    let goldens = ah_tui::golden::GoldenManager::new(std::env::var("UPDATE_GOLDENS").is_ok());
    goldens
        .compare_golden("footer_states", "all_four", &combined)
        .expect("footer states screenshot must match committed golden");
}

/// The native SessionViewer footer and the Agent Activity footer render the
/// IDENTICAL unified spine (session-health metrics + `N% ctx`) given the
/// same inputs; only the right-docked affordance slot differs. This pins the
/// footer-redesign invariant that the bar is stable across a runtime UI switch.
#[test]
fn native_and_activity_share_identical_footer_spine() {
    // Wide enough for every label's full form beside the shortcut widgets
    // (SVSB-AREQ14).
    const WIDTH: u16 = 200;
    const HEIGHT: u16 = 30;

    let mut session = make_session_with_native_view(ActiveUi::Native, true);
    session.set_agent_display_name(Some("Codex".to_string()));
    // A main request's usage record drives `N% ctx`: 60K/200K → 30%
    // (LRC-AREQ3). The native footer picks it up via the switchable
    // session's context propagation.
    session.feed_contract_session_event(main_request("req_main-1", 60_000));

    let native_footer = render_footer_row(&mut session, WIDTH, HEIGHT);

    let mut sw = RecordingSwitch::default();
    session.toggle(&mut sw).unwrap();
    assert!(session.active().is_activity());
    let activity_footer = render_footer_row(&mut session, WIDTH, HEIGHT);

    // Both footers carry the identical health + `N% ctx` spine segments.
    for seg in [
        "0 halts prevented",
        "0 changes recorded \u{b7} 0 MB",
        "30% ctx",
    ] {
        assert!(
            native_footer.contains(seg),
            "native footer must contain `{seg}`: {native_footer:?}"
        );
        assert!(
            activity_footer.contains(seg),
            "activity footer must contain `{seg}`: {activity_footer:?}"
        );
    }

    // The left health group is identical (the Activity view keeps a one-column
    // outer content indent, so compare after trimming leading padding); the
    // vi-mode text and the inline shortcut chips are gone from both.
    let left = "30% ctx \u{2022} 0 halts prevented \u{2022} 0 changes recorded \u{b7} 0 MB";
    assert!(native_footer.contains(left), "native: {native_footer:?}");
    assert!(
        activity_footer.contains(left),
        "activity: {activity_footer:?}"
    );
    for gone in [
        "EDITING",
        "NORMAL",
        "F1 Dashboard",
        "F2 Context",
        "Target: main",
    ] {
        assert!(!native_footer.contains(gone), "native still has `{gone}`");
        assert!(
            !activity_footer.contains(gone),
            "activity still has `{gone}`"
        );
    }

    // Only the affordance slot differs (native → AH TUI, activity → Codex TUI).
    assert!(native_footer.contains("Switch to AH TUI"));
    assert!(activity_footer.contains("Switch to Codex TUI"));
}

#[test]
fn test_with_native_view_shows_switch_affordance_and_toggles() {
    // Regression guard for the normal (record/replay) path: a session WITH a
    // native view still advertises the switch affordance and toggles both ways.
    let mut session = make_session_with_native_view(ActiveUi::Native, true);
    let mut sw = RecordingSwitch::default();
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

    assert!(session.has_native_view());

    // The native footer draws the "Switch to AH TUI" affordance with a hit zone.
    session.render(&mut terminal).unwrap();
    assert!(
        buffer_string(&terminal).contains("Switch to"),
        "a session with a native view must draw the footer switch affordance"
    );
    let (col, row) = session.switch_zone_cell().expect("native footer switch hit-zone registered");

    // Clicking the affordance toggles to Activity; F4 toggles back to Native.
    assert!(matches!(
        session.handle_mouse_click(col, row, &mut sw).unwrap(),
        SwitchMouseOutcome::Toggled
    ));
    assert!(session.active().is_activity());
    assert!(matches!(
        session.handle_key(f4(), &mut sw).unwrap(),
        SwitchKeyOutcome::Toggled
    ));
    assert!(session.active().is_native());

    // The switcher still offers both primary views.
    assert_eq!(session.switcher().len(), 2);
}

// ---------------------------------------------------------------------------
// Live `ah agent record` viewer — the same runtime switch while recording.
// ---------------------------------------------------------------------------

/// The terminal configuration of the live recorder's viewer: it stays on the
/// primary screen and leaves the mouse to the terminal / multiplexer
/// (`record.rs`), in both views.
fn live_record_config() -> TerminalConfig {
    TerminalConfig {
        alternate_screen: false,
        mouse_capture: false,
        bracketed_paste: true,
        ..TerminalConfig::minimal()
    }
}

fn live_record_session(settings: Settings) -> SwitchableSession {
    // The live recorder no longer sets `close_session_hint`: its status row
    // names the leader instead (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ5),
    // which the live session draws itself.
    let native = make_native(100, 30);
    let activity = AgentSessionViewModel::new(
        "live-record",
        Vec::new(),
        20,
        settings.clone(),
        None,
        Theme::default(),
    );
    SwitchableSession::for_live_recording(
        native,
        activity,
        live_record_config(),
        settings,
        Theme::default(),
        Some("Claude".to_string()),
    )
}

/// `specs/ah-agent-record.md` §6.0.2 for the LIVE recorder (the issue: a live
/// `ah agent record` / `ah claude` session could not switch and F4 did
/// nothing). The session the live viewer builds shows the leader caption
/// "Ctrl+6 then key" on the native view (§6.0.5 LRK-AREQ5; the
/// bare-key "F10 Close session" hint is gone, since the key is a follower of
/// the leader there) and no switch affordance
/// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ4: the leader and the
/// palette reach the switch), F4 flips to the Agent Activity
/// view whose footer names the recorded agent, both models stay hydrated while
/// hidden (PTY bytes and `SessionEvent`s fed meanwhile are shown after the
/// flip), and the flips never touch the live terminal modes: the recorder
/// stays on the primary screen without mouse capture in both views.
#[test]
fn live_record_session_offers_switch_and_keeps_live_terminal_modes() {
    // 200 columns: wide enough for the full caption and affordance beside
    // the shortcut widgets (LRK-AREQ5, SVSB-AREQ14; narrower rows shorten
    // them, see `live_record_session_status_row_names_the_leader`).
    let mut terminal = Terminal::new(TestBackend::new(200, 30)).unwrap();
    let mut session = live_record_session(Settings::default());
    let mut sw = RecordingSwitch::default();

    assert!(
        session.active().is_native(),
        "the live recorder starts on the agent's terminal"
    );
    assert!(session.has_native_view());
    session.feed_pty_bytes(b"LIVE-MARKER before the switch\r\n");
    session.render(&mut terminal).unwrap();
    let native = buffer_string(&terminal);
    assert!(
        !native.contains("Switch to AH TUI"),
        "the live native row shows no switch (SVSB-AREQ4):\n{native}"
    );
    assert!(
        native.contains("Ctrl+6 then key") && !native.contains("F10 Close session"),
        "the live native footer names the leader instead of the close key (LRK-AREQ5):\n{native}"
    );
    assert!(
        native.contains("LIVE-MARKER"),
        "native view shows the PTY:\n{native}"
    );

    assert!(matches!(
        session.handle_key(f4(), &mut sw).unwrap(),
        SwitchKeyOutcome::Toggled
    ));
    assert!(session.active().is_activity());
    // The structured stream arrives as the recorder's contract events.
    session.feed_contract_session_event(ah_rest_api_contract::SessionEvent::thought(
        "catching up from the recording".to_string(),
        None,
        0,
    ));
    session.feed_pty_bytes(b"HIDDEN-OUTPUT while the Activity view is shown\r\n");
    session.render(&mut terminal).unwrap();
    let activity = buffer_string(&terminal);
    assert!(
        activity.contains("F4 Switch to Claude TUI"),
        "the Activity footer names the recorded agent:\n{activity}"
    );
    assert!(
        rows_contain(session.activity_rows(), "catching up from the recording"),
        "the Activity model ingests the recorder's session events"
    );

    assert!(matches!(
        session.handle_key(f4(), &mut sw).unwrap(),
        SwitchKeyOutcome::Toggled
    ));
    assert!(session.active().is_native());
    session.render(&mut terminal).unwrap();
    let back = buffer_string(&terminal);
    assert!(
        back.contains("LIVE-MARKER"),
        "native content survives the round trip:\n{back}"
    );
    assert!(
        back.contains("HIDDEN-OUTPUT"),
        "PTY output produced while hidden is shown after flipping back:\n{back}"
    );
    assert!(!back.contains("Switch to AH TUI") && back.contains("Ctrl+6 then key"));

    // Neither flip reconfigured the terminal: the live recorder never enters the
    // alternate screen or captures the mouse.
    assert!(
        sw.ops.is_empty(),
        "no terminal mode changes, got {:?}",
        sw.ops
    );
    assert_eq!(
        session.modes(),
        TerminalModes::from_config(&live_record_config())
    );
    assert!(!session.modes().alternate_screen && !session.modes().mouse_capture);
}

/// The live affordance and toggle honour a user override of
/// `keys:toggle-agent-activity-ui`.
#[test]
fn live_record_session_honours_toggle_key_override() {
    use ah_tui::settings::{KeyBinding, KeymapConfig};
    let keymap = KeymapConfig {
        toggle_agent_activity_ui: Some(vec![
            KeyBinding::from_string("F7").unwrap().to_matcher().unwrap(),
        ]),
        ..KeymapConfig::default()
    };
    let settings = Settings {
        keymap: Some(keymap),
        ..Settings::default()
    };
    // 200 columns: wide enough for the full caption and affordance beside
    // the shortcut widgets (LRK-AREQ5, SVSB-AREQ14; narrower rows shorten
    // them, see `live_record_session_status_row_names_the_leader`).
    let mut terminal = Terminal::new(TestBackend::new(200, 30)).unwrap();
    let mut session = live_record_session(settings);
    let mut sw = RecordingSwitch::default();

    session.render(&mut terminal).unwrap();
    let native = buffer_string(&terminal);
    // The native view's switch is a follower of the leader (LRK-AREQ5/6) and
    // its row shows no affordance (SVSB-AREQ4); the overridden key shows in
    // the leader-mode row
    // (`live_recorder_leader_key::lrk_status_row_follows_a_leader_override`).
    assert!(
        !native.contains("Switch to AH TUI"),
        "the native row shows no switch (SVSB-AREQ4):\n{native}"
    );
    assert!(
        !session.key_resolves_toggle(f4()),
        "F4 is no longer the toggle"
    );
    let f7 = KeyEvent::new(KeyCode::F(7), KeyModifiers::NONE);
    assert!(session.key_resolves_toggle(f7));
    assert!(matches!(
        session.handle_key(f7, &mut sw).unwrap(),
        SwitchKeyOutcome::Toggled
    ));
    session.render(&mut terminal).unwrap();
    assert!(buffer_string(&terminal).contains("F7 Switch to Claude TUI"));
}

/// `specs/ah-agent-record.md` §6.0.5 LRK-AREQ5: the live native status row
/// starts with `<leader> then key` (default `Ctrl+6`) at 160 columns and
/// wider, and with its compact form `<leader> …` at 100 and 120, where the
/// shortcut widgets and the indicators take the room (step 1 of § "When
/// the row is too narrow"; the caption leads the left edge, SVSB-AREQ14,
/// the operator's decision of 2026-12-02). It shows no bare-key hint of before and no switch affordance
/// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ4). The exact rows and the
/// narrowing are pinned by `status_row_layout.rs`.
#[test]
fn live_record_session_status_row_names_the_leader() {
    for width in [100_u16, 120, 160] {
        let mut session = live_record_session(Settings::default());
        let row = render_footer_row(&mut session, width, 30);
        let caption = if width < 160 {
            "Ctrl+6 \u{2026}"
        } else {
            "Ctrl+6 then key"
        };
        assert!(
            row.trim_start().starts_with(caption)
                && row.contains("% ctx")
                && row.contains("$0.00/h"),
            "width {width}: the status row starts with the leader caption: {row:?}"
        );
        for gone in ["F4 Switch to AH TUI", "F10 Close session"] {
            assert!(
                !row.contains(gone),
                "width {width}: `{gone}` is gone: {row:?}"
            );
        }
    }
}

/// LRC-AREQ1: the live view takes the recorder's usage records into its
/// usage ledger (what the status row's cost and context figures read), each
/// provider request once however many times the feed repeats it, and keeps
/// them off the Activity timeline.
#[test]
fn live_view_counts_each_usage_record_once() {
    use ah_llm_usage::{RequestRole, UsageSource};
    let mut session = make_session(ActiveUi::Native);
    let record = |id: &str, role: RequestRole| {
        ah_rest_api_contract::SessionEvent::LlmUsage(ah_rest_api_contract::SessionLlmUsageEvent {
            request_id: id.as_bytes().to_vec(),
            role: role.as_str().as_bytes().to_vec(),
            source: UsageSource::RemoteProxy.as_str().as_bytes().to_vec(),
            ..Default::default()
        })
    };
    let rows_before = session.activity_rows().len();
    assert!(session.feed_contract_session_event(record("req_1", RequestRole::Main)));
    assert!(session.feed_contract_session_event(record("req_2", RequestRole::Subagent)));
    // A replay of a request already counted changes nothing.
    assert!(!session.feed_contract_session_event(record("req_1", RequestRole::Main)));
    let ledger = session.usage_ledger();
    let counted: Vec<(&str, RequestRole)> = ledger
        .records()
        .iter()
        .map(|record| (record.request_id.as_str(), record.role))
        .collect();
    assert_eq!(
        counted,
        vec![
            ("req_1", RequestRole::Main),
            ("req_2", RequestRole::Subagent)
        ]
    );
    assert!(!ledger.figures_partial());
    assert_eq!(
        session.activity_rows().len(),
        rows_before,
        "no timeline row for a usage record"
    );
}
