// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session viewer's status row as each view draws it
//! (`specs/Session-Viewer-Status-Bar.md` § Layout, § Gutters and § "When the
//! row is too narrow"; SVSB-AREQ1, SVSB-AREQ2, SVSB-AREQ4, SVSB-AREQ5,
//! SVSB-AREQ6, SVSB-AREQ10, SVSB-AREQ13).
//!
//! Layer: the real `SwitchableSession` the live recorder builds
//! (`SwitchableSession::for_live_recording`) and the one the post-record
//! viewer builds (`SwitchableSession::new`), fed the way their loops feed
//! them (PTY bytes, a usage record, the halts and snapshot
//! figures, the session's agent and snapshot mode) and rendered through the
//! real renderer into a `TestBackend`. The terminal is a `TestBackend`
//! instead of a TTY.
//!
//! # Test doubles
//!
//! The `tools` widget tests (SVSB-AREQ13) give the session `RecordingTools`,
//! a fake of the `WorkspaceTools` port (`ah_tui::workspace_tools`). The port
//! is the boundary between the session TUI and how a tool is started (the
//! `[workspace-tools]` configuration, `ah session run` and the multiplexer
//! placement, the TUI Workspace Tools plan's M3); what these tests check is
//! the TUI's side of it: which tools have a chip, what each chip shows, and
//! which tool and which kind of opening a click on it asks the port for.
//! The fake answers which tools are configured and records every call; it
//! replaces nothing the TUI does itself.
//!
//! The rows are compared whole, cell by cell, gutters and spacer included.

use std::cell::RefCell;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_domain_types::AgentSoftware;
use ah_recorder::TerminalState;
use ah_rest_api_contract::types::SessionSnapshotFootprint;
use ah_tui::settings::Settings;
use ah_tui::switchable::{ActiveUi, SwitchMouseOutcome, SwitchableSession, TerminalModeSwitch};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::FsSnapshotMode;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use ah_tui::workspace_tools::{ToolOpening, WorkspaceTool, WorkspaceToolError, WorkspaceTools};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::UnicodeWidthStr;

#[path = "support/viewer_dependencies.rs"]
mod viewer_dependencies;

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

const HALTS: &str = "3 halts prevented";
const HALTS_COMPACT: &str = "3 halts";
const CHANGES: &str = "5 changes recorded \u{00B7} 412 MB";
const CHANGES_NO_DISK: &str = "5 changes";
const CONTEXT: &str = "30% ctx";
/// The cost of the fixture's one request (60,000 uncached input tokens of
/// Claude Sonnet 4.5 at its $3 per million, LRC-AREQ2), and its spending
/// rate, long idle (the request completed at the epoch's first millisecond).
const COST: &str = "$0.18";
const RATE: &str = "$0.00/h";
/// The leader caption: the `{leader}` widget and the default template's text
/// after it (SVSB-AREQ20), then its compact form, the text shortened to `…`.
const CAPTION: &str = "Ctrl+6 then";
const CAPTION_SHORT: &str = "Ctrl+6 \u{2026}";
/// The model of the fixture's request (`claude-sonnet-4-5`) as the `model`
/// widget names it (SVSB-AREQ14, assets/model-names.json).
const MODEL: &str = "Sonnet 4.5";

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
    let autocomplete_deps = viewer_dependencies::viewer_dependencies(Settings::default());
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

/// M16b: the status-row tests' viewers and Activity models get the
/// dependencies `ah session view` gives a viewer outside any repository, so
/// that none indexes the agent-harbor checkout
/// (`support/viewer_dependencies.rs`). That index took four of these tests
/// past nextest's 60-second limit.
///
/// Falsifying mutation: `viewer_dependencies` enumerating the working
/// directory (`ah_repo::VcsRepo::new(".")`, as the helpers did before M16b)
/// fails the first assertion with the checkout's tracked-file count.
#[tokio::test(flavor = "multi_thread")]
async fn the_status_row_fixtures_do_not_index_the_checkout() {
    use futures::StreamExt as _;

    let mut log = TestLog::new("the_status_row_fixtures_do_not_index_the_checkout");
    let deps = viewer_dependencies::viewer_dependencies(Settings::default());
    let files = deps
        .workspace_files
        .stream_repository_files()
        .await
        .expect("the workspace file stream")
        .count()
        .await;
    log.line(format!("workspace files: {files}"));
    assert_eq!(
        files, 0,
        "the status-row viewers enumerate the workspace's files"
    );
    // The term index of an empty workspace is ready at once. The bound is
    // generous for a loaded host; the checkout's index takes tens of seconds
    // in a debug build.
    let started = Instant::now();
    while !deps.workspace_terms.is_ready() {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the workspace term index was not ready in 10 s"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    log.line(format!("term index ready in {:?}", started.elapsed()));
}

/// M16b: building, drawing and dropping a live status-row session costs
/// milliseconds, so a test that narrows the row one column at a time (about
/// 400 sessions) stays well inside nextest's 60-second limit. Twenty in 5 s
/// leaves a wide margin for a loaded host. With an Activity model that
/// indexes the checkout they took 19.4 s on gpu-server-002 (2026-12-13), and
/// the narrowing test 428 s.
///
/// Falsifying mutation: `make_activity` passing no autocomplete dependencies
/// (the Activity model then indexes the working directory,
/// `viewer::default_autocomplete_dependencies`) fails it.
#[test]
fn twenty_live_status_row_sessions_take_seconds_not_minutes() {
    let mut log = TestLog::new("twenty_live_status_row_sessions_take_seconds_not_minutes");
    let started = Instant::now();
    for width in 100..120u16 {
        let mut session = live_session(width, AgentSoftware::Claude, FsSnapshotMode::Enabled);
        let row = status_row(&mut session, width);
        log.line(format!("{width}: {:?} {row:?}", started.elapsed()));
    }
    let elapsed = started.elapsed();
    log.line(format!("twenty sessions in {elapsed:?}"));
    assert!(
        elapsed < Duration::from_secs(5),
        "twenty live sessions took {elapsed:?}"
    );
}

fn make_activity() -> AgentSessionViewModel {
    AgentSessionViewModel::new(
        "status-row",
        Vec::new(),
        HEIGHT as usize - 4,
        Settings::default(),
        Some(viewer_dependencies::viewer_dependencies(Settings::default())),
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

/// The row a view draws (§ Layout, SVSB-AREQ14): `inset` blank columns, the
/// left group, the centre group centred in the free room between the left
/// and the right group, the right group and `inset` blank columns. Groups
/// are written out literally by each test; an empty group takes no room.
fn expected_row(width: u16, inset: usize, left: &str, centre: &str, right: &str) -> String {
    let width = usize::from(width);
    let left_end = inset + left.width();
    let right_start = width
        .checked_sub(inset + right.width())
        .unwrap_or_else(|| panic!("the right group does not fit {width} columns: {right:?}"));
    let free = right_start
        .checked_sub(left_end + centre.width())
        .unwrap_or_else(|| panic!("the groups do not fit {width} columns"));
    let before = free / 2;
    format!(
        "{pad}{left}{}{centre}{}{right}{pad}",
        " ".repeat(before),
        " ".repeat(free - before),
        pad = " ".repeat(inset),
    )
}

/// The row with runs of spaces collapsed.
fn words(row: &str) -> String {
    row.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn sep(a: &str, b: &str) -> String {
    format!("{a} \u{2022} {b}")
}

/// The indicators (the right group, SVSB-AREQ14) in the WebUI's order: the
/// model, the cost, the spending rate and `N% ctx`, followed by `rest` (the
/// halts and the changes).
fn indicators(rest: &str) -> String {
    sep(&sep(&sep(&sep(MODEL, COST), RATE), CONTEXT), rest)
}

/// The live recorder's global shortcuts without an inbox source: New
/// conversation and All shortcuts by their post-leader keys (SVSB-AREQ14).
const LIVE_SHORTCUTS: &str = "n New conversation \u{2022} ? All shortcuts";
const HELP: &str = "? All shortcuts";

/// The agents of the matrix and their gutters (§ Gutters).
const AGENTS: [(AgentSoftware, usize); 2] = [(AgentSoftware::Claude, 2), (AgentSoftware::Codex, 1)];

// ---------------------------------------------------------------------------
// The default layout at 80, 120 and 200 columns (M16, SVSB-AREQ14)
// ---------------------------------------------------------------------------

/// The live recorder's left group: the leader caption, then New
/// conversation and All shortcuts by their post-leader keys (SVSB-AREQ14,
/// the operator's decision of 2026-12-02); the caption ends in the
/// template's text, so one space follows it (SVSB-AREQ20).
fn live_left(caption: &str) -> String {
    format!("{caption} {LIVE_SHORTCUTS}")
}

/// M17 (SVSB-AREQ20; M16's test of the same rows, brought to the new
/// caption): the native live recorder's default row, `{leader:5} then
/// {new:20} {help:40} {inbox:95} {next:90} {tools:10} {switch:35} {spacer}
/// {model:75} {cost:80} {cost-rate:50} {context:85} {halts:70} {changes:65}
/// {shared:60}` (§ Layout), for Claude Code (gutter 2) and Codex (gutter 1),
/// with snapshots on and off, at 80, 120 and 200 columns: exact rows.
///
/// The leader caption `Ctrl+6 then` is the row's first item, the shortcuts
/// follow it one space on, and the indicators end at the right gutter;
/// nothing is centred and there is no runway (SVSB-AREQ17). 200 columns show
/// both groups whole. At 120 the labels shorten (`then` to `…`, the halts and
/// the changes) and, with snapshots on, nothing else needs to go. At 80 New
/// conversation (20) drops, then All shortcuts (40) and the caption with it,
/// the last leader command gone: the indicators are kept before any
/// shortcut. Without snapshots there is no changes segment (SVSB-AREQ1) and
/// no New conversation (SVSB-AREQ18). No row has a scroll position
/// (SVSB-AREQ2), and the word `key` is gone (SVSB-AREQ20).
#[test]
fn m17_default_rows_at_80_120_and_200_columns() {
    let mut log = TestLog::new("m17_default_rows_at_80_120_and_200_columns");
    for (agent, inset) in AGENTS {
        for snapshots in [FsSnapshotMode::Enabled, FsSnapshotMode::Disabled] {
            let on = snapshots == FsSnapshotMode::Enabled;
            for width in [80u16, 120, 200] {
                let mut session = live_session(width, agent, snapshots);
                let row = status_row(&mut session, width);
                log.line(format!("{agent:?} {snapshots:?} {width}: {row:?}"));
                let expected = match (on, width) {
                    (true, 200) => expected_row(
                        width,
                        inset,
                        &live_left(CAPTION),
                        "",
                        &indicators(&sep(HALTS, CHANGES)),
                    ),
                    // The compact caption leaves room for the changes' disk
                    // size in both agents' gutters.
                    (true, 120) => expected_row(
                        width,
                        inset,
                        &live_left(CAPTION_SHORT),
                        "",
                        &indicators(&sep(HALTS_COMPACT, "5 changes \u{00B7} 412 MB")),
                    ),
                    (true, _) => expected_row(
                        width,
                        inset,
                        "",
                        "",
                        &indicators(&sep(HALTS_COMPACT, CHANGES_NO_DISK)),
                    ),
                    // Without snapshots New conversation is not offered
                    // (SVSB-AREQ18): the caption and All shortcuts.
                    (false, 200 | 120) => expected_row(
                        width,
                        inset,
                        &format!("{CAPTION} {HELP}"),
                        "",
                        &indicators(HALTS),
                    ),
                    // The caption and the halts take their short forms.
                    (false, _) => expected_row(
                        width,
                        inset,
                        &format!("{CAPTION_SHORT} {HELP}"),
                        "",
                        &indicators(HALTS_COMPACT),
                    ),
                };
                assert_eq!(row, expected, "{agent:?}, {snapshots:?}, {width} columns");
                assert!(!row.contains("key"), "SVSB-AREQ20: {row:?}");
                // No runway (SVSB-AREQ17) and no centred group: whatever the
                // row shows ends at the right gutter.
                assert!(!row.contains('\u{27f3}'), "{row:?}");
                assert_eq!(
                    row.trim_end().len() + inset,
                    row.len(),
                    "{agent:?}, {snapshots:?}, {width}: the indicators end at the gutter: {row:?}"
                );

                // The vacuity guards: what the spec removed from this row is
                // absent although its conditions hold (the content scrolls) ...
                assert!(
                    session.native().recording_terminal_state.borrow().total_output_lines()
                        > usize::from(HEIGHT),
                    "the content is scrollable"
                );
                assert!(!row.contains('\u{2195}'), "{row:?}");
                // ... and the changes segment follows the snapshot mode.
                assert_eq!(row.contains(" changes"), on, "{snapshots:?}: {row:?}");
            }
        }
    }
}

/// M16 (SVSB-AREQ18, the operator's decision of 2026-12-02): New
/// conversation is offered only where it can act, inside Agent Harbor's own
/// multiplexer while the session records snapshots. A session outside that
/// multiplexer (an `ai --ah-lite` session in the operator's own tmux, or one
/// under no multiplexer) and one without snapshots show no
/// `n New conversation` widget, list no New conversation in the palette, and
/// take leader `n` as no follower; the same session inside Agent Harbor's
/// multiplexer with snapshots has all three.
#[test]
fn m16_new_conversation_is_offered_only_where_it_can_act() {
    use ah_tui::settings::KeyboardOperation;
    use ah_tui::switchable::LiveKeyOutcome;
    let mut log = TestLog::new("m16_new_conversation_is_offered_only_where_it_can_act");
    let key = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
    let leader = KeyEvent::new(KeyCode::Char('6'), KeyModifiers::CONTROL);
    for (own, snapshots, offered) in [
        (true, FsSnapshotMode::Enabled, true),
        (false, FsSnapshotMode::Enabled, false),
        (true, FsSnapshotMode::Disabled, false),
        (false, FsSnapshotMode::Disabled, false),
    ] {
        let case = format!("own multiplexer {own}, {snapshots:?}");
        let mut session = live_session(200, AgentSoftware::Claude, snapshots);
        session.set_multiplexer_is_agent_harbors(own);
        assert_eq!(session.new_conversation_offered(), offered, "{case}");

        // The widget.
        let row = status_row(&mut session, 200);
        log.line(format!("{case}: {row:?}"));
        assert_eq!(row.contains("New conversation"), offered, "{case}: {row:?}");
        // Vacuity guard: the rest of the left group is there either way.
        assert!(
            row.contains(&format!("{CAPTION} ")) && row.contains(HELP),
            "{case}: {row:?}"
        );

        // The palette row.
        session.handle_live_key(leader, false, &mut NoSwitch).expect("leader");
        session.handle_live_key(key('h'), false, &mut NoSwitch).expect("palette");
        let listed = session
            .palette()
            .expect("leader h opens the palette")
            .entries()
            .iter()
            .any(|entry| entry.operation == KeyboardOperation::NewConversation);
        assert_eq!(listed, offered, "{case}: the palette row");
        session
            .handle_live_key(
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                false,
                &mut NoSwitch,
            )
            .expect("close the palette");

        // The follower.
        session.handle_live_key(leader, false, &mut NoSwitch).expect("leader");
        let outcome = session.handle_live_key(key('n'), false, &mut NoSwitch).expect("n");
        log.line(format!("{case}: leader n -> {outcome:?}"));
        assert_eq!(
            outcome == LiveKeyOutcome::Operation(KeyboardOperation::NewConversation),
            offered,
            "{case}: leader n -> {outcome:?}"
        );
    }
}

/// M16 (SVSB-AREQ16, ACM-AREQ2): a built-in indicator whose fact the
/// session's agent already shows on its own screen is hidden from the native
/// row, by the capability model's record. agy 1.3.5 shows its model, so its
/// native live row has no model widget; the same session as Claude Code (the
/// control) shows it; the agy session's Agent Activity view, which does not
/// draw agy's screen, shows it; and an agy version no record covers shows it.
#[test]
fn m16_agy_hides_the_model_widget_claude_code_shows_it() {
    use ah_tui::view::status_bar::agent_screen_facts;
    let mut log = TestLog::new("m16_agy_hides_the_model_widget_claude_code_shows_it");
    let mut row_of = |agent: AgentSoftware, version: Option<&str>, active: ActiveUi| {
        let mut session = live_session(200, agent, FsSnapshotMode::Enabled);
        session.set_agent_screen_facts(agent_screen_facts(Some(agent), version));
        if active == ActiveUi::Activity {
            session.set_active(ActiveUi::Activity, &mut NoSwitch).expect("activity");
        }
        let row = status_row(&mut session, 200);
        log.line(format!("{agent:?} {version:?} {active:?}: {row:?}"));
        row
    };
    let agy = row_of(AgentSoftware::AntiGravity, Some("1.3.5"), ActiveUi::Native);
    assert!(
        !agy.contains(MODEL),
        "agy shows its model, so the row does not: {agy:?}"
    );
    // Vacuity guard: the other indicators are there, so the model is not
    // missing for want of a usage source.
    assert!(agy.contains(COST) && agy.contains(CONTEXT), "{agy:?}");
    let claude = row_of(AgentSoftware::Claude, Some("2.1.312"), ActiveUi::Native);
    assert!(
        claude.contains(MODEL),
        "Claude Code does not show its model: {claude:?}"
    );
    let activity = row_of(
        AgentSoftware::AntiGravity,
        Some("1.3.5"),
        ActiveUi::Activity,
    );
    assert!(
        activity.contains(MODEL),
        "the Activity view keeps every widget: {activity:?}"
    );
    let unrecorded = row_of(AgentSoftware::AntiGravity, Some("1.2.0"), ActiveUi::Native);
    assert!(
        unrecorded.contains(MODEL),
        "no record, nothing hidden: {unrecorded:?}"
    );
    // The agy row is the Claude Code row without the model and its separator.
    assert_eq!(
        words(&agy).replace(&format!("{MODEL} \u{2022} "), ""),
        words(&claude).replace(&format!("{MODEL} \u{2022} "), "")
    );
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
        assert!(
            row[first..].starts_with(&live_left(CAPTION)),
            "{agent:?}: the row starts with the leader caption, then the shortcuts: {row:?}"
        );
        assert_eq!(
            last,
            202 - 1 - inset,
            "{agent:?}: the last glyph's column: {row:?}"
        );
        // The indicators end the row, and there is no switch (SVSB-AREQ4).
        assert!(row.trim_end().ends_with(CHANGES), "{row:?}");
        assert!(!row.contains("Switch to AH TUI"), "{row:?}");
    }
}

/// § "When the row is too narrow", walked one column at a time from 202 down
/// to 1 for a Claude Code session: the labels shorten first (the caption,
/// the halts and changes, the changes' disk size); then New conversation
/// (priority 20) drops, then All shortcuts (40) and the caption with it (the
/// live row has no switch, SVSB-AREQ4); then
/// the indicators in their order (the spending rate, the changes, the halts,
/// the model, the cost) and `N% ctx` last. Each, once gone, stays gone, and
/// the gutters hold at every width.
#[test]
fn native_live_row_narrows_in_the_specified_order() {
    let mut log = TestLog::new("native_live_row_narrows_in_the_specified_order");
    for snapshots in [FsSnapshotMode::Enabled, FsSnapshotMode::Disabled] {
        let rows: Vec<(u16, String)> = (1..=202u16)
            .map(|width| {
                let mut session = live_session(width, AgentSoftware::Claude, snapshots);
                let row = status_row(&mut session, width);
                log.line(format!("{snapshots:?} {width}: {row:?}"));
                // The gutters stay blank at every width.
                if width >= 4 {
                    assert!(
                        row.starts_with("  ") && row.ends_with("  "),
                        "{snapshots:?}, {width}: the gutters: {row:?}"
                    );
                }
                (width, words(&row))
            })
            .collect();
        // The width below which `needle` is gone: one less than the
        // narrowest width that shows it.
        let gone_below = |needle: &str| -> u16 {
            rows.iter()
                .filter(|(_, row)| row.contains(needle))
                .map(|(width, _)| *width)
                .min()
                .unwrap_or_else(|| panic!("{snapshots:?}: `{needle}` is never shown"))
                - 1
        };
        let mut needles = vec![CAPTION, HALTS];
        if snapshots == FsSnapshotMode::Enabled {
            needles.extend(["\u{00B7} 412 MB"]);
        }
        // Without snapshots New conversation is not offered at all
        // (SVSB-AREQ18).
        if snapshots == FsSnapshotMode::Enabled {
            needles.push("New conversation");
        }
        needles.extend(["All shortcuts", RATE]);
        if snapshots == FsSnapshotMode::Enabled {
            needles.push(CHANGES_NO_DISK);
        }
        needles.extend([HALTS_COMPACT, MODEL, COST, CONTEXT]);
        let order: Vec<(u16, &str)> = needles.iter().map(|n| (gone_below(n), *n)).collect();
        assert!(
            order.windows(2).all(|pair| pair[0].0 > pair[1].0),
            "{snapshots:?}: {order:?}"
        );
        // The caption goes with All shortcuts, the last leader command.
        assert_eq!(
            gone_below(CAPTION_SHORT),
            gone_below("All shortcuts"),
            "{snapshots:?}"
        );
        assert_eq!(rows[0].1, "", "a row of one column shows nothing");
    }
}

// ---------------------------------------------------------------------------
// The post-record viewer and the Agent Activity view
// ---------------------------------------------------------------------------

/// The post-record viewer's row, `{leader:5} {help:40} {tools:10}
/// {switch:35} {spacer} {model:75} …` (§ Layout, M16): All shortcuts by its
/// own key (the viewer has no leader, so no caption) and the switch
/// affordance docked after it on the left, the indicators at the right
/// gutter, in the gutter of the session's agent (§ Gutters). At 120 columns
/// only the switch takes its short form; at 80, without snapshots, the short
/// switch still fits beside All shortcuts with the halts compact.
#[test]
fn post_record_viewer_row_keeps_the_switch_affordance() {
    let mut log = TestLog::new("post_record_viewer_row_keeps_the_switch_affordance");
    for (agent, inset) in AGENTS {
        for (width, switch) in [(200u16, "F4 Switch to AH TUI"), (120, "AH TUI")] {
            let mut session =
                post_record_session(width, agent, FsSnapshotMode::Enabled, ActiveUi::Native);
            let row = status_row(&mut session, width);
            log.line(format!("{agent:?} {width}: {row:?}"));
            assert_eq!(
                row,
                expected_row(
                    width,
                    inset,
                    &format!("{HELP}  {switch}"),
                    "",
                    &indicators(&sep(HALTS, CHANGES)),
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
                &format!("{HELP}  AH TUI"),
                "",
                &indicators(HALTS_COMPACT)
            ),
            "{agent:?}, without snapshots"
        );
    }
}

/// The Agent Activity view keeps its switch affordance, docked after All
/// shortcuts on the left (§ Layout, M16), and the default gutter of 1
/// whatever the agent (§ Gutters).
#[test]
fn activity_view_row_keeps_the_switch_affordance_and_the_default_gutter() {
    let mut log =
        TestLog::new("activity_view_row_keeps_the_switch_affordance_and_the_default_gutter");
    for (width, switch) in [(200u16, "F4 Switch to Claude TUI"), (120, "Claude TUI")] {
        let mut session = post_record_session(
            width,
            AgentSoftware::Claude,
            FsSnapshotMode::Enabled,
            ActiveUi::Activity,
        );
        let row = status_row(&mut session, width);
        log.line(format!("{width}: {row:?}"));
        assert_eq!(
            row,
            expected_row(
                width,
                1,
                &format!("{HELP}  {switch}"),
                "",
                &indicators(&sep(HALTS, CHANGES))
            ),
            "{width}"
        );
    }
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
            "  h All commands   Tab Switch to AH TUI   c Context   $ Cost   F10 Close session"
        ),
        "{row:?}"
    );
}

// ---------------------------------------------------------------------------
// SVSB-AREQ13: the `tools` widget
// ---------------------------------------------------------------------------

/// A recording fake of the `WorkspaceTools` port (justified in the header):
/// it says which tools are configured and records every opening asked of it.
#[derive(Clone, Default)]
struct RecordingTools {
    configured: Vec<WorkspaceTool>,
    calls: Arc<Mutex<Vec<(WorkspaceTool, ToolOpening)>>>,
}

impl RecordingTools {
    fn with(configured: &[WorkspaceTool]) -> Self {
        Self {
            configured: configured.to_vec(),
            ..Self::default()
        }
    }

    fn calls(&self) -> Vec<(WorkspaceTool, ToolOpening)> {
        self.calls.lock().unwrap().clone()
    }
}

impl WorkspaceTools for RecordingTools {
    fn is_configured(&self, tool: WorkspaceTool) -> bool {
        self.configured.contains(&tool)
    }

    fn open(
        &mut self,
        tool: WorkspaceTool,
        opening: ToolOpening,
    ) -> Result<ah_tui::workspace_tools::ToolOpened, WorkspaceToolError> {
        self.calls.lock().unwrap().push((tool, opening));
        Ok(ah_tui::workspace_tools::ToolOpened::Placed)
    }
}

/// The leader (0x1E, `Ctrl+6`).
fn leader() -> KeyEvent {
    KeyEvent::new(KeyCode::Char('6'), KeyModifiers::CONTROL)
}

/// The column (cell index) `needle` starts at in `row`, a row of one-cell
/// glyphs up to it.
fn column_of(row: &str, needle: &str) -> u16 {
    let at = row.find(needle).unwrap_or_else(|| panic!("`{needle}` is not in {row:?}"));
    u16::try_from(row[..at].chars().count()).expect("a column")
}

/// Click at `column` of the status row.
fn click(session: &mut SwitchableSession, column: u16) -> SwitchMouseOutcome {
    session.handle_mouse_click(column, HEIGHT - 1, &mut NoSwitch).expect("click")
}

/// With `terminal` and `editor` configured, the live recorder's Agent
/// Activity view's left group lists `t Shell  e Editor` after the shortcuts
/// and before the switch affordance (SVSB-AREQ13's _Observed_; TWT-AREQ3;
/// the layout of SVSB-AREQ14, M16): one chip
/// per configured tool, each its follower after the leader, the leader named
/// once by the caption, and no chip for the changes viewer, which is not
/// configured. The native live view's row shows the same chips (SVSB-AREQ1).
/// As the row narrows the widget takes its compact form, the keys only
/// (`t e`, step 5), before it drops (step 7, priority 10),
/// and it drops before New conversation (20); the caption stays while a
/// leader command is shown.
///
/// Negative control: the same session with no tool configured shows no
/// chip: its left group is the caption, the shortcuts and the switch alone.
#[test]
fn status_row_tools_widget_lists_configured_tools() {
    let mut log = TestLog::new("status_row_tools_widget_lists_configured_tools");
    let width = 202;
    let tools = RecordingTools::with(&[WorkspaceTool::Terminal, WorkspaceTool::Editor]);
    let right = indicators(&sep(HALTS, CHANGES));
    let left = |tail: &str| format!("{CAPTION} {LIVE_SHORTCUTS}{tail}");

    // The Agent Activity view of the live recorder.
    let mut session = live_session(width, AgentSoftware::Claude, FsSnapshotMode::Enabled);
    session.set_workspace_tools(Box::new(tools.clone()));
    session.set_active(ActiveUi::Activity, &mut NoSwitch).expect("activity");
    let row = status_row(&mut session, width);
    log.line(format!("activity: {row:?}"));
    assert_eq!(
        row,
        expected_row(
            width,
            1,
            &left(" \u{2022} t Shell  e Editor  F4 Switch to Claude TUI"),
            "",
            &right,
        ),
    );
    assert!(
        !row.contains("Changes "),
        "no chip for the changes viewer: {row:?}"
    );

    // The negative control: nothing configured, no chip.
    let mut bare = live_session(width, AgentSoftware::Claude, FsSnapshotMode::Enabled);
    bare.set_active(ActiveUi::Activity, &mut NoSwitch).expect("activity");
    let bare_row = status_row(&mut bare, width);
    log.line(format!("activity, nothing configured: {bare_row:?}"));
    assert_eq!(
        bare_row,
        expected_row(width, 1, &left("  F4 Switch to Claude TUI"), "", &right),
    );

    // The native live view, in Claude Code's gutter of 2.
    session.set_active(ActiveUi::Native, &mut NoSwitch).expect("native");
    let row = status_row(&mut session, width);
    log.line(format!("native: {row:?}"));
    assert_eq!(
        row,
        expected_row(width, 2, &left(" \u{2022} t Shell  e Editor"), "", &right),
    );

    // Narrowing (§ "When the row is too narrow"): the native live row walked
    // one column at a time from 202 columns down, until both the widget and
    // New conversation are gone. Every transition this test reads (the full
    // form, the compact form, the widget dropping, then New conversation
    // dropping) happens above that width, so the walk stops there instead of
    // building a session for each narrower width no assertion reads (each
    // costs a whole live session, and the full walk to one column took
    // minutes on a loaded host).
    let shows = |words: &[String], needle: &[&str]| -> bool {
        words
            .windows(needle.len())
            .any(|window| window.iter().zip(needle).all(|(a, b)| a == b))
    };
    let mut rows: Vec<(u16, Vec<String>)> = Vec::new();
    for w in (1..=width).rev() {
        let mut session = live_session(w, AgentSoftware::Claude, FsSnapshotMode::Enabled);
        session.set_workspace_tools(Box::new(tools.clone()));
        let row = status_row(&mut session, w);
        log.line(format!("{w}: {row:?}"));
        let words: Vec<String> = row.split_whitespace().map(str::to_string).collect();
        let done = !shows(&words, &["t", "Shell"])
            && !shows(&words, &["t", "e"])
            && !shows(&words, &["New", "conversation"]);
        rows.push((w, words));
        if done {
            break;
        }
    }
    let narrowest = |needle: &[&str]| -> u16 {
        rows.iter()
            .filter(|(_, words)| shows(words, needle))
            .map(|(w, _)| *w)
            .min()
            .unwrap_or_else(|| panic!("`{needle:?}` is never shown"))
    };
    let full = narrowest(&["t", "Shell", "e", "Editor"]);
    let compact = narrowest(&["t", "e"]);
    let new_conversation = narrowest(&["New", "conversation"]);
    log.line(format!(
        "full {full}, compact {compact}, new {new_conversation}"
    ));
    assert!(
        compact < full,
        "the compact form `t e` outlasts the full one"
    );
    // Steps 1 to 4 shorten other labels first, so one column short of the
    // full form the widget is compact (step 5), not gone (step 7).
    let below_full = &rows.iter().find(|(w, _)| *w == full - 1).expect("walked").1;
    assert!(
        shows(below_full, &["t", "e"]),
        "{}: the compact form one column short of the full one: {below_full:?}",
        full - 1
    );
    assert!(
        new_conversation < compact,
        "the tools (priority 10) drop before New conversation (20)"
    );
    // The compact form is the keys only: where it is shown, no label is.
    for (w, words) in &rows {
        if shows(words, &["t", "e"]) && !shows(words, &["t", "Shell"]) {
            assert!(
                !words.iter().any(|word| word == "Shell" || word == "Editor"),
                "{w}: {words:?}"
            );
        }
    }
}

/// A click on `e Editor` asks the `WorkspaceTools` port for the editor,
/// opened or focused (`ToolOpening::OpenOrFocus`), exactly what leader `e`
/// asks for (SVSB-AREQ13: "a click on a chip does what its key does"); the
/// click needs no leader and reaches nothing else (`Composited`: the
/// recorder forwards nothing to the agent). It holds on the key's cell and
/// on the label's, in both views of the live recorder; `t Shell` opens the
/// terminal. The blanks between the chips are no target.
///
/// Negative control: with the editor not configured there is no chip, and a
/// click where it was drawn asks the port for nothing.
#[test]
fn status_row_tools_widget_click_opens_the_tool() {
    let mut log = TestLog::new("status_row_tools_widget_click_opens_the_tool");
    let width = 202;
    let open = |tool| (tool, ToolOpening::OpenOrFocus);

    // What the follower asks for: leader, then `e`.
    let follower = RecordingTools::with(&[WorkspaceTool::Terminal, WorkspaceTool::Editor]);
    let mut session = live_session(width, AgentSoftware::Claude, FsSnapshotMode::Enabled);
    session.set_workspace_tools(Box::new(follower.clone()));
    session.handle_live_key(leader(), false, &mut NoSwitch).expect("leader");
    session
        .handle_live_key(
            KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
            false,
            &mut NoSwitch,
        )
        .expect("e");
    assert_eq!(follower.calls(), vec![open(WorkspaceTool::Editor)]);

    for active in [ActiveUi::Native, ActiveUi::Activity] {
        let tools = RecordingTools::with(&[WorkspaceTool::Terminal, WorkspaceTool::Editor]);
        let mut session = live_session(width, AgentSoftware::Claude, FsSnapshotMode::Enabled);
        session.set_workspace_tools(Box::new(tools.clone()));
        session.set_active(active, &mut NoSwitch).expect("view");
        let row = status_row(&mut session, width);
        log.line(format!("{active:?}: {row:?}"));
        let editor = column_of(&row, "e Editor");
        let shell = column_of(&row, "t Shell");

        // The key's cell, then the label's last cell: the follower's call.
        for column in [editor, editor + "e Editor".len() as u16 - 1] {
            let outcome = click(&mut session, column);
            assert!(
                matches!(outcome, SwitchMouseOutcome::Composited),
                "{active:?}, column {column}: {outcome:?}"
            );
        }
        assert_eq!(
            tools.calls(),
            vec![open(WorkspaceTool::Editor), open(WorkspaceTool::Editor)],
            "{active:?}"
        );
        assert_eq!(&tools.calls()[..1], follower.calls().as_slice());
        // The blanks between `t Shell` and `e Editor` are no target.
        for column in shell + "t Shell".len() as u16..editor {
            click(&mut session, column);
        }
        assert_eq!(
            tools.calls().len(),
            2,
            "{active:?}: a click between the chips"
        );
        click(&mut session, shell + 2);
        assert_eq!(
            tools.calls().last(),
            Some(&open(WorkspaceTool::Terminal)),
            "{active:?}"
        );
        assert!(
            !session.leader_pending(),
            "{active:?}: a click enters no leader mode"
        );

        // The negative control: the editor unconfigured, the same column.
        let unconfigured = RecordingTools::with(&[WorkspaceTool::Terminal]);
        let mut session = live_session(width, AgentSoftware::Claude, FsSnapshotMode::Enabled);
        session.set_workspace_tools(Box::new(unconfigured.clone()));
        session.set_active(active, &mut NoSwitch).expect("view");
        let row = status_row(&mut session, width);
        log.line(format!("{active:?}, no editor: {row:?}"));
        assert!(!row.contains("Editor"), "{row:?}");
        for column in editor..editor + "e Editor".len() as u16 {
            click(&mut session, column);
        }
        assert!(
            !unconfigured.calls().contains(&open(WorkspaceTool::Editor)),
            "{active:?}: {:?}",
            unconfigured.calls()
        );
    }
}

/// The post-record viewer has no leader, so its chips carry no keys: its row
/// shows `Shell  Changes  Editor` before the switch affordance, after All
/// shortcuts on the left (the layout of SVSB-AREQ14, M16), in both its
/// views (SVSB-AREQ13, TWT-AREQ2), and shows no leader caption for them (the
/// caption is shown only while a leader command is, SVSB-AREQ14). A click on
/// a chip opens its tool as the live recorder's key would.
///
/// Negative control: with no tool configured the row is the one without the
/// widget (`post_record_viewer_row_keeps_the_switch_affordance`).
#[test]
fn status_row_tools_widget_has_no_keys_without_a_leader() {
    let mut log = TestLog::new("status_row_tools_widget_has_no_keys_without_a_leader");
    let width = 202;
    let right = indicators(&sep(HALTS, CHANGES));
    for (active, inset, switch) in [
        (ActiveUi::Native, 2, "F4 Switch to AH TUI"),
        (ActiveUi::Activity, 1, "F4 Switch to Claude TUI"),
    ] {
        let tools = RecordingTools::with(&WorkspaceTool::ALL);
        let mut session = post_record_session(
            width,
            AgentSoftware::Claude,
            FsSnapshotMode::Enabled,
            active,
        );
        session.set_workspace_tools(Box::new(tools.clone()));
        let row = status_row(&mut session, width);
        log.line(format!("{active:?}: {row:?}"));
        assert_eq!(
            row,
            expected_row(
                width,
                inset,
                &format!("{HELP} \u{2022} Shell  Changes  Editor  {switch}"),
                "",
                &right,
            ),
            "{active:?}"
        );
        assert!(
            !row.contains("t Shell") && !row.contains("g Changes") && !row.contains("e Editor"),
            "no chip carries a key: {row:?}"
        );
        assert!(!row.contains("Ctrl+6"), "no leader caption: {row:?}");

        let changes = column_of(&row, "Changes ");
        let outcome = click(&mut session, changes + 1);
        assert!(
            matches!(outcome, SwitchMouseOutcome::Composited),
            "{outcome:?}"
        );
        assert_eq!(
            tools.calls(),
            vec![(WorkspaceTool::Changes, ToolOpening::OpenOrFocus)]
        );

        // The negative control.
        let mut bare = post_record_session(
            width,
            AgentSoftware::Claude,
            FsSnapshotMode::Enabled,
            active,
        );
        let bare_row = status_row(&mut bare, width);
        log.line(format!("{active:?}, nothing configured: {bare_row:?}"));
        assert_eq!(
            bare_row,
            expected_row(width, inset, &format!("{HELP}  {switch}"), "", &right),
            "{active:?}"
        );
    }
}
