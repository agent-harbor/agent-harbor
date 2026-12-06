// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `TestLog::drop` reports the failure log's path on `stderr`, which AGENTS.md
// § "Test writing guidelines" requires of every test here ("the test runner
// prints the path and file size of the relevant log(s) so developers (or
// agents) can open them directly without flooding the console or context").
// That needs `eprintln!`, which `clippy.toml` disallows — its entry says
// "Prevent use of println!/eprintln! in production code", so the ban is scoped
// to production and this is an integration test. Allowed crate-wide as the
// other integration tests that print on failure do (for example
// `crates/agentharborfs/tests/shared_fs_tests.rs`,
// `crates/ah-agents/tests/agentharborfs_static_guard.rs`).
#![allow(clippy::disallowed_methods)]

//! The prevented-halts count reaches the TUI's indicators from the session
//! host's publication, and never from a count the TUI makes itself
//! (`specs/Prevented-Halts-Metric.md` PHM-AREQ1;
//! `issues/2026-11-25-nothing-publishes-the-prevented-halts-count-so-the-tui-shows-zero-and-the-webui-counts-its-own.org`).
//!
//! Layers exercised (`docs/contributors/Designing-Automated-Tests.md`):
//!
//! - **The production publication path.** The recorded session's events go
//!   through [`ah_analytics::SessionPreventedHalts::publish_after`] — the one
//!   publisher both hosts call (the live recorder's `RecorderEventSinks`
//!   fan-out in `crates/ah-tui/src/record.rs`, and the daemon's
//!   `build_session_event_sse` in `crates/ah-rest-server`) — and the
//!   publications it returns are forwarded into the TUI exactly as those
//!   hosts forward them.
//! - **The production TUI ingestion path.** The real
//!   [`SwitchableSession::feed_contract_session_event`], which converts with
//!   `ah_core::rest_task_manager::session_event_from_contract` and feeds both
//!   co-owned view models.
//! - **The real renderer**, into a `TestBackend`: the assertions read the
//!   status row's and the footer's actual cells.
//!
//! No test here calls `set_halts_prevented`: if the publication stops
//! happening, or the conversion drops the publication, or the view models stop
//! adopting it, the indicators fall back to `0 halts prevented` and every test
//! below fails. That is the regression the issue recorded.
//!
//! Nothing is mocked. The only stand-in is the terminal (a `TestBackend`
//! instead of a TTY), and the "recording" is the contract event list a
//! recorded session's `.ahr` reconstructs to
//! (`ah_rest_server::ahr_events::reconstruct_session_events`), built here with
//! the same constructors the source subsystems record with.

use std::cell::RefCell;
use std::io::Write as _;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use ah_analytics::SessionPreventedHalts;
use ah_recorder::TerminalState;
use ah_rest_api_contract::{SessionDeliverer, SessionEvent};
use ah_tui::settings::Settings;
use ah_tui::switchable::{ActiveUi, SwitchableSession};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::FsSnapshotMode;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

/// The `.ahr` recording writer and the replay viewer the `ah replay` host
/// builds, shared with the status-row tests. Used by the replay half below.
#[path = "support/replay_fixture.rs"]
mod replay_fixture;

const WIDTH: u16 = 202;
const HEIGHT: u16 = 24;

/// Where the cross-surface parity fixture lives. The WebUI reads this same
/// file (`webui/app/src/viewmodel/__tests__/prevented-halts-cross-surface-parity.test.ts`),
/// which is what ties the two surfaces' numbers together.
fn parity_fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/prevented_halts_cross_surface.json")
}

/// The environment variable that lets this test rewrite the parity fixture
/// instead of failing on a mismatch.
const PARITY_FIXTURE_UPDATE_ENV: &str = "AH_UPDATE_PREVENTED_HALTS_FIXTURE";

// ---------------------------------------------------------------------------
// Logging (AGENTS.md "Test writing guidelines")
// ---------------------------------------------------------------------------

/// A per-test log file holding the test's full output; on failure its path and
/// size are printed instead of the content, so a console (or an agent's
/// context) is never flooded.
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
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("full output: {} ({size} bytes)", self.path.display());
        } else {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

// ---------------------------------------------------------------------------
// The real session the TUI loops build
// ---------------------------------------------------------------------------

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
        "prevented-halts",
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
        "prevented-halts",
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

/// The session the post-record viewer builds for a replayed recording
/// (`agent_session_loop::build_viewer_session`), with `active` on screen.
fn viewer_session(active: ActiveUi) -> SwitchableSession {
    let mut session = SwitchableSession::new(
        active,
        make_native(SessionViewerMode::SessionReview),
        make_activity(),
        live_config(),
        live_config(),
        Settings::default(),
        Theme::default(),
        true,
    );
    // Snapshots on, so the row carries both health segments as it does live.
    session.set_fs_snapshot_mode(FsSnapshotMode::Enabled);
    session
}

/// Everything the active view draws, row by row — the status row / footer
/// among them. The whole screen is searched rather than one row, so the
/// assertion is about what a person sees and not about which row the active
/// view happens to dock its indicators to.
fn rendered_screen(session: &mut SwitchableSession) -> String {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    session.render(&mut terminal).expect("render");
    let buffer = terminal.backend().buffer();
    (0..HEIGHT)
        .map(|y| (0..WIDTH).map(|x| buffer[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------------------
// The production publication path
// ---------------------------------------------------------------------------

/// Drive `recorded` through the host's publication and the TUI's ingestion,
/// exactly as the live recorder and the daemon do: fold each event, forward it,
/// and forward the publication it produced.
///
/// Returns the publications the host produced, so a test can state what the
/// surface was told as well as what it shows.
fn host_publishes_into(session: &mut SwitchableSession, recorded: &[SessionEvent]) -> Vec<u64> {
    let mut halts = SessionPreventedHalts::new("sess-recorded-1");
    let mut published = Vec::new();
    for event in recorded {
        let publication = halts.publish_after(event);
        session.feed_contract_session_event(event.clone());
        if let Some(publication) = publication {
            let SessionEvent::PreventedHalts(level) = &publication else {
                panic!("the publisher produced {publication:?}, not a publication");
            };
            published.push(level.count);
            session.feed_contract_session_event(publication);
        }
    }
    published
}

/// A recorded session with exactly one anti-halting recovery episode, plus
/// events that are not prevented halts: the agent's own output, and a resume a
/// human answered (a halt that happened, not one prevented).
fn one_recovery_recording() -> Vec<SessionEvent> {
    vec![
        SessionEvent::status(ah_rest_api_contract::SessionStatus::Running, 1),
        SessionEvent::session_resumed(SessionDeliverer::Human, 2),
        SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 3),
    ]
}

// ---------------------------------------------------------------------------
// (a) A recorded anti-halting recovery shows 1 in the TUI
// ---------------------------------------------------------------------------

/// A recorded session holding one `AntiHaltingResumeConfirmed` episode, driven
/// through the production publication path, makes **both** TUI surfaces show
/// `1 halts prevented`: the native session viewer's status bar and the Agent
/// Activity footer.
///
/// This test never sets the count itself. It fails — with `0 halts prevented`
/// — if the host stops publishing, if the contract→core conversion drops the
/// publication, or if either view model stops adopting it.
#[test]
fn e2e_recorded_anti_halting_recovery_shows_one_halt_prevented_in_the_tui() {
    let mut log = TestLog::new("e2e_recorded_anti_halting_recovery_shows_one_halt_prevented");
    let recorded = one_recovery_recording();

    for active in [ActiveUi::Native, ActiveUi::Activity] {
        let mut session = viewer_session(active);

        // Before the host publishes anything the surface has no count: the
        // indicator is the "not yet told" zero, never a locally-derived one.
        let before = rendered_screen(&mut session);
        log.line(format!("{active:?} before:\n{before}"));
        assert!(
            before.contains("0 halts prevented"),
            "{active:?}: a surface that has not been told the count shows none"
        );

        let published = host_publishes_into(&mut session, &recorded);
        log.line(format!("{active:?} published: {published:?}"));
        assert_eq!(
            published,
            vec![1],
            "{active:?}: the host publishes one level for the one episode"
        );

        let after = rendered_screen(&mut session);
        log.line(format!("{active:?} after:\n{after}"));
        assert!(
            after.contains("1 halts prevented"),
            "{active:?}: the indicator shows the published count (see the log)"
        );

        // Both view models hold it, whichever view is on screen: the hidden
        // one keeps catching up (`SwitchableSession::feed_session_event`).
        assert_eq!(
            session.native().status_bar_indicators().halts_label(),
            "1 halts prevented",
            "{active:?}: the native status bar's indicator"
        );
        assert_eq!(
            session.activity().footer_indicators().halts_label(),
            "1 halts prevented",
            "{active:?}: the Agent Activity footer's indicator"
        );
    }
}

// ---------------------------------------------------------------------------
// (c) Multi-episode / dedup through the published path
// ---------------------------------------------------------------------------

/// The dedup survives publication: one episode recorded several times stays
/// `1`, two distinct episodes give `2`, and a non-qualifying event moves
/// nothing — all observed through the published level the TUI displays, not
/// through the derivation's internals.
///
/// It fails if the publication path loses the dedup (every record publishing
/// its own increment), or publishes a constant.
#[test]
fn e2e_prevented_halts_publication_keeps_the_episode_dedup_in_the_tui() {
    let mut log = TestLog::new("e2e_prevented_halts_publication_keeps_the_episode_dedup");
    let mut session = viewer_session(ActiveUi::Native);

    // One stall incident, its intervention recorded twice (a retry inside the
    // same episode), then a second, distinct incident.
    let recorded = vec![
        SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 10),
        SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 11),
        SessionEvent::anti_halting_resume_confirmed("iv-2", "deadlock", 12),
    ];

    let mut halts = SessionPreventedHalts::new("sess-dedup-1");
    let mut shown = Vec::new();
    for event in &recorded {
        let publication = halts.publish_after(event);
        session.feed_contract_session_event(event.clone());
        if let Some(publication) = publication {
            session.feed_contract_session_event(publication);
        }
        let label = session.native().status_bar_indicators().halts_label();
        log.line(format!("{event:?} -> {label}"));
        shown.push(label);
    }

    assert_eq!(
        shown,
        vec![
            "1 halts prevented".to_string(),
            // The retried record of episode `iv-1` published nothing, so the
            // indicator did not move.
            "1 halts prevented".to_string(),
            "2 halts prevented".to_string(),
        ]
    );

    // A proxy request retried three times is one absorbed-throttle episode,
    // and a Manager continuation is one more — eight records, two episodes.
    let mut session = viewer_session(ActiveUi::Activity);
    let recorded = vec![
        SessionEvent::proxy_rate_limit_absorbed("req-1", 1, 1_000, 20),
        SessionEvent::proxy_rate_limit_absorbed("req-1", 2, 2_000, 21),
        SessionEvent::proxy_rate_limit_absorbed("req-1", 3, 3_000, 22),
        SessionEvent::session_resumed(SessionDeliverer::Manager, 23),
        // A redundant re-record of the same continuation (same instant).
        SessionEvent::session_resumed(SessionDeliverer::Manager, 23),
        // Neither of these is a prevented halt.
        SessionEvent::session_resumed(SessionDeliverer::Human, 24),
        SessionEvent::session_resumed(SessionDeliverer::System, 25),
        SessionEvent::status(ah_rest_api_contract::SessionStatus::Running, 26),
    ];
    let published = host_publishes_into(&mut session, &recorded);
    log.line(format!("multi-source published: {published:?}"));
    assert_eq!(published, vec![1, 2]);
    assert_eq!(
        session.activity().footer_indicators().halts_label(),
        "2 halts prevented"
    );
    assert_eq!(
        session.native().status_bar_indicators().halts_label(),
        "2 halts prevented"
    );
}

// ---------------------------------------------------------------------------
// (b) Cross-surface parity: the TUI and the WebUI show the same N
// ---------------------------------------------------------------------------

/// The parity session: one episode from each of the five counted sources,
/// each followed by a retried record of the same episode (the dedup's
/// negative control), plus events that are no prevented halt. Both
/// cross-surface fixtures are written from it.
fn parity_recorded_session() -> (&'static str, Vec<SessionEvent>) {
    let recorded = vec![
        SessionEvent::proxy_credential_rotated("req-1", "anthropic", "acct-b", 401, 10),
        SessionEvent::proxy_credential_rotated("req-1", "anthropic", "acct-b", 401, 11),
        SessionEvent::proxy_rate_limit_absorbed("req-2", 1, 1_000, 12),
        SessionEvent::proxy_rate_limit_absorbed("req-2", 2, 2_000, 13),
        SessionEvent::dispatcher_restarted("camp-1", 1, 14),
        SessionEvent::dispatcher_restarted("camp-1", 1, 15),
        SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 16),
        SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 17),
        SessionEvent::session_resumed(SessionDeliverer::Manager, 18),
        SessionEvent::session_resumed(SessionDeliverer::Manager, 18),
        SessionEvent::session_resumed(SessionDeliverer::Human, 19),
        SessionEvent::status(ah_rest_api_contract::SessionStatus::Running, 20),
    ];
    ("sess-parity-1", recorded)
}

/// The TUI and the WebUI show the **same** number for the same recorded
/// session, because both are given the same published payload.
///
/// This half runs the real derivation over a recorded session, asserts the
/// published payload and the TUI indicator built from it, and pins both into
/// `tests/fixtures/prevented_halts_cross_surface.json`. The other half —
/// `webui/app/src/viewmodel/__tests__/prevented-halts-cross-surface-parity.test.ts`
/// — reads that same file and asserts the WebUI chip renders that payload's
/// number with that same label.
///
/// What catches a drift: this test rewrites the fixture only when
/// `AH_UPDATE_PREVENTED_HALTS_FIXTURE` is set, so a change to the derivation,
/// to the publication payload, or to the TUI's label fails here until the
/// fixture is regenerated — and a regenerated fixture then fails the WebUI
/// half unless the chip agrees with the new payload and label.
#[test]
fn test_prevented_halts_tui_and_webui_show_the_same_count_for_one_recorded_session() {
    let mut log = TestLog::new("test_prevented_halts_tui_and_webui_show_the_same_count");

    let (session_id, recorded) = parity_recorded_session();

    // The host's publication over the recorded session's whole history — the
    // very frame the daemon sends a surface that opens a recorded session
    // (`build_session_event_sse`).
    let mut halts = SessionPreventedHalts::new(session_id);
    let publication = halts.publish_history(&recorded);
    let SessionEvent::PreventedHalts(level) = &publication else {
        panic!("publish_history produced {publication:?}, not a publication");
    };
    assert_eq!(level.count, 5, "five sources, one episode each");

    // The TUI, given that payload and nothing else.
    let mut session = viewer_session(ActiveUi::Native);
    session.feed_contract_session_event(publication.clone());
    let tui_label = session.native().status_bar_indicators().halts_label();
    assert_eq!(tui_label, "5 halts prevented");
    assert_eq!(
        session.activity().footer_indicators().halts_label(),
        tui_label,
        "both TUI surfaces show the one published number"
    );

    // The fixture the WebUI half reads.
    let fixture = serde_json::json!({
        "_comment": concat!(
            "Cross-surface parity fixture for the prevented-halts metric ",
            "(specs/Prevented-Halts-Metric.md PHM-AREQ1). WRITTEN BY ",
            "crates/ah-tui/tests/prevented_halts_published.rs ",
            "(test_prevented_halts_tui_and_webui_show_the_same_count_for_one_recorded_session); ",
            "READ BY that test and by ",
            "webui/app/src/viewmodel/__tests__/prevented-halts-cross-surface-parity.test.ts. ",
            "Regenerate with AH_UPDATE_PREVENTED_HALTS_FIXTURE=1 on the Rust test; do not hand-edit."
        ),
        "sessionId": session_id,
        // The recorded session, as the surfaces receive its events. Present so
        // the WebUI half can prove the chip's number comes from the
        // publication and NOT from these events.
        "recordedEvents": recorded,
        // What the session's host published for that recording.
        "publication": publication,
        // What the TUI's indicator renders from it.
        "tuiHaltsLabel": tui_label,
    });
    let rendered = format!(
        "{}\n",
        serde_json::to_string_pretty(&fixture).expect("fixture json")
    );
    log.line(&rendered);

    let path = parity_fixture_path();
    if std::env::var_os(PARITY_FIXTURE_UPDATE_ENV).is_some() {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("fixture dir");
        }
        std::fs::write(&path, &rendered).expect("write fixture");
        return;
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "{}: {error}. Regenerate it with {PARITY_FIXTURE_UPDATE_ENV}=1",
            path.display()
        )
    });
    // Compared whole, but reported tersely: the produced fixture is in this
    // test's log file (whose path and size the harness prints on a panic),
    // never dumped into the console.
    assert!(
        committed == rendered,
        "{} is stale: the derivation, the published payload or the TUI's label changed. \
         The fixture this run produced is in the log named below. Regenerate with \
         {PARITY_FIXTURE_UPDATE_ENV}=1 and check the WebUI half still agrees.",
        path.display()
    );
}

// ---------------------------------------------------------------------------
// (b2) Cross-surface parity of the halts popup: the WebUI shows the TUI's rows
// ---------------------------------------------------------------------------

/// Where the halts popup's cross-surface fixture lives. The WebUI reads it
/// (`webui/app/src/components/task-details/__tests__/halts-popup-cross-surface.test.tsx`
/// and the task page's `HaltsPopup` story, through `webui/app/src/stand-ins/halts-popup.ts`).
fn halts_popup_fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/halts_popup_cross_surface.json")
}

/// The TUI popup's lines as the fixture records them: each line's kind and
/// its text as the popup writes it (`<count> × <name>` for a leaf, whose
/// indentation under a heading is `headed`).
fn popup_rows_json(leaves: &[ah_domain_types::PreventedHaltLeafCount]) -> serde_json::Value {
    use ah_tui::view::halts_popup::{
        HaltsPopupLine, NOTHING_NEEDED_ROW, OPEN_ANALYTICS_ROW, halts_popup_lines,
    };
    let rows: Vec<serde_json::Value> = halts_popup_lines(leaves)
        .into_iter()
        .map(|line| match line {
            HaltsPopupLine::Heading(name) => serde_json::json!({ "kind": "heading", "text": name }),
            HaltsPopupLine::Note(note) => serde_json::json!({ "kind": "note", "text": note }),
            HaltsPopupLine::Leaf {
                count,
                name,
                headed,
            } => serde_json::json!({
                "kind": "leaf",
                "text": format!("{count} \u{d7} {name}"),
                "headed": headed,
            }),
            HaltsPopupLine::Nothing => {
                serde_json::json!({ "kind": "nothing", "text": NOTHING_NEEDED_ROW })
            }
            HaltsPopupLine::OpenAnalytics => {
                serde_json::json!({ "kind": "openAnalytics", "text": OPEN_ANALYTICS_ROW })
            }
        })
        .collect();
    serde_json::Value::Array(rows)
}

/// The WebUI's halts popup shows the **same rows** as the TUI's for the same
/// session (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ19, § Halts popup;
/// Session-Analytics M7 test `webui_halts_chip_opens_popup`, its Rust half).
///
/// The parity session's history goes through the host's publication
/// (`SessionPreventedHalts::publish_history`) into a TUI session by the
/// production ingestion path; the rows are the TUI popup's lines
/// (`halts_popup_lines`) over the leaves the TUI's status-row view model then
/// holds. With them the fixture records what the WebUI is given for the same
/// session: the publication, and the leaf table
/// `GET /api/v1/analytics/prevented-halt-leaves` serves (the handler's own
/// builder). Further published levels, each with the TUI's rows, cover what
/// the one session does not: the stalled commands headed with their note, no
/// prevented halt, and a key the table does not hold.
///
/// The fixture is rewritten only with `AH_UPDATE_PREVENTED_HALTS_FIXTURE`, so
/// a change to the popup's rules, to a name or to the publication fails here
/// until it is regenerated, and a regenerated fixture fails the WebUI half
/// unless the WebUI popup shows the new rows.
#[test]
fn test_halts_popup_tui_rows_for_the_webui_on_the_parity_session() {
    let mut log = TestLog::new("test_halts_popup_tui_rows_for_the_webui");
    let (session_id, recorded) = parity_recorded_session();
    let mut halts = SessionPreventedHalts::new(session_id);
    let publication = halts.publish_history(&recorded);
    assert!(matches!(publication, SessionEvent::PreventedHalts(_)));

    // The TUI given that payload, by its production ingestion path.
    let mut session = viewer_session(ActiveUi::Native);
    session.feed_contract_session_event(publication.clone());
    let held = session.native().status_bar_indicators().halts_leaves.clone();
    assert_eq!(held.len(), 5, "five sources, one leaf each: {held:?}");
    let rows = popup_rows_json(&held);

    // Published levels the parity session does not reach.
    let level = |pairs: &[(&str, u64)]| -> Vec<ah_domain_types::PreventedHaltLeafCount> {
        pairs
            .iter()
            .map(|(leaf, count)| ah_domain_types::PreventedHaltLeafCount {
                leaf: (*leaf).to_string(),
                count: *count,
            })
            .collect()
    };
    use ah_analytics::prevented_halts::leaf;
    let cases: Vec<(&str, Vec<ah_domain_types::PreventedHaltLeafCount>)> = vec![
        (
            "stalled commands headed, with a lone ungrouped leaf",
            level(&[
                (leaf::STALL_DEADLOCK, 2),
                (leaf::STALL_NETWORK, 1),
                (leaf::SAFETY_PROMPT, 1),
            ]),
        ),
        ("no prevented halt", level(&[])),
        (
            "a key the table does not hold, after the table's leaves",
            level(&[("proxy.not_in_this_build", 3), (leaf::MANAGER_ANSWER, 1)]),
        ),
        (
            "every leaf",
            leaf::LEAVES
                .iter()
                .map(|l| ah_domain_types::PreventedHaltLeafCount {
                    leaf: l.key.to_string(),
                    count: 1,
                })
                .collect(),
        ),
    ];
    let cases_json: Vec<serde_json::Value> = cases
        .iter()
        .map(|(name, leaves)| {
            let published: Vec<ah_rest_api_contract::SessionPreventedHaltLeafCount> =
                leaves.iter().map(Into::into).collect();
            serde_json::json!({
                "name": name,
                "leaves": published,
                "rows": popup_rows_json(leaves),
            })
        })
        .collect();

    let fixture = serde_json::json!({
        "_comment": concat!(
            "Cross-surface fixture of the halts popup (specs/Session-Viewer-Status-Bar.md ",
            "SVSB-AREQ19, § Halts popup). WRITTEN BY crates/ah-tui/tests/prevented_halts_published.rs ",
            "(test_halts_popup_tui_rows_for_the_webui_on_the_parity_session) from the TUI popup's lines ",
            "and the server's leaf table; READ BY that test and by the WebUI ",
            "(webui/app/src/stand-ins/halts-popup.ts). Regenerate with ",
            "AH_UPDATE_PREVENTED_HALTS_FIXTURE=1 on the Rust test; do not hand-edit."
        ),
        "sessionId": session_id,
        // What the session's host published for the parity session.
        "publication": publication,
        // What `GET /api/v1/analytics/prevented-halt-leaves` serves.
        "leafTable": ah_rest_server::handlers::analytics::prevented_halt_leaf_table(),
        // The TUI popup for that publication: its title and its rows.
        "tuiPopup": {
            "title": ah_tui::view::halts_popup::HALTS_POPUP_TITLE,
            "rows": rows,
        },
        // More published levels, each with the TUI popup's rows.
        "cases": cases_json,
    });
    let rendered = format!(
        "{}\n",
        serde_json::to_string_pretty(&fixture).expect("fixture json")
    );
    log.line(&rendered);

    let path = halts_popup_fixture_path();
    if std::env::var_os(PARITY_FIXTURE_UPDATE_ENV).is_some() {
        std::fs::write(&path, &rendered).expect("write fixture");
        return;
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "{}: {error}. Regenerate it with {PARITY_FIXTURE_UPDATE_ENV}=1",
            path.display()
        )
    });
    assert!(
        committed == rendered,
        "{} is stale: the TUI popup's rows, the leaf table or the publication changed. \
         The fixture this run produced is in the log named below. Regenerate with \
         {PARITY_FIXTURE_UPDATE_ENV}=1 and check the WebUI half still agrees.",
        path.display()
    );
}

// ---------------------------------------------------------------------------
// (d) The `ah replay` host: a replayed recording's own fold
// ---------------------------------------------------------------------------

/// Everything the replay viewer draws, row by row.
fn rendered_replay_screen(viewer: &mut ah_tui::ReplayViewer) -> String {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    terminal.draw(|frame| viewer.render(frame)).expect("draw");
    let buffer = terminal.backend().buffer().clone();
    (0..HEIGHT)
        .map(|y| (0..WIDTH).map(|x| buffer[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A recording opened with `ah replay` has neither a daemon nor a live
/// recorder behind it, so the **replaying process** is the session's host: it
/// folds the recording's own objective events and publishes the level, which
/// the viewer then only displays
/// (`specs/Prevented-Halts-Metric.md` PHM-AREQ1, the "Host: the replay viewer"
/// row of its implementation table).
///
/// This drives a real `.ahr` — written with the recorder's own `AhrWriter` and
/// read back by `replay_ahr_file` — through the production path
/// `ah replay --viewer` runs: `ah_tui::replay::replay_view_model` and
/// `ah_tui::replay::configure_replay_viewer`, which is what calls
/// [`ah_tui::replay::recording_prevented_halts`]. The count is then read off
/// the rendered status row.
///
/// It never calls `set_halts_prevented`. If `recording_prevented_halts` stops
/// folding, publishes a constant, or `configure_replay_viewer` stops applying
/// it, the row falls back to `0 halts prevented` and this fails. The recording
/// holds one episode recorded twice plus a second, distinct episode, so a lost
/// dedup reads `3 halts prevented` instead of `2`.
///
/// Runs on the entrypoint stack for the reason the status-row replay tests do:
/// the `configure_replay_viewer` future overflows a 2 MiB test thread in a
/// debug build.
#[test]
fn e2e_replayed_recording_shows_its_own_prevented_halts_count_in_the_replay_viewer() {
    ah_core::async_entrypoint::run_on_entrypoint_stack("replay-prevented-halts-test", || {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build the test's tokio runtime")
            .block_on(replayed_recording_shows_its_own_prevented_halts_count())
    })
    .expect("spawn the thread the test runs on");
}

async fn replayed_recording_shows_its_own_prevented_halts_count() {
    let mut log = TestLog::new("e2e_replayed_recording_shows_its_own_prevented_halts_count");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("recorded.ahr");
    let launch = replay_fixture::record_args("claude", Some("1.2.3"));

    // The recording's own events: one stall incident whose intervention was
    // recorded twice (the dedup's negative control), a second and distinct
    // episode, and events that are no prevented halt at all.
    let recorded = [
        SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 10),
        SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 11),
        SessionEvent::proxy_rate_limit_absorbed("req-1", 1, 1_000, 12),
        SessionEvent::session_resumed(SessionDeliverer::Human, 13),
        SessionEvent::status(ah_rest_api_contract::SessionStatus::Running, 14),
    ];
    replay_fixture::write_recording(
        &path,
        &replay_fixture::Recording {
            lines: 3,
            launch: Some(&launch),
            events: &recorded,
        },
    );

    // The viewer exactly as `ah replay --viewer` builds it. No daemon: the
    // version popup's hubs are out of reach, which this test does not read.
    let (mut viewer, _config) = replay_fixture::replay_viewer(
        &path,
        &Settings::default(),
        Some(replay_fixture::DEV_LINE),
        dir.path().join("absent.pid"),
    )
    .await;
    replay_fixture::close_startup_overlay(&mut viewer);

    let screen = rendered_replay_screen(&mut viewer);
    log.line(format!("replay screen:\n{screen}"));
    assert!(
        screen.contains("2 halts prevented"),
        "the replay host folded the recording's two episodes and the status row \
         shows the published count (see the log)"
    );
    // The dedup and the selection both held: neither the retried record nor
    // the human-answered resume moved the number.
    assert!(
        !screen.contains("3 halts prevented") && !screen.contains("0 halts prevented"),
        "the replay host counted each episode once and counted nothing else (see the log)"
    );
    assert_eq!(
        viewer.view_model().status_bar_indicators().halts_label(),
        "2 halts prevented",
        "the view model holds the replay host's published count"
    );
}
