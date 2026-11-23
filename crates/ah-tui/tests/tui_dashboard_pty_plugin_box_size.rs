// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]

//! PMON-M2, framework change (3): a TUI plugin renders for its real box
//! (PF-AREQ3, `specs/Plugin-Framework.md` § Box size), end to end.
//!
//! The pattern of `tui_dashboard_pty_plugin_panel.rs`: an `ah-rest-server`
//! (the production `plugin_frames::routes()`) and the [`PluginHostSupervisor`]
//! running the real `tsx serve.ts` host, here over the `box-probe` fixture
//! plugin (`js-libs/plugin-host/tests/fixtures/plugins-box-size`), and the real
//! `run_dashboard` loop (the `mock-tui-dashboard` binary) under a PTY with the
//! Analytics screen open. The probe's TUI frame names the box it renders for:
//! `box 40x3 minSize` (its `minSize`) until it is told a box, then
//! `box WxH told`, followed by its host generation's token and its frame count
//! since `activate`.
//!
//! The test checks, on the composited cells of the live loop's terminal:
//!
//! 1. before the dashboard runs, the probe's frame is its `minSize` (the
//!    vacuity guard: a probe that printed a constant could not pass);
//! 2. at 120 x 40 it shows `box 118x6 told`: the Analytics band's content
//!    rect (inside the screen's border, the band's 7 rows less the tab strip),
//!    never the terminal's size, and the server's kept box says the same;
//! 3. after the PTY is resized to 80 x 30 it shows `box 78x6 told`;
//! 4. after the host is reloaded, the new generation's second frame (the one
//!    right after its `activate` frame) is already `box 78x6 told`: the box the
//!    server replayed after the new host's `hello`, since the dashboard, whose
//!    box did not change, sends nothing.
//!
//! The run writes the screens it saw to a log file under the system temp
//! directory, named in every failure.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_rest_server::plugin_frames::{DEFAULT_TENANT, plugin_frame_hub, routes};
use ah_rest_server::plugin_host_supervisor::{PluginHostConfig, PluginHostSupervisor};
use axum::Router;
use tokio::net::TcpListener;

const WIDTH: u16 = 120;
const HEIGHT: u16 = 40;
const RENDER_TIMEOUT: Duration = Duration::from_secs(45);
const PROBE: &str = "box-probe:box";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root is two levels above the crate manifest")
        .to_path_buf()
}

fn plugins_dir() -> PathBuf {
    repo_root().join("js-libs/plugin-host/tests/fixtures/plugins-box-size")
}

fn host_config() -> PluginHostConfig {
    let root = repo_root();
    PluginHostConfig {
        plugins_dir: plugins_dir(),
        tsx_bin: root.join("node_modules/.bin/tsx"),
        serve_entry: root.join("js-libs/plugin-host/src/serve.ts"),
        commercial: false,
        backoff_base: Duration::from_millis(50),
        backoff_max: Duration::from_secs(2),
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

/// The `mock-tui-dashboard` binary (the real `run_dashboard`), pre-built by
/// the `build-mock-tui-dashboard` nextest setup script, as in
/// `tui_dashboard_pty_plugin_panel.rs`; built on demand when a runner skips it.
fn ensure_mock_dashboard() -> PathBuf {
    let target_dir = std::env::var("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| repo_root().join("target"));
    let path = target_dir.join("debug/mock-tui-dashboard");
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
        "mock-tui-dashboard binary missing at {}",
        path.display()
    );
    path
}

/// The run's log: every screen the test looked at, appended as it goes.
struct RunLog(PathBuf);

impl RunLog {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-tui-pty-plugin-box-size-{}.log",
            std::process::id()
        ));
        std::fs::write(&path, "").expect("create the log");
        Self(path)
    }

    fn note(&self, what: &str, text: &str) {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(&self.0) {
            let _ = writeln!(f, "=== {what}\n{text}");
        }
    }

    fn named(&self) -> String {
        let size = std::fs::metadata(&self.0).map(|m| m.len()).unwrap_or(0);
        format!("log: {} ({size} bytes)", self.0.display())
    }
}

/// The probe's latest TUI frame as the hub keeps it for a late viewer.
fn latest_probe_frame() -> Option<String> {
    let (latest, _rx) = plugin_frame_hub().subscribe_tui_with_snapshot(DEFAULT_TENANT);
    latest.iter().find_map(|event| {
        let payload: serde_json::Value = serde_json::from_str(&event.data).ok()?;
        (payload["contributionId"] == PROBE)
            .then(|| payload["ansi"].as_str().map(str::to_string))?
    })
}

/// The probe's frame text on the screen (`box WxH … frame N`), if it is drawn.
/// (The tab strip's `box-probe:box` is not it: a frame text has a digit after
/// `box `.)
fn probe_text(screen: &str) -> Option<String> {
    screen.lines().find_map(|line| {
        let start = line
            .match_indices("box ")
            .map(|(i, _)| i)
            .find(|&i| line[i + 4..].starts_with(|c: char| c.is_ascii_digit()))?;
        let text = &line[start..];
        let at = text.find(" frame ")? + 7;
        let digits = text[at..].chars().take_while(char::is_ascii_digit).count();
        (digits > 0).then(|| text[..at + digits].to_string())
    })
}

/// The generation token in a probe text (`… gen <token> frame N`).
fn generation(text: &str) -> Option<&str> {
    let at = text.find(" gen ")? + 5;
    text[at..].split(' ').next()
}

/// Read the PTY until the probe's text satisfies `pred`, returning it.
async fn wait_for_probe(
    runner: &mut tui_testing::TuiTestRunner,
    log: &RunLog,
    what: &str,
    pred: impl Fn(&str) -> bool,
) -> String {
    let deadline = tokio::time::Instant::now() + RENDER_TIMEOUT;
    loop {
        runner.read_and_parse().await.ok();
        let screen = runner.screen_text();
        if let Some(text) = probe_text(&screen).filter(|t| pred(t)) {
            log.note(what, &screen);
            return text;
        }
        if tokio::time::Instant::now() >= deadline {
            log.note(&format!("timed out: {what}"), &screen);
            panic!(
                "timed out after {RENDER_TIMEOUT:?} waiting for {what}; the probe shows {:?}; {}",
                probe_text(&screen),
                log.named()
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// PF-AREQ3: the real dashboard loop tells the plugin the content rect of its
/// box after the first frame and after a terminal resize, and a reloaded host
/// is told the box again by the server, before the dashboard says anything.
#[tokio::test]
async fn test_tui_plugin_receives_its_real_box_and_re_renders_on_resize() {
    let bin = ensure_mock_dashboard();
    let log = RunLog::new();
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");

    let addr = spawn_routes().await;
    let sup = PluginHostSupervisor::spawn_if_enabled(host_config())
        .expect("host is spawned when experimental.plugins is on");

    // 1. Vacuity guard: told nothing yet, the probe renders for its minSize.
    let deadline = tokio::time::Instant::now() + RENDER_TIMEOUT;
    let before = loop {
        if let Some(frame) = latest_probe_frame() {
            break frame;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the probe's first frame never reached the hub; {}",
            log.named()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    log.note("the probe's frame before any box", &before);
    assert!(
        before.starts_with("box 40x3 minSize gen "),
        "before any box the probe renders for its minSize: {before:?}; {}",
        log.named()
    );
    assert!(
        plugin_frame_hub().last_boxes().is_empty(),
        "no box was reported yet"
    );

    let mut runner = tui_testing::TestedTerminalProgram::new(bin.to_string_lossy().as_ref())
        .width(WIDTH)
        .height(HEIGHT)
        .env("AH_TUI_MINIMAL_TERMINAL", "1")
        .env("TERM", "xterm-256color")
        .env_remove("NO_COLOR")
        .env("AH_EXPERIMENTAL_PLUGINS", "1")
        .env("AH_PLUGIN_TUI_FRAMES_ADDR", addr.to_string())
        .env("AH_TUI_OPEN_ANALYTICS_ON_START", "1")
        .env("RUST_LOG", "ah_tui=warn")
        .spawn()
        .await
        .expect("spawn mock-tui-dashboard under PTY");

    // 2. At 120 x 40: the band's content rect, 118 x 6.
    let wide = wait_for_probe(&mut runner, &log, "box 118x6 at 120 x 40", |t| {
        t.starts_with("box 118x6 told ")
    })
    .await;
    let screen = runner.screen_text();
    assert!(
        !screen.contains("box 120x"),
        "the terminal's width is never reported: {wide:?}; {}",
        log.named()
    );
    let kept: Vec<_> = plugin_frame_hub()
        .last_boxes()
        .into_iter()
        .map(|r| (r.contribution_id, r.box_w, r.box_h))
        .collect();
    assert_eq!(
        kept,
        vec![(PROBE.to_string(), 118, 6)],
        "the box the dashboard sent; {}",
        log.named()
    );
    let first_generation = generation(&wide).expect("a generation token").to_string();

    // 3. The terminal is resized to 80 x 30: 78 x 6.
    runner.resize(80, 30).expect("resize the PTY");
    let narrow = wait_for_probe(&mut runner, &log, "box 78x6 at 80 x 30", |t| {
        t.starts_with("box 78x6 told ")
    })
    .await;
    assert_eq!(
        generation(&narrow),
        Some(first_generation.as_str()),
        "same host"
    );

    // 4. A new host generation: its frame after `activate` is already for the
    // replayed box.
    sup.reload().await;
    let replayed = wait_for_probe(&mut runner, &log, "the new generation's frame", |t| {
        generation(t).is_some_and(|g| g != first_generation) && t.contains(" told ")
    })
    .await;
    let new_generation = generation(&replayed).expect("a generation token").to_string();
    assert_eq!(
        replayed,
        format!("box 78x6 told gen {new_generation} frame 2"),
        "the replayed box, delivered once, right after activate; {}",
        log.named()
    );

    runner.send_control('c').await.ok();
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(300)).await;
    sup.shutdown().await;
}
