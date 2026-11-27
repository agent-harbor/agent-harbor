// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Multi-agent real-terminal (`tmux`) screen-parity test suite.
//!
//! For each third-party coding agent with native-TUI + `llm-api-proxy` scenario
//! support, this suite runs the exact same deterministic rich-markdown scenario
//! (`tests/scenarios/basic/rich_markdown_render.yaml`) twice:
//!
//! 1. **Direct regular terminal**: inside a private `tmux` pane (`140x42`,
//!    `TERM=tmux-256color`) with no Agent Harbor recorder or live viewer.
//! 2. **Under Agent Harbor**: the exact same isolated agent command wrapped in
//!    `ah agent record --no-monitoring --env TERM=tmux-256color -o <ahr>` inside
//!    a private `tmux` pane (`140x43`, leaving 1 bottom row for AH's status bar
//!    so the wrapped agent gets an identical `140x42` PTY).
//!
//! It then asserts two orthogonal layers of terminal-emulation parity:
//!
//! - **Live viewport parity**: every rendered markdown content line (heading,
//!   table rows, indented code block, Unicode bullet, closing sentinel) and the
//!   contiguous block between heading and sentinel appear identically (exact
//!   text and column alignment) in the direct `tmux` pane and in Agent Harbor's
//!   live viewer viewport.
//! - **Exact `.ahr` replay parity**: replaying the recorded `.ahr` raw PTY byte
//!   stream through `ah_recorder::TerminalState` matches replaying the exact
//!   same bytes into a real `tmux` pane (`stty -opost`) across all `42` rows
//!   with zero diffs.

#![cfg(unix)]

#[path = "../../../../crates/ah-cli/tests/common/private_daemon.rs"]
mod private_daemon;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::native_tui_harness::NativeTuiHarnessBuilder;
use acp_client_runs_scenario::workspace_binaries;
use ah_recorder::{AhrEvent, AhrReader, TerminalState};
use ci_skip_tracker::skip;
use tui_testing::tmux_oracle::{
    TmuxTerminal, assert_screen_rows_match, expand_tabs, replay_bytes_in_tmux, shell_quote,
    tmux_available, vt100_screen_rows,
};

const PTY_COLS: u16 = 140;
const PTY_ROWS: u16 = 42;
const PROMPT: &str = "Run the parity check";
const SENTINEL: &str = "PARITY_SENTINEL_COMPLETE";
const STARTUP_TIMEOUT: Duration = Duration::from_secs(60);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

const CONTENT_NEEDLES: &[&str] = &[
    "Terminal Parity Check",
    "Cursor backward tabulation",
    "Character position absolute",
    "Repeat preceding character",
    "fn verify_alignment()",
    "let ok = true;",
    "assert!(ok);",
    SENTINEL,
];

/// Environment variables scrubbed from the parent shell before running an
/// isolated agent command so host credentials or outer agent sessions cannot
/// leak into either the direct or recorded run.
const SCRUBBED_AMBIENT_ENV: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "OPENAI_API_BASE",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDECODE",
    "NO_COLOR",
    "AH_SESSION_ID",
    "AH_TASK_ID",
    "AH_RECORDING_FILE",
];

struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah_screen_parity_logs");
        std::fs::create_dir_all(&dir).expect("create screen parity test log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create screen parity test log file");
        Self { file, path }
    }

    fn line(&mut self, msg: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", msg.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = self.file.flush();
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "screen-parity log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn scenario_path() -> PathBuf {
    workspace_binaries::workspace_root()
        .join("tests")
        .join("scenarios")
        .join("basic")
        .join("rich_markdown_render.yaml")
}

fn is_macos_zcode_gui_wrapper(path: &Path) -> bool {
    std::fs::read(path).ok().is_some_and(|bytes| {
        let text = String::from_utf8_lossy(&bytes);
        text.contains("ZCode.app/Contents/MacOS/ZCode")
    })
}

fn agent_binary_available(agent_type: AgentType) -> bool {
    let bin = agent_type.native_tui_binary().unwrap_or_else(|| agent_type.binary_name());
    if let Ok(resolved) = which::which(bin) {
        if matches!(agent_type, AgentType::Zcode) && is_macos_zcode_gui_wrapper(&resolved) {
            return false;
        }
        return true;
    }
    if matches!(agent_type, AgentType::Cursor) {
        return which::which("cursor-agent").is_ok() || which::which("agent").is_ok();
    }
    if matches!(agent_type, AgentType::AntiGravity) {
        if let Ok(explicit) = std::env::var("AH_AGY_BINARY") {
            return Path::new(&explicit).is_file();
        }
    }
    false
}

fn trust_dialog_visible(agent_type: AgentType, screen: &str) -> bool {
    let lower = screen.to_ascii_lowercase();
    match agent_type {
        AgentType::Codex => {
            screen.contains("Trust and continue")
                || screen.contains("Yes, continue")
                || lower.contains("do you trust the contents")
        }
        AgentType::Cursor => {
            lower.contains("do you trust")
                || lower.contains("trust this workspace")
                || lower.contains("trust workspace")
        }
        AgentType::ClaudeCode => {
            lower.contains("do you trust the files in this folder")
                || lower.contains("yes, i trust this folder")
        }
        _ => false,
    }
}

fn normalize_screen_lines(screen: &str, max_rows: usize) -> Vec<String> {
    let mut lines: Vec<String> = screen
        .lines()
        .take(max_rows)
        .map(|l| expand_tabs(l).trim_end().to_string())
        .collect();
    lines.resize(max_rows, String::new());
    lines
}

fn find_line<'a>(lines: &'a [String], needle: &str) -> Option<(usize, &'a str)> {
    lines
        .iter()
        .enumerate()
        .find_map(|(idx, line)| line.contains(needle).then_some((idx, line.as_str())))
}

#[derive(Clone, Copy)]
struct PaneGeometry {
    cols: u16,
    rows: u16,
    viewport_rows: u16,
}

fn drive_agent_in_tmux<F>(
    tmux_dir: &Path,
    label: &str,
    agent_type: AgentType,
    script: &str,
    geom: PaneGeometry,
    is_ready: F,
) -> Result<String, String>
where
    F: Fn(&str) -> bool,
{
    let tmux = TmuxTerminal::start_script(tmux_dir, label, script, geom.cols, geom.rows)
        .map_err(|e| format!("{label}: failed to start private tmux: {e:#}"))?;

    let deadline = Instant::now() + STARTUP_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let last = tmux.capture_screen().unwrap_or_default();
            return Err(format!(
                "{label}: {agent_type:?} did not reach composer within {STARTUP_TIMEOUT:?}; screen:\n{last}"
            ));
        }
        let slice_viewport = |s: &str| -> String {
            s.lines().take(usize::from(geom.viewport_rows)).collect::<Vec<_>>().join("\n")
        };
        let screen = tmux
            .wait_until(
                remaining,
                |_| {},
                |s| {
                    let vp = slice_viewport(s);
                    is_ready(&vp)
                        || trust_dialog_visible(agent_type, &vp)
                        || (matches!(agent_type, AgentType::Amp)
                            && (vp.contains("Space to continue")
                                || vp.contains("Enter to get started")))
                        || s.contains("AH-EXITED")
                },
            )
            .map_err(|last| {
                format!("{label}: {agent_type:?} did not reach composer; screen:\n{last}")
            })?;
        if screen.contains("AH-EXITED") {
            return Err(format!(
                "{label}: {agent_type:?} exited before reaching composer; screen:\n{screen}"
            ));
        }
        let vp = slice_viewport(&screen);
        if matches!(agent_type, AgentType::Amp) && vp.contains("Space to continue") {
            std::thread::sleep(Duration::from_millis(400));
            let _ = tmux.send_keys(&["Space"]);
            std::thread::sleep(Duration::from_millis(800));
            continue;
        }
        if matches!(agent_type, AgentType::Amp) && vp.contains("Enter to get started") {
            std::thread::sleep(Duration::from_millis(400));
            let _ = tmux.send_keys(&["Enter"]);
            std::thread::sleep(Duration::from_millis(800));
            continue;
        }
        if trust_dialog_visible(agent_type, &vp) {
            std::thread::sleep(Duration::from_millis(600));
            let _ = tmux.send_keys(&["Enter"]);
            std::thread::sleep(Duration::from_millis(800));
            continue;
        }
        break;
    }

    // Wait briefly for initial paint animations/layout to settle before typing.
    let _ = tmux.wait_until_settled(Duration::from_millis(800), Duration::from_secs(4));

    tmux.type_text(PROMPT)
        .map_err(|e| format!("{label}: type_text failed: {e:#}"))?;
    let _ = tmux.wait_until(
        Duration::from_secs(5),
        |_| {},
        |s| s.contains(PROMPT) || s.contains("AH-EXITED"),
    );
    std::thread::sleep(Duration::from_millis(350));
    tmux.send_keys(&["Enter"])
        .map_err(|e| format!("{label}: send Enter failed: {e:#}"))?;

    // Some TUIs (notably Ink/Bubbletea variants) occasionally need a second
    // Enter if the first landed while a paste/completion popup was active; wait
    // for the sentinel first and nudge once if the prompt is still sitting in
    // the composer after 8 seconds.
    let first_wait = tmux.wait_until(
        Duration::from_secs(8),
        |_| {},
        |s| s.contains(SENTINEL) || s.contains("AH-EXITED"),
    );
    let answered = match first_wait {
        Ok(screen) => screen,
        Err(intermediate) => {
            if intermediate.contains(PROMPT) && !intermediate.contains("Terminal Parity Check") {
                let _ = tmux.send_keys(&["Enter"]);
            }
            let remaining = ANSWER_TIMEOUT.saturating_sub(Duration::from_secs(8));
            tmux.wait_until(
                remaining,
                |_| {},
                |s| s.contains(SENTINEL) || s.contains("AH-EXITED"),
            )
            .map_err(|last| {
                format!("{label}: {agent_type:?} timed out waiting for {SENTINEL}; screen:\n{last}")
            })?
        }
    };
    if answered.contains("AH-EXITED") && !answered.contains(SENTINEL) {
        return Err(format!(
            "{label}: {agent_type:?} exited before rendering {SENTINEL}; screen:\n{answered}"
        ));
    }

    // Let final streaming repaints settle completely before capturing the screen.
    let final_screen = tmux
        .wait_until_settled(Duration::from_secs(1), Duration::from_secs(5))
        .map_err(|e| format!("{label}: wait_until_settled failed: {e:#}"))?;

    // Exit cleanly so `ah agent record` flushes its `.ahr` stream cleanly.
    let _ = tmux.send_keys(&["C-c"]);
    std::thread::sleep(Duration::from_millis(400));
    let _ = tmux.send_keys(&["C-c"]);
    let _ = tmux.wait_until(Duration::from_secs(5), |_| {}, |s| s.contains("AH-EXITED"));

    Ok(final_screen)
}

fn scrub_env_shell_prefix() -> String {
    SCRUBBED_AMBIENT_ENV
        .iter()
        .map(|k| format!("unset {k};"))
        .collect::<Vec<_>>()
        .join(" ")
}

async fn run_agent_screen_parity(agent_type: AgentType, test_name: &str) -> anyhow::Result<()> {
    if !tmux_available() {
        skip!("screen_parity_matrix: tmux is unavailable on PATH");
    }
    if !agent_binary_available(agent_type) {
        let msg = format!(
            "screen_parity_matrix: {:?} binary ({}) is not installed on PATH",
            agent_type,
            agent_type.native_tui_binary().unwrap_or_else(|| agent_type.binary_name())
        );
        skip!(&msg);
    }

    let scenario = scenario_path();
    assert!(
        scenario.is_file(),
        "missing shared parity scenario: {}",
        scenario.display()
    );

    let mut log = TestLog::new(test_name);
    log.line(format!(
        "agent={agent_type:?} scenario={}",
        scenario.display()
    ));

    let work = tempfile::tempdir().expect("create screen parity workdir");
    let (direct_work, recorded_work) = if matches!(agent_type, AgentType::Cursor) {
        (
            work.path().join(".cache/ah/zfs/d"),
            work.path().join(".cache/ah/zfs/r"),
        )
    } else {
        (work.path().join("direct"), work.path().join("recorded"))
    };
    std::fs::create_dir_all(&direct_work).expect("create direct workdir");
    std::fs::create_dir_all(&recorded_work).expect("create recorded workdir");

    // Short `/tmp` root so private tmux + daemon Unix socket paths stay well
    // below macOS's 104-byte SUN_LEN limit.
    let short_dir = tempfile::Builder::new()
        .prefix("ahpar")
        .tempdir_in("/tmp")
        .expect("create short /tmp dir");

    // -------------------------------------------------------------------------
    // 1. Run A: Direct regular real `tmux` pane (`PTY_COLS x PTY_ROWS`)
    // -------------------------------------------------------------------------
    let direct_harness = NativeTuiHarnessBuilder::new(scenario.clone())
        .agent_type(agent_type)
        .working_dir(direct_work.clone())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(10))
        .use_recorder(false)
        .build()
        .await
        .expect("build direct harness");
    let direct_port = direct_harness
        .start_scenario_proxy()
        .await
        .expect("start direct scenario proxy");
    let direct_cmd = direct_harness
        .prepare_isolated_native_command_string()
        .expect("prepare isolated direct agent command");
    log.line(format!(
        "direct_port={direct_port}\ndirect_cmd={direct_cmd}"
    ));

    let direct_inner_path = direct_work.join("run-direct.sh");
    let scrub = scrub_env_shell_prefix();
    std::fs::write(
        &direct_inner_path,
        format!(
            "#!/bin/sh\n{scrub}\nexport TERM=tmux-256color\ncd {}\nexec sh -c {}\n",
            shell_quote(&direct_work.display().to_string()),
            shell_quote(&direct_cmd),
        ),
    )
    .expect("write direct inner script");

    let direct_script = format!(
        "sh {}; echo AH-EXITED $?; sleep 600",
        shell_quote(&direct_inner_path.display().to_string()),
    );
    let direct_tmux_dir = short_dir.path().join("d");
    std::fs::create_dir_all(&direct_tmux_dir).expect("create direct tmux dir");

    let direct_harness_arc = std::sync::Arc::new(direct_harness);
    let readiness_direct = std::sync::Arc::clone(&direct_harness_arc);
    let direct_screen = tokio::task::spawn_blocking(move || {
        drive_agent_in_tmux(
            &direct_tmux_dir,
            "direct",
            agent_type,
            &direct_script,
            PaneGeometry {
                cols: PTY_COLS,
                rows: PTY_ROWS,
                viewport_rows: PTY_ROWS,
            },
            move |s| readiness_direct.is_composer_ready_on_screen(s),
        )
    })
    .await
    .expect("join direct tmux task")
    .unwrap_or_else(|e| {
        let proxy_log =
            std::fs::read_to_string(direct_harness_arc.proxy_process_log()).unwrap_or_default();
        let req_log =
            std::fs::read_to_string(direct_harness_arc.proxy_request_log()).unwrap_or_default();
        log.line(format!(
            "DIRECT FAILED: {e}\nproxy_log:\n{proxy_log}\nreq_log:\n{req_log}"
        ));
        panic!(
            "{agent_type:?} direct run failed: {e}\nlog: {}",
            log.path.display()
        );
    });
    let _ = direct_harness_arc.stop_scenario_proxy().await;

    // -------------------------------------------------------------------------
    // 2. Run B: Under `ah agent record` in real `tmux` (`PTY_COLS x (PTY_ROWS + 1)`)
    // -------------------------------------------------------------------------
    let rec_harness = NativeTuiHarnessBuilder::new(scenario.clone())
        .agent_type(agent_type)
        .working_dir(recorded_work.clone())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(10))
        .use_recorder(false)
        .build()
        .await
        .expect("build recorded harness");
    let rec_port = rec_harness.start_scenario_proxy().await.expect("start recorded scenario proxy");
    let rec_cmd = rec_harness
        .prepare_isolated_native_command_string()
        .expect("prepare isolated recorded agent command");
    log.line(format!("recorded_port={rec_port}\nrecorded_cmd={rec_cmd}"));

    let daemon_home = short_dir.path().join("dh");
    std::fs::create_dir_all(&daemon_home).expect("create daemon home");
    let private_daemon = private_daemon::PrivateDaemon::new(&daemon_home);
    let mut daemon_env_probe = Command::new("true");
    private_daemon.configure(&mut daemon_env_probe);

    let mut outer_env: Vec<(String, String)> = Vec::new();
    for (k, v) in daemon_env_probe.get_envs() {
        if let Some(val) = v {
            let key = k.to_string_lossy().into_owned();
            // Do not clobber the inner agent's own isolated AH_HOME/XDG_STATE_HOME
            // (used by `ah agent start --agent agy|cursor-cli`).
            if key != "AH_HOME" && key != "XDG_STATE_HOME" {
                outer_env.push((key, val.to_string_lossy().into_owned()));
            }
        }
    }
    outer_env.push(("AH_TEST_HARNESS".into(), "1".into()));
    outer_env.push(("AH_CMDTRACE_LOG".into(), "0".into()));
    outer_env.push(("STACKABLE_HOOKS_LOG".into(), "0".into()));
    outer_env.push((
        "AH_LOG_FILE".into(),
        recorded_work.join("ah.log").display().to_string(),
    ));

    let rec_inner_path = recorded_work.join("run-recorded.sh");
    std::fs::write(
        &rec_inner_path,
        format!(
            "#!/bin/sh\n{scrub}\nexport TERM=tmux-256color\ncd {}\nexec sh -c {}\n",
            shell_quote(&recorded_work.display().to_string()),
            shell_quote(&rec_cmd),
        ),
    )
    .expect("write recorded inner script");

    let ah_bin =
        workspace_binaries::resolve_or_build_binary("ah").expect("resolve workspace ah binary");
    let ahr_path = recorded_work.join("session.ahr");
    let outer_exports = outer_env
        .iter()
        .map(|(k, v)| format!("export {k}={};", shell_quote(v)))
        .collect::<Vec<_>>()
        .join(" ");

    let rec_script = format!(
        "{outer_exports} export TERM=tmux-256color; cd {} && {} agent record --no-monitoring --env TERM=tmux-256color -o {} -- sh {}; echo AH-EXITED $?; sleep 600",
        shell_quote(&recorded_work.display().to_string()),
        shell_quote(&ah_bin.display().to_string()),
        shell_quote(&ahr_path.display().to_string()),
        shell_quote(&rec_inner_path.display().to_string()),
    );

    let rec_tmux_dir = short_dir.path().join("r");
    std::fs::create_dir_all(&rec_tmux_dir).expect("create recorded tmux dir");

    let rec_harness_arc = std::sync::Arc::new(rec_harness);
    let readiness_rec = std::sync::Arc::clone(&rec_harness_arc);
    let recorded_screen_full = tokio::task::spawn_blocking(move || {
        drive_agent_in_tmux(
            &rec_tmux_dir,
            "ah",
            agent_type,
            &rec_script,
            PaneGeometry {
                cols: PTY_COLS,
                rows: PTY_ROWS + 1,
                viewport_rows: PTY_ROWS,
            },
            move |s| readiness_rec.is_composer_ready_on_screen(s),
        )
    })
    .await
    .expect("join recorded tmux task")
    .unwrap_or_else(|e| {
        let ah_log = std::fs::read_to_string(recorded_work.join("ah.log")).unwrap_or_default();
        let tail: String = ah_log
            .lines()
            .rev()
            .take(40)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        let proxy_log =
            std::fs::read_to_string(rec_harness_arc.proxy_process_log()).unwrap_or_default();
        log.line(format!(
            "RECORDED FAILED: {e}\nah.log tail:\n{tail}\nproxy_log:\n{proxy_log}"
        ));
        panic!(
            "{agent_type:?} recorded run failed: {e}\nah.log tail:\n{tail}\nlog: {}",
            log.path.display()
        );
    });
    let _ = rec_harness_arc.stop_scenario_proxy().await;
    drop(private_daemon);

    // Strip AH's 1-row bottom status bar when comparing the agent viewport.
    let direct_lines = normalize_screen_lines(&direct_screen, usize::from(PTY_ROWS));
    let recorded_lines = normalize_screen_lines(&recorded_screen_full, usize::from(PTY_ROWS));

    log.line(format!(
        "=== DIRECT TMUX SCREEN ({PTY_COLS}x{PTY_ROWS}) ===\n{}",
        direct_lines.join("\n")
    ));
    log.line(format!(
        "=== AH LIVE VIEWER TMUX VIEWPORT ({PTY_COLS}x{PTY_ROWS}) ===\n{}",
        recorded_lines.join("\n")
    ));

    // -------------------------------------------------------------------------
    // 3. Layer 1: Direct regular `tmux` vs `ah agent record` live viewport parity
    // -------------------------------------------------------------------------
    for needle in CONTENT_NEEDLES {
        let (_, direct_line) = find_line(&direct_lines, needle).unwrap_or_else(|| {
            panic!(
                "{agent_type:?}: direct tmux screen missing {needle:?}; log {}",
                log.path.display()
            )
        });
        let (_, ah_line) = find_line(&recorded_lines, needle).unwrap_or_else(|| {
            panic!(
                "{agent_type:?}: AH live viewer missing {needle:?} (direct had {direct_line:?}); log {}",
                log.path.display()
            )
        });
        assert_eq!(
            ah_line,
            direct_line,
            "{agent_type:?}: AH live viewer line for {needle:?} drifted from direct regular terminal; log {}",
            log.path.display()
        );
    }

    // Also verify the entire contiguous rendered block from the heading through
    // the closing sentinel matches row-for-row (catching blank-row insertion,
    // table border corruption, or right-margin wrapping in between needles).
    if let (Some((d_start, _)), Some((d_end, _)), Some((a_start, _)), Some((a_end, _))) = (
        find_line(&direct_lines, "Terminal Parity Check"),
        find_line(&direct_lines, SENTINEL),
        find_line(&recorded_lines, "Terminal Parity Check"),
        find_line(&recorded_lines, SENTINEL),
    ) {
        if d_start <= d_end && a_start <= a_end {
            assert_screen_rows_match(
                "direct_tmux_block",
                &direct_lines[d_start..=d_end],
                "ah_live_viewer_block",
                &recorded_lines[a_start..=a_end],
            )
            .unwrap_or_else(|diff| {
                panic!(
                    "{agent_type:?}: rendered markdown block under AH diverged from direct tmux:\n{diff}\nlog: {}",
                    log.path.display()
                )
            });
        }
    }

    // -------------------------------------------------------------------------
    // 4. Layer 2: Exact row-for-row `.ahr` replay parity (`TerminalState` vs `tmux`)
    // -------------------------------------------------------------------------
    assert!(
        ahr_path.is_file(),
        "{agent_type:?}: expected recorded .ahr file at {}",
        ahr_path.display()
    );
    let mut reader = AhrReader::new(&ahr_path).expect("open recorded ahr");
    let events = reader.read_all_events().expect("read recorded ahr events");
    let mut raw_pty = Vec::new();
    let mut cols = PTY_COLS;
    let mut rows = PTY_ROWS;
    for ev in events {
        match ev {
            AhrEvent::Resize {
                cols: c, rows: r, ..
            } => {
                cols = c;
                rows = r;
            }
            AhrEvent::Data { data, .. } => raw_pty.extend_from_slice(&data),
            _ => {}
        }
    }
    assert!(
        !raw_pty.is_empty(),
        "{agent_type:?}: recorded .ahr had no PTY output"
    );

    let mut state = TerminalState::new_with_scrollback(rows, cols, 10_000);
    state.process_data(&raw_pty);
    let vt_rows = vt100_screen_rows(state.parser().screen(), cols);

    let raw_for_tmux = raw_pty.clone();
    let tmux_snap = tokio::task::spawn_blocking(move || {
        replay_bytes_in_tmux(cols, rows, &raw_for_tmux)
            .expect("replay recorded .ahr bytes in real tmux")
    })
    .await
    .expect("join ahr replay tmux task");

    log.line(format!(
        "=== AHR REPLAY: raw_bytes={} cols={cols} rows={rows} vt_cursor={:?} tmux_cursor={:?} ===",
        raw_pty.len(),
        state.parser().screen().cursor_position(),
        tmux_snap.cursor,
    ));
    log.line(format!(
        "--- TerminalState rows ---\n{}",
        vt_rows.join("\n")
    ));
    log.line(format!(
        "--- Real tmux replay rows ---\n{}",
        tmux_snap.rows.join("\n")
    ));

    assert_screen_rows_match("TerminalState", &vt_rows, "real_tmux", &tmux_snap.rows)
        .unwrap_or_else(|diff| {
            panic!(
                "{agent_type:?}: TerminalState replay of recorded .ahr diverged from real tmux:\n{diff}\nlog: {}",
                log.path.display()
            )
        });
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn screen_parity_agy() -> anyhow::Result<()> {
    run_agent_screen_parity(AgentType::AntiGravity, "screen_parity_agy").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn screen_parity_claude() -> anyhow::Result<()> {
    run_agent_screen_parity(AgentType::ClaudeCode, "screen_parity_claude").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn screen_parity_codex() -> anyhow::Result<()> {
    run_agent_screen_parity(AgentType::Codex, "screen_parity_codex").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn screen_parity_gemini() -> anyhow::Result<()> {
    run_agent_screen_parity(AgentType::Gemini, "screen_parity_gemini").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn screen_parity_qwen() -> anyhow::Result<()> {
    run_agent_screen_parity(AgentType::Qwen, "screen_parity_qwen").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn screen_parity_grok() -> anyhow::Result<()> {
    run_agent_screen_parity(AgentType::Grok, "screen_parity_grok").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn screen_parity_zcode() -> anyhow::Result<()> {
    run_agent_screen_parity(AgentType::Zcode, "screen_parity_zcode").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn screen_parity_copilot() -> anyhow::Result<()> {
    run_agent_screen_parity(AgentType::Copilot, "screen_parity_copilot").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn screen_parity_goose() -> anyhow::Result<()> {
    run_agent_screen_parity(AgentType::Goose, "screen_parity_goose").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn screen_parity_amp() -> anyhow::Result<()> {
    run_agent_screen_parity(AgentType::Amp, "screen_parity_amp").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn screen_parity_cursor() -> anyhow::Result<()> {
    run_agent_screen_parity(AgentType::Cursor, "screen_parity_cursor").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn screen_parity_opencode() -> anyhow::Result<()> {
    run_agent_screen_parity(AgentType::OpenCode, "screen_parity_opencode").await
}
