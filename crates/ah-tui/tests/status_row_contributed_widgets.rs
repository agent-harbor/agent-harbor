// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An Extension's status row widget through a REAL plugin host
//! (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ9, § Contributed widgets;
//! `specs/Plugin-Framework.md` § Extension Points, `slot`, protocol 1.1).
//!
//! The production chain runs end to end:
//!
//! 1. `ah-rest-server`'s `PluginHostSupervisor` spawns and supervises the real
//!    `tsx js-libs/plugin-host/src/serve.ts` host, which loads the fixture
//!    plugin `plugins-status-widget/ci-status` in a worker thread. The host
//!    says `hello` with the plugin's manifest (its `session-viewer.status-bar`
//!    slot `ci`) and relays the plugin's `slot/upsert`s and panel frames;
//! 2. the server's `GET /api/v1/plugin/tui-frames` stream serves them;
//! 3. the session viewer's `StatusWidgetFeed` reads the stream, and the
//!    switchable session (`SwitchableSession`, as `ah session view` and the
//!    live recorder drive it) and the replay viewer's status row
//!    (`ViewerContextBreakdown`) draw the widget where the template names it
//!    and run its action when it is clicked.
//!
//! The widget renders, updates, shortens (its forms are 22, 6 and 2 columns
//! wide), drops, keeps to 4 updates a second, is sanitized, hides, and opens
//! its plugin's panel as a popup from a click, the panel rendered for the
//! popup's box. Negative control: killing the plugin host process makes the
//! widget take no space and leaves the rest of the row exactly as a template
//! without the widget renders it.
//!
//! Nothing is mocked. The stand-ins are the terminal (a `TestBackend`
//! instead of a TTY) and the terminal-mode switch, which a session viewer
//! does not exercise here; events the plugin reacts to are posted to the
//! server's real `POST /api/v1/plugin/events` route, as the dashboard posts
//! its keys.

use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use ah_recorder::TerminalState;
use ah_rest_server::plugin_frames::routes;
use ah_rest_server::plugin_host_supervisor::{PluginHostConfig, PluginHostSupervisor};
use ah_tui::settings::Settings;
use ah_tui::status_widgets::StatusWidgetHost;
use ah_tui::switchable::{ActiveUi, SwitchKeyOutcome, SwitchableSession, TerminalModeSwitch};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view::plugin_feed::StatusWidgetFeed;
use ah_tui::view::status_bar::{Gutter, GutterSetting, StatusBarLayout};
use ah_tui::view::status_popup::{StatusPopup, StatusPopupKind};
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use axum::Router;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use unicode_width::UnicodeWidthStr;

const HEIGHT: u16 = 40;
const HALTS: &str = "0 halts prevented";
const HALTS_SHORT: &str = "0 halts";
const DOT: &str = " \u{2022} ";
/// The widget's forms as the plugin sends them, after the host strips the
/// widest one's escape sequence and bell.
const FULL: &str = "CI 3 passed, 1 running";
const SHORT: &str = "CI 3/4";
const SHORTEST: &str = "CI";
/// The template under test, and the same template without the widget.
const TEMPLATE: &str = "{halts} {ci-status.ci} {spacer} {switch}";
const BASELINE: &str = "{halts} {spacer} {switch}";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root")
        .to_path_buf()
}

/// The real host, loading the fixture plugin. A crash restarts it only
/// after a minute, so the test sees the host down for as long as it looks.
fn host_config() -> PluginHostConfig {
    let root = repo_root();
    PluginHostConfig {
        plugins_dir: root.join("js-libs/plugin-host/tests/fixtures/plugins-status-widget"),
        tsx_bin: root.join("node_modules/.bin/tsx"),
        serve_entry: root.join("js-libs/plugin-host/src/serve.ts"),
        commercial: false,
        backoff_base: Duration::from_secs(60),
        backoff_max: Duration::from_secs(60),
    }
}

async fn spawn_routes() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::<()>::new().nest("/api/v1", routes());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

/// Post a `contribution/event` the plugin reacts to.
async fn post_event(addr: std::net::SocketAddr, name: &str) {
    let body = serde_json::json!({
        "contributionId": "ci-status:ci",
        "surface": "tui",
        "type": "action",
        "name": name,
    })
    .to_string();
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "POST /api/v1/plugin/events HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
}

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

/// The settings of a user file with `template` and a gutter of 1.
fn settings(template: &str) -> Settings {
    Settings {
        status_bar_layout: StatusBarLayout {
            template: Some(template.to_string()),
            ..StatusBarLayout::default()
        },
        status_bar_gutter: Some(GutterSetting::Fixed(Gutter::both(1))),
        ..Settings::default()
    }
}

/// A native post-record view model of `width` columns.
fn native(settings: &Settings, width: u16) -> SessionViewerViewModel {
    use ah_core::WorkspaceFilesEnumerator;
    use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};

    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(ah_repo::VcsRepo::new(PathBuf::from(".")).unwrap());
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
    let workspace_terms: Arc<dyn ah_core::WorkspaceTermsEnumerator> = Arc::new(
        ah_core::DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let deps = Arc::new(AutocompleteDependencies {
        workspace_files,
        workspace_workflows,
        workspace_terms,
        settings: settings.clone(),
    });
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &deps,
        "widgets",
        None,
        &Theme::default(),
    );
    SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(TerminalState::new_with_scrollback(
            HEIGHT, width, 1_000,
        ))),
        width,
        HEIGHT,
        deps,
        SessionViewerMode::SessionReview,
        Theme::default(),
    )
}

/// The post-record viewer's session with `template`, a gutter of 1.
fn session(template: &str, width: u16) -> SwitchableSession {
    let settings = settings(template);
    let activity = AgentSessionViewModel::new(
        "widgets",
        Vec::new(),
        20,
        settings.clone(),
        None,
        Theme::default(),
    );
    let config = TerminalConfig {
        alternate_screen: false,
        mouse_capture: false,
        bracketed_paste: true,
        ..TerminalConfig::minimal()
    };
    SwitchableSession::new(
        ActiveUi::Native,
        native(&settings, width),
        activity,
        config.clone(),
        config,
        settings,
        Theme::default(),
        true,
    )
}

/// Every row of `session` drawn at `width`.
fn screen(session: &mut SwitchableSession, width: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, HEIGHT)).unwrap();
    session.render(&mut terminal).unwrap();
    let buffer = terminal.backend().buffer();
    (0..HEIGHT)
        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

fn status_row(session: &mut SwitchableSession, width: u16) -> String {
    screen(session, width).pop().unwrap()
}

/// Render until `done` holds for the screen, or fail after 45 s.
async fn until(
    session: &mut SwitchableSession,
    width: u16,
    what: &str,
    done: impl Fn(&[String]) -> bool,
) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    loop {
        let rows = screen(session, width);
        if done(&rows) {
            return rows;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{what} never happened; the screen:\n{}",
            rows.join("\n")
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The contribution id of the panel whose status-row popup is open.
fn open_panel(popup: Option<&StatusPopup>) -> Option<&str> {
    match popup.map(StatusPopup::kind) {
        Some(StatusPopupKind::Panel {
            contribution_id, ..
        }) => Some(contribution_id.as_str()),
        _ => None,
    }
}

/// A row of `width` columns: `left` after the gutter, `right` before it.
fn laid_out(width: u16, left: &str, right: &str) -> String {
    let fill = usize::from(width) - 2 - left.width() - right.width();
    format!(" {left}{}{right} ", " ".repeat(fill))
}

#[tokio::test]
async fn an_extension_widget_renders_updates_shortens_drops_and_opens_its_panel() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    let addr = spawn_routes().await;
    let supervisor = PluginHostSupervisor::spawn_if_enabled(host_config())
        .expect("the host is spawned when experimental.plugins is on");

    let width = 120;
    let mut viewer = session(TEMPLATE, width);
    viewer.set_status_widgets(StatusWidgetHost::with_feed(StatusWidgetFeed::connect(
        addr, None,
    )));
    let switch = viewer.native().switch_affordance_label.clone();
    let switch_short = viewer.native().switch_affordance_short.clone();
    assert!(!switch.is_empty() && !switch_short.is_empty());

    // --- Renders, sanitized: the plugin's escape sequence and bell are gone.
    let full_row = laid_out(width, &[HALTS, FULL].join(DOT), &switch);
    let rows = until(&mut viewer, width, "the widget's first render", |rows| {
        rows.last().unwrap() == &full_row
    })
    .await;
    assert!(
        rows.iter().all(|row| !row.contains('\u{1b}') && !row.contains('\u{7}')),
        "no control character reaches the screen"
    );

    // --- Shortens, then drops (§ "When the row is too narrow"): the switch
    // shortens and the halts compact first (steps 2 and 3), then the widget
    // takes its shorter forms (step 6); then the switch, a shortcut, drops
    // before any indicator (SVSB-AREQ14), and the widget, the first
    // indicator to go (step 11), drops before the halts.
    let fits = |left: &[&str], right: &str| 2 + left.join(DOT).width() + 2 + right.width();
    let w_short = fits(&[HALTS_SHORT, SHORT], &switch_short) as u16;
    let w_shortest = fits(&[HALTS_SHORT, SHORTEST], &switch_short) as u16;
    assert_eq!(
        status_row(&mut viewer, w_short),
        laid_out(w_short, &[HALTS_SHORT, SHORT].join(DOT), &switch_short)
    );
    assert_eq!(
        status_row(&mut viewer, w_short - 1),
        laid_out(
            w_short - 1,
            &[HALTS_SHORT, SHORTEST].join(DOT),
            &switch_short
        )
    );
    assert_eq!(
        status_row(&mut viewer, w_shortest - 1),
        laid_out(w_shortest - 1, &[HALTS_SHORT, SHORTEST].join(DOT), ""),
        "the switch drops before the indicators"
    );
    let w_left = (2 + [HALTS_SHORT, SHORTEST].join(DOT).width()) as u16;
    assert_eq!(
        status_row(&mut viewer, w_left - 1),
        laid_out(w_left - 1, HALTS_SHORT, ""),
        "the widget drops before the halts"
    );

    // --- Opens its panel from a click: a popup above the widget, the
    // plugin's panel frame rendered for the popup's content box (56 x 10
    // inside the border and the shared popup's padding columns).
    let widget_x = (1 + HALTS.width() + DOT.width()) as u16;
    assert_eq!(status_row(&mut viewer, width), full_row);
    viewer.handle_mouse_click(widget_x, HEIGHT - 1, &mut NoSwitch).unwrap();
    assert_eq!(
        open_panel(viewer.status_popup()),
        Some("ci-status:ci-detail")
    );
    let rows = until(
        &mut viewer,
        width,
        "the panel rendered for the popup",
        |rows| rows.iter().any(|row| row.contains("box: 56x10")),
    )
    .await;
    let popup = viewer.status_popup().and_then(|popup| popup.layout()).expect("drawn").rect;
    assert_eq!(popup, ratatui::layout::Rect::new(widget_x, 27, 60, 12));
    assert!(rows[28].contains("CI runs"), "{}", rows.join("\n"));
    assert!(
        rows[29].contains("passed: 3  running: 1"),
        "{}",
        rows.join("\n")
    );
    // While it is open it takes every key; `Esc` closes it.
    let outcome = viewer
        .handle_key(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut NoSwitch,
        )
        .unwrap();
    assert!(matches!(outcome, SwitchKeyOutcome::Composited));
    assert!(viewer.status_popup().is_none());

    // --- Updates: the run finishes.
    post_event(addr, "advance").await;
    let updated = laid_out(width, &[HALTS, "CI 4 passed, 0 running"].join(DOT), &switch);
    until(&mut viewer, width, "the widget's update", |rows| {
        rows.last().unwrap() == &updated
    })
    .await;

    // --- The update cap: the plugin sends six updates at once; the host
    // applies four in a second and drops the rest.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    post_event(addr, "burst").await;
    let fourth = laid_out(width, &[HALTS, "burst 4"].join(DOT), &switch);
    until(&mut viewer, width, "the burst", |rows| {
        rows.last().unwrap() == &fourth
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        status_row(&mut viewer, width),
        fourth,
        "the fifth and sixth update of the second are dropped"
    );

    // --- Negative control: the plugin host process is killed. Its widget
    // takes no space, and the row is exactly the row of the template without
    // the widget.
    let mut baseline = session(BASELINE, width);
    let baseline_row = status_row(&mut baseline, width);
    assert_eq!(baseline_row, laid_out(width, HALTS, &switch));
    assert_ne!(status_row(&mut viewer, width), baseline_row);
    // The host's crash is a `SIGKILL` to its process group: Unix only.
    #[cfg(unix)]
    {
        let pid = supervisor.child_pid().expect("the host is running");
        // SAFETY: the host is its own process group leader; SIGKILL to the group
        // kills the `tsx` launcher and its `node` host, as a crash would.
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
        }
        until(&mut viewer, width, "the widget leaving the row", |rows| {
            rows.last().unwrap() == &baseline_row
        })
        .await;
        // It stays gone: the host is down for its backoff.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(status_row(&mut viewer, width), baseline_row);
        assert!(supervisor.child_pid().is_none(), "the host is down");
    }

    supervisor.shutdown().await;
}

/// The standalone viewer (`ViewerEventLoop`, the `.ahr` replay) draws the
/// widget the same way through `ViewerContextBreakdown`, opens its panel from
/// a click, and a widget the plugin hides takes no space.
#[tokio::test]
async fn the_replay_viewer_draws_the_widget_and_a_hidden_one_takes_no_space() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    let addr = spawn_routes().await;
    let supervisor = PluginHostSupervisor::spawn_if_enabled(host_config()).expect("spawned");
    let width = 100;
    let settings = settings(TEMPLATE);
    let mut context = ah_tui::ViewerContextBreakdown::with_settings(Default::default(), &settings);
    context.set_status_widgets(StatusWidgetHost::with_feed(StatusWidgetFeed::connect(
        addr, None,
    )));
    // The replay viewer's view model has no switch affordance.
    let mut vm = native(&settings, width);
    let mut draw = |context: &mut ah_tui::ViewerContextBreakdown| -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, HEIGHT)).unwrap();
        terminal.draw(|f| context.render(f, &mut vm, &Theme::default())).unwrap();
        let buffer = terminal.backend().buffer();
        (0..HEIGHT)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    };
    let shown = laid_out(width, &[HALTS, FULL].join(DOT), "");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    while draw(&mut context).last().unwrap() != &shown {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the widget never showed"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let widget_x = (1 + HALTS.width() + DOT.width()) as u16;
    assert!(context.handle_click(widget_x, HEIGHT - 1));
    assert_eq!(
        open_panel(context.status_popup()),
        Some("ci-status:ci-detail")
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    while !draw(&mut context).iter().any(|row| row.contains("box: 56x10")) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the panel never rendered"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // A click outside the popup closes it.
    assert!(context.handle_click(0, 0));
    assert!(context.status_popup().is_none());

    post_event(addr, "hide").await;
    let hidden = laid_out(width, HALTS, "");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    while draw(&mut context).last().unwrap() != &hidden {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the widget never hid"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    supervisor.shutdown().await;
}

/// Two viewers of different sessions each draw the content the plugin sent
/// for their own session and view (protocol 1.4, `specs/Plugin-Framework.md`
/// § Per-viewer slot content; `specs/Session-Viewer-Status-Bar.md`
/// § Contributed widgets). Each viewer names its session; its feed opens the
/// widget with the session and the view; the fixture plugin answers each open
/// with `CI <session> <view>` addressed to that viewer; the server routes it to
/// that viewer's stream alone. A view change reaches the plugin and changes
/// that viewer's content only.
///
/// Negative control: at every frame drawn, neither viewer shows the other
/// session's content.
#[tokio::test]
async fn two_viewers_of_different_sessions_each_draw_their_own_content() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    let addr = spawn_routes().await;
    let supervisor = PluginHostSupervisor::spawn_if_enabled(host_config()).expect("spawned");
    let width = 120;

    let viewer = |session_id: &str| {
        let mut viewer = session(TEMPLATE, width);
        viewer.set_status_widgets(StatusWidgetHost::with_feed(StatusWidgetFeed::connect(
            addr, None,
        )));
        viewer.set_viewed_session(Some(session_id.to_string()));
        viewer
    };
    let mut alpha = viewer("s-alpha");
    let mut beta = viewer("s-beta");
    let switch = alpha.native().switch_affordance_label.clone();

    // Draw both until `done` holds, checking at every frame that neither
    // shows the other's session.
    async fn both_until(
        alpha: &mut SwitchableSession,
        beta: &mut SwitchableSession,
        width: u16,
        what: &str,
        done: impl Fn(&[String], &[String]) -> bool,
    ) -> (Vec<String>, Vec<String>) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        loop {
            let (a, b) = (screen(alpha, width), screen(beta, width));
            assert!(
                a.iter().all(|row| !row.contains("s-beta")),
                "the s-alpha viewer drew the s-beta content:\n{}",
                a.join("\n")
            );
            assert!(
                b.iter().all(|row| !row.contains("s-alpha")),
                "the s-beta viewer drew the s-alpha content:\n{}",
                b.join("\n")
            );
            if done(&a, &b) {
                return (a, b);
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{what} never happened; the screens:\n{}\n---\n{}",
                a.join("\n"),
                b.join("\n")
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    // Each viewer draws its own session's content, in the post-record view.
    let alpha_row = laid_out(width, &[HALTS, "CI s-alpha post-record"].join(DOT), &switch);
    let beta_row = laid_out(width, &[HALTS, "CI s-beta post-record"].join(DOT), &switch);
    both_until(
        &mut alpha,
        &mut beta,
        width,
        "each viewer's own content",
        |a, b| a.last().unwrap() == &alpha_row && b.last().unwrap() == &beta_row,
    )
    .await;

    // The s-alpha viewer switches to the Agent Activity view: the plugin is
    // told, and only that viewer's content changes.
    alpha.toggle(&mut NoSwitch).unwrap();
    assert_eq!(alpha.active(), ActiveUi::Activity);
    let (a, b) = both_until(
        &mut alpha,
        &mut beta,
        width,
        "the Activity view's content",
        |a, _| a.last().unwrap().contains("CI s-alpha activity"),
    )
    .await;
    assert_eq!(
        b.last().unwrap(),
        &beta_row,
        "the other viewer's row is unchanged"
    );
    assert!(!a.last().unwrap().contains("post-record"));

    // Unaddressed content still reaches both: the fixture's `advance` updates
    // the widget for every viewer, and then each viewer draws that.
    post_event(addr, "advance").await;
    let everyone = "CI 4 passed, 0 running";
    both_until(
        &mut alpha,
        &mut beta,
        width,
        "the unaddressed update",
        |a, b| a.last().unwrap().contains(everyone) && b.last().unwrap().contains(everyone),
    )
    .await;

    supervisor.shutdown().await;
}

/// A widget's `intent` action (protocol 1.5, `specs/Intents.md` INT-AREQ7):
/// the click sends the intent to the layer with the widget's plugin as the
/// origin, and the refusal for a missing grant (no hosted plugin is linked to
/// an installed Extension until M9d, so none holds one) shows
/// `<plugin-id>: not allowed to open a session popup` in the relay notice's
/// place, and nothing opens.
#[tokio::test]
async fn a_widgets_intent_without_a_grant_shows_the_notice_and_opens_nothing() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    let addr = spawn_routes().await;
    let supervisor = PluginHostSupervisor::spawn_if_enabled(host_config()).expect("spawned");
    let width = 120;
    let mut viewer = session(TEMPLATE, width);
    viewer.set_status_widgets(StatusWidgetHost::with_feed(StatusWidgetFeed::connect(
        addr, None,
    )));
    viewer.set_viewed_session(Some("01JDX7Q3ABCDEF".to_string()));
    until(&mut viewer, width, "the viewer's own content", |rows| {
        rows.last().unwrap().contains("CI 01JDX7Q3ABCDEF post-record")
    })
    .await;

    post_event(addr, "intent-action").await;
    until(&mut viewer, width, "the widget's intent action", |rows| {
        rows.last().unwrap().contains("cost 01JDX7Q3ABCDEF")
    })
    .await;
    let widget_x = (1 + HALTS.width() + DOT.width()) as u16;
    viewer.handle_mouse_click(widget_x, HEIGHT - 1, &mut NoSwitch).unwrap();
    let rows = until(&mut viewer, width, "the refusal's notice", |rows| {
        rows.last().unwrap().contains("ci-status: not allowed to open a session popup")
    })
    .await;
    assert!(viewer.status_popup().is_none(), "nothing opened: {rows:?}");
    supervisor.shutdown().await;
}
