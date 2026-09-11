// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]

//! Plugin-Framework **X9a** verification (closes the X8 crossterm-PTY residual):
//! the REAL `ah-tui` `run_dashboard` crossterm loop composites the live plugin
//! panel + status-bar slot when driven under a pseudo-terminal against a LIVE host
//! feed — not the isolated `PluginSurfaceFeed` unit the X8b test covers.
//!
//! ## What this drives
//!
//! 1. an `ah-rest-server` (the frozen `plugin_frames::routes()`) + the X8a
//!    [`PluginHostSupervisor`], which spawns the REAL `tsx serve.ts` host loading
//!    the X5 `repo-stats` worked example over real `worker_threads` and streams
//!    `panel/tui/frame` (ANSI) + `slot/frame` up its stdout — the SAME production
//!    glue a deployed server runs;
//! 2. the REAL `run_dashboard` event loop — via the `mock-tui-dashboard` binary,
//!    which builds the production [`ah_tui::view::TuiDependencies`] and calls
//!    `run_dashboard` — spawned inside a real PTY by the `tui-testing` harness,
//!    with `experimental.plugins` on and `AH_PLUGIN_TUI_FRAMES_ADDR` pointed at
//!    the server above;
//! 3. the loop's own `resolve_plugin_feed` + tick-driven `apply_pending` pumps the
//!    live `/api/v1/plugin/tui-frames` SSE into the Analytics screen, which
//!    composites each ANSI frame through the frozen X7c VT compositor and renders
//!    it to the real crossterm backend on the PTY.
//!
//! The test then asserts, against the vt100-parsed **composited cells of the live
//! loop's terminal output**, that the plugin panel tab strip, the VT-parsed panel
//! title (BOLD, from the live ANSI SGR 1), the provider-derived body, and the
//! status-bar slot are all present — every byte having arrived over the live feed.
//!
//! ## Level achieved (honest)
//!
//! This runs the REAL `run_dashboard` loop end-to-end under a PTY with a LIVE
//! supervised host feed, and asserts the plugin panel/slot render as real
//! composited cells. The Analytics screen is opened via a gated startup seam
//! (`AH_TUI_OPEN_ANALYTICS_ON_START`) rather than by a `Ctrl+G` keystroke, to keep
//! this test off the dashboard's startup timing. Keystrokes themselves do arrive
//! through the basic test PTY — `dashboard_integration_tests::
//! e2e_tui_analytics_screen_from_dashboard` opens this same screen with a real
//! `Ctrl+G` — but the first key event can wait tens of seconds behind
//! `start_background_loading` before the `select_biased!` loop drains `rx_ev`, and
//! that latency is not what this test is about. Everything after the seam — the
//! loop, the tick pump, the VT compositing, and the render to the real terminal —
//! is the unmodified production path.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_rest_server::plugin_frames::routes;
use ah_rest_server::plugin_host_supervisor::{PluginHostConfig, PluginHostSupervisor};
use axum::Router;
use tokio::net::TcpListener;

const WIDTH: u16 = 120;
const HEIGHT: u16 = 40;
const RENDER_TIMEOUT: Duration = Duration::from_secs(45);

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

/// Path to the `mock-tui-dashboard` binary in the workspace target dir.
fn mock_dashboard_binary() -> PathBuf {
    let target_dir = std::env::var("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| repo_root().join("target"));
    target_dir.join("debug/mock-tui-dashboard")
}

/// Require a FRESH `mock-tui-dashboard` binary (which runs the REAL
/// `run_dashboard`). It is pre-built OUTSIDE the per-test timeout by the
/// `build-mock-tui-dashboard` nextest setup script (scoped to this binary in
/// `.config/nextest.toml`) — the same pattern as `build-loop-driver` — because
/// `cargo nextest run -p ah-tui` does not otherwise build it (it is a separate
/// workspace member that depends on `ah-tui`, not vice-versa). As a fallback for
/// runners that bypass the setup script, build it on demand (a no-op when fresh).
fn ensure_mock_dashboard() -> PathBuf {
    let path = mock_dashboard_binary();
    if !path.exists() {
        let status = std::process::Command::new(env!("CARGO"))
            .args(["build", "-p", "mock-tui-dashboard"])
            .current_dir(repo_root())
            .status()
            .expect("failed to invoke cargo build for mock-tui-dashboard");
        assert!(status.success(), "cargo build -p mock-tui-dashboard failed");
    }
    assert!(
        path.exists(),
        "mock-tui-dashboard binary missing at {} — build it with \
         `cargo build -p mock-tui-dashboard` (normally done by the \
         build-mock-tui-dashboard nextest setup script)",
        path.display()
    );
    path
}

async fn wait_for_pid(sup: &PluginHostSupervisor, timeout: Duration) -> u32 {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(pid) = sup.child_pid() {
            return pid;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("supervisor never reported a child pid");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Wait until independent regions contain the same text. The panel id and slot
/// badge intentionally share the `repo-stats:` prefix; waiting only for the first
/// panel render can race the separately streamed slot frame.
async fn wait_for_text_occurrences(
    runner: &mut tui_testing::TuiTestRunner,
    needle: &str,
    minimum: usize,
    timeout: Duration,
) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        runner.read_and_parse().await.ok();
        let found = runner.find_all_text(needle).len();
        if found >= minimum {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "Timed out after {timeout:?} waiting for {minimum} occurrences of {needle:?}; \
                 found {found}. Current screen contents:\n{}",
                runner.screen_text()
            ));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// X9a — flag ON: the REAL `run_dashboard` loop, driven under a PTY against a LIVE
/// supervised host, composites the plugin panel + status-bar slot into real cells.
#[tokio::test]
async fn test_real_dashboard_loop_composites_live_plugin_panel_under_pty() {
    let bin = ensure_mock_dashboard();

    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    set_host_env();

    // The server the dashboard talks to (serves the flag-gated tui-frames route).
    let addr = spawn_routes().await;

    // The X8a supervisor spawns + supervises the REAL host subprocess streaming the
    // live TUI panel + slot frames. This is the deployed-server entry.
    let sup = PluginHostSupervisor::spawn_if_enabled(host_config())
        .expect("host is spawned when experimental.plugins is on");
    wait_for_pid(&sup, Duration::from_secs(20)).await;

    // Spawn the REAL run_dashboard loop (mock-tui-dashboard binary) inside a PTY,
    // pointed at the live server. The gated startup seam opens the Analytics screen
    // (keystroke delivery is unavailable through the basic PTY — see module docs).
    let mut runner = tui_testing::TestedTerminalProgram::new(bin.to_string_lossy().as_ref())
        .width(WIDTH)
        .height(HEIGHT)
        .env("AH_TUI_MINIMAL_TERMINAL", "1")
        // The host running nextest may intentionally export TERM=dumb and
        // NO_COLOR. This cell asserts the SGR-derived bold attribute, so give
        // its isolated PTY an explicit styled-terminal capability contract.
        .env("TERM", "xterm-256color")
        .env_remove("NO_COLOR")
        .env("AH_EXPERIMENTAL_PLUGINS", "1")
        .env("AH_PLUGIN_TUI_FRAMES_ADDR", addr.to_string())
        .env("AH_TUI_OPEN_ANALYTICS_ON_START", "1")
        .env("RUST_LOG", "ah_tui=warn")
        .spawn()
        .await
        .expect("spawn mock-tui-dashboard under PTY");

    // The Analytics screen is up (opened at startup by the real loop).
    runner
        .wait_for_text("Analytics", RENDER_TIMEOUT)
        .await
        .expect("Analytics screen should render in the live loop");

    // The container-owned plugin tab strip names the live contribution — this only
    // appears once a real `panel/tui/frame` arrived over the SSE and the loop's tick
    // pump attached the surface + composited it.
    runner
        .wait_for_text("repo-stats:repo-overview", RENDER_TIMEOUT)
        .await
        .expect("plugin panel tab strip (from the live feed) should render");

    // The focused panel's LIVE ANSI frame, VT-parsed into real cells by the loop.
    runner
        .wait_for_text("Repository Stats", RENDER_TIMEOUT)
        .await
        .expect("VT-composited live panel title should render in the loop");

    wait_for_text_occurrences(&mut runner, "repo-stats:", 2, RENDER_TIMEOUT)
        .await
        .expect("panel tab and independently streamed status slot should both render");

    // Refresh the parser and inspect the composited screen.
    runner.read_and_parse().await.ok();
    let screen = runner.screen_text();

    // Analytics chrome + standard sections remain (the screen is not replaced).
    assert!(
        screen.contains("Analytics"),
        "analytics chrome still present:\n{screen}"
    );

    // Provider-derived body rows composited from the live worker-thread output.
    assert!(
        screen.contains("providers:") || screen.contains("merged PRs:"),
        "provider-derived panel body should composite into cells:\n{screen}"
    );

    // The status-bar slot auto-placed from the streamed `slot/frame`: the badge
    // `repo-stats: N PRs` starts with `repo-stats:` just like the tab, so BOTH the
    // panel tab strip AND the status-bar slot rendering yields >= 2 occurrences.
    let repo_stats_hits = runner.find_all_text("repo-stats:").len();
    assert!(
        repo_stats_hits >= 2,
        "expected the panel tab strip AND the status-bar slot to render (>=2 `repo-stats:` occurrences), got {repo_stats_hits}:\n{screen}"
    );

    // The composited title carries the BOLD attribute (from the live ANSI SGR 1),
    // proving the cells came through the VT compositor — not a plain string blit.
    let (col, row) = runner.find_text("Repository Stats").expect("composited title present");
    let title_cell = runner.screen().cell(row, col);
    let bold = title_cell.map(|c| c.bold()).unwrap_or(false);
    assert!(
        bold,
        "composited panel title must be bold (from the live ANSI SGR 1 frame) at \
         ({col},{row}); cell={title_cell:?}; formatted screen={:?}",
        runner.screen_contents()
    );

    // Clean exit.
    runner.send_control('c').await.ok();
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(300)).await;
    sup.shutdown().await;
}

/// X9a — flag OFF: the same real loop under a PTY attaches NO plugin surface and
/// renders no plugin panel/slot content (the tui-frames route would 404 and the
/// feed is never even constructed). The default dashboard renders normally.
#[tokio::test]
async fn test_real_dashboard_loop_no_plugin_surface_when_flag_off() {
    let bin = ensure_mock_dashboard();

    std::env::remove_var("AH_EXPERIMENTAL_PLUGINS");

    // Spawn the real loop with the flag OFF. The startup seam is a no-op because
    // `resolve_plugin_feed` returns None (no feed), so Analytics is not opened and
    // no plugin surface is ever attached — the default dashboard renders.
    let mut runner = tui_testing::TestedTerminalProgram::new(bin.to_string_lossy().as_ref())
        .width(WIDTH)
        .height(HEIGHT)
        .env("AH_TUI_MINIMAL_TERMINAL", "1")
        .env("TERM", "xterm-256color")
        .env_remove("NO_COLOR")
        .env_remove("AH_EXPERIMENTAL_PLUGINS")
        .env("AH_TUI_OPEN_ANALYTICS_ON_START", "1")
        .env("RUST_LOG", "ah_tui=warn")
        .spawn()
        .await
        .expect("spawn mock-tui-dashboard under PTY (flag off)");

    // The default dashboard renders (the "New Task" draft card).
    runner
        .wait_for_text("New Task", RENDER_TIMEOUT)
        .await
        .expect("default dashboard should render with the flag off");

    runner.read_and_parse().await.ok();
    let screen = runner.screen_text();

    assert!(
        !screen.contains("repo-stats:repo-overview"),
        "no plugin panel tab strip with the flag off:\n{screen}"
    );
    assert!(
        !screen.contains("Repository Stats"),
        "no composited plugin panel with the flag off:\n{screen}"
    );

    runner.send_control('c').await.ok();
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(300)).await;
}
