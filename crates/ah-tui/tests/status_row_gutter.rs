// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The status row's gutter measured from the third-party agent's own screen
//! (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ5, § Gutters,
//! § Configuration `tui.status-bar.gutter`).
//!
//! Layer: the real `SwitchableSession` the live recorder builds
//! (`SwitchableSession::for_live_recording`) and the one the post-record
//! viewer builds (`SwitchableSession::new`), and the `.ahr` replay viewer's
//! own view (`ViewerContextBreakdown` over a `SessionViewerViewModel`), fed
//! the agent's PTY bytes and resizes the way their loops feed them, and
//! rendered through the real renderer into a `TestBackend`. Nothing is
//! mocked; the only stand-in is the terminal, a `TestBackend` instead of a
//! TTY.
//!
//! The agents' screens are real captures:
//!
//! - `crates/ah-agent-activity/tests/fixtures/` (read from that crate, not
//!   copied): Claude Code, Codex 0.165.0, grok 1.0.70, opencode 1.19.4 and
//!   agy 1.3.5 captured with `tmux capture-pane` at 120 columns on
//!   2026-11-08/09, each against the scenario mock
//!   (`specs/evidence/live-upgrades-lu-m5/idle-prompts.md`). They are plain
//!   text, so a test redraws one as the agents do, cursor home and erase
//!   (`ESC [ H ESC [ 2 J`), then its rows.
//! - `tests/fixtures/status_row_gutter/agy-main-120x40.{txt,ansi}`: agy's
//!   main screen, Antigravity CLI 1.5.5 at 120x40, taken by the manager on
//!   host m4 from a live agy in a private tmux (2026-11-12): the plain text
//!   and `tmux capture-pane -e`, copied unchanged. Its eligibility banner
//!   failed because that host has no model access, which does not affect the
//!   layout. The `.ansi` capture is what the tests feed through the terminal
//!   model (its rows redrawn as below); the `.txt` gives the columns the row
//!   must line up with.
//!
//! The one synthetic screen is the full-width frame (no agent with one was
//! captured); it is labeled where it is built.

use std::cell::RefCell;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use ah_domain_types::AgentSoftware;
use ah_recorder::TerminalState;
use ah_recorder::screen_gutter::Gutter;
use ah_tui::settings::Settings;
use ah_tui::switchable::{ActiveUi, SwitchableSession};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view::status_bar::{GutterSetting, status_row_inset};
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use unicode_width::UnicodeWidthStr;

// ---------------------------------------------------------------------------
// Logging (AGENTS.md "Test writing guidelines")
// ---------------------------------------------------------------------------

/// A per-test log file; on a panic its path and size are printed.
struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah_tui_test_logs");
        std::fs::create_dir_all(&dir).expect("create log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create log");
        Self { file, path }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = self.file.flush();
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(io::stderr(), "log: {} ({size} bytes)", self.path.display());
        }
    }
}

// ---------------------------------------------------------------------------
// The captured screens
// ---------------------------------------------------------------------------

/// The width the screens were captured at.
const WIDTH: u16 = 120;
/// Rows of the agent's screen: room for the tallest capture (41 rows).
const AGENT_ROWS: u16 = 44;
/// Rows of the viewer's terminal.
const HEIGHT: u16 = 12;

macro_rules! captured {
    ($path:literal) => {
        include_str!(concat!(
            "../../ah-agent-activity/tests/fixtures/",
            $path,
            ".screen"
        ))
    };
}

const CLAUDE_AFTER_TURN: &str = captured!("idle-prompts/claude-after-turn");
const CLAUDE_DRAFT: &str = captured!("drafts/claude-draft4");
const AGY_IDLE: &str = captured!("idle-prompts/agy-idle");
const AGY_AFTER_TURN: &str = captured!("idle-prompts/agy-after-turn");
const AGY_DRAFT: &str = captured!("drafts/agy-draft4");
const AGY_MODEL_PICKER: &str = captured!("idle-prompts/agy-model-picker");
const CODEX_IDLE: &str = captured!("idle-prompts/codex-idle");
const CODEX_AFTER_TURN: &str = captured!("idle-prompts/codex-after-turn");
const GROK_IDLE: &str = captured!("idle-prompts/grok-idle");
/// agy 1.5.5's main screen, with its colors (`tmux capture-pane -e`).
const AGY_MAIN_ANSI: &str = include_str!("fixtures/status_row_gutter/agy-main-120x40.ansi");
/// The same screen as plain text.
const AGY_MAIN_TEXT: &str = include_str!("fixtures/status_row_gutter/agy-main-120x40.txt");

/// The bytes that redraw `screen` from the top: cursor home and erase (one
/// frame boundary), then its rows.
fn redraw(screen: &str) -> Vec<u8> {
    let mut bytes = b"\x1b[H\x1b[2J".to_vec();
    bytes.extend_from_slice(screen.trim_end_matches('\n').replace('\n', "\r\n").as_bytes());
    bytes
}

/// The agent's own bottom-most text row in `screen` and the display column
/// of its first and last glyph: what the status row must line up with.
fn agent_footer(screen: &str) -> (String, usize, usize) {
    let row = screen
        .lines()
        .rev()
        .find(|row| {
            !row.trim().is_empty()
                && !row
                    .chars()
                    .filter(|ch| *ch != ' ')
                    .all(ah_recorder::screen_gutter::is_rule_char)
        })
        .expect("a text row");
    let first = row.width() - row.trim_start().width();
    let last = row.trim_end().width() - 1;
    (row.to_string(), first, last)
}

// ---------------------------------------------------------------------------
// The views
// ---------------------------------------------------------------------------

fn make_native(mode: SessionViewerMode) -> SessionViewerViewModel {
    use ah_core::WorkspaceFilesEnumerator;
    use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};

    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(ah_repo::VcsRepo::new(PathBuf::from(".")).unwrap());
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
        "status-row-gutter",
        None,
        &Theme::default(),
    );
    let terminal_state = TerminalState::new_with_scrollback(AGENT_ROWS, WIDTH, 10_000);
    SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal_state)),
        WIDTH,
        HEIGHT,
        autocomplete_deps,
        mode,
        Theme::default(),
    )
}

fn make_activity() -> AgentSessionViewModel {
    AgentSessionViewModel::new(
        "status-row-gutter",
        Vec::new(),
        HEIGHT as usize - 4,
        Settings::default(),
        None,
        Theme::default(),
    )
}

fn config() -> TerminalConfig {
    TerminalConfig {
        alternate_screen: false,
        mouse_capture: false,
        bracketed_paste: true,
        ..TerminalConfig::minimal()
    }
}

fn settings(gutter: GutterSetting) -> Settings {
    Settings {
        status_bar_gutter: Some(gutter),
        ..Settings::default()
    }
}

/// The live recorder's session of `agent`, configured with `gutter`.
fn live_session(agent: AgentSoftware, gutter: GutterSetting) -> SwitchableSession {
    let mut session = SwitchableSession::for_live_recording(
        make_native(SessionViewerMode::LiveRecording),
        make_activity(),
        config(),
        settings(gutter),
        Theme::default(),
        Some(agent.short_display_name().to_string()),
    );
    session.set_status_row_agent(Some(agent));
    session
}

/// The post-record viewer's session of `agent` (`agent_session_loop`).
fn post_record_session(agent: AgentSoftware) -> SwitchableSession {
    let mut session = SwitchableSession::new(
        ActiveUi::Native,
        make_native(SessionViewerMode::SessionReview),
        make_activity(),
        config(),
        config(),
        Settings::default(),
        Theme::default(),
        true,
    );
    session.set_agent_display_name(Some(agent.short_display_name().to_string()));
    session.set_status_row_agent(Some(agent));
    session
}

/// The status row (the screen's last row), one string per cell.
fn status_cells(session: &mut SwitchableSession) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    session.render(&mut terminal).expect("render");
    let buffer = terminal.backend().buffer();
    (0..WIDTH).map(|x| buffer[(x, HEIGHT - 1)].symbol().to_string()).collect()
}

/// The blank cells at the two ends of a drawn row.
fn row_gutters(cells: &[String]) -> (usize, usize) {
    let left = cells.iter().take_while(|cell| *cell == " ").count();
    let right = cells.iter().rev().take_while(|cell| *cell == " ").count();
    assert!(left < cells.len(), "the row is drawn: {cells:?}");
    (left, right)
}

/// Show `screen` the way an agent's redraws do, `frames` times.
fn show(session: &mut SwitchableSession, screen: &str, frames: usize) {
    for _ in 0..frames {
        session.feed_pty_bytes(&redraw(screen));
    }
}

fn measured(session: &SwitchableSession) -> Option<Gutter> {
    session.native().recording_terminal_state.borrow().measured_gutter()
}

// ---------------------------------------------------------------------------
// The agents
// ---------------------------------------------------------------------------

/// Claude Code's screens measure 2 at both ends (SVSB-AREQ5's observation:
/// the row's first glyph is in the column of Claude Code's `⏵⏵` line), the
/// table's value, so a Claude Code session's row does not move.
#[test]
fn claude_code_screens_measure_two_at_both_ends() {
    let mut log = TestLog::new("claude_code_screens_measure_two_at_both_ends");
    for screen in [CLAUDE_AFTER_TURN, CLAUDE_DRAFT] {
        let (footer, first, _) = agent_footer(screen);
        assert!(
            footer.trim_start().starts_with("\u{23F5}\u{23F5}"),
            "{footer:?}"
        );
        let mut session = live_session(AgentSoftware::Claude, GutterSetting::Auto);
        show(&mut session, screen, 3);
        let cells = status_cells(&mut session);
        log.line(format!(
            "{footer:?}: {:?} {}",
            measured(&session),
            cells.concat()
        ));
        assert_eq!(measured(&session), Some(Gutter::both(2)));
        assert_eq!(row_gutters(&cells), (2, 2));
        assert_eq!(first, 2, "the row's first glyph is in the column of `⏵⏵`");
    }
    assert_eq!(status_row_inset(Some(AgentSoftware::Claude)), 2);
}

/// A real Claude Code recording (`tests/fixtures/dual_ui/claude.ahr`, the
/// agent drawing synchronized-output frames) replayed into the live
/// recorder's grid measures 2 at both ends too.
#[test]
fn a_claude_code_recording_measures_two_at_both_ends() {
    let replay = ah_recorder::replay_ahr_file(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dual_ui/claude.ahr"),
    )
    .expect("replay");
    let mut state = TerminalState::new(replay.initial_rows, replay.initial_cols);
    for event in &replay.events {
        match event {
            ah_recorder::AhrEvent::Data { data, .. } => state.process_data(data),
            ah_recorder::AhrEvent::Resize { cols, rows, .. } => state.resize(*cols, *rows),
            _ => {}
        }
    }
    assert_eq!(state.measured_gutter(), Some(Gutter::both(2)));
}

/// agy 1.5.5's main screen: under its prompt, `>` at the first column
/// between two full-width rules (skipped), its `? for shortcuts` footer
/// starts at the first column. A short left-aligned row: the right mirrors
/// the left's 0, and the row's first glyph is in agy's footer's column.
#[test]
fn agy_s_main_screen_measures_zero() {
    let mut log = TestLog::new("agy_s_main_screen_measures_zero");
    let (footer, first, _) = agent_footer(AGY_MAIN_TEXT);
    assert_eq!(footer.trim_end(), "? for shortcuts");
    assert_eq!(first, 0);
    let rows: Vec<&str> = AGY_MAIN_TEXT.lines().filter(|row| !row.trim().is_empty()).collect();
    let tail = &rows[rows.len() - 4..];
    assert!(tail[0].chars().all(|ch| ch == '\u{2500}') && tail[0].chars().count() == 120);
    assert_eq!(tail[1].trim_end(), ">");
    assert!(tail[2].chars().all(|ch| ch == '\u{2500}') && tail[2].chars().count() == 120);
    let mut session = live_session(AgentSoftware::AntiGravity, GutterSetting::Auto);
    show(&mut session, AGY_MAIN_ANSI, 3);
    let cells = status_cells(&mut session);
    log.line(format!("{footer:?}: {}", cells.concat()));
    assert_eq!(measured(&session), Some(Gutter::both(0)));
    assert_eq!(row_gutters(&cells), (0, 0));
}

/// agy 1.3.5's screens: its `? for shortcuts … gpt-6-astra` footer runs from
/// the first column to the last, and the measured row spans the same
/// columns. Its draft and model picker leave only the right-aligned model
/// name at the bottom, which says nothing about the left margin: the left
/// mirrors the right's 0.
#[test]
fn agy_screens_measure_zero_and_the_row_spans_agy_s_footer() {
    let mut log = TestLog::new("agy_screens_measure_zero_and_the_row_spans_agy_s_footer");
    for screen in [AGY_IDLE, AGY_AFTER_TURN] {
        let (footer, first, last) = agent_footer(screen);
        assert!(footer.starts_with("? for shortcuts"), "{footer:?}");
        let mut session = live_session(AgentSoftware::AntiGravity, GutterSetting::Auto);
        show(&mut session, screen, 3);
        let cells = status_cells(&mut session);
        log.line(format!("{footer:?}: {}", cells.concat()));
        assert_eq!(measured(&session), Some(Gutter::both(0)));
        let (left, right) = row_gutters(&cells);
        assert_eq!((left, right), (0, 0));
        assert_eq!((left, usize::from(WIDTH) - 1 - right), (first, last));
    }
    for screen in [AGY_DRAFT, AGY_MODEL_PICKER] {
        let (footer, _, last) = agent_footer(screen);
        assert_eq!(footer.trim(), "gpt-6-astra");
        assert_eq!(last, usize::from(WIDTH) - 1);
        let mut session = live_session(AgentSoftware::AntiGravity, GutterSetting::Auto);
        show(&mut session, screen, 3);
        assert_eq!(measured(&session), Some(Gutter::both(0)), "{footer:?}");
    }
}

/// Negative control: forcing the fallback table (`tui.status-bar.gutter =
/// 1`, agy's inset in the table, the default) misaligns the row with agy
/// 1.5.5's footer: the row starts a column right of `? for shortcuts`.
#[test]
fn forcing_the_table_misaligns_the_row_with_agy() {
    let table = status_row_inset(Some(AgentSoftware::AntiGravity));
    assert_eq!(table, 1);
    let (_, first, _) = agent_footer(AGY_MAIN_TEXT);
    let mut session = live_session(
        AgentSoftware::AntiGravity,
        GutterSetting::Fixed(Gutter::both(table)),
    );
    show(&mut session, AGY_MAIN_ANSI, 3);
    let (left, right) = row_gutters(&status_cells(&mut session));
    assert_ne!(left, first, "the row starts a column right of agy's footer");
    assert_eq!((left, right), (1, 1));
}

/// Codex: its idle footer `  ← for agents · ? for shortcuts` is a short
/// left-aligned row, so the right mirrors the left's 2. After a turn the
/// footer gains a right-aligned `⚠ 1 warning  f2 to view` ending one column
/// before the edge: the row reaches the right side and keeps 1 there.
#[test]
fn codex_screens_measure_their_footer() {
    let mut log = TestLog::new("codex_screens_measure_their_footer");
    for (screen, expected) in [
        (CODEX_IDLE, Gutter::both(2)),
        (CODEX_AFTER_TURN, Gutter { left: 2, right: 1 }),
    ] {
        let (footer, first, last) = agent_footer(screen);
        let mut session = live_session(AgentSoftware::Codex, GutterSetting::Auto);
        show(&mut session, screen, 3);
        let cells = status_cells(&mut session);
        log.line(format!("{footer:?}: {}", cells.concat()));
        assert_eq!(measured(&session), Some(expected), "{footer:?}");
        let (left, right) = row_gutters(&cells);
        assert_eq!(
            (left, right),
            (usize::from(expected.left), usize::from(expected.right))
        );
        assert_eq!(left, first);
        if expected.left != expected.right {
            assert_eq!(usize::from(WIDTH) - 1 - right, last, "the right ends align");
        }
    }
}

/// A short left-aligned row says nothing about the right margin: Claude
/// Code's `⏵⏵` line ends 82 columns before the edge, and the right gutter
/// mirrors the left's 2 instead of being 82 (clamped to 4).
#[test]
fn a_short_left_aligned_row_mirrors_its_left_gutter() {
    let (footer, first, last) = agent_footer(CLAUDE_AFTER_TURN);
    assert!(usize::from(WIDTH) - 1 - last > 4, "{footer:?} is short");
    let mut session = live_session(AgentSoftware::Claude, GutterSetting::Auto);
    show(&mut session, CLAUDE_AFTER_TURN, 3);
    assert_eq!(measured(&session), Some(Gutter::both(2)));
    assert_eq!(first, 2);
}

/// A right-aligned bottom row says nothing about the left margin: grok's
/// `Logged in with API key` sits two columns from the right edge, and the
/// left mirrors that 2 (grok's prompt box starts at the third column).
#[test]
fn a_right_aligned_row_mirrors_its_right_gutter() {
    let (footer, _, last) = agent_footer(GROK_IDLE);
    assert_eq!(footer.trim(), "Logged in with API key");
    assert_eq!(usize::from(WIDTH) - 1 - last, 2);
    let mut session = live_session(AgentSoftware::Grok, GutterSetting::Auto);
    show(&mut session, GROK_IDLE, 3);
    assert_eq!(measured(&session), Some(Gutter::both(2)));
}

/// A full-width frame (synthetic: no captured agent draws one at its
/// bottom): the frame's text row `│ … │` reaches both edges and its closing
/// `╰──╯` is a rule row, skipped. The row keeps no gutter, and one blank
/// column at both ends once the frame is inset by one.
#[test]
fn a_full_width_frame_measures_its_edges() {
    let frame = |inset: usize| {
        let inner = usize::from(WIDTH) - 2 * inset - 2;
        let pad = " ".repeat(inset);
        format!(
            "{pad}\u{256D}{rule}\u{256E}\n{pad}\u{2502} status{blank}\u{2502}\n{pad}\u{2570}{rule}\u{256F}\n",
            rule = "\u{2500}".repeat(inner),
            blank = " ".repeat(inner - 7),
        )
    };
    for inset in [0u16, 1] {
        let mut session = live_session(AgentSoftware::Opencode, GutterSetting::Auto);
        show(&mut session, &frame(usize::from(inset)), 3);
        assert_eq!(measured(&session), Some(Gutter::both(inset)));
        assert_eq!(
            row_gutters(&status_cells(&mut session)),
            (usize::from(inset), usize::from(inset))
        );
    }
}

/// Rule rows are separators, not text: a full-width `─` rule drawn under
/// Claude Code's footer (synthetic: no captured agent draws one at the
/// bottom; Claude Code and agy draw them around their prompts) is skipped,
/// and the footer above it still measures 2.
#[test]
fn a_rule_row_under_the_footer_is_skipped() {
    let screen = format!(
        "{}\n{}\n",
        CLAUDE_AFTER_TURN.trim_end_matches('\n'),
        "\u{2500}".repeat(usize::from(WIDTH))
    );
    let mut session = live_session(AgentSoftware::Claude, GutterSetting::Auto);
    show(&mut session, &screen, 3);
    assert_eq!(measured(&session), Some(Gutter::both(2)));
}

/// A resize re-measures: Codex's after-turn footer reaches the right edge at
/// 120 columns (1 blank column), but no longer at 140 (21), where the right
/// mirrors the left's 2. The resize is one measurement and Codex's redraw
/// for the new size the second, so the row changes then and not before.
#[test]
fn a_resize_re_measures_the_screen() {
    let mut session = live_session(AgentSoftware::Codex, GutterSetting::Auto);
    show(&mut session, CODEX_AFTER_TURN, 3);
    assert_eq!(measured(&session), Some(Gutter { left: 2, right: 1 }));
    session.resize_native_grid(140, AGENT_ROWS);
    assert_eq!(
        measured(&session),
        Some(Gutter { left: 2, right: 1 }),
        "one measurement does not change the gutter"
    );
    show(&mut session, CODEX_AFTER_TURN, 1);
    assert_eq!(measured(&session), Some(Gutter::both(2)));
}

/// The hysteresis: a value is applied only once measured on two consecutive
/// redraws. Screens alternating between agy's idle footer (0) and Codex's
/// (2) keep the gutter; two of the same move it.
#[test]
fn the_gutter_changes_only_after_two_consecutive_measurements() {
    let mut log = TestLog::new("the_gutter_changes_only_after_two_consecutive_measurements");
    let mut session = live_session(AgentSoftware::Claude, GutterSetting::Auto);
    // Until a value has been measured twice in a row, the table's 2.
    show(&mut session, AGY_IDLE, 2);
    assert_eq!(measured(&session), None);
    assert_eq!(row_gutters(&status_cells(&mut session)), (2, 2));
    show(&mut session, AGY_IDLE, 1);
    assert_eq!(measured(&session), Some(Gutter::both(0)));
    for step in 0..6 {
        show(
            &mut session,
            if step % 2 == 0 { CODEX_IDLE } else { AGY_IDLE },
            1,
        );
        let cells = status_cells(&mut session);
        log.line(format!("{step}: {}", cells.concat()));
        assert_eq!(row_gutters(&cells), (0, 0), "step {step}");
    }
    // A redraw measures the screen it replaces: the first redraw of Codex's
    // footer measures agy's, the second measures Codex's once, the third
    // twice.
    show(&mut session, CODEX_IDLE, 2);
    assert_eq!(row_gutters(&status_cells(&mut session)), (0, 0));
    show(&mut session, CODEX_IDLE, 1);
    assert_eq!(row_gutters(&status_cells(&mut session)), (2, 2));
}

/// The gutter is 0 to 4 columns: a right-aligned word four columns from the
/// right edge gives 4 at both ends, while a short row five columns in
/// reaches neither edge and measures nothing, so the row keeps the table's
/// gutter.
#[test]
fn the_measured_gutter_is_at_most_four() {
    let mut session = live_session(AgentSoftware::Codex, GutterSetting::Auto);
    show(&mut session, &format!("{}four", " ".repeat(112)), 3);
    assert_eq!(measured(&session), Some(Gutter::both(4)));
    assert_eq!(row_gutters(&status_cells(&mut session)), (4, 4));

    let mut session = live_session(AgentSoftware::Codex, GutterSetting::Auto);
    show(&mut session, "     five", 3);
    assert_eq!(measured(&session), None);
    assert_eq!(row_gutters(&status_cells(&mut session)), (1, 1));
}

// ---------------------------------------------------------------------------
// `tui.status-bar.gutter`
// ---------------------------------------------------------------------------

/// The configured gutter replaces the measured one, `<n>` at both ends and
/// `[<left>, <right>]` each; `"auto"` measures.
#[test]
fn the_configured_gutter_overrides_the_measurement() {
    for (setting, expected) in [
        (GutterSetting::Auto, (0, 0)),
        (GutterSetting::Fixed(Gutter::both(3)), (3, 3)),
        (GutterSetting::Fixed(Gutter { left: 0, right: 2 }), (0, 2)),
    ] {
        let mut session = live_session(AgentSoftware::AntiGravity, setting);
        show(&mut session, AGY_IDLE, 3);
        assert_eq!(
            measured(&session),
            Some(Gutter::both(0)),
            "measured either way"
        );
        assert_eq!(
            row_gutters(&status_cells(&mut session)),
            expected,
            "{setting:?}"
        );
    }
}

/// `tui.status-bar.gutter` is read from the user file: `"auto"`, `<n>` and
/// `[<left>, <right>]` with each count 0 to 4; anything else is ignored
/// (the default, `"auto"`, applies).
#[test]
fn the_gutter_key_parses_its_three_shapes() {
    use ah_tui::settings::{parse_status_bar_gutter, status_bar_gutter_setting};
    let read = |text: &str| status_bar_gutter_setting(&toml::from_str(text).expect("toml"));
    assert_eq!(
        read("[tui.status-bar]\ngutter = \"auto\"\n"),
        Some(GutterSetting::Auto)
    );
    assert_eq!(
        read("[tui.status-bar]\ngutter = 4\n"),
        Some(GutterSetting::Fixed(Gutter::both(4)))
    );
    assert_eq!(
        read("[tui.status-bar]\ngutter = [0, 1]\n"),
        Some(GutterSetting::Fixed(Gutter { left: 0, right: 1 }))
    );
    assert_eq!(read("[tui.status-bar]\ncost = \"real\"\n"), None);
    for rejected in [
        "5",
        "-1",
        "\"wide\"",
        "[1]",
        "[1, 2, 3]",
        "[0, 5]",
        "1.5",
        "true",
    ] {
        let value: toml::Value = toml::from_str(&format!("v = {rejected}")).expect("toml");
        assert_eq!(parse_status_bar_gutter(&value["v"]), None, "{rejected}");
    }
    assert_eq!(Settings::default().status_bar_gutter(), GutterSetting::Auto);
    assert_eq!(
        ah_tui::view::status_bar::MAX_GUTTER,
        u16::from(ah_config_types::status_bar_gutter::MAX_STATUS_BAR_GUTTER)
    );
}

// ---------------------------------------------------------------------------
// The post-record and replay viewers
// ---------------------------------------------------------------------------

/// The post-record viewer measures the recorded screen the same way.
#[test]
fn the_post_record_viewer_measures_the_recorded_screen() {
    let mut session = post_record_session(AgentSoftware::AntiGravity);
    show(&mut session, AGY_IDLE, 3);
    assert_eq!(measured(&session), Some(Gutter::both(0)));
    assert_eq!(row_gutters(&status_cells(&mut session)), (0, 0));
}

/// The `.ahr` replay viewer (`ah agent replay`) measures the replayed screen
/// the same way, and follows `tui.status-bar.gutter`.
#[test]
fn the_replay_viewer_measures_the_replayed_screen() {
    use ah_tui::ViewerContextBreakdown;
    for (setting, expected) in [
        (GutterSetting::Auto, (2usize, 1usize)),
        (GutterSetting::Fixed(Gutter::both(3)), (3, 3)),
    ] {
        let mut view_model = make_native(SessionViewerMode::SessionReview);
        // A right-aligned widget, so the row's right end is drawn.
        view_model.show_switch_affordance = true;
        view_model.switch_affordance_label = "F4 Switch to AH TUI".to_string();
        view_model.switch_affordance_short = "AH TUI".to_string();
        for _ in 0..3 {
            view_model
                .recording_terminal_state
                .borrow_mut()
                .process_data(&redraw(CODEX_AFTER_TURN));
        }
        let mut viewer =
            ViewerContextBreakdown::with_settings(Default::default(), &settings(setting));
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
        terminal
            .draw(|frame| viewer.render(frame, &mut view_model, &Theme::default()))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let cells: Vec<String> =
            (0..WIDTH).map(|x| buffer[(x, HEIGHT - 1)].symbol().to_string()).collect();
        assert_eq!(
            row_gutters(&cells),
            expected,
            "{setting:?}: {}",
            cells.concat()
        );
    }
}
