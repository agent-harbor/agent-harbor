// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session viewer's status row as each view draws it
//! (`specs/Session-Viewer-Status-Bar.md` § Layout, § Gutters and § "When the
//! row is too narrow"; SVSB-AREQ1, SVSB-AREQ2, SVSB-AREQ4, SVSB-AREQ5,
//! SVSB-AREQ6, SVSB-AREQ10).
//!
//! Layer: the real `SwitchableSession` the live recorder builds
//! (`SwitchableSession::for_live_recording`) and the one the post-record
//! viewer builds (`SwitchableSession::new`), fed the way their loops feed
//! them (PTY bytes, a usage record, the halts and snapshot
//! figures, the session's agent and snapshot mode) and rendered through the
//! real renderer into a `TestBackend`. Nothing is mocked; the only stand-in
//! is the terminal, a `TestBackend` instead of a TTY.
//!
//! The rows are compared whole, cell by cell, gutters and spacer included.

use std::cell::RefCell;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use ah_domain_types::AgentSoftware;
use ah_recorder::TerminalState;
use ah_rest_api_contract::types::SessionSnapshotFootprint;
use ah_tui::settings::Settings;
use ah_tui::switchable::{ActiveUi, SwitchableSession, TerminalModeSwitch};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::FsSnapshotMode;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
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
// Fixtures
// ---------------------------------------------------------------------------

const HEIGHT: u16 = 12;
const MIB: u64 = 1024 * 1024;

const HALTS: &str = "\u{26E8} 3 halts prevented";
const HALTS_COMPACT: &str = "\u{26E8} 3";
const CHANGES: &str = "\u{25F3} 5 changes recorded \u{00B7} 412 MB";
const CHANGES_COMPACT: &str = "\u{25F3} 5 \u{00B7} 412 MB";
const CHANGES_NO_DISK: &str = "\u{25F3} 5";
const CONTEXT: &str = "30% ctx";
/// The cost of the fixture's one request (60,000 uncached input tokens of
/// Claude Sonnet 4.5 at its $3 per million, LRC-AREQ2), and its spending
/// rate, long idle (the request completed at the epoch's first millisecond).
const COST: &str = "$0.18";
const RATE: &str = "$0.00/h";
const CAPTION: &str = "Ctrl+6 to execute AH commands";
const CAPTION_SHORT: &str = "Ctrl+6 AH commands";
const CAPTION_KEY: &str = "Ctrl+6";

/// The terminal-mode double of the switch: the live recorder never changes
/// modes, and these tests never toggle.
#[derive(Default)]
struct NoSwitch;

impl TerminalModeSwitch for NoSwitch {
    fn set_alternate_screen(&mut self, _on: bool) -> io::Result<()> {
        Ok(())
    }
    fn set_mouse_capture(&mut self, _on: bool) -> io::Result<()> {
        Ok(())
    }
    fn set_bracketed_paste(&mut self, _on: bool) -> io::Result<()> {
        Ok(())
    }
}

fn make_native(width: u16, mode: SessionViewerMode) -> SessionViewerViewModel {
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
        "status-row",
        None,
        &Theme::default(),
    );
    let terminal_state = TerminalState::new_with_scrollback(HEIGHT, width, 100_000);
    SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal_state)),
        width,
        HEIGHT,
        autocomplete_deps,
        mode,
        Theme::default(),
    )
}

fn make_activity() -> AgentSessionViewModel {
    AgentSessionViewModel::new(
        "status-row",
        Vec::new(),
        HEIGHT as usize - 4,
        Settings::default(),
        None,
        Theme::default(),
    )
}

fn live_config() -> TerminalConfig {
    TerminalConfig {
        alternate_screen: false,
        mouse_capture: false,
        bracketed_paste: true,
        ..TerminalConfig::minimal()
    }
}

/// The session the live recorder builds for `agent` with `snapshots`, fed as
/// a busy session: 3 halts prevented, 5 recorded changes using 412 MB, a turn
/// at 30% of the context window, and more output than fits the screen.
fn live_session(width: u16, agent: AgentSoftware, snapshots: FsSnapshotMode) -> SwitchableSession {
    let mut session = SwitchableSession::for_live_recording(
        make_native(width, SessionViewerMode::LiveRecording),
        make_activity(),
        live_config(),
        Settings::default(),
        Theme::default(),
        Some(agent.short_display_name().to_string()),
    );
    feed_busy_session(&mut session, agent, snapshots);
    session
}

/// The session the post-record viewer builds (`agent_session_loop`
/// `build_viewer_session`), fed the same way.
fn post_record_session(
    width: u16,
    agent: AgentSoftware,
    snapshots: FsSnapshotMode,
    active: ActiveUi,
) -> SwitchableSession {
    let mut session = SwitchableSession::new(
        active,
        make_native(width, SessionViewerMode::SessionReview),
        make_activity(),
        live_config(),
        live_config(),
        Settings::default(),
        Theme::default(),
        true,
    );
    session.set_agent_display_name(Some(agent.short_display_name().to_string()));
    feed_busy_session(&mut session, agent, snapshots);
    session
}

fn feed_busy_session(
    session: &mut SwitchableSession,
    agent: AgentSoftware,
    snapshots: FsSnapshotMode,
) {
    session.set_status_row_agent(Some(agent));
    session.set_fs_snapshot_mode(snapshots);
    for i in 0..200 {
        session.feed_pty_bytes(format!("output line {i}\r\n").as_bytes());
    }
    // A main request of 60K tokens on a 200K-window model: 30%
    // (LRC-AREQ3). The record attaches the usage source (SVSB-AREQ3).
    session.feed_contract_session_event(main_request("req_main-1", 60_000));
    session.native_mut().set_halts_prevented(3);
    session.native_mut().set_snapshot_footprint(SessionSnapshotFootprint {
        snapshot_count: 5,
        total_nominal_bytes: 412 * MIB,
        total_reclaimable_bytes: 0,
        reclaimable_reportable: false,
    });
    session.activity_mut().set_halts_prevented(3);
    session.activity_mut().set_snapshot_footprint(SessionSnapshotFootprint {
        snapshot_count: 5,
        total_nominal_bytes: 412 * MIB,
        total_reclaimable_bytes: 0,
        reclaimable_reportable: false,
    });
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

/// The status row (the screen's last row) at `width`, one string of every
/// cell, trailing blanks included.
fn status_row(session: &mut SwitchableSession, width: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, HEIGHT)).expect("terminal");
    session.render(&mut terminal).expect("render");
    let buffer = terminal.backend().buffer();
    (0..width).map(|x| buffer[(x, HEIGHT - 1)].symbol()).collect()
}

/// The row a view draws: `inset` blank columns, the left group, the spacer
/// that right-aligns the right group, the right group and `inset` blank
/// columns. Groups are written out literally by each test.
fn expected_row(width: u16, inset: usize, left: &str, right: &str) -> String {
    let used = 2 * inset + left.width() + right.width();
    let spacer = usize::from(width).checked_sub(used).unwrap_or_else(|| {
        panic!("the expected groups do not fit {width} columns: {left:?} {right:?}")
    });
    format!(
        "{pad}{left}{gap}{right}{pad}",
        pad = " ".repeat(inset),
        gap = " ".repeat(spacer)
    )
}

/// The row with runs of spaces collapsed.
fn words(row: &str) -> String {
    row.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn sep(a: &str, b: &str) -> String {
    format!("{a} \u{2022} {b}")
}

/// `left` followed by the cost and the spending rate (§ Layout: `{changes}
/// {cost} {cost-rate}`).
fn with_cost(left: &str) -> String {
    sep(&sep(left, COST), RATE)
}

/// The agents of the matrix and their gutters (§ Gutters).
const AGENTS: [(AgentSoftware, usize); 2] = [(AgentSoftware::Claude, 2), (AgentSoftware::Codex, 1)];

// ---------------------------------------------------------------------------
// The native live recorder at 80, 120 and 202 columns
// ---------------------------------------------------------------------------

/// The native live recorder's row, `{inbox} {halts} {changes} {cost}
/// {cost-rate} {spacer} {context} {leader}`, for Claude Code (gutter 2) and
/// Codex (gutter 1), with snapshots on and off, at 80, 120 and 202 columns:
/// exact rows.
///
/// With snapshots the full row needs 113 columns for Claude Code and 111 for
/// Codex, so 120 and 202 show it whole; 80 shortens the caption (step 1) and,
/// that not being enough, takes the halts and changes' compact forms (step 3),
/// keeping the cost and the rate. Without snapshots there is no changes
/// segment (SVSB-AREQ1): the full row needs 81 columns for Claude Code, whose
/// caption shortens at 80, and 79 for Codex. No row has a scroll position
/// (SVSB-AREQ2) or a switch affordance (SVSB-AREQ4).
#[test]
fn native_live_row_at_80_120_and_202_columns() {
    let mut log = TestLog::new("native_live_row_at_80_120_and_202_columns");
    let full_right = format!("{CONTEXT}  {CAPTION}");
    let short_right = format!("{CONTEXT}  {CAPTION_SHORT}");
    for (agent, inset) in AGENTS {
        for snapshots in [FsSnapshotMode::Enabled, FsSnapshotMode::Disabled] {
            let on = snapshots == FsSnapshotMode::Enabled;
            for width in [80u16, 120, 202] {
                let mut session = live_session(width, agent, snapshots);
                let row = status_row(&mut session, width);
                log.line(format!("{agent:?} {snapshots:?} {width}: {row:?}"));
                let expected = match (on, width) {
                    (true, 80) => expected_row(
                        width,
                        inset,
                        &with_cost(&sep(HALTS_COMPACT, CHANGES_COMPACT)),
                        &short_right,
                    ),
                    (true, _) => {
                        expected_row(width, inset, &with_cost(&sep(HALTS, CHANGES)), &full_right)
                    }
                    (false, 80) if inset == 2 => {
                        expected_row(width, inset, &with_cost(HALTS), &short_right)
                    }
                    (false, _) => expected_row(width, inset, &with_cost(HALTS), &full_right),
                };
                assert_eq!(row, expected, "{agent:?}, {snapshots:?}, {width} columns");

                // The vacuity guards: what the spec removed from this row is
                // absent although its conditions hold (the content scrolls,
                // the session has a native view to switch from) ...
                assert!(
                    session.native().recording_terminal_state.borrow().total_output_lines()
                        > usize::from(HEIGHT),
                    "the content is scrollable"
                );
                assert!(session.has_native_view());
                for gone in ["\u{2195}", "Switch to AH TUI", "AH TUI"] {
                    assert!(!row.contains(gone), "`{gone}` in {row:?}");
                }
                // ... and the changes segment follows the snapshot mode.
                assert_eq!(
                    row.contains("changes recorded") || row.contains('\u{25F3}'),
                    on,
                    "{snapshots:?}: {row:?}"
                );
            }
        }
    }
}

/// SVSB-AREQ5: in a Claude Code session the row's first glyph is in the third
/// column (Claude Code's own inset, where its `⏵⏵ bypass permissions` line
/// starts) and its last glyph two columns before the right edge; in a Codex
/// session one column in at both ends.
#[test]
fn native_live_row_gutters_match_the_agent_at_202_columns() {
    let mut log = TestLog::new("native_live_row_gutters_match_the_agent_at_202_columns");
    for (agent, inset) in AGENTS {
        let mut session = live_session(202, agent, FsSnapshotMode::Enabled);
        let row = status_row(&mut session, 202);
        log.line(format!("{agent:?}: {row:?}"));
        let cells: Vec<char> = row.chars().collect();
        let first = cells.iter().position(|c| *c != ' ').expect("a drawn row");
        let last = cells.iter().rposition(|c| *c != ' ').expect("a drawn row");
        assert_eq!(first, inset, "{agent:?}: the first glyph's column: {row:?}");
        assert_eq!(
            cells[first], '\u{26E8}',
            "{agent:?}: the row starts with the halts"
        );
        assert_eq!(
            last,
            202 - 1 - inset,
            "{agent:?}: the last glyph's column: {row:?}"
        );
        assert!(row.trim_end().ends_with(CAPTION), "{row:?}");
    }
}

/// § "When the row is too narrow", walked one column at a time from 202 down
/// to 1 for a Claude Code session: every width shows exactly the forms its
/// range calls for, in the order the spec gives up segments — the caption's
/// short form, the halts and changes' compact forms, the changes without its
/// disk size, the caption's key-only form, the spending rate (step 7), then
/// the changes, the halts, the cost (step 11) and `N% ctx` dropping, and
/// nothing on a row too narrow for the caption.
#[test]
fn native_live_row_narrows_in_the_specified_order() {
    let mut log = TestLog::new("native_live_row_narrows_in_the_specified_order");
    let row_of = |left: String, right: &str| words(&format!("{left} {CONTEXT} {right}"));
    let with_snapshots: Vec<(u16, u16, String)> = vec![
        (113, 202, row_of(with_cost(&sep(HALTS, CHANGES)), CAPTION)),
        (
            102,
            112,
            row_of(with_cost(&sep(HALTS, CHANGES)), CAPTION_SHORT),
        ),
        (
            69,
            101,
            row_of(
                with_cost(&sep(HALTS_COMPACT, CHANGES_COMPACT)),
                CAPTION_SHORT,
            ),
        ),
        (
            60,
            68,
            row_of(
                with_cost(&sep(HALTS_COMPACT, CHANGES_NO_DISK)),
                CAPTION_SHORT,
            ),
        ),
        (
            48,
            59,
            row_of(with_cost(&sep(HALTS_COMPACT, CHANGES_NO_DISK)), CAPTION_KEY),
        ),
        // 7. The spending rate.
        (
            38,
            47,
            row_of(sep(&sep(HALTS_COMPACT, CHANGES_NO_DISK), COST), CAPTION_KEY),
        ),
        // 10. The changes, then the halts.
        (32, 37, row_of(sep(HALTS_COMPACT, COST), CAPTION_KEY)),
        (26, 31, row_of(COST.to_string(), CAPTION_KEY)),
        // 11. The cost; 12. `N% ctx`.
        (19, 25, words(&format!("{CONTEXT} {CAPTION_KEY}"))),
        (10, 18, CAPTION_KEY.to_string()),
        (1, 9, String::new()),
    ];
    let without_snapshots: Vec<(u16, u16, String)> = vec![
        (81, 202, row_of(with_cost(HALTS), CAPTION)),
        (70, 80, row_of(with_cost(HALTS), CAPTION_SHORT)),
        (54, 69, row_of(with_cost(HALTS_COMPACT), CAPTION_SHORT)),
        (42, 53, row_of(with_cost(HALTS_COMPACT), CAPTION_KEY)),
        (32, 41, row_of(sep(HALTS_COMPACT, COST), CAPTION_KEY)),
        (26, 31, row_of(COST.to_string(), CAPTION_KEY)),
        (19, 25, words(&format!("{CONTEXT} {CAPTION_KEY}"))),
        (10, 18, CAPTION_KEY.to_string()),
        (1, 9, String::new()),
    ];
    for (snapshots, ranges) in [
        (FsSnapshotMode::Enabled, with_snapshots),
        (FsSnapshotMode::Disabled, without_snapshots),
    ] {
        for (low, high, expected) in ranges {
            for width in low..=high {
                let mut session = live_session(width, AgentSoftware::Claude, snapshots);
                let row = status_row(&mut session, width);
                log.line(format!("{snapshots:?} {width}: {row:?}"));
                assert_eq!(words(&row), expected, "{snapshots:?}, {width} columns");
                // The gutters hold at every width: two blank columns after
                // the last glyph and, when the left group is shown, before
                // its first.
                if expected.starts_with('\u{26E8}') || expected.starts_with('$') {
                    assert!(
                        row.starts_with("  \u{26E8}") || row.starts_with("  $"),
                        "{snapshots:?}, {width}: the left gutter is two columns: {row:?}"
                    );
                }
                if !expected.is_empty() {
                    assert!(
                        row.ends_with(&format!("{CAPTION_KEY}  "))
                            || row.ends_with(&format!("{CAPTION_SHORT}  "))
                            || row.ends_with(&format!("{CAPTION}  ")),
                        "{snapshots:?}, {width}: the right gutter is two columns: {row:?}"
                    );
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Where the spec keeps what the live row drops
// ---------------------------------------------------------------------------

/// The post-record viewer keeps its switch affordance (SVSB-AREQ4), docked
/// after `N% ctx` by two spaces, in the gutter of the session's agent
/// (§ Gutters); its changes segment follows the snapshot mode too.
#[test]
fn post_record_viewer_row_keeps_the_switch_affordance() {
    let mut log = TestLog::new("post_record_viewer_row_keeps_the_switch_affordance");
    for (agent, inset) in AGENTS {
        for width in [120u16, 202] {
            let mut session =
                post_record_session(width, agent, FsSnapshotMode::Enabled, ActiveUi::Native);
            let row = status_row(&mut session, width);
            log.line(format!("{agent:?} {width}: {row:?}"));
            assert_eq!(
                row,
                expected_row(
                    width,
                    inset,
                    &with_cost(&sep(HALTS, CHANGES)),
                    &format!("{CONTEXT}  F4 Switch to AH TUI")
                ),
                "{agent:?}, {width} columns"
            );
        }
        let mut session =
            post_record_session(80, agent, FsSnapshotMode::Disabled, ActiveUi::Native);
        let row = status_row(&mut session, 80);
        log.line(format!("{agent:?} 80, no snapshots: {row:?}"));
        assert_eq!(
            row,
            expected_row(
                80,
                inset,
                &with_cost(HALTS),
                &format!("{CONTEXT}  F4 Switch to AH TUI")
            ),
            "{agent:?}, without snapshots"
        );
    }
}

/// The Agent Activity view keeps its switch affordance and the default
/// gutter of 1 whatever the agent (§ Gutters).
#[test]
fn activity_view_row_keeps_the_switch_affordance_and_the_default_gutter() {
    let mut log =
        TestLog::new("activity_view_row_keeps_the_switch_affordance_and_the_default_gutter");
    let mut session = post_record_session(
        120,
        AgentSoftware::Claude,
        FsSnapshotMode::Enabled,
        ActiveUi::Activity,
    );
    let row = status_row(&mut session, 120);
    log.line(format!("{row:?}"));
    assert_eq!(
        row,
        expected_row(
            120,
            1,
            &with_cost(&sep(HALTS, CHANGES)),
            &format!("{CONTEXT}  F4 Switch to Claude TUI")
        )
    );
}

/// The live recorder's leader-mode row still names the switch
/// (§ Leader mode), in the session's gutter.
#[test]
fn leader_mode_row_still_names_the_switch() {
    let mut log = TestLog::new("leader_mode_row_still_names_the_switch");
    let mut session = live_session(202, AgentSoftware::Claude, FsSnapshotMode::Enabled);
    let leader = KeyEvent::new(KeyCode::Char('6'), KeyModifiers::CONTROL);
    session.handle_live_key(leader, false, &mut NoSwitch).expect("leader");
    assert!(session.leader_pending());
    let row = status_row(&mut session, 202);
    log.line(format!("{row:?}"));
    assert!(
        row.starts_with(
            "  h All commands   t Switch to AH TUI   c Context   $ Cost   F10 Close session"
        ),
        "{row:?}"
    );
}
