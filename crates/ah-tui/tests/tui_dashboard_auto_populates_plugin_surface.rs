// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Plugin-Framework **X8b** verification: the `ah-tui` dashboard's Analytics
//! screen auto-populates its plugin surface from a LIVE host feed — NOT a
//! test-set frame.
//!
//! This drives the REAL production glue end-to-end:
//!
//!   1. the X8a [`PluginHostSupervisor`] spawns + supervises the REAL
//!      `tsx js-libs/plugin-host/src/serve.ts` host, which loads the X5
//!      `repo-stats` worked example over real `worker_threads` and now also
//!      streams `panel/tui/frame` (ANSI) + `slot/frame` up its stdout;
//!   2. the supervisor pushes those into the shared `PluginFrameHub`, and the
//!      new `GET /api/v1/plugin/tui-frames` SSE route serves them;
//!   3. the dashboard's [`PluginSurfaceFeed`] — the same unit the real
//!      `dashboard_loop` uses behind `experimental.plugins` — subscribes to that
//!      stream, lazily attaches the [`AnalyticsPluginSurface`] to the
//!      [`AnalyticsViewModel`], and stores each streamed ANSI frame + placed slot.
//!
//! The Analytics screen then composites the frame through the frozen X7c VT
//! compositor. The test asserts the composited repo-stats cells (bold title from
//! the ANSI SGR, provider-derived body) and the auto-placed status-bar slot — all
//! of which arrived over the live feed. The test body NEVER calls `set_frame` /
//! `attach_plugin_surface`. With the flag off the surface stays `None` and the
//! standard sections render unchanged.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_analytics::{AnalyticsStore, SnapshotFootprintInput};
use ah_rest_server::plugin_frames::routes;
use ah_rest_server::plugin_host_supervisor::{PluginHostConfig, PluginHostSupervisor};
use ah_tui::theme::Theme;
use ah_tui::view::analytics_view::render_analytics_screen;
use ah_tui::view::plugin_feed::PluginSurfaceFeed;
use ah_tui::view_model::analytics_model::AnalyticsViewModel;
use axum::Router;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use tokio::net::TcpListener;

const WIDTH: u16 = 80;
const HEIGHT: u16 = 40;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root is two levels above the crate manifest")
        .to_path_buf()
}

fn host_config() -> PluginHostConfig {
    let root = repo_root();
    PluginHostConfig {
        plugins_dir: root.join("js-libs/plugin-host/tests/fixtures/plugins-live-x5"),
        tsx_bin: root.join("node_modules/.bin/tsx"),
        serve_entry: root.join("js-libs/plugin-host/src/serve.ts"),
        commercial: false,
        backoff_base: Duration::from_millis(50),
        backoff_max: Duration::from_secs(2),
    }
}

fn set_host_env() {
    let root = repo_root();
    std::env::set_var(
        "AH_PLUGIN_HOST_PLUGINS_DIR",
        root.join("js-libs/plugin-host/tests/fixtures/plugins-live-x5"),
    );
    std::env::set_var("AH_PLUGIN_HOST_TSX_BIN", root.join("node_modules/.bin/tsx"));
    std::env::set_var(
        "AH_PLUGIN_HOST_SERVE_ENTRY",
        root.join("js-libs/plugin-host/src/serve.ts"),
    );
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

fn base_view_model() -> AnalyticsViewModel {
    AnalyticsViewModel::from_rollup(
        &AnalyticsStore::new(),
        None,
        None,
        SnapshotFootprintInput::default(),
    )
}

fn render(vm: &mut AnalyticsViewModel) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    let area = Rect::new(0, 0, WIDTH, HEIGHT);
    terminal
        .draw(|f| render_analytics_screen(f, vm, area, &Theme::default()))
        .expect("render");
    terminal.backend().buffer().clone()
}

fn row_text(buf: &Buffer, y: u16) -> String {
    (0..WIDTH)
        .map(|x| buf[(x, y)].symbol().to_string())
        .collect::<String>()
        .trim_end()
        .to_string()
}

fn find_cell(buf: &Buffer, needle: &str) -> Option<(u16, u16)> {
    for y in 0..HEIGHT {
        let line = row_text(buf, y);
        if let Some(byte_idx) = line.find(needle) {
            let col = line[..byte_idx].chars().count() as u16;
            return Some((col, y));
        }
    }
    None
}

fn contains(buf: &Buffer, needle: &str) -> bool {
    (0..HEIGHT).any(|y| row_text(buf, y).contains(needle))
}

fn buffer_dump(buf: &Buffer) -> String {
    (0..HEIGHT).map(|y| row_text(buf, y)).collect::<Vec<_>>().join("\n")
}

/// X8b — flag ON: the dashboard's Analytics screen auto-populates its plugin
/// surface from the LIVE supervised host feed, and composites real repo-stats
/// ANSI cells. The test never sets a frame; every populated byte arrived over the
/// `/api/v1/plugin/tui-frames` SSE stream.
#[tokio::test]
async fn test_tui_dashboard_auto_populates_plugin_surface() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    set_host_env();

    // The server the dashboard talks to (serves the flag-gated tui-frames route).
    let addr = spawn_routes().await;

    // The dashboard's live feed — the SAME unit the real dashboard_loop uses.
    let feed = PluginSurfaceFeed::connect(addr, None);

    // The X8a supervisor spawns + supervises the REAL host subprocess that streams
    // the live TUI panel + slot frames. This is the deployed-server entry; the test
    // pushes NOTHING into the hub.
    let sup = PluginHostSupervisor::spawn_if_enabled(host_config())
        .expect("host is spawned when experimental.plugins is on");

    // A fresh Analytics ViewModel — no plugin surface attached by the test.
    let mut vm = base_view_model();
    assert!(
        vm.plugin_surface().is_none(),
        "surface must start None (nothing the test set)"
    );

    // Pump the live feed until the surface auto-populates with a real ANSI frame.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    loop {
        feed.apply_pending(&mut vm);
        let ready = vm
            .plugin_surface()
            .map(|s| {
                // A frame is present once the focused panel has stored ANSI.
                s.panels.container().focused_id().is_some() && s.status_slot.is_some()
            })
            .unwrap_or(false);
        if ready {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!(
                "plugin surface never auto-populated from the live feed (surface_present={})",
                vm.plugin_surface().is_some()
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // The surface auto-attached from the live feed.
    assert!(
        vm.plugins_enabled(),
        "plugin surface auto-attached from the live feed"
    );
    let surface = vm.plugin_surface().expect("surface present");
    // The status-bar slot auto-placed from the streamed `slot/frame`.
    let slot = surface
        .status_slot
        .as_ref()
        .expect("status-bar slot auto-placed from live feed");
    assert!(
        slot.tui.as_deref().unwrap_or_default().starts_with("repo-stats:"),
        "slot content is the repo-stats badge; got {:?}",
        slot.tui
    );

    // Render the Analytics screen and assert the LIVE frame composited into cells.
    let on = render(&mut vm);

    // Analytics chrome + standard sections are still present (screen not replaced).
    assert!(contains(&on, "Analytics"), "analytics title still drawn");
    assert!(
        contains(&on, "Tokens"),
        "standard metric sections still drawn"
    );

    // The container-owned tab strip names the streamed contribution.
    assert!(
        contains(&on, "repo-stats:repo-overview"),
        "plugin panel tab strip names the live contribution; got:\n{}",
        buffer_dump(&on)
    );

    // The focused panel's LIVE ANSI frame VT-parsed into real cells (repo-stats),
    // with provider-derived content composed over the real worker threads.
    assert!(
        contains(&on, "Repository Stats"),
        "VT-parsed live panel title composited into cells; got:\n{}",
        buffer_dump(&on)
    );
    assert!(
        contains(&on, "providers:"),
        "VT-parsed provider-derived panel row composited into cells; got:\n{}",
        buffer_dump(&on)
    );
    assert!(
        contains(&on, "merged PRs:"),
        "VT-parsed counts row composited into cells; got:\n{}",
        buffer_dump(&on)
    );

    // The title carries the frame's BOLD attribute (SGR 1) — proving the cells came
    // through the VT compositor, not a plain string blit.
    let (tx, ty) = find_cell(&on, "Repository Stats").expect("title composited");
    assert!(
        on[(tx, ty)].modifier.contains(Modifier::BOLD),
        "composited panel title is bold (from the live ANSI SGR 1 frame)"
    );

    // The auto-placed slot renders in its host-managed status-bar location.
    assert!(
        contains(&on, "repo-stats:"),
        "auto-placed slot rendered in its host status-bar location"
    );

    sup.shutdown().await;
}

/// X8b — flag OFF: the tui-frames route 404s, the feed receives nothing, the
/// surface stays `None`, and the Analytics screen renders exactly as today (the
/// standard sections; none of the plugin panel / slot content).
#[tokio::test]
async fn test_flag_off_leaves_surface_none_and_screen_unchanged() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "0");
    set_host_env();

    // A server whose plugin routes 404 (flag off) — the feed will get no frames.
    let addr = spawn_routes().await;
    let feed = PluginSurfaceFeed::connect(addr, None);

    let mut vm = base_view_model();
    assert!(!vm.plugins_enabled(), "no surface on the default product");

    // Spin the feed for a while: with the route 404ing, nothing ever populates.
    let deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
    while tokio::time::Instant::now() < deadline {
        feed.apply_pending(&mut vm);
        assert!(
            vm.plugin_surface().is_none(),
            "surface must stay None when the flag is off"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // The Analytics screen renders exactly as today.
    let off = render(&mut vm);
    assert!(
        contains(&off, "Analytics"),
        "analytics title drawn flag-off"
    );
    assert!(contains(&off, "Tokens"), "metric sections drawn flag-off");
    assert!(
        !contains(&off, "repo-stats:repo-overview"),
        "no plugin tab strip when the flag is off"
    );
    assert!(
        !contains(&off, "Repository Stats"),
        "no composited plugin panel when the flag is off"
    );
}
