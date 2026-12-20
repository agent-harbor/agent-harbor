// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `TestLog::drop` reports the failure log's path on `stderr`, which AGENTS.md
// § "Test writing guidelines" requires; `clippy.toml` bans `eprintln!` in
// production code only, so it is allowed here as in the other integration
// tests that print on failure (`tests/prevented_halts_published.rs`).
#![allow(clippy::disallowed_methods)]

//! The halts popup (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ19,
//! § Halts popup; `specs/Prevented-Halts-Metric.md` PHM-AREQ2, § "Leaf
//! counters and their names"), Session-Analytics M7 D4: tests
//! `tui_halts_popup_lists_named_leaves` and the TUI half of
//! `leaf_names_come_from_one_table`.
//!
//! - **Content.** The popup drawn by the shared status-row popup on ratatui's
//!   `TestBackend` for sessions with no prevented halts, one source, one
//!   source with two leaves, and several sources, compared with insta
//!   snapshots, and checked against the rule written out from the code table
//!   (`ah_analytics::prevented_halts::leaf`): one row per non-zero leaf in the
//!   table's order, `<count> × <name>`; a source's group heading only when
//!   two or more of its leaves are non-zero; the "Stuck commands" note under
//!   that heading, or right under the one stall row when only one is
//!   non-zero; `Open analytics` last.
//! - **Hosts.** In each view that hosts the status row's popups — the live
//!   recorder's native view and its Agent Activity view
//!   (`SwitchableSession::for_live_recording`), the post-record viewer
//!   (`SwitchableSession::new` in `SessionReview`) and the `.ahr` replay
//!   viewer (`ReplayViewer`, built from a real recording by the functions
//!   `ah agent replay --viewer` runs) — a click on the drawn halts indicator
//!   opens the popup above it with the published leaves, and `Open analytics`
//!   (its click target or `Enter`) closes it and opens the host's Session
//!   Analytics view (M9; `tui_open_analytics_draws_session_analytics_in_every_host`
//!   checks what that view draws and how it closes).
//! - **Names come from one table.** Every leaf rendered alone and all of them
//!   together give exactly the table's names, and no source file of `ah-tui`
//!   spells a leaf name, a group name or the note.
//!
//! The leaves come from the real publication path: the recorded events go
//! through `ah_analytics::SessionPreventedHalts::publish_history`, the one
//! fold both hosts run, and reach the views through their production
//! ingestion (`SwitchableSession::feed_contract_session_event`, and
//! `ah_tui::replay::configure_replay_viewer` for a replay). Expected names
//! and headings are read from the code table, never written here.
//!
//! Stand-ins: the terminal (`TestBackend`) and the terminal-mode switch
//! (`NoSwitch`: the live recorder never changes modes).

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use ah_analytics::prevented_halts::leaf;
use ah_domain_types::PreventedHaltLeafCount;
use ah_recorder::TerminalState;
use ah_rest_api_contract::{ProxyHoldReason, SessionEvent};
use ah_tui::live_mouse::AgentMouseTracking;
use ah_tui::settings::Settings;
use ah_tui::switchable::{ActiveUi, LiveKeyOutcome, SwitchableSession, TerminalModeSwitch};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view::halts_popup::{
    HALTS_POPUP_TITLE, HaltsPopupLine, NOTHING_NEEDED_ROW, OPEN_ANALYTICS_ROW, halts_popup,
    halts_popup_content, halts_popup_lines,
};
use ah_tui::view::status_popup::PopupBody;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

#[path = "support/replay_fixture.rs"]
mod replay_fixture;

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
            eprintln!("log: {} ({size} bytes)", self.path.display());
        }
    }
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

const WIDTH: u16 = 202;
const HEIGHT: u16 = 40;

/// The live recorder never changes terminal modes.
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

fn make_native(mode: SessionViewerMode) -> SessionViewerViewModel {
    use ah_core::WorkspaceFilesEnumerator;
    use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};

    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(ah_repo::VcsRepo::new(PathBuf::from(".")).expect("repo"));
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
        "halts-popup",
        None,
        &Theme::default(),
    );
    let terminal_state = TerminalState::new_with_scrollback(HEIGHT, WIDTH, 100_000);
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
        "halts-popup",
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

/// The live recorder's session (`SwitchableSession::for_live_recording`).
fn live_session() -> SwitchableSession {
    SwitchableSession::for_live_recording(
        make_native(SessionViewerMode::LiveRecording),
        make_activity(),
        live_config(),
        Settings::default(),
        Theme::default(),
        Some("Claude".to_string()),
    )
}

/// The post-record viewer's session (`SwitchableSession::new` in
/// `SessionReview`, as `agent_session_loop::build_viewer_session` builds it).
fn post_record_session() -> SwitchableSession {
    SwitchableSession::new(
        ActiveUi::Native,
        make_native(SessionViewerMode::SessionReview),
        make_activity(),
        live_config(),
        live_config(),
        Settings::default(),
        Theme::default(),
        true,
    )
}

/// A recorded session whose episodes fall in four leaves of three sources:
/// a hold whose held answer was a rate limit (`proxy`), two stalls the agent
/// recovered from, a deadlock and a network wait (`stall`, two non-zero
/// leaves: headed), and a safety prompt answered behind the gate (`safety`),
/// recorded with the constructors their producers record with.
fn recorded_events() -> Vec<SessionEvent> {
    let mut events = SessionEvent::proxy_rate_limit_absorbed_pair(
        "req-1",
        2,
        1_000,
        ProxyHoldReason::RateLimit,
        10,
    );
    events.push(SessionEvent::anti_halting_resume_confirmed(
        "iv-1", "deadlock", 11,
    ));
    events.push(SessionEvent::anti_halting_resume_confirmed(
        "iv-2", "network", 12,
    ));
    events.push(SessionEvent::anti_halting_resume_confirmed(
        "perm-1",
        leaf::SAFETY_PROMPT_STALL_TYPE,
        13,
    ));
    events
}

/// The leaves [`recorded_events`] publish, in the table's order.
const RECORDED_LEAVES: [&str; 4] = [
    leaf::PROXY_RATE_LIMIT,
    leaf::STALL_DEADLOCK,
    leaf::STALL_NETWORK,
    leaf::SAFETY_PROMPT,
];

/// The session host's publication of `events`: the one fold both hosts run.
fn publication(events: &[SessionEvent]) -> SessionEvent {
    ah_analytics::SessionPreventedHalts::new("halts-popup").publish_history(events)
}

fn leaves(pairs: &[(&str, u64)]) -> Vec<PreventedHaltLeafCount> {
    pairs
        .iter()
        .map(|(key, count)| PreventedHaltLeafCount {
            leaf: (*key).to_string(),
            count: *count,
        })
        .collect()
}

/// `<count> × <name>` with the name read from the code table.
fn leaf_row(key: &str, count: u64) -> String {
    format!(
        "{count} \u{d7} {}",
        leaf::name_of(key).unwrap_or_else(|| panic!("{key} is a row of the leaf table"))
    )
}

fn left_click(column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn rows_of(buffer: &ratatui::buffer::Buffer, width: u16, height: u16) -> Vec<String> {
    (0..height)
        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

fn render_session(session: &mut SwitchableSession) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    session.render(&mut terminal).expect("render");
    rows_of(terminal.backend().buffer(), WIDTH, HEIGHT)
}

fn render_replay(viewer: &mut ah_tui::ReplayViewer) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    terminal.draw(|frame| viewer.render(frame)).expect("draw");
    rows_of(terminal.backend().buffer(), WIDTH, HEIGHT)
}

/// The column of `text` in `row`, in cells.
fn column_of(row: &str, text: &str) -> u16 {
    let byte = row.find(text).unwrap_or_else(|| panic!("{text:?} in {row:?}"));
    row[..byte].chars().count() as u16
}

/// The (column, row) where `text` is drawn in `frame`.
fn position_of(frame: &[String], text: &str) -> Option<(u16, u16)> {
    frame
        .iter()
        .enumerate()
        .find(|(_, row)| row.contains(text))
        .map(|(y, row)| (column_of(row, text), y as u16))
}

/// The popup's content rows as drawn in `frame` between its border's sides,
/// trimmed of the padding and of trailing blanks, from the row below the
/// title to the row above the bottom border.
fn drawn_popup_rows(frame: &[String], layout: ratatui::layout::Rect) -> Vec<String> {
    (layout.y + 1..layout.y + layout.height - 1)
        .map(|y| {
            frame[usize::from(y)]
                .chars()
                .skip(usize::from(layout.x) + 2)
                .take(usize::from(layout.width.saturating_sub(4)))
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect()
}

/// The columns the note has under its heading: the popup's 60 columns less
/// the border and padding (4) and the heading's indent (2).
const NOTE_ROOM: usize = 54;

/// `text` wrapped greedily at spaces into lines of at most `width` columns.
fn wrapped(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split(' ') {
        match lines.last_mut() {
            Some(line) if line.chars().count() + 1 + word.chars().count() <= width => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.to_string()),
        }
    }
    lines
}

/// The popup's rows the spec gives for the published `leaves`, written out
/// from the code table: one per non-zero leaf in the table's order,
/// `<count> × <name>`; a group's heading (and the note the table gives it)
/// before its first leaf only when two or more of its leaves are non-zero,
/// its leaves and the note (wrapped to the popup) then indented by two
/// columns under it; a group's note right under its leaf's row, indented
/// the same, when that leaf is its only non-zero one; `Nothing has been needed
/// yet` alone when no leaf is; `Open analytics` last.
fn expected_rows(published: &[(&str, u64)]) -> Vec<String> {
    let shown: Vec<(&leaf::Leaf, u64)> = leaf::LEAVES
        .iter()
        .filter_map(|l| {
            published
                .iter()
                .find(|(key, count)| *key == l.key && *count > 0)
                .map(|(_, count)| (l, *count))
        })
        .collect();
    let mut rows = Vec::new();
    let mut headed = BTreeSet::new();
    for (l, count) in &shown {
        let members = shown.iter().filter(|(other, _)| other.group == l.group).count();
        let group = leaf::group_of(l.key).filter(|_| members >= 2);
        if let Some(group) = group {
            if headed.insert(group.key) {
                rows.push(group.name.to_string());
                if let Some(note) = group.note {
                    rows.extend(wrapped(note, NOTE_ROOM).iter().map(|part| format!("  {part}")));
                }
            }
            rows.push(format!("  {}", leaf_row(l.key, *count)));
        } else {
            rows.push(leaf_row(l.key, *count));
            // A group's note when its lone non-zero leaf is not headed: right
            // under that row, indented as under a heading (driver decision
            // 2026-12-06: a lone stall row needs the explanation most).
            if let Some(note) = leaf::group_of(l.key).and_then(|group| group.note) {
                rows.extend(wrapped(note, NOTE_ROOM).iter().map(|part| format!("  {part}")));
            }
        }
    }
    if shown.is_empty() {
        rows.push(NOTHING_NEEDED_ROW.to_string());
    }
    rows.push(OPEN_ANALYTICS_ROW.to_string());
    rows
}

/// The popup drawn alone on a screen wide and tall enough for all of it,
/// anchored at the status row's right end: its rectangle's rows, for a
/// snapshot, and its content rows.
fn draw_popup_alone(published: &[(&str, u64)]) -> (String, Vec<String>) {
    const W: u16 = 64;
    const H: u16 = 30;
    let theme = Theme::default();
    let leaves = leaves(published);
    let mut popup = halts_popup();
    let mut terminal = Terminal::new(TestBackend::new(W, H)).expect("terminal");
    terminal
        .draw(|frame| {
            let content = halts_popup_content(&leaves, W, &theme);
            popup.render(frame, frame.area(), None, &content, &theme);
        })
        .expect("draw");
    let layout = popup.layout().expect("drawn").rect;
    let frame = rows_of(terminal.backend().buffer(), W, H);
    let boxed: Vec<String> = (layout.y..layout.y + layout.height)
        .map(|y| {
            frame[usize::from(y)]
                .chars()
                .skip(usize::from(layout.x))
                .take(usize::from(layout.width))
                .collect()
        })
        .collect();
    (boxed.join("\n"), drawn_popup_rows(&frame, layout))
}

/// What the replay host publishes and the post-record and live hosts take
/// in: the leaves of `publication`, as the view models hold them.
fn published_pairs(publication: &SessionEvent) -> Vec<(String, u64)> {
    let SessionEvent::PreventedHalts(level) = publication else {
        panic!("a prevented-halts publication: {publication:?}");
    };
    level
        .leaves
        .iter()
        .map(|entry| {
            (
                String::from_utf8(entry.leaf.clone()).expect("utf-8 key"),
                entry.count,
            )
        })
        .collect()
}

/// Check the drawn popup in `frame` against the rows of [`expected_rows`]
/// for `pairs`, and that its title is drawn.
fn assert_popup_shows(
    frame: &[String],
    layout: ratatui::layout::Rect,
    pairs: &[(&str, u64)],
    log: &mut TestLog,
    view: &str,
) {
    for row in frame {
        log.line(row.trim_end());
    }
    let top = &frame[usize::from(layout.y)];
    assert!(
        top.contains(&format!(" {HALTS_POPUP_TITLE} ")),
        "{view}: the title in the top border: {top:?}"
    );
    assert_eq!(
        drawn_popup_rows(frame, layout),
        expected_rows(pairs),
        "{view}: the popup's rows"
    );
}

// ---------------------------------------------------------------------------
// The content (snapshots)
// ---------------------------------------------------------------------------

/// § Halts popup: zero, one and several sources. A source is headed only
/// when two or more of its leaves are non-zero; "Stuck commands" carries the
/// note; rows are in the table's order whatever order they were published
/// in; a zero leaf is no row.
#[test]
fn tui_halts_popup_lists_named_leaves_snapshots() {
    let mut log = TestLog::new("tui_halts_popup_lists_named_leaves_snapshots");
    let cases: [(&str, Vec<(&str, u64)>); 6] = [
        ("zero_sources", vec![]),
        ("one_source_one_leaf", vec![(leaf::PROXY_RATE_LIMIT, 2)]),
        (
            "one_source_two_leaves",
            vec![(leaf::PROXY_ROTATION_LIMIT, 1), (leaf::PROXY_RATE_LIMIT, 3)],
        ),
        ("one_stall_leaf", vec![(leaf::STALL_INTERACTIVE, 1)]),
        (
            "several_sources",
            vec![
                (leaf::PROXY_OVERLOAD, 1),
                (leaf::LOOP_DISPATCHER_RESTART, 1),
                (leaf::MANAGER_ANSWER, 2),
                (leaf::MANAGER_CONTINUE, 1),
                (leaf::STALL_DEADLOCK, 3),
                (leaf::STALL_NETWORK, 1),
                (leaf::STALL_BUSY_LOOP, 0),
                (leaf::SAFETY_PROMPT, 1),
            ],
        ),
        (
            "all_leaves",
            leaf::LEAVES.iter().map(|l| (l.key, 1)).collect(),
        ),
    ];
    let mut failures = Vec::new();
    let mut drawn = Vec::new();
    let mut drawn_rows = Vec::new();
    for (name, published) in &cases {
        let (boxed, rows) = draw_popup_alone(published);
        drawn_rows.push(rows.clone());
        log.line(format!("== {name}\n{boxed}"));
        let expected = expected_rows(published);
        if rows != expected {
            failures.push(format!("{name}: drawn {rows:#?}\nexpected {expected:#?}"));
        }
        drawn.push((*name, boxed));
    }
    // The headings the cases must show, so none passes on a rule that never
    // heads anything or heads every source.
    let several = expected_rows(&cases[4].1);
    let heading = |key: &str| leaf::group_of(key).expect("a group").name.to_string();
    for (present, key) in [
        (true, leaf::MANAGER_ANSWER),
        (true, leaf::STALL_DEADLOCK),
        (false, leaf::PROXY_OVERLOAD),
        (false, leaf::LOOP_DISPATCHER_RESTART),
    ] {
        assert_eq!(
            several.contains(&heading(key)),
            present,
            "several_sources: heading of {key}"
        );
    }
    assert!(
        !expected_rows(&cases[3].1).contains(&heading(leaf::STALL_INTERACTIVE)),
        "one stall leaf is not headed"
    );
    // The "Stuck commands" note shows whenever a stall leaf is non-zero: a
    // lone stall row is followed directly by the note, indented, with no
    // heading above it; under the heading when two or more are.
    let note = leaf::group_of(leaf::STALL_INTERACTIVE)
        .and_then(|group| group.note)
        .expect("the stalled commands' group has a note");
    let note_lines: Vec<String> =
        wrapped(note, NOTE_ROOM).iter().map(|part| format!("  {part}")).collect();
    let lone = &drawn_rows[3];
    let at = lone
        .iter()
        .position(|row| *row == leaf_row(leaf::STALL_INTERACTIVE, 1))
        .expect("the lone stall row is drawn");
    assert_eq!(
        lone.get(at + 1..at + 1 + note_lines.len()),
        Some(&note_lines[..]),
        "one_stall_leaf: the note directly under the stall row: {lone:#?}"
    );
    assert!(
        !lone.contains(&heading(leaf::STALL_INTERACTIVE)),
        "one_stall_leaf: no heading: {lone:#?}"
    );
    let several_drawn = &drawn_rows[4];
    let heading_at = several_drawn
        .iter()
        .position(|row| *row == heading(leaf::STALL_DEADLOCK))
        .expect("several_sources: the Stuck commands heading");
    assert_eq!(
        several_drawn.get(heading_at + 1..heading_at + 1 + note_lines.len()),
        Some(&note_lines[..]),
        "several_sources: the note under the heading"
    );
    assert!(
        failures.is_empty(),
        "{} of {} cases differ:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
    // The drawn frames: border, title, padding and styles of the shared
    // popup around these rows.
    for (name, boxed) in drawn {
        insta::assert_snapshot!(name, boxed);
    }
}

/// The popup's lines name only what the table holds and keep its order;
/// `Enter` is its key for `Open analytics`, and `Open analytics` is the last
/// row and its only click target.
#[test]
fn tui_halts_popup_lists_named_leaves_open_analytics_is_last_and_on_enter() {
    use ah_tui::view::status_popup::PopupAction;
    let theme = Theme::default();
    for published in [
        vec![],
        vec![(leaf::STALL_DEADLOCK, 2), (leaf::STALL_FILE_IO, 1)],
    ] {
        let content = halts_popup_content(&leaves(&published), 120, &theme);
        assert_eq!(content.title, HALTS_POPUP_TITLE);
        let PopupBody::Rows(rows) = &content.body else {
            panic!("rows");
        };
        let targets: Vec<_> = rows.iter().map(|row| row.target).collect();
        assert!(!targets.is_empty(), "the popup has rows: {published:?}");
        let last = targets.len() - 1;
        assert_eq!(targets[last], Some(PopupAction::OpenAnalytics));
        assert!(targets[..last].iter().all(Option::is_none), "{targets:?}");
        assert_eq!(
            halts_popup_lines(&leaves(&published)).last(),
            Some(&HaltsPopupLine::OpenAnalytics)
        );
    }
    let mut popup = halts_popup();
    // `Enter` before any frame: the content key still runs.
    assert_eq!(
        popup.handle_key(&key(KeyCode::Enter)),
        ah_tui::view::status_popup::PopupKeyOutcome::Action(PopupAction::OpenAnalytics)
    );
}

// ---------------------------------------------------------------------------
// The hosts: a click on the indicator opens it; Open analytics goes on
// ---------------------------------------------------------------------------

/// The live recorder's native view: a click on the drawn halts indicator
/// opens the popup above it with the published leaves; `Enter` runs
/// `Open analytics`, which closes it and opens the Session Analytics view.
#[test]
fn tui_halts_popup_lists_named_leaves_live_native_view() {
    let mut log = TestLog::new("tui_halts_popup_lists_named_leaves_live_native_view");
    let mut session = live_session();
    let published = publication(&recorded_events());
    session.feed_contract_session_event(published.clone());
    let pairs = published_pairs(&published);
    let keys: Vec<&str> = pairs.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(keys, RECORDED_LEAVES, "the published leaves");
    let pairs: Vec<(&str, u64)> = pairs.iter().map(|(k, c)| (k.as_str(), *c)).collect();
    let mut switch = NoSwitch;
    let tracking = AgentMouseTracking::default();

    let frame = render_session(&mut session);
    let (column, row) = position_of(&frame, "4 halts prevented").expect("the indicator is drawn");
    session
        .handle_live_mouse(left_click(column, row), tracking, &mut switch)
        .expect("click");
    assert!(
        session.halts_popup_open(),
        "a click on the halts indicator opens the halts popup"
    );
    let frame = render_session(&mut session);
    let layout = session.status_popup().and_then(|p| p.layout()).expect("drawn").rect;
    assert_popup_shows(&frame, layout, &pairs, &mut log, "live native");
    assert_eq!(
        layout.x,
        column.min(WIDTH - layout.width),
        "anchored to the indicator, moved left only to stay on screen"
    );
    assert_eq!(layout.y + layout.height, row, "above the status row");
    assert!(!session.analytics_open(), "nothing opened yet");

    session.handle_live_key(key(KeyCode::Enter), false, &mut switch).expect("enter");
    assert!(
        !session.halts_popup_open(),
        "Open analytics closes the popup"
    );
    assert!(session.analytics_open(), "and opens the analytics view");
}

/// The live recorder's Agent Activity view: the same popup from its own
/// halts indicator; a click on `Open analytics` closes it and opens the
/// Session Analytics view.
#[test]
fn tui_halts_popup_lists_named_leaves_live_activity_view() {
    let mut log = TestLog::new("tui_halts_popup_lists_named_leaves_live_activity_view");
    let mut session = live_session();
    let mut switch = NoSwitch;
    session.set_active(ActiveUi::Activity, &mut switch).expect("switch");
    let published = publication(&recorded_events());
    session.feed_contract_session_event(published.clone());
    let pairs = published_pairs(&published);
    let pairs: Vec<(&str, u64)> = pairs.iter().map(|(k, c)| (k.as_str(), *c)).collect();
    let tracking = AgentMouseTracking::default();

    let frame = render_session(&mut session);
    let (column, row) = position_of(&frame, "4 halts prevented").expect("the indicator is drawn");
    session
        .handle_live_mouse(left_click(column, row), tracking, &mut switch)
        .expect("click");
    assert!(
        session.halts_popup_open(),
        "the click opens the halts popup"
    );
    let frame = render_session(&mut session);
    let layout = session.status_popup().and_then(|p| p.layout()).expect("drawn").rect;
    assert_popup_shows(&frame, layout, &pairs, &mut log, "live activity");

    let (x, y) = position_of(&frame, OPEN_ANALYTICS_ROW).expect("Open analytics is drawn");
    session
        .handle_live_mouse(left_click(x, y), tracking, &mut switch)
        .expect("click Open analytics");
    assert!(
        !session.halts_popup_open(),
        "Open analytics closes the popup"
    );
    assert!(session.analytics_open(), "and opens the analytics view");
}

/// The post-record viewer: the click opens the popup; `Esc` closes it and
/// goes nowhere; a session with no prevented halts says so.
#[test]
fn tui_halts_popup_lists_named_leaves_post_record_viewer() {
    let mut log = TestLog::new("tui_halts_popup_lists_named_leaves_post_record_viewer");
    let mut session = post_record_session();
    let mut switch = NoSwitch;

    // No prevented halts: the one row says so.
    let frame = render_session(&mut session);
    let (column, row) = position_of(&frame, "0 halts prevented").expect("the indicator is drawn");
    session.handle_mouse_click(column, row, &mut switch).expect("click");
    assert!(
        session.halts_popup_open(),
        "the click opens the halts popup"
    );
    let frame = render_session(&mut session);
    let layout = session.status_popup().and_then(|p| p.layout()).expect("drawn").rect;
    assert_popup_shows(&frame, layout, &[], &mut log, "post-record, none");
    session.handle_key(key(KeyCode::Esc), &mut switch).expect("esc");
    assert!(!session.halts_popup_open(), "Esc closes it");
    assert!(!session.analytics_open(), "Esc goes nowhere");

    // The recording's publication.
    let published = publication(&recorded_events());
    session.feed_contract_session_event(published.clone());
    let pairs = published_pairs(&published);
    let pairs: Vec<(&str, u64)> = pairs.iter().map(|(k, c)| (k.as_str(), *c)).collect();
    let frame = render_session(&mut session);
    let (column, row) = position_of(&frame, "4 halts prevented").expect("the indicator is drawn");
    session.handle_mouse_click(column, row, &mut switch).expect("click");
    assert!(session.halts_popup_open());
    let frame = render_session(&mut session);
    let layout = session.status_popup().and_then(|p| p.layout()).expect("drawn").rect;
    assert_popup_shows(&frame, layout, &pairs, &mut log, "post-record");
    session.handle_key(key(KeyCode::Enter), &mut switch).expect("enter");
    assert!(!session.halts_popup_open());
    assert!(
        session.analytics_open(),
        "Open analytics opens the analytics view"
    );
}

/// The `.ahr` replay viewer, built from a real recording as
/// `ah agent replay --viewer` builds it: the replay host's own publication
/// fills the popup; `Enter` runs `Open analytics`.
#[test]
fn tui_halts_popup_lists_named_leaves_replay_viewer() {
    ah_core::async_entrypoint::run_on_entrypoint_stack("halts-popup-replay-test", || {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build the test's tokio runtime")
            .block_on(replay_viewer_case())
    })
    .expect("spawn the thread the test runs on");
}

async fn replay_viewer_case() {
    let mut log = TestLog::new("tui_halts_popup_lists_named_leaves_replay_viewer");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("recorded.ahr");
    let launch = replay_fixture::record_args("claude", Some("1.2.3"));
    let events = recorded_events();
    replay_fixture::write_recording(
        &path,
        &replay_fixture::Recording {
            lines: 3,
            launch: Some(&launch),
            events: &events,
        },
    );
    let (mut viewer, _config) = replay_fixture::replay_viewer(
        &path,
        &Settings::default(),
        Some(replay_fixture::DEV_LINE),
        dir.path().join("absent.pid"),
    )
    .await;
    replay_fixture::close_startup_overlay(&mut viewer);
    let pairs = published_pairs(&publication(&events));
    let pairs: Vec<(&str, u64)> = pairs.iter().map(|(k, c)| (k.as_str(), *c)).collect();

    let frame = render_replay(&mut viewer);
    let (column, row) = position_of(&frame, "4 halts prevented").expect("the indicator is drawn");
    viewer.handle_mouse(left_click(column, row));
    assert!(
        viewer.context().halts_popup_open(),
        "a click on the halts indicator opens the halts popup"
    );
    let frame = render_replay(&mut viewer);
    let layout = viewer.status_popup().and_then(|p| p.layout()).expect("drawn").rect;
    assert_popup_shows(&frame, layout, &pairs, &mut log, "replay");

    viewer.handle_key(key(KeyCode::Enter));
    assert!(
        !viewer.context().halts_popup_open(),
        "Open analytics closes it"
    );
    assert!(viewer.analytics_open(), "and opens the analytics view");
}

// ---------------------------------------------------------------------------
// tui_open_analytics_draws_session_analytics_in_every_host (M9)
// ---------------------------------------------------------------------------

/// The value a metric row of the Analytics screen ends with, inside the
/// screen's border.
fn drawn_value(row: &str) -> &str {
    row.trim_end_matches(|c: char| c == '\u{2502}' || c.is_whitespace())
        .rsplit(' ')
        .next()
        .unwrap_or_default()
}

/// What every host's session analytics view must show for
/// [`recorded_events`]: the Analytics screen with the Session tab only, and
/// its halts section listing each published leaf by its table name with its
/// count, totalling the indicator's.
fn assert_session_analytics_drawn(frame: &[String], log: &mut TestLog, host: &str) {
    for row in frame {
        log.line(row.trim_end());
    }
    log.line(format!("-- {host} --"));
    assert!(
        position_of(frame, " Analytics ").is_some(),
        "{host}: the Analytics screen is drawn"
    );
    assert!(
        position_of(frame, "Session").is_some(),
        "{host}: the Session tab"
    );
    for absent in ["Global", "Project", "halts prevented"] {
        assert!(
            position_of(frame, absent).is_none(),
            "{host}: no {absent:?} (one session, drawn over the whole terminal)"
        );
    }
    let total = frame
        .iter()
        .skip_while(|row| !row.contains("Halts prevented"))
        .find(|row| row.contains("total"))
        .unwrap_or_else(|| panic!("{host}: the halts section's total"));
    assert_eq!(drawn_value(total), "4", "{host}: 4 in all: {total:?}");
    for key in RECORDED_LEAVES {
        let name = leaf::name_of(key).expect("a table leaf");
        let row = frame
            .iter()
            .find(|row| row.contains(name))
            .unwrap_or_else(|| panic!("{host}: {name} is listed"));
        assert_eq!(drawn_value(row), "1", "{host}: once: {row:?}");
    }
    assert!(
        position_of(frame, "reclaimable unknown").is_some(),
        "{host}: the host does not know what could be reclaimed"
    );
}

/// Session-Analytics M9 (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ19,
/// § "Open analytics in the recorder and the viewers"): in every host that
/// draws the halts popup, `Open analytics` draws the Session Analytics view
/// the host folds from the session's own events; `Esc` closes it and the
/// session view is drawn again; any other key, the leader included, is taken
/// by it and reaches nothing else. Control: before `Open analytics` no
/// Analytics screen is drawn.
#[test]
fn tui_open_analytics_draws_session_analytics_in_every_host() {
    let mut log = TestLog::new("tui_open_analytics_draws_session_analytics_in_every_host");
    let events = recorded_events();
    let published = publication(&events);
    let tracking = AgentMouseTracking::default();
    let mut switch = NoSwitch;

    // The live recorder's native view: the recorder feeds every event it
    // records, then the publication that follows it.
    let mut session = live_session();
    for event in &events {
        session.feed_contract_session_event(event.clone());
    }
    session.feed_contract_session_event(published.clone());
    let frame = render_session(&mut session);
    assert!(
        position_of(&frame, " Analytics ").is_none(),
        "control: not yet"
    );
    let (column, row) = position_of(&frame, "4 halts prevented").expect("the indicator is drawn");
    session
        .handle_live_mouse(left_click(column, row), tracking, &mut switch)
        .expect("click");
    session.handle_live_key(key(KeyCode::Enter), false, &mut switch).expect("enter");
    assert!(
        session.analytics_open(),
        "live native: Open analytics opens it"
    );
    let frame = render_session(&mut session);
    assert_session_analytics_drawn(&frame, &mut log, "live native");
    let outcome = session.handle_live_key(key(KeyCode::Char('x')), false, &mut switch).expect("x");
    assert!(
        matches!(outcome, LiveKeyOutcome::Consumed),
        "a key while it is open reaches no session: {outcome:?}"
    );
    let leader = KeyEvent::new(KeyCode::Char('6'), KeyModifiers::CONTROL);
    let outcome = session.handle_live_key(leader, false, &mut switch).expect("leader");
    assert!(
        matches!(outcome, LiveKeyOutcome::Consumed),
        "nor the leader: {outcome:?}"
    );
    assert!(
        session.handle_live_paste("echo hi\n"),
        "a paste is taken, so it reaches no session"
    );
    assert!(session.analytics_open(), "other keys leave it open");
    session.handle_live_key(key(KeyCode::Esc), false, &mut switch).expect("esc");
    assert!(!session.analytics_open(), "Esc closes it");
    let frame = render_session(&mut session);
    assert!(position_of(&frame, " Analytics ").is_none(), "closed");
    assert!(
        position_of(&frame, "4 halts prevented").is_some(),
        "the session view is drawn again"
    );

    // The live recorder's Agent Activity view, by a click on the row.
    let mut session = live_session();
    session.set_active(ActiveUi::Activity, &mut switch).expect("switch");
    for event in &events {
        session.feed_contract_session_event(event.clone());
    }
    session.feed_contract_session_event(published.clone());
    let frame = render_session(&mut session);
    let (column, row) = position_of(&frame, "4 halts prevented").expect("the indicator is drawn");
    session
        .handle_live_mouse(left_click(column, row), tracking, &mut switch)
        .expect("click");
    let frame = render_session(&mut session);
    let (x, y) = position_of(&frame, OPEN_ANALYTICS_ROW).expect("Open analytics is drawn");
    session
        .handle_live_mouse(left_click(x, y), tracking, &mut switch)
        .expect("click Open analytics");
    assert!(
        session.analytics_open(),
        "live activity: the click opens it"
    );
    let frame = render_session(&mut session);
    assert_session_analytics_drawn(&frame, &mut log, "live activity");
    session
        .handle_live_mouse(left_click(column, row), tracking, &mut switch)
        .expect("a click while open");
    assert!(
        session.analytics_open() && !session.halts_popup_open(),
        "a click while it is open opens nothing under it"
    );
    session.handle_live_key(key(KeyCode::Esc), false, &mut switch).expect("esc");
    assert!(!session.analytics_open(), "Esc closes it");

    // A viewer given only the published level (a joined shared session, a
    // follower): nothing to fold, so the view says so instead of zeros.
    let mut session = post_record_session();
    session.feed_session_event(&ah_core::rest_task_manager::session_event_from_contract(
        published.clone(),
    ));
    let frame = render_session(&mut session);
    let (column, row) = position_of(&frame, "4 halts prevented").expect("the indicator is drawn");
    session.handle_mouse_click(column, row, &mut switch).expect("click");
    session.handle_key(key(KeyCode::Enter), &mut switch).expect("enter");
    assert!(
        session.analytics_open(),
        "no events: Open analytics still opens the view"
    );
    let frame = render_session(&mut session);
    for row in &frame {
        log.line(row.trim_end());
    }
    assert!(
        position_of(&frame, "This viewer is not given the session's events").is_some(),
        "no events: the view says it has nothing to show"
    );
    assert!(
        position_of(&frame, "Halts prevented").is_none(),
        "no events: no zeros it cannot vouch for"
    );

    // The post-record viewer and the `.ahr` replay viewer, from a real
    // recording.
    // The cases run on the entrypoint's own thread, which takes the log.
    ah_core::async_entrypoint::run_on_entrypoint_stack("open-analytics-replay-test", move || {
        let mut log = log;
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build the test's tokio runtime")
            .block_on(async {
                open_analytics_post_record_case(&mut log).await;
                open_analytics_replay_case(&mut log).await;
            })
    })
    .expect("spawn the thread the test runs on");
}

/// The post-record viewer, given what `record.rs` gives it for a finished
/// recording: its session events (`record::recorded_session_events`) and
/// its feed (`record::post_record_viewer_feed`), which carries the
/// prevented-halts level the stopped recorder no longer publishes.
async fn open_analytics_post_record_case(log: &mut TestLog) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("recorded.ahr");
    let launch = replay_fixture::record_args("claude", Some("1.2.3"));
    replay_fixture::write_recording(
        &path,
        &replay_fixture::Recording {
            lines: 3,
            launch: Some(&launch),
            events: &recorded_events(),
        },
    );
    let events = ah_tui::record::recorded_session_events(&path);
    let mut session = post_record_session();
    let mut switch = NoSwitch;
    session.set_session_events(&events);
    let feed = ah_tui::record::post_record_viewer_feed(&path, &events).await;
    for event in feed.try_iter() {
        session.feed_session_event(&event);
    }
    let frame = render_session(&mut session);
    let (column, row) = position_of(&frame, "4 halts prevented")
        .expect("the feed carries the recording's prevented-halts level");
    session.handle_mouse_click(column, row, &mut switch).expect("click");
    session.handle_key(key(KeyCode::Enter), &mut switch).expect("enter");
    assert!(
        session.analytics_open(),
        "post-record: Open analytics opens it"
    );
    let frame = render_session(&mut session);
    assert_session_analytics_drawn(&frame, log, "post-record");
    session.handle_key(key(KeyCode::Char('q')), &mut switch).expect("q");
    assert!(session.analytics_open(), "q does not close it");
    session.handle_key(key(KeyCode::Esc), &mut switch).expect("esc");
    assert!(!session.analytics_open(), "Esc closes it");
    let frame = render_session(&mut session);
    assert!(
        position_of(&frame, "4 halts prevented").is_some(),
        "drawn again"
    );
}

/// The `.ahr` replay viewer, from a real recording.
async fn open_analytics_replay_case(log: &mut TestLog) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("recorded.ahr");
    let launch = replay_fixture::record_args("claude", Some("1.2.3"));
    let events = recorded_events();
    replay_fixture::write_recording(
        &path,
        &replay_fixture::Recording {
            lines: 3,
            launch: Some(&launch),
            events: &events,
        },
    );
    let (mut viewer, _config) = replay_fixture::replay_viewer(
        &path,
        &Settings::default(),
        Some(replay_fixture::DEV_LINE),
        dir.path().join("absent.pid"),
    )
    .await;
    replay_fixture::close_startup_overlay(&mut viewer);
    let frame = render_replay(&mut viewer);
    assert!(
        position_of(&frame, " Analytics ").is_none(),
        "control: not yet"
    );
    let (column, row) = position_of(&frame, "4 halts prevented").expect("the indicator is drawn");
    viewer.handle_mouse(left_click(column, row));
    viewer.handle_key(key(KeyCode::Enter));
    assert!(viewer.analytics_open(), "replay: Open analytics opens it");
    let frame = render_replay(&mut viewer);
    assert_session_analytics_drawn(&frame, log, "replay");
    viewer.handle_key(key(KeyCode::Char('q')));
    assert!(viewer.analytics_open(), "q does not close it");
    viewer.handle_mouse(left_click(column, row));
    assert!(
        viewer.analytics_open() && !viewer.context().halts_popup_open(),
        "a click while it is open opens nothing under it"
    );
    viewer.handle_key(key(KeyCode::Esc));
    assert!(!viewer.analytics_open(), "Esc closes it");
    let frame = render_replay(&mut viewer);
    assert!(
        position_of(&frame, "4 halts prevented").is_some(),
        "drawn again"
    );
}

// ---------------------------------------------------------------------------
// leaf_names_come_from_one_table: the TUI half
// ---------------------------------------------------------------------------

/// The TUI renders leaf names only from the code table: each leaf alone, and
/// all of them together, give exactly the table's names in its order; and no
/// source file of `ah-tui` spells a leaf's name, a group's name or the note
/// (the code-table half, against the spec, is
/// `crates/ah-analytics/tests/prevented_halt_leaves.rs`).
#[test]
fn leaf_names_come_from_one_table_in_the_tui() {
    for l in leaf::LEAVES {
        let mut expected = vec![HaltsPopupLine::Leaf {
            count: 1,
            name: l.name.to_string(),
            headed: false,
        }];
        // A lone leaf of a group with a note is followed by the note.
        if let Some(note) = leaf::group_of(l.key).and_then(|group| group.note) {
            expected.push(HaltsPopupLine::Note(note));
        }
        expected.push(HaltsPopupLine::OpenAnalytics);
        assert_eq!(
            halts_popup_lines(&leaves(&[(l.key, 1)])),
            expected,
            "{}",
            l.key
        );
    }
    let all: Vec<String> = halts_popup_lines(&leaves(
        &leaf::LEAVES.iter().rev().map(|l| (l.key, 1)).collect::<Vec<_>>(),
    ))
    .into_iter()
    .filter_map(|line| match line {
        HaltsPopupLine::Leaf { name, .. } => Some(name),
        _ => None,
    })
    .collect();
    let table: Vec<String> = leaf::LEAVES.iter().map(|l| l.name.to_string()).collect();
    assert_eq!(all, table, "every name, in the table's order");

    let spelled: Vec<String> = leaf::LEAVES
        .iter()
        .map(|l| l.name)
        .chain(leaf::GROUPS.iter().map(|g| g.name))
        .chain(leaf::GROUPS.iter().filter_map(|g| g.note))
        .map(|text| format!("\"{text}\""))
        .collect();
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = 0;
    let mut found = Vec::new();
    let mut stack = vec![src];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read src") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                files += 1;
                let text = std::fs::read_to_string(&path).expect("read source");
                for literal in &spelled {
                    if text.contains(literal.as_str()) {
                        found.push(format!("{}: {literal}", path.display()));
                    }
                }
            }
        }
    }
    assert!(
        files > 100,
        "the scan read ah-tui's sources ({files} files)"
    );
    assert!(
        found.is_empty(),
        "names spelled outside the table: {found:#?}"
    );
}
