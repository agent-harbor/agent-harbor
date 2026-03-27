// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real tmux-client end-to-end dashboard integration tests.
//!
//! These tests run the mock dashboard inside a real tmux session, attach a real
//! tmux client through a PTY, and drive mouse/keyboard input against the
//! attached client. This covers the last integration leg that the regular PTY
//! dashboard tests do not cover: tmux window switching and return-to-dashboard
//! flows.

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use ah_tui::view_model::session_viewer_model::build_dashboard_switch_command;
use tui_testing::TestedTerminalProgram;
use unicode_width::UnicodeWidthStr;

fn mock_dashboard_binary() -> String {
    let target_dir = std::env::var("CARGO_TARGET_DIR").unwrap_or_else(|_| {
        let crate_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let workspace_root = crate_dir
            .parent()
            .and_then(|p| p.parent())
            .expect("failed to locate workspace root from CARGO_MANIFEST_DIR");
        workspace_root.join("target").to_string_lossy().to_string()
    });
    format!("{target_dir}/debug/mock-tui-dashboard")
}

fn require_binary() -> String {
    let path = mock_dashboard_binary();
    assert!(
        Path::new(&path).exists(),
        "mock-tui-dashboard binary not found at {}. Build it with `just build-mock-tui-dashboard` first.",
        path
    );
    path
}

struct TmuxDashboardHarness {
    socket: String,
    session: String,
}

impl TmuxDashboardHarness {
    fn new(test_name: &str, log: &mut std::fs::File) -> Self {
        let unique = format!(
            "{test_name}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("valid time")
                .as_nanos()
        );
        let socket = format!("ah_ds309_{unique}");
        let session = format!("ah-ds309-{unique}");

        let _ = Command::new("tmux").args(["-L", &socket, "kill-server"]).output();
        let _ = writeln!(log, "cleanup stale server on socket {socket}");

        Self { socket, session }
    }

    fn tmux(&self, args: &[&str], log: &mut std::fs::File) -> Output {
        let output = Command::new("tmux")
            .args(["-L", &self.socket])
            .args(args)
            .output()
            .unwrap_or_else(|err| panic!("failed to run tmux {:?}: {err}", args));

        let _ = writeln!(
            log,
            "tmux {:?} => status={} stdout={} stderr={}",
            args,
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );

        output
    }

    fn tmux_ok(&self, args: &[&str], log: &mut std::fs::File, context: &str) {
        let output = self.tmux(args, log);
        assert!(
            output.status.success(),
            "{context} failed on socket {}: {}",
            self.socket,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn start_dashboard(
        &self,
        binary: &str,
        trace_log: &Path,
        handoff_trigger: Option<&Path>,
        log: &mut std::fs::File,
    ) {
        // Real tmux-client coverage needs the normal terminal config so the
        // dashboard enables mouse reporting for the attached client.
        let mut dashboard_cmd = String::from(
            "env -u TMUX -u TMUX_PANE -u NO_COLOR TERM=xterm-256color COLORTERM=truecolor ",
        );
        dashboard_cmd.push_str(&format!(
            "TMUX_TEST_SOCKET='{}' AH_TMUX_SOCKET='{}' ",
            self.socket, self.socket
        ));
        if let Some(trigger_path) = handoff_trigger {
            dashboard_cmd.push_str(&format!(
                "AH_TUI_TEST_SUSPEND_DASHBOARD_HANDOFF_TRIGGER='{}' ",
                trigger_path.display()
            ));
        }
        dashboard_cmd.push_str(&format!(
            "AH_TUI_TRACE_LOG='{}' '{}' ",
            trace_log.display(),
            binary
        ));
        self.tmux_ok(
            &[
                "new-session",
                "-d",
                "-s",
                &self.session,
                "-n",
                "ah-dashboard",
                &dashboard_cmd,
            ],
            log,
            "create dashboard session",
        );
        self.tmux_ok(
            &["set-option", "-g", "mouse", "on"],
            log,
            "enable tmux mouse",
        );
    }

    fn create_task_window(
        &self,
        task_id: &str,
        ready_text: &str,
        log: &mut std::fs::File,
    ) -> String {
        let window_name = format!("ah-task-{task_id}");
        let command = format!("sh -lc 'printf %s\\\\n {:?}; sleep 300'", ready_text);
        self.tmux_ok(
            &[
                "new-window",
                "-t",
                &self.session,
                "-n",
                &window_name,
                &command,
            ],
            log,
            "create task window",
        );

        let windows = self.tmux(
            &[
                "list-windows",
                "-t",
                &self.session,
                "-F",
                "#{window_index}\t#{window_name}\t#{window_id}",
            ],
            log,
        );
        assert!(
            windows.status.success(),
            "list-windows failed on socket {}: {}",
            self.socket,
            String::from_utf8_lossy(&windows.stderr)
        );
        let window_index = String::from_utf8_lossy(&windows.stdout)
            .lines()
            .find_map(|line| {
                let mut parts = line.split('\t');
                let index = parts.next()?;
                let name = parts.next()?;
                if name == window_name {
                    Some(index.to_string())
                } else {
                    None
                }
            })
            .unwrap_or_else(|| {
                panic!(
                    "failed to resolve task window '{}' on socket {}",
                    window_name, self.socket
                )
            });
        let pane_target = format!("{}:{}.0", self.session, window_index);
        self.tmux_ok(
            &["set-option", "-pt", &pane_target, "@ah_task_id", task_id],
            log,
            "set @ah_task_id",
        );
        self.tmux_ok(
            &["set-option", "-pt", &pane_target, "@ah_session_id", task_id],
            log,
            "set @ah_session_id",
        );

        format!("{}:{}", self.session, window_index)
    }

    fn install_dashboard_binding(&self, log: &mut std::fs::File) {
        let dashboard_target = format!("{}:0", self.session);
        self.tmux_ok(
            &[
                "set-option",
                "-g",
                "@ah_dashboard_window",
                &dashboard_target,
            ],
            log,
            "set @ah_dashboard_window",
        );
        let switch_cmd = build_dashboard_switch_command(&self.socket);
        self.tmux_ok(
            &["bind-key", "-n", "F1", "run-shell", &switch_cmd],
            log,
            "bind F1 switch command",
        );
    }

    fn select_window(&self, target: &str, log: &mut std::fs::File, context: &str) {
        let window_target = target.strip_prefix('=').unwrap_or(target);
        let _ = self.tmux(
            &[
                "list-windows",
                "-t",
                &self.session,
                "-F",
                "#{window_index}\t#{window_name}\t#{window_id}",
            ],
            log,
        );
        let clients = self.tmux(
            &["list-clients", "-t", &self.session, "-F", "#{client_name}"],
            log,
        );
        let has_attached_client = clients.status.success()
            && !String::from_utf8_lossy(&clients.stdout).trim().is_empty();

        if has_attached_client {
            self.tmux_ok(&["switch-client", "-t", window_target], log, context);
        } else {
            self.tmux_ok(&["select-window", "-t", window_target], log, context);
        }
    }
}

impl Drop for TmuxDashboardHarness {
    fn drop(&mut self) {
        let _ = Command::new("tmux").args(["-L", &self.socket, "kill-server"]).output();
    }
}

fn find_text_position(screen: &str, needle: &str) -> Option<(u16, u16)> {
    screen.lines().enumerate().find_map(|(row, line)| {
        line.find(needle).map(|byte_idx| {
            let col = UnicodeWidthStr::width(&line[..byte_idx]) as u16;
            (col, row as u16)
        })
    })
}

async fn drain_screen(runner: &mut tui_testing::TuiTestRunner) -> String {
    runner.drain_output(100).await.expect("drain PTY output should succeed");
    runner.screen_text()
}

#[tokio::test]
async fn ds309_open_f1_first_mouse_click_requires_no_keyboard_rearm() {
    let (mut log, log_path) = common::create_test_log("ds309_open_f1_first_mouse_click");
    let log_hint = common::format_log_hint(&log_path, &mut log);
    let trace_log = PathBuf::from(format!("/tmp/ds309_tmux_trace_{}.log", std::process::id()));
    let handoff_trigger = PathBuf::from(format!(
        "/tmp/ds309_tmux_handoff_{}_{}.trigger",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("valid time")
            .as_nanos()
    ));
    let dashboard_bin = require_binary();

    let harness = TmuxDashboardHarness::new("ds309_open_f1_first_mouse_click", &mut log);
    let _ = std::fs::remove_file(&handoff_trigger);
    harness.start_dashboard(&dashboard_bin, &trace_log, Some(&handoff_trigger), &mut log);
    let task_window_target = harness.create_task_window(
        "Implement user authentication flow",
        "Task window ready",
        &mut log,
    );
    harness.install_dashboard_binding(&mut log);
    harness.select_window(
        &format!("={}:0", &harness.session),
        &mut log,
        "restore dashboard window before attach",
    );

    let mut runner = TestedTerminalProgram::new("tmux")
        .args([
            "-L",
            &harness.socket,
            "attach-session",
            "-t",
            &harness.session,
        ])
        .width(160)
        .height(42)
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .spawn()
        .await
        .unwrap_or_else(|err| panic!("failed to attach tmux client ({log_hint}): {err}"));

    runner
        .wait_for_text("New Task", Duration::from_secs(10))
        .await
        .unwrap_or_else(|err| panic!("dashboard did not render on attach ({log_hint}): {err}"));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let initial_dashboard = drain_screen(&mut runner).await;
    let _ = writeln!(
        log,
        "dashboard immediately after attach:\n{initial_dashboard}"
    );

    harness.select_window(&task_window_target, &mut log, "select task window");

    let task_screen = drain_screen(&mut runner).await;
    let _ = writeln!(
        log,
        "screen after switching client to task window:\n{task_screen}"
    );
    runner
        .wait_for_text("Task window ready", Duration::from_secs(10))
        .await
        .unwrap_or_else(|err| {
            panic!("task window did not render after client switch ({log_hint}): {err}")
        });
    std::fs::write(&handoff_trigger, b"1")
        .unwrap_or_else(|err| panic!("failed to arm handoff trigger ({log_hint}): {err}"));
    for _ in 0..50 {
        if !handoff_trigger.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        !handoff_trigger.exists(),
        "dashboard did not consume the handoff trigger before F1 ({log_hint})"
    );

    // F1 on xterm-compatible terminals.
    runner
        .send("\u{1b}OP")
        .await
        .unwrap_or_else(|err| panic!("failed to send F1 ({log_hint}): {err}"));
    runner
        .wait_for_text("New Task", Duration::from_secs(10))
        .await
        .unwrap_or_else(|err| {
            panic!("dashboard did not regain focus after F1 ({log_hint}): {err}")
        });

    let returned_dashboard = drain_screen(&mut runner).await;
    let _ = writeln!(log, "dashboard immediately after F1:\n{returned_dashboard}");

    // The dashboard clears tmux handoff suspension on its next tick after focus
    // returns. That recovery must happen without any sacrificial keyboard input,
    // but it is not synchronous with the F1 tmux binding itself.
    tokio::time::sleep(Duration::from_millis(300)).await;

    let recovered_dashboard = drain_screen(&mut runner).await;
    let _ = writeln!(
        log,
        "dashboard after handoff recovery tick:\n{recovered_dashboard}"
    );
    let (advanced_col, advanced_row) = find_text_position(&recovered_dashboard, "OPTIONS")
        .unwrap_or_else(|| panic!("failed to locate OPTIONS button after F1 ({log_hint})"));
    let click_col =
        advanced_col.saturating_add(UnicodeWidthStr::width("OPTIONS").saturating_sub(1) as u16);
    let _ = writeln!(
        log,
        "clicking OPTIONS at row={}, col={} (label starts at col={})",
        advanced_row, click_col, advanced_col
    );

    // This is the regression check: the first mouse click after returning from
    // the task window must work immediately, without any sacrificial keyboard
    // input to re-arm dashboard mouse capture.
    runner
        .send_mouse_click(click_col, advanced_row)
        .await
        .unwrap_or_else(|err| panic!("failed to click OPTIONS after F1 ({log_hint}): {err}"));
    let after_click = drain_screen(&mut runner).await;
    let _ = writeln!(log, "dashboard after first post-F1 click:\n{after_click}");
    runner
        .wait_for_text("Advanced Launch Options", Duration::from_secs(10))
        .await
        .unwrap_or_else(|err| {
            panic!(
                "Advanced Launch Options did not open on first post-F1 click ({log_hint}): {err}"
            )
        });

    let advanced_modal = drain_screen(&mut runner).await;
    let _ = writeln!(
        log,
        "advanced modal after first post-F1 click:\n{advanced_modal}"
    );

    runner.send_control('b').await.ok();
    runner.send("d").await.ok();
}
