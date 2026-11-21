// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]

//! PMON-M2 "promotion-monitor panel renders in the TUI": the real promotion
//! monitor's ANSI frames in the real dashboard's Analytics band, end to end.
//!
//! The pattern of `tui_dashboard_pty_plugin_panel.rs` and
//! `tui_dashboard_pty_plugin_box_size.rs`: an `ah-rest-server` (the production
//! `plugin_frames::routes()`) and the [`PluginHostSupervisor`] running the real
//! `tsx serve.ts` host over the reference plugins directory
//! (`js-libs/plugin-host/plugins`), and the real `run_dashboard` loop (the
//! `mock-tui-dashboard` binary) under a PTY with the Analytics screen open.
//!
//! The host reads an enablement file (`AH_PLUGIN_HOST_ENABLEMENT_FILE`, as the
//! server writes it) that enables only the monitor for the default tenant and
//! carries its options: the 99 repositories of the 2026-11-04 capture and a
//! 10 min refresh interval. `AH_PLUGIN_HTTP_FIXTURES` points the monitor at
//! the recording that replays the captured GitHub responses at the capture's
//! clock (`js-libs/plugin-host/tests/fixtures/promotion-monitor/live/`), so no
//! network is used.
//!
//! The expected rows come from the capture's `index.json` `expected` (the
//! phases promotion-status computed), ordered as promotion-status orders them,
//! not from the plugin. The test checks, on the composited cells:
//!
//! 1. at 120 x 40 (a 118 x 6 box) the wide layout: the title with the last
//!    refresh (`refreshed 2026-11-04 13:07 UTC`) and the next read, the counts
//!    per phase, the three most urgent repositories one per line with their
//!    phase, and `+96 more`;
//! 2. after a resize to 50 x 40 (a 48 x 6 box) the counts per phase: no
//!    repository line, the counts adding up to 99, the refresh time still
//!    shown.
//!
//! The run writes the screens it saw to a log file under the system temp
//! directory, named in every failure.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_rest_server::plugin_frames::{DEFAULT_TENANT, routes};
use ah_rest_server::plugin_host_supervisor::{PluginHostConfig, PluginHostSupervisor};
use axum::Router;
use tokio::net::TcpListener;

const WIDTH: u16 = 120;
const HEIGHT: u16 = 40;
const NARROW: u16 = 50;
const RENDER_TIMEOUT: Duration = Duration::from_secs(60);

/// promotion-status's urgency order (dotfiles `bin/promotion-status`), the
/// phases and then the two non-phases.
const ORDER: [&str; 12] = [
    "anomaly-several-open",
    "pr-red",
    "pr-closed-unmerged",
    "step5-owed",
    "stale-stabilising",
    "pr-pending",
    "stabilising",
    "pr-green",
    "to-promote",
    "in-sync",
    "no-agents-branch",
    "unknown",
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root is two levels above the crate manifest")
        .to_path_buf()
}

fn fixtures_dir() -> PathBuf {
    repo_root().join("js-libs/plugin-host/tests/fixtures/promotion-monitor")
}

fn host_config() -> PluginHostConfig {
    let root = repo_root();
    PluginHostConfig {
        plugins_dir: root.join("js-libs/plugin-host/plugins"),
        tsx_bin: root.join("node_modules/.bin/tsx"),
        serve_entry: root.join("js-libs/plugin-host/src/serve.ts"),
        commercial: false,
        backoff_base: Duration::from_millis(50),
        backoff_max: Duration::from_secs(2),
    }
}

/// The capture's repositories (in batch order) and, in promotion-status's
/// order, each repository with the phase promotion-status computed for it.
fn captured() -> (Vec<String>, Vec<(String, String)>) {
    let index: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(fixtures_dir().join("captured-2026-11-04/index.json"))
            .expect("read the capture's index"),
    )
    .expect("parse the capture's index");
    let repos: Vec<String> = index["batches"]
        .as_array()
        .expect("batches")
        .iter()
        .flat_map(|b| b["repos"].as_array().expect("repos").iter())
        .map(|r| r.as_str().expect("a repository name").to_string())
        .collect();
    let mut ranked: Vec<(String, String)> = repos
        .iter()
        .map(|r| {
            let phase = index["expected"][r]["phase"]
                .as_str()
                .unwrap_or_else(|| panic!("an expected phase for {r}"))
                .to_string();
            (r.clone(), phase)
        })
        .collect();
    let rank = |p: &str| ORDER.iter().position(|o| *o == p).expect("a known phase");
    // promotion-status sorts by (phase rank, repository name), the name by
    // code point (Python's string order), which byte order is for ASCII names.
    ranked.sort_by(|a, b| rank(&a.1).cmp(&rank(&b.1)).then_with(|| a.0.cmp(&b.0)));
    (repos, ranked)
}

/// Point the host at an enablement file enabling only the monitor for the
/// default tenant, with its options, and at the recorded GitHub responses.
fn set_host_env(dir: &Path, repos: &[String]) {
    let enablement = dir.join("enablement.json");
    let body = serde_json::json!({
        "tenants": { DEFAULT_TENANT: ["promotion-monitor"] },
        "options": { DEFAULT_TENANT: { "promotion-monitor": {
            "repos": repos,
            "refresh-interval": "10m",
        } } },
    });
    std::fs::write(&enablement, body.to_string()).expect("write the enablement file");
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    std::env::set_var("AH_PLUGIN_HOST_ENABLEMENT_FILE", &enablement);
    std::env::set_var("AH_PLUGIN_HTTP_FIXTURES", fixtures_dir().join("live"));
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
/// the `build-mock-tui-dashboard` nextest setup script; built on demand when a
/// runner skips it.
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
            "ah-tui-pty-promotion-monitor-{}.log",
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

/// The lines of the panel's box: the screen's lines from the panel's title
/// line (`Promotions  …`), at most the box's 6 rows, each with the screen's
/// border and padding trimmed.
fn panel_lines(screen: &str) -> Option<Vec<String>> {
    let lines: Vec<&str> = screen.lines().collect();
    let start = lines.iter().position(|l| l.contains("Promotions  "))?;
    Some(
        lines[start..]
            .iter()
            .take(6)
            .map(|l| {
                l.trim_matches(|c: char| c == '│' || c == '║' || c.is_whitespace()).to_string()
            })
            .collect(),
    )
}

/// Read the PTY until the panel's lines satisfy `pred`, returning them.
async fn wait_for_panel(
    runner: &mut tui_testing::TuiTestRunner,
    log: &RunLog,
    what: &str,
    pred: impl Fn(&[String]) -> bool,
) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + RENDER_TIMEOUT;
    loop {
        runner.read_and_parse().await.ok();
        let screen = runner.screen_text();
        if let Some(lines) = panel_lines(&screen).filter(|l| pred(l)) {
            log.note(what, &screen);
            return lines;
        }
        if tokio::time::Instant::now() >= deadline {
            log.note(&format!("timed out: {what}"), &screen);
            panic!(
                "timed out after {RENDER_TIMEOUT:?} waiting for {what}; the panel shows {:?}; {}",
                panel_lines(&screen),
                log.named()
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The sum of the counts on the counts lines (`anomaly 1  red 14  …`).
fn counted(lines: &[String]) -> u32 {
    lines
        .iter()
        .flat_map(|l| l.split_whitespace())
        .filter_map(|w| w.parse::<u32>().ok())
        .sum()
}

/// The TUI Analytics band shows the monitor's rows from its live ANSI frames:
/// the wide layout at 120 columns, the counts per phase after a resize to 50.
#[tokio::test]
async fn test_tui_promotion_monitor_panel_wide_and_counts_layouts() {
    let bin = ensure_mock_dashboard();
    let log = RunLog::new();
    let (repos, ranked) = captured();
    assert_eq!(repos.len(), 99, "the capture's repositories");
    let tmp = tempfile::tempdir().expect("a temp dir");
    set_host_env(tmp.path(), &repos);

    let addr = spawn_routes().await;
    let sup = PluginHostSupervisor::spawn_if_enabled(host_config())
        .expect("host is spawned when experimental.plugins is on");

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

    // 1. Wide: at 120 x 40 the band's box is 118 x 6 (PF-AREQ3), so after the
    // dashboard reports it the frame is the wide layout.
    // (Wait for the whole frame: the band may briefly show a mix of the
    // minSize frame and the wide one while the terminal redraws.)
    let wide = wait_for_panel(&mut runner, &log, "the wide layout at 120 x 40", |l| {
        l.len() == 6
            && l[0].contains(" · next ")
            && l[5].starts_with("+96 more; the web panel lists every repository")
    })
    .await;
    assert!(
        wide[0].contains("99 repos · refreshed 2026-11-04 13:07 UTC · next 13:17 UTC"),
        "the title with the last refresh and the next read: {wide:?}; {}",
        log.named()
    );
    assert_eq!(
        counted(&wide[1..2]),
        99,
        "the counts line: {wide:?}; {}",
        log.named()
    );
    for (i, (repo, phase)) in ranked.iter().take(3).enumerate() {
        let line = &wide[2 + i];
        assert!(
            line.starts_with(phase.as_str()) && line.contains(repo.as_str()),
            "row {i} is {repo} ({phase}), the {}th most urgent: {line:?}; {}",
            i + 1,
            log.named()
        );
    }
    assert!(
        wide[5].starts_with("+96 more; the web panel lists every repository"),
        "{wide:?}; {}",
        log.named()
    );

    // 2. Narrow: at 50 columns the box is 48 x 6, below the wide layout's 60.
    runner.resize(NARROW, HEIGHT).expect("resize the PTY");
    let narrow = wait_for_panel(&mut runner, &log, "the counts layout at 50 x 40", |l| {
        !l.iter().any(|x| x.contains("more;")) && l[0].contains("refreshed 13:07 UTC")
    })
    .await;
    let counts: Vec<String> = narrow[1..]
        .iter()
        .take_while(|l| l.split_whitespace().any(|w| w.parse::<u32>().is_ok()))
        .cloned()
        .collect();
    assert_eq!(
        counted(&counts),
        99,
        "the counts per phase add up to every repository: {narrow:?}; {}",
        log.named()
    );
    for (repo, _) in &ranked {
        assert!(
            !narrow.iter().any(|l| l.split_whitespace().any(|w| w == repo)),
            "no repository line in the counts layout ({repo}): {narrow:?}; {}",
            log.named()
        );
    }

    runner.send_control('c').await.ok();
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(300)).await;
    sup.shutdown().await;
}
