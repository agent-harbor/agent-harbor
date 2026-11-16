// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The viewer's side of the on-demand context breakdown
//! (`just test-rust-package ah-tui context_breakdown_endpoint`;
//! `specs/Session-Viewer-Status-Bar.md` § Context breakdown;
//! `specs/LLM-Request-Capture.md` LRC-AREQ4; milestone M4).
//!
//! Layer: the real `SwitchableSession` the live recorder builds
//! (`SwitchableSession::for_live_recording`), fed usage records the way the
//! recorder feeds them, driven through its real key and mouse routers and
//! rendered through the real renderers into a `TestBackend`, exactly as
//! `context_occupancy.rs` does. The only stand-ins are the terminal (a
//! `TestBackend`) and **the endpoint**: a [`StubSource`] that counts its asks,
//! records what it was asked and answers when the test lets it. The endpoint
//! itself (hub, proxy, holder) is covered end to end by
//! `crates/ah-cli/tests/remote_llm_proxy_e2e.rs`
//! (`e2e_remote_proxy_context_breakdown_reaches_the_viewer_through_the_hub`);
//! what is under test here is the viewer's handling of its answers: when it
//! asks, what it draws while it waits, how it keeps and ages an answer, and
//! what it says of each error.

use std::cell::RefCell;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_recorder::TerminalState;
use ah_rest_api_contract::{
    ContextBreakdown, ContextBreakdownCache, ContextBreakdownCacheLifetime,
    ContextBreakdownCounting, ContextBreakdownCountingMethod, ContextBreakdownCountingReason,
    ContextBreakdownFile, ContextBreakdownFilesOmitted, ContextBreakdownLargestItem,
    ContextBreakdownLineRange, ContextBreakdownOtherToolResults, ContextBreakdownPart,
    ContextBreakdownPartKind, ContextBreakdownPriceBasis, ContextBreakdownTokens,
    ContextBreakdownToolSet, ContextBreakdownWindow, SessionEvent, SessionLlmUsageEvent,
    TokenUsage,
};
use ah_tui::settings::Settings;
use ah_tui::switchable::{LiveKeyOutcome, SwitchableSession, TerminalModeSwitch};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::context_endpoint::{
    ContextAsk, ContextBreakdownSource, ContextEndpointError,
};
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use futures::future::BoxFuture;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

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

    fn frame(&mut self, title: &str, rows: &[String]) {
        self.line(format!("---- {title}"));
        for row in rows {
            self.line(row.trim_end());
        }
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
// The stub endpoint
// ---------------------------------------------------------------------------

/// What the stub answers each ask with, in order; the last repeats.
#[derive(Clone)]
enum Reply {
    Answer(Box<ContextBreakdown>),
    Error(ContextEndpointError),
}

struct StubInner {
    asks: AtomicUsize,
    seen: Mutex<Vec<ContextAsk>>,
    replies: Mutex<Vec<Reply>>,
    /// While `true` the stub holds its answer back (the loading state).
    gate_open: Mutex<bool>,
    gate: tokio::sync::Notify,
}

/// The endpoint's stand-in; see the module documentation.
#[derive(Clone)]
struct StubSource(Arc<StubInner>);

impl StubSource {
    fn new(replies: Vec<Reply>, hold: bool) -> Self {
        Self(Arc::new(StubInner {
            asks: AtomicUsize::new(0),
            seen: Mutex::new(Vec::new()),
            replies: Mutex::new(replies),
            gate_open: Mutex::new(!hold),
            gate: tokio::sync::Notify::new(),
        }))
    }

    fn asks(&self) -> usize {
        self.0.asks.load(Ordering::SeqCst)
    }

    fn seen(&self) -> Vec<ContextAsk> {
        self.0.seen.lock().expect("lock").clone()
    }

    fn release(&self) {
        *self.0.gate_open.lock().expect("lock") = true;
        self.0.gate.notify_waiters();
    }

    fn hold(&self) {
        *self.0.gate_open.lock().expect("lock") = false;
    }

    fn set_replies(&self, replies: Vec<Reply>) {
        *self.0.replies.lock().expect("lock") = replies;
    }
}

impl ContextBreakdownSource for StubSource {
    fn fetch(
        &self,
        ask: ContextAsk,
    ) -> BoxFuture<'static, Result<ContextBreakdown, ContextEndpointError>> {
        let inner = Arc::clone(&self.0);
        let index = inner.asks.fetch_add(1, Ordering::SeqCst);
        inner.seen.lock().expect("lock").push(ask);
        Box::pin(async move {
            loop {
                let notified = inner.gate.notified();
                if *inner.gate_open.lock().expect("lock") {
                    break;
                }
                notified.await;
            }
            let replies = inner.replies.lock().expect("lock");
            let reply = replies.get(index).or_else(|| replies.last()).expect("a reply").clone();
            match reply {
                Reply::Answer(answer) => Ok(*answer),
                Reply::Error(error) => Err(error),
            }
        })
    }
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

const WIDTH_80: u16 = 80;
const WIDTH_120: u16 = 120;
const HEIGHT: u16 = 44;
const MODEL: &str = "claude-sonnet-4-5";
/// The popup's inner text width (48 columns, less borders and padding).
const POPUP_TEXT: usize = 44;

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

fn make_native(settings: &Settings, mode: SessionViewerMode, width: u16) -> SessionViewerViewModel {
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
        settings: settings.clone(),
    });
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &autocomplete_deps,
        "context-breakdown-endpoint",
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

fn live_session(width: u16) -> SwitchableSession {
    let settings = Settings::default();
    let native = make_native(&settings, SessionViewerMode::LiveRecording, width);
    let activity = AgentSessionViewModel::new(
        "context-breakdown-endpoint",
        Vec::new(),
        20,
        settings.clone(),
        None,
        Theme::default(),
    );
    let mut session = SwitchableSession::for_live_recording(
        native,
        activity,
        TerminalConfig {
            alternate_screen: false,
            mouse_capture: false,
            bracketed_paste: true,
            ..TerminalConfig::minimal()
        },
        settings,
        Theme::default(),
        Some("Claude".to_string()),
    );
    session.set_status_row_agent(Some(ah_domain_types::AgentSoftware::Claude));
    session
}

fn usage(
    id: &str,
    role: &str,
    [input, read, write, output]: [u64; 4],
    completed: u64,
) -> SessionEvent {
    SessionEvent::LlmUsage(SessionLlmUsageEvent {
        request_id: id.as_bytes().to_vec(),
        role: role.as_bytes().to_vec(),
        model: MODEL.as_bytes().to_vec(),
        usage: Some(Arc::new(TokenUsage {
            input_tokens: Some(input),
            cache_read_input_tokens: Some(read),
            cache_creation_input_tokens: Some(write),
            output_tokens: Some(output),
            ..TokenUsage::default()
        })),
        source: b"remote-proxy".to_vec(),
        started_at_ms: completed.saturating_sub(5),
        completed_at_ms: completed,
        ..Default::default()
    })
}

fn render(session: &mut SwitchableSession, width: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, HEIGHT)).expect("terminal");
    session.render(&mut terminal).expect("render");
    let buffer = terminal.backend().buffer();
    (0..HEIGHT)
        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// The popup's inner rows, exactly as drawn, from a rendered frame: found by
/// its ` Context ` title, its left border, and the rows down to its bottom
/// border; trailing spaces trimmed.
fn popup_rows(frame: &[String]) -> Vec<String> {
    let title_row = frame
        .iter()
        .position(|row| row.contains(" Context "))
        .expect("the popup's title row");
    let chars: Vec<Vec<char>> = frame.iter().map(|row| row.chars().collect()).collect();
    let title_col = frame[title_row]
        .find(" Context ")
        .map(|byte| frame[title_row][..byte].chars().count())
        .expect("title");
    let left = title_col.saturating_sub(1);
    let mut rows = Vec::new();
    for row in chars.iter().skip(title_row + 1) {
        // The side border is a vertical bar; the bottom border is not.
        if row.get(left).is_none_or(|c| !matches!(c, '\u{2502}' | '\u{2503}' | '|')) {
            break;
        }
        // The text sits two columns in from the border.
        let inner: String = row.iter().skip(left + 2).take(POPUP_TEXT).collect();
        rows.push(inner.trim_end().to_string());
    }
    rows
}

/// A figure row as the popup draws it: the label, the value right-aligned to
/// the popup's text width.
fn fig(label: &str, value: &str) -> String {
    let gap = POPUP_TEXT.saturating_sub(label.chars().count() + value.chars().count()).max(1);
    format!("{label}{}{value}", " ".repeat(gap))
}

/// The label of a figure row cut as the popup cuts a long one: its start
/// dropped for an ellipsis, so the file name and ranges stay.
fn fit(label: &str, value: &str) -> String {
    let room = POPUP_TEXT.saturating_sub(value.chars().count() + 1);
    let chars: Vec<char> = label.chars().collect();
    if chars.len() <= room {
        return fig(label, value);
    }
    let kept: String = chars[chars.len() - (room - 1)..].iter().collect();
    fig(&format!("\u{2026}{kept}"), value)
}

fn wait_for_answer(session: &SwitchableSession) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !session.context_breakdown_changed() {
        assert!(
            std::time::Instant::now() < deadline,
            "the stub's answer never arrived"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn open_popup(session: &mut SwitchableSession) {
    session.open_context_popup();
}

/// A breakdown the endpoint answers for `request_id`: two files with ranges
/// (one read twice), a memory file, the parts with an MCP tool set, the
/// largest results (a tool result and an image) and the cache.
fn answer(request_id: &str, estimated: bool) -> ContextBreakdown {
    let range = |start, end| ContextBreakdownLineRange { start, end };
    let part = |kind, tokens| ContextBreakdownPart {
        kind,
        tokens,
        estimated,
    };
    ContextBreakdown {
        session_id: "ses-1".into(),
        request_id: request_id.into(),
        model: MODEL.into(),
        answered_at_ms: 1_762_500_123_456,
        computed_at_ms: 1_762_500_101_000,
        window: ContextBreakdownWindow { tokens: 200_000, source: "catalog".into() },
        prompt: ContextBreakdownTokens { tokens: 21_057 },
        output: ContextBreakdownTokens { tokens: 287 },
        counting: ContextBreakdownCounting {
            method: if estimated { ContextBreakdownCountingMethod::ClaudeLegacyBpe } else { ContextBreakdownCountingMethod::Tiktoken },
            estimated,
            reason: if estimated { ContextBreakdownCountingReason::Proportional } else { ContextBreakdownCountingReason::Ok },
            scale: 0.97,
        },
        parts: vec![
            part(ContextBreakdownPartKind::System, 3_120),
            part(ContextBreakdownPartKind::Tools, 9_410),
            part(ContextBreakdownPartKind::Memory, 1_850),
            part(ContextBreakdownPartKind::Messages, 6_677),
        ],
        tool_sets: vec![
            ContextBreakdownToolSet { label: "built-in".into(), tokens: 7_010, tools: 17 },
            ContextBreakdownToolSet { label: "mcp__playwright".into(), tokens: 2_400, tools: 21 },
        ],
        files: vec![
            ContextBreakdownFile {
                path: "src/foo.rs".into(),
                tokens: 3_100,
                ranges: Some(vec![range(1, 200), range(410, 460)]),
                ranges_truncated: false,
                access: vec!["read".into(), "edit".into()],
                calls: 3,
                estimated,
            },
            ContextBreakdownFile {
                path: "CLAUDE.md".into(),
                tokens: 1_850,
                ranges: None,
                ranges_truncated: false,
                access: vec!["memory".into()],
                calls: 1,
                estimated,
            },
            ContextBreakdownFile {
                path: "/very/long/directory/of/the/workspace/crates/ah-tui/src/view_model/context_breakdown.rs".into(),
                tokens: 842,
                ranges: Some(vec![range(7, 7), range(20, 31)]),
                ranges_truncated: true,
                access: vec!["read".into()],
                calls: 2,
                estimated,
            },
        ],
        files_omitted: ContextBreakdownFilesOmitted { count: 0, tokens: 0 },
        other_tool_results: ContextBreakdownOtherToolResults { tokens: 840, count: 6 },
        largest_items: vec![
            ContextBreakdownLargestItem::ToolResult { tool: "Bash".into(), turn: 14, tokens: 1_900, estimated },
            ContextBreakdownLargestItem::Attachment { media_type: "image/png".into(), turn: 3, tokens: 1_250, estimated: true },
        ],
        cache: ContextBreakdownCache {
            read_tokens: 21_054,
            write5m_tokens: 0,
            write1h_tokens: 0,
            write_default_tokens: 0,
            uncached_tokens: 3,
            lifetime: ContextBreakdownCacheLifetime::FiveMinutes,
            // A duration at the moment of the answer: the viewer counts it down
            // from receipt (900 ms of margin keeps the second shown stable).
            expires_in_ms: Some(184_900),
            expired: false,
        },
        cost_if_cold_micro_usd: Some(79_240),
        price_basis: Some(ContextBreakdownPriceBasis { table_version: "2026-11-05".into(), model: MODEL.into() }),
    }
}

/// The usage rows the popup draws at once, for the main request of `usage()`
/// below: 22,000 uncached+cached input and 1,000 output over a 200K window.
const OCCUPANCY_ROW: (&str, &str) = ("Occupancy", "11% of 200K (22,000 tokens)");

fn live_with_source(width: u16, source: &StubSource) -> SwitchableSession {
    let mut session = live_session(width);
    session.set_context_source(Arc::new(source.clone()));
    // One main request: 1,000 uncached + 20,000 cached + 0 written + 1,000 output.
    assert!(session.feed_contract_session_event(usage(
        "req_main-1",
        "main",
        [1_000, 20_000, 0, 1_000],
        10
    )));
    session
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// The popup asks the endpoint when it opens, draws the usage rows at once
/// and a loading state for the rest, then the files with their ranges, the
/// parts, the largest results and the cache, at both terminal widths. The ask
/// names the request the figure describes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_popup_asks_when_it_opens_shows_loading_then_the_files_with_their_ranges() {
    let mut log = TestLog::new("the_popup_asks_when_it_opens");
    for width in [WIDTH_80, WIDTH_120] {
        let source = StubSource::new(
            vec![Reply::Answer(Box::new(answer("req_main-1", true)))],
            true,
        );
        let mut session = live_with_source(width, &source);
        assert_eq!(
            source.asks(),
            0,
            "nothing is asked until the operator opens the popup"
        );

        open_popup(&mut session);
        assert_eq!(source.asks(), 1);
        assert_eq!(
            source.seen(),
            vec![ContextAsk {
                request_id: Some("req_main-1".into()),
                refresh: false
            }]
        );

        // The usage rows are drawn at once; the endpoint's rows are loading.
        let loading = render(&mut session, width);
        log.frame(&format!("{width} columns, loading"), &loading);
        let rows = popup_rows(&loading);
        assert_eq!(rows[0], fig(OCCUPANCY_ROW.0, OCCUPANCY_ROW.1), "{rows:#?}");
        assert!(rows.contains(&fig("Cached", "20,000 (91%)")), "{rows:#?}");
        let at = rows.iter().position(|r| r == "Files in context").expect("the files heading");
        assert_eq!(rows[at + 1], "counting\u{2026}", "{rows:#?}");
        assert!(!rows.iter().any(|r| r.contains("src/foo.rs")), "{rows:#?}");
        // The usage rows below it do not wait for the endpoint.
        assert!(rows.contains(&"Compactions".to_string()));

        // The answer arrives; the popup is redrawn with it.
        source.release();
        wait_for_answer(&session);
        let ready = render(&mut session, width);
        log.frame(&format!("{width} columns, answered"), &ready);
        let rows = popup_rows(&ready);
        let expected_endpoint = vec![
            "Files in context".to_string(),
            fig("src/foo.rs 1-200, 410-460", "~3.1K"),
            fig("CLAUDE.md", "~1.9K"),
            fit(
                "/very/long/directory/of/the/workspace/crates/ah-tui/src/view_model/context_breakdown.rs 7, 20-31, ...",
                "~842",
            ),
            "Prompt parts".to_string(),
            fig("System prompt", "~3.1K"),
            fig("Tool definitions", "~9.4K"),
            fig("  built-in (17)", "~7.0K"),
            fig("  mcp__playwright (21)", "~2.4K"),
            fig("Memory files", "~1.9K"),
            fig("Messages", "~6.7K"),
            "Largest results".to_string(),
            fig("Bash result, turn 14", "~1.9K"),
            fig("image/png, turn 3", "~1.2K"),
            fig("Other tool results (6)", "~840"),
            "Cache".to_string(),
            fig("Lifetime", "5 minutes"),
            fig("Expires in", "3:04"),
            fig("Cost if cold", "$0.0792"),
            "~ estimated: each count is the legacy Claude tokenizer's share of the provider's total".to_string(),
        ];
        let start = rows.iter().position(|r| r == "Files in context").expect("the files heading");
        let shown = &rows[start..start + expected_endpoint.len()];
        // The footnote is one long line the popup clips; compare its start.
        for (got, want) in shown.iter().zip(&expected_endpoint) {
            if want.starts_with("~ estimated") {
                assert!(
                    want.starts_with(got.trim_end_matches('\u{2026}')),
                    "{got:?} / {want:?}"
                );
            } else {
                assert_eq!(got, want, "at {width} columns");
            }
        }
        // The usage rows are still there, and the compactions follow.
        assert_eq!(rows[0], fig(OCCUPANCY_ROW.0, OCCUPANCY_ROW.1));
        assert!(rows.contains(&"Compactions".to_string()));
        // Asked once, ever, for this request.
        assert_eq!(source.asks(), 1);
    }
}

/// Reopening the popup for the same request asks nothing a second time (the
/// answer is kept per request), and so does opening the Agent Activity view's
/// `F2` sidebar for it; a request completing while the popup is open never
/// makes it ask by itself, only marks the answer stale (`r` asks again).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_is_kept_per_request_and_a_later_request_only_marks_it_stale() {
    let mut log = TestLog::new("an_answer_is_kept_per_request");
    let source = StubSource::new(
        vec![
            Reply::Answer(Box::new(answer("req_main-1", false))),
            Reply::Answer(Box::new(answer("req_main-2", false))),
        ],
        false,
    );
    let mut session = live_with_source(WIDTH_120, &source);
    let mut switch = NoSwitch;

    open_popup(&mut session);
    wait_for_answer(&session);
    assert_eq!(source.asks(), 1);
    // Close, reopen: the same request, nothing asked.
    session.handle_live_key(key(KeyCode::Esc), false, &mut switch).expect("esc");
    open_popup(&mut session);
    assert_eq!(
        source.asks(),
        1,
        "reopening for the same request asks nothing"
    );
    let rows = popup_rows(&render(&mut session, WIDTH_120));
    assert!(
        rows.contains(&fig("src/foo.rs 1-200, 410-460", "3.1K")),
        "an exact count has no `~`: {rows:#?}"
    );
    assert!(
        !rows.iter().any(|r| r.contains("estimated")),
        "and no footnote: {rows:#?}"
    );
    assert!(!rows.iter().any(|r| r.starts_with("stale")), "{rows:#?}");

    // A later main request completes while the popup is open: the rows are
    // marked stale; nothing is asked (the negative control: the stub's count
    // stays 1).
    assert!(session.feed_contract_session_event(usage(
        "req_main-2",
        "main",
        [1_000, 21_000, 0, 1_000],
        20
    )));
    let frame = render(&mut session, WIDTH_120);
    log.frame("stale after one request", &frame);
    let rows = popup_rows(&frame);
    assert!(
        rows.contains(&"stale: 1 request old, press r".to_string()),
        "{rows:#?}"
    );
    assert_eq!(
        source.asks(),
        1,
        "a completing request never makes the popup ask by itself"
    );
    // The usage rows moved on at once to the new request (23,000 tokens, 12%).
    assert_eq!(
        rows[0],
        fig("Occupancy", "12% of 200K (23,000 tokens)"),
        "{rows:#?}"
    );
    // A second one: two requests old.
    assert!(session.feed_contract_session_event(usage(
        "req_main-3",
        "main",
        [1_000, 22_000, 0, 1_000],
        30
    )));
    let rows = popup_rows(&render(&mut session, WIDTH_120));
    assert!(
        rows.contains(&"stale: 2 requests old, press r".to_string()),
        "{rows:#?}"
    );
    assert_eq!(source.asks(), 1);

    // `r` asks again, for the request the figure now describes, and the stale
    // mark is gone once its answer is in.
    source.set_replies(vec![
        Reply::Answer(Box::new(answer("req_main-1", false))),
        Reply::Answer(Box::new(answer("req_main-3", false))),
    ]);
    session.handle_live_key(key(KeyCode::Char('r')), false, &mut switch).expect("r");
    assert_eq!(source.asks(), 2);
    assert_eq!(
        source.seen()[1],
        ContextAsk {
            request_id: Some("req_main-3".into()),
            refresh: true
        },
        "`r` recomputes, for the latest main request"
    );
    wait_for_answer(&session);
    let rows = popup_rows(&render(&mut session, WIDTH_120));
    assert!(!rows.iter().any(|r| r.starts_with("stale")), "{rows:#?}");
    assert_eq!(source.asks(), 2);

    // The popup takes the key: `r` did not reach the agent.
    assert_eq!(
        session
            .handle_live_key(key(KeyCode::Char('r')), false, &mut switch)
            .expect("key"),
        LiveKeyOutcome::Consumed
    );
}

/// While a new answer is being counted the older one stays on screen, marked
/// stale (the viewer does not blank what it has).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_answer_stays_marked_stale_while_the_new_one_is_counted() {
    let source = StubSource::new(
        vec![Reply::Answer(Box::new(answer("req_main-1", true)))],
        false,
    );
    let mut session = live_with_source(WIDTH_80, &source);
    open_popup(&mut session);
    wait_for_answer(&session);
    assert!(session.feed_contract_session_event(usage(
        "req_main-2",
        "main",
        [1_000, 21_000, 0, 1_000],
        20
    )));
    source.hold();
    source.set_replies(vec![
        Reply::Answer(Box::new(answer("req_main-1", true))),
        Reply::Answer(Box::new(answer("req_main-2", true))),
    ]);
    let mut switch = NoSwitch;
    session.handle_live_key(key(KeyCode::Char('r')), false, &mut switch).expect("r");
    let rows = popup_rows(&render(&mut session, WIDTH_80));
    assert!(
        rows.contains(&"stale: 1 request old, press r".to_string()),
        "{rows:#?}"
    );
    assert!(
        rows.iter().any(|r| r.starts_with("src/foo.rs")),
        "the older answer is still drawn: {rows:#?}"
    );
    source.release();
    wait_for_answer(&session);
    let rows = popup_rows(&render(&mut session, WIDTH_80));
    assert!(!rows.iter().any(|r| r.starts_with("stale")), "{rows:#?}");
}

/// Each error is shown in words, in place of the endpoint's rows, and never
/// blocks the usage rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_error_is_shown_in_words_and_never_blocks_the_usage_rows() {
    let mut log = TestLog::new("each_error_is_shown_in_words");
    let cases: Vec<(ContextEndpointError, &str)> = vec![
        (
            ContextEndpointError::SessionEnded,
            "the session has ended, so its request is no longer held",
        ),
        (
            ContextEndpointError::Evicted,
            "the request is no longer held",
        ),
        (
            ContextEndpointError::TooLarge,
            "the request was too large to be held",
        ),
        (
            ContextEndpointError::NotCaptured,
            "no request of this session was captured here",
        ),
        (
            ContextEndpointError::Superseded {
                latest_request_id: Some("req_main-9".into()),
            },
            "a newer request finished; press r",
        ),
        (
            ContextEndpointError::HolderUnreachable,
            "the proxy did not answer",
        ),
        (
            ContextEndpointError::TooManyRequests {
                retry_after_secs: Some(12),
            },
            "too many requests, try again in 12s",
        ),
        (
            ContextEndpointError::Unparseable,
            "the held request could not be read",
        ),
        (ContextEndpointError::NotAvailable, "not available"),
    ];
    for (error, words) in cases {
        for width in [WIDTH_80, WIDTH_120] {
            let source = StubSource::new(vec![Reply::Error(error.clone())], false);
            let mut session = live_with_source(width, &source);
            open_popup(&mut session);
            wait_for_answer(&session);
            let frame = render(&mut session, width);
            log.frame(&format!("{error:?} at {width}"), &frame);
            let rows = popup_rows(&frame);
            // The error is the endpoint's rows; the usage rows are all there.
            let at = rows.iter().position(|r| r == "Files in context").expect("the heading");
            assert!(
                words.starts_with(rows[at + 1].trim_end_matches('\u{2026}')),
                "{words:?} vs {:?}",
                rows[at + 1]
            );
            assert_eq!(rows[0], fig(OCCUPANCY_ROW.0, OCCUPANCY_ROW.1), "{error:?}");
            assert!(rows.contains(&"Compactions".to_string()));
        }
    }
    // The words of a 409 and the `r` it offers: pressing it asks for the
    // request the figure describes, recomputing.
    let source = StubSource::new(
        vec![
            Reply::Error(ContextEndpointError::Superseded {
                latest_request_id: Some("req_main-9".into()),
            }),
            Reply::Answer(Box::new(answer("req_main-1", true))),
        ],
        false,
    );
    let mut session = live_with_source(WIDTH_120, &source);
    open_popup(&mut session);
    wait_for_answer(&session);
    let mut switch = NoSwitch;
    session.handle_live_key(key(KeyCode::Char('r')), false, &mut switch).expect("r");
    wait_for_answer(&session);
    assert_eq!(source.asks(), 2);
    assert!(
        popup_rows(&render(&mut session, WIDTH_120))
            .iter()
            .any(|r| r.starts_with("src/foo.rs"))
    );
}

/// A failure is not an answer: reopening the popup asks again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_ask_is_asked_again_when_the_popup_is_reopened() {
    let source = StubSource::new(
        vec![
            Reply::Error(ContextEndpointError::HolderUnreachable),
            Reply::Answer(Box::new(answer("req_main-1", true))),
        ],
        false,
    );
    let mut session = live_with_source(WIDTH_120, &source);
    let mut switch = NoSwitch;
    open_popup(&mut session);
    wait_for_answer(&session);
    session.handle_live_key(key(KeyCode::Esc), false, &mut switch).expect("esc");
    open_popup(&mut session);
    wait_for_answer(&session);
    assert_eq!(source.asks(), 2);
    assert!(
        popup_rows(&render(&mut session, WIDTH_120))
            .iter()
            .any(|r| r.starts_with("src/foo.rs"))
    );
}

/// A session with no main request yet has nothing to ask about; one with no
/// source shows the usage rows and the placeholders, as before this
/// milestone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_is_asked_without_a_request_or_without_a_source() {
    let source = StubSource::new(
        vec![Reply::Answer(Box::new(answer("req_main-1", true)))],
        false,
    );
    let mut session = live_session(WIDTH_120);
    session.set_context_source(Arc::new(source.clone()));
    open_popup(&mut session);
    assert_eq!(
        source.asks(),
        0,
        "no main request has completed: no figure to describe"
    );

    let mut sourceless = live_session(WIDTH_120);
    assert!(sourceless.feed_contract_session_event(usage(
        "req_main-1",
        "main",
        [1_000, 20_000, 0, 1_000],
        10
    )));
    open_popup(&mut sourceless);
    let rows = popup_rows(&render(&mut sourceless, WIDTH_120));
    assert!(rows.contains(&"Prompt parts".to_string()));
    assert!(
        rows.contains(&"Not reported for this session".to_string()),
        "{rows:#?}"
    );
}

/// The Agent Activity view's `F2` sidebar asks the endpoint when it opens, and
/// shows the same endpoint rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_f2_sidebar_asks_when_it_opens_and_shows_the_files() {
    let mut log = TestLog::new("the_f2_sidebar_asks");
    let source = StubSource::new(
        vec![Reply::Answer(Box::new(answer("req_main-1", true)))],
        true,
    );
    let mut session = live_with_source(WIDTH_120, &source);
    let mut switch = NoSwitch;
    session.toggle(&mut switch).expect("toggle to the Agent Activity view");
    assert!(session.active().is_activity());
    assert_eq!(source.asks(), 0);
    session.handle_live_key(key(KeyCode::F(2)), false, &mut switch).expect("F2");
    assert!(session.activity().context_sidebar_visible());
    assert_eq!(source.asks(), 1);
    assert_eq!(
        source.seen(),
        vec![ContextAsk {
            request_id: Some("req_main-1".into()),
            refresh: false
        }]
    );
    let loading = render(&mut session, WIDTH_120);
    log.frame("sidebar, loading", &loading);
    let collapse = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        loading.iter().any(|r| collapse(r).contains("counting\u{2026}")),
        "{loading:#?}"
    );
    // The sidebar is narrower than the row: the label is cut at its end and the
    // figure is kept whole.
    assert!(loading.iter().any(|r| collapse(r).contains("11% of 200K (22,000 tokens)")));
    source.release();
    wait_for_answer(&session);
    let frame = render(&mut session, WIDTH_120);
    log.frame("sidebar, answered", &frame);
    for text in [
        "Files in context",
        "src/foo.rs 1-200, 410-460 ~3.1K",
        "Prompt parts",
        "Tool definitions ~9.4K",
        "Lifetime 5 minutes",
        "Cost if cold $0.0792",
    ] {
        assert!(
            frame.iter().any(|r| collapse(r).contains(text)),
            "the sidebar shows {text:?}:\n{}",
            frame.join("\n")
        );
    }
    // Hiding and showing it again for the same request asks nothing.
    session.handle_live_key(key(KeyCode::F(2)), false, &mut switch).expect("F2");
    session.handle_live_key(key(KeyCode::F(2)), false, &mut switch).expect("F2");
    assert_eq!(source.asks(), 1);
}

/// The countdown of the time left: counted from receipt, shown as `expired` at
/// zero; an expiry the holder reported as passed is `expired` at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cache_expiry_is_counted_down_from_the_answer() {
    let mut soon = answer("req_main-1", false);
    soon.cache.expires_in_ms = Some(900);
    let source = StubSource::new(vec![Reply::Answer(Box::new(soon))], false);
    let mut session = live_with_source(WIDTH_120, &source);
    open_popup(&mut session);
    wait_for_answer(&session);
    let rows = popup_rows(&render(&mut session, WIDTH_120));
    assert!(
        rows.iter().any(|r| r.starts_with("Expires in") && r.ends_with("0:00")),
        "{rows:#?}"
    );
    std::thread::sleep(Duration::from_millis(1100));
    let rows = popup_rows(&render(&mut session, WIDTH_120));
    assert!(
        rows.contains(&fig("Expires in", "expired")),
        "counted down against the viewer's own clock: {rows:#?}"
    );

    let mut gone = answer("req_main-1", false);
    gone.cache.expires_in_ms = Some(0);
    gone.cache.expired = true;
    let source = StubSource::new(vec![Reply::Answer(Box::new(gone))], false);
    let mut session = live_with_source(WIDTH_120, &source);
    open_popup(&mut session);
    wait_for_answer(&session);
    assert!(popup_rows(&render(&mut session, WIDTH_120)).contains(&fig("Expires in", "expired")));

    // An unknown lifetime has no expiry row and an unpriced model no cost.
    let mut unknown = answer("req_main-1", false);
    unknown.cache.lifetime = ContextBreakdownCacheLifetime::Unknown;
    unknown.cache.expires_in_ms = None;
    unknown.cost_if_cold_micro_usd = None;
    unknown.price_basis = None;
    let source = StubSource::new(vec![Reply::Answer(Box::new(unknown))], false);
    let mut session = live_with_source(WIDTH_120, &source);
    open_popup(&mut session);
    wait_for_answer(&session);
    let rows = popup_rows(&render(&mut session, WIDTH_120));
    assert!(rows.contains(&fig("Lifetime", "unknown")));
    assert!(
        !rows
            .iter()
            .any(|r| r.starts_with("Expires in") || r.starts_with("Cost if cold")),
        "{rows:#?}"
    );
}

/// A recording or the replay viewer shows "the session has ended" without
/// asking: the post-record viewer's popup, opened by a click on `N% ctx`,
/// makes no ask even with a source it was handed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recording_shows_the_session_has_ended_and_asks_nothing() {
    use ah_tui::view_model::context_breakdown::SessionUsage;
    use ah_tui::viewer::ViewerContextBreakdown;
    let mut log = TestLog::new("a_recording_shows_the_session_has_ended");
    let source = StubSource::new(
        vec![Reply::Answer(Box::new(answer("req_main-1", true)))],
        false,
    );
    let mut usage_source = SessionUsage::default();
    usage_source.set_context_source(Arc::new(source.clone()));
    let record = match usage("req_main-1", "main", [1_000, 20_000, 0, 1_000], 10) {
        SessionEvent::LlmUsage(record) => record,
        _ => unreachable!(),
    };
    assert!(usage_source.ingest(&ah_domain_types::LlmUsageRecord::from(&record)));

    let mut viewer = ViewerContextBreakdown::new(usage_source);
    let settings = Settings::default();
    let mut native = make_native(&settings, SessionViewerMode::LiveRecording, WIDTH_120);
    viewer.apply_to(&mut native);
    let theme = Theme::default();
    let mut terminal = Terminal::new(TestBackend::new(WIDTH_120, HEIGHT)).expect("terminal");
    terminal.draw(|f| viewer.render(f, &mut native, &theme)).expect("draw");
    // Click on `N% ctx` in the status row.
    let buffer = terminal.backend().buffer().clone();
    let last: String = (0..WIDTH_120).map(|x| buffer[(x, HEIGHT - 1)].symbol()).collect();
    let byte = last.find("% ctx").expect("`N% ctx` in the row");
    let start = last[..byte].rfind(' ').map_or(0, |i| i + 1);
    let column = last[..start].chars().count() as u16;
    assert!(
        viewer.handle_click(column, HEIGHT - 1),
        "the click opens the popup"
    );
    assert!(viewer.popup_open());
    terminal.draw(|f| viewer.render(f, &mut native, &theme)).expect("draw");
    let buffer = terminal.backend().buffer();
    let frame: Vec<String> = (0..HEIGHT)
        .map(|y| (0..WIDTH_120).map(|x| buffer[(x, y)].symbol()).collect())
        .collect();
    log.frame("replay popup", &frame);
    let rows = popup_rows(&frame);
    let at = rows.iter().position(|r| r == "Files in context").expect("the heading");
    assert!(
        "the session has ended, so its request is no longer held"
            .starts_with(rows[at + 1].trim_end_matches('\u{2026}')),
        "{rows:#?}"
    );
    assert_eq!(
        rows[0],
        fig(OCCUPANCY_ROW.0, OCCUPANCY_ROW.1),
        "the usage rows are still drawn"
    );
    assert_eq!(source.asks(), 0, "a recording's popup makes no ask");
}

/// The estimate marks: `~` before a count only when it is an estimate, and the
/// footnote names the tokenizer.
#[test]
fn counts_are_formatted_with_a_tilde_only_when_estimated() {
    use ah_tui::view_model::context_endpoint::{
        format_cost, format_count, format_duration, format_ranges,
    };
    assert_eq!(format_count(842, false), "842");
    assert_eq!(format_count(842, true), "~842");
    assert_eq!(format_count(3_100, true), "~3.1K");
    assert_eq!(format_count(3_149, false), "3.1K");
    assert_eq!(format_count(1_250_000, true), "~1.2M");
    assert_eq!(format_count(0, true), "~0");
    assert_eq!(format_duration(184_000), "3:04");
    assert_eq!(format_duration(3_723_000), "1:02:03");
    assert_eq!(format_duration(0), "0:00");
    assert_eq!(format_cost(79_240), "$0.0792");
    assert_eq!(format_cost(12_340_000), "$12.34");
    let range = |start, end| ContextBreakdownLineRange { start, end };
    assert_eq!(
        format_ranges(Some(&[range(1, 200), range(410, 460)]), false),
        "1-200, 410-460"
    );
    assert_eq!(format_ranges(Some(&[range(7, 7)]), true), "7, ...");
    assert_eq!(format_ranges(None, false), "");
}

/// The words of a REST refusal: each code and reason of the endpoint's table
/// maps to the viewer's sentence.
#[test]
fn a_rest_refusal_maps_to_the_viewers_words() {
    use ah_rest_api_contract::{
        ContextBodyUnavailableReason as Reason, ContextBreakdownErrorCode as Code,
    };
    let words = |status, code, reason, latest, retry| {
        ContextEndpointError::from_refusal(status, code, reason, latest, retry).words()
    };
    assert_eq!(
        words(
            Some(410),
            Some(Code::BodyUnavailable),
            Some(Reason::SessionEnded),
            None,
            None
        ),
        "the session has ended, so its request is no longer held"
    );
    assert_eq!(
        words(
            Some(410),
            Some(Code::BodyUnavailable),
            Some(Reason::Evicted),
            None,
            None
        ),
        "the request is no longer held"
    );
    assert_eq!(
        words(
            Some(410),
            Some(Code::BodyUnavailable),
            Some(Reason::TooLarge),
            None,
            None
        ),
        "the request was too large to be held"
    );
    assert_eq!(
        words(
            Some(410),
            Some(Code::BodyUnavailable),
            Some(Reason::NotCaptured),
            None,
            None
        ),
        "no request of this session was captured here"
    );
    assert_eq!(
        words(
            Some(409),
            Some(Code::RequestSuperseded),
            None,
            Some("r".into()),
            None
        ),
        "a newer request finished; press r"
    );
    for code in [
        Code::HolderError,
        Code::HolderUnreachable,
        Code::HolderTimeout,
    ] {
        assert_eq!(
            words(Some(502), Some(code), None, None, None),
            "the proxy did not answer",
            "{code:?}"
        );
    }
    assert_eq!(
        words(Some(429), Some(Code::TooManyRequests), None, None, Some(7)),
        "too many requests, try again in 7s"
    );
    assert_eq!(
        words(Some(404), Some(Code::SessionNotFound), None, None, None),
        "not available"
    );
    assert_eq!(words(Some(401), None, None, None, None), "not available");
    assert_eq!(
        words(None, None, None, None, None),
        "the proxy did not answer",
        "no connection"
    );
    assert_eq!(
        words(Some(422), Some(Code::UnparseableBody), None, None, None),
        "the held request could not be read"
    );
}
