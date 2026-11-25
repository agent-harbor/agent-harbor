// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GA8 / HLTH-AREQ2 (`specs/CLI/repo.md` § "ah health fix-accessibility",
//! "fix-screen-recording", "fix-daemon"): the real `ah` binary runs the grant
//! checks and the fix actions against a scripted grant service.
//!
//! Justification for the fake (the mock rule): a real grant prompt cannot be
//! raised, answered or reset in CI, and the OS cannot be made to hold or lose
//! a grant on demand. `AH_TEST_HEALTH_FAKE_GRANTS` names a JSON script (a
//! debug-build-only seam, `ah_cli::health::grant_service`) that replaces only
//! the OS-facing calls: the daemon's grant snapshot, the request the daemon
//! makes, the System Settings opener and the daemon's start and stop. The
//! command, its arguments, the checks, the fix logic, the JSON and the exit
//! statuses are the production ones, run through the real binary. Every
//! call the fake receives is appended to `calls.jsonl`, so a test can assert
//! that a run requested nothing.
//!
//! The script (every field optional):
//!
//! ```json
//! {
//!   "daemon": "running" | "not-running" | "unreachable",
//!   "build": "same" | "other",
//!   "holder": "Agent Harbor",
//!   "accessibility": "granted" | "denied" | "not-determined",
//!   "screen_recording": "granted" | "denied" | "not-determined",
//!   "on_request": { "accessibility": "prompt-raised" | "already-granted" | "os-suppressed" | "failed" },
//!   "granted_on_prompt": ["accessibility"]
//! }
//! ```
//!
//! The fake is not compiled into a release build, so these tests cover the
//! debug binary that `cargo test` builds.

#![cfg(all(unix, debug_assertions))]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use tempfile::TempDir;

struct Sandbox {
    root: TempDir,
}

impl Sandbox {
    fn new() -> Self {
        let root = TempDir::new().expect("sandbox tempdir");
        std::fs::create_dir_all(root.path().join("home")).expect("mkdir home");
        std::fs::create_dir_all(root.path().join("run")).expect("mkdir run");
        Self { root }
    }

    fn calls_log(&self) -> PathBuf {
        self.root.path().join("calls.jsonl")
    }

    /// Write `script` (with the calls log filled in) and return its path.
    fn script(&self, mut script: Value) -> PathBuf {
        script["calls_log"] = json!(self.calls_log());
        let path = self.root.path().join("grants.json");
        std::fs::write(&path, script.to_string()).expect("write script");
        path
    }

    fn calls(&self) -> Vec<Value> {
        match std::fs::read_to_string(self.calls_log()) {
            Ok(text) => text
                .lines()
                .map(|line| serde_json::from_str(line).expect("a call line"))
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    fn ah(&self, script: Option<&Path>, args: &[&str]) -> Output {
        let home = self.root.path().join("home");
        let mut command = Command::new(assert_cmd::cargo::cargo_bin("ah"));
        command
            .args(args)
            .env("HOME", &home)
            .env("AH_HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_RUNTIME_DIR", self.root.path().join("run"))
            .env(
                "AH_DAEMON_PID_FILE",
                self.root.path().join("run/server.pid"),
            )
            .env(
                "AH_DAEMON_CONTROL_SOCK",
                self.root.path().join("run/server.sock"),
            )
            .env_remove("AH_DESKTOP_SUBSTRATE")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null());
        if let Some(path) = script {
            command.env("AH_TEST_HEALTH_FAKE_GRANTS", path);
        }
        command.reliable_output().expect("spawn ah")
    }
}

fn json_stdout(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "stdout is not JSON ({error}); status {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn requests(calls: &[Value]) -> Vec<&Value> {
    calls.iter().filter(|call| call["call"] == "request").collect()
}

fn has_call(calls: &[Value], name: &str) -> bool {
    calls.iter().any(|call| call["call"] == name)
}

fn assert_no_terminal_name(text: &str) {
    for name in ["tmux", "iTerm", "Terminal", "terminal"] {
        assert!(!text.contains(name), "names a terminal ({name}): {text}");
    }
}

// ---------------------------------------------------------------------------
// Not applicable and idempotence
// ---------------------------------------------------------------------------

/// Linux has no such grant: the command says so and exits 0 (HLTH-AREQ2).
#[cfg(target_os = "linux")]
#[test]
fn fix_accessibility_is_not_applicable_on_linux() {
    let sandbox = Sandbox::new();
    let output = sandbox.ah(None, &["health", "fix-accessibility"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Accessibility needs no grant on this platform; nothing to do."),
        "{stdout}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn fix_screen_recording_json_is_not_applicable_on_linux() {
    let sandbox = Sandbox::new();
    let output = sandbox.ah(None, &["health", "fix-screen-recording", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_stdout(&output);
    assert_eq!(report["grant"], "screen-recording", "{report}");
    assert_eq!(report["applicable"], false, "{report}");
    assert_eq!(report["outcome"], "not-applicable", "{report}");
}

#[test]
fn granted_grant_is_idempotent_and_makes_no_request() {
    let sandbox = Sandbox::new();
    let script = sandbox.script(json!({
        "daemon": "running", "accessibility": "granted", "screen_recording": "granted",
    }));
    for _ in 0..2 {
        let output = sandbox.ah(Some(&script), &["health", "fix-accessibility", "--json"]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report = json_stdout(&output);
        assert_eq!(report["outcome"], "already-granted", "{report}");
        assert_eq!(report["before"], "granted", "{report}");
    }
    assert!(
        requests(&sandbox.calls()).is_empty(),
        "{:?}",
        sandbox.calls()
    );
}

// ---------------------------------------------------------------------------
// The request, its outcomes and the exit codes
// ---------------------------------------------------------------------------

#[test]
fn dry_run_requests_nothing_and_exits_one() {
    let sandbox = Sandbox::new();
    let script = sandbox.script(json!({
        "daemon": "running", "accessibility": "denied", "screen_recording": "granted",
    }));
    let output = sandbox.ah(
        Some(&script),
        &["health", "fix-accessibility", "--dry-run", "--json"],
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_stdout(&output);
    assert_eq!(report["outcome"], "needs-user-action", "{report}");
    let calls = sandbox.calls();
    assert!(
        requests(&calls).is_empty(),
        "a dry run requested: {calls:?}"
    );
    assert!(
        !has_call(&calls, "open-settings"),
        "a dry run opened Settings: {calls:?}"
    );
}

#[test]
fn yes_raises_one_request_for_the_daemon_and_is_granted() {
    let sandbox = Sandbox::new();
    let script = sandbox.script(json!({
        "daemon": "running", "accessibility": "denied", "screen_recording": "granted",
        "on_request": { "accessibility": "prompt-raised" },
        "granted_on_prompt": ["accessibility"],
    }));
    let output = sandbox.ah(
        Some(&script),
        &["health", "fix-accessibility", "--yes", "--json"],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_stdout(&output);
    assert_eq!(report["outcome"], "granted", "{report}");
    assert_eq!(report["before"], "denied", "{report}");
    assert_eq!(report["after"], "granted", "{report}");
    assert_eq!(report["holder"], "Agent Harbor", "{report}");
    assert_eq!(report["restart_required"], false, "{report}");
    assert_eq!(
        report["changes"][0]["action"], "raise-accessibility-prompt",
        "{report}"
    );
    assert_eq!(report["changes"][0]["outcome"], "done", "{report}");

    let calls = sandbox.calls();
    let requested = requests(&calls);
    assert_eq!(requested.len(), 1, "{calls:?}");
    assert_eq!(requested[0]["grant"], "accessibility", "{calls:?}");
}

#[test]
fn screen_recording_granted_on_prompt_says_restart_is_required() {
    let sandbox = Sandbox::new();
    let script = sandbox.script(json!({
        "daemon": "running", "accessibility": "granted", "screen_recording": "denied",
        "on_request": { "screen-recording": "prompt-raised" },
        "granted_on_prompt": ["screen-recording"],
    }));
    let output = sandbox.ah(
        Some(&script),
        &["health", "fix-screen-recording", "--yes", "--json"],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_stdout(&output);
    assert_eq!(report["grant"], "screen-recording", "{report}");
    assert_eq!(report["outcome"], "granted", "{report}");
    assert_eq!(report["restart_required"], true, "{report}");
    assert_eq!(
        report["changes"][0]["action"], "raise-screen-recording-prompt",
        "{report}"
    );
}

#[test]
fn prompt_raised_but_still_missing_exits_one_and_names_agent_harbor() {
    let sandbox = Sandbox::new();
    let script = sandbox.script(json!({
        "daemon": "running", "accessibility": "denied", "screen_recording": "granted",
        "on_request": { "accessibility": "prompt-raised" },
    }));
    let output = sandbox.ah(
        Some(&script),
        &["health", "fix-accessibility", "--yes", "--json"],
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_stdout(&output);
    assert_eq!(report["outcome"], "needs-user-action", "{report}");
    let steps = report["next_steps"].as_array().expect("next_steps");
    assert!(!steps.is_empty(), "{report}");
    let text = steps.iter().map(|s| s.as_str().unwrap_or("")).collect::<Vec<_>>().join("\n");
    assert!(text.contains("Agent Harbor"), "{text}");
    assert_no_terminal_name(&text);
}

#[test]
fn os_suppressed_request_opens_the_settings_pane_once() {
    let sandbox = Sandbox::new();
    let script = sandbox.script(json!({
        "daemon": "running", "accessibility": "denied", "screen_recording": "granted",
        "on_request": { "accessibility": "os-suppressed" },
    }));
    let output = sandbox.ah(
        Some(&script),
        &["health", "fix-accessibility", "--yes", "--json"],
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_stdout(&output);
    let opened = sandbox.calls().into_iter().filter(|c| c["call"] == "open-settings").count();
    assert_eq!(opened, 1, "{report}");
    assert!(
        report["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["action"] == "open-settings-pane" && c["outcome"] == "done"),
        "{report}"
    );
}

#[test]
fn no_open_settings_suppresses_the_pane() {
    let sandbox = Sandbox::new();
    let script = sandbox.script(json!({
        "daemon": "running", "accessibility": "denied", "screen_recording": "granted",
        "on_request": { "accessibility": "os-suppressed" },
    }));
    let output = sandbox.ah(
        Some(&script),
        &[
            "health",
            "fix-accessibility",
            "--yes",
            "--no-open-settings",
            "--json",
        ],
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_stdout(&output);
    assert!(!has_call(&sandbox.calls(), "open-settings"), "{report}");
    assert!(
        report["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["action"] == "open-settings-pane" && c["outcome"] == "skipped"),
        "{report}"
    );
}

/// The test harness has no terminal, so without `--yes` nothing is requested.
#[test]
fn without_a_terminal_and_without_yes_nothing_is_requested() {
    let sandbox = Sandbox::new();
    let script = sandbox.script(json!({
        "daemon": "running", "accessibility": "denied", "screen_recording": "granted",
    }));
    let output = sandbox.ah(Some(&script), &["health", "fix-accessibility"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        requests(&sandbox.calls()).is_empty(),
        "{:?}",
        sandbox.calls()
    );
}

/// DMI-AREQ1 decision D6: the request reaches the daemon the OS attributes the
/// grant to, so the fix readies the daemon first (on macOS: started through
/// launchd, one launchd did not start handed over), also when a daemon is
/// running, and only then asks for the prompt. There is no "not eligible"
/// outcome any more.
#[test]
fn a_fix_readies_the_daemon_before_it_requests_the_grant() {
    let sandbox = Sandbox::new();
    let script = sandbox.script(json!({
        "daemon": "running", "accessibility": "denied", "screen_recording": "granted",
        "on_request": { "accessibility": "prompt-raised" },
        "granted_on_prompt": ["accessibility"],
    }));
    let output = sandbox.ah(
        Some(&script),
        &["health", "fix-accessibility", "--yes", "--json"],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_stdout(&output);
    assert!(
        !report.to_string().contains("eligible"),
        "no eligibility state reaches the report: {report}"
    );
    let names: Vec<String> = sandbox
        .calls()
        .iter()
        .map(|call| call["call"].as_str().unwrap_or_default().to_string())
        .collect();
    let start = names.iter().position(|name| name == "start");
    let request = names.iter().position(|name| name == "request");
    assert!(
        matches!((start, request), (Some(start), Some(request)) if start < request),
        "the daemon must be readied before the request: {names:?}"
    );
}

// ---------------------------------------------------------------------------
// The health checks
// ---------------------------------------------------------------------------

#[test]
fn desktop_check_names_agent_harbor_and_the_fix_for_each_missing_grant() {
    let sandbox = Sandbox::new();
    let script = sandbox.script(json!({
        "daemon": "running", "accessibility": "denied", "screen_recording": "denied",
    }));
    let output = sandbox.ah(Some(&script), &["health", "--checks", "desktop", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_stdout(&output);
    let issues = report["issues"].as_array().expect("issues");

    let accessibility = issues
        .iter()
        .find(|i| i["id"] == "desktop.accessibility-grant-missing")
        .unwrap_or_else(|| panic!("no accessibility issue: {report}"));
    let summary = accessibility["summary"].as_str().unwrap();
    assert!(summary.contains("Agent Harbor"), "{summary}");
    assert_no_terminal_name(summary);
    assert_eq!(
        accessibility["fix"]["action"], "fix-accessibility",
        "{report}"
    );
    assert_eq!(
        accessibility["fix"]["argv"],
        json!(["ah", "health", "fix-accessibility"]),
        "{report}"
    );
    assert_eq!(accessibility["fix"]["interactive"], true, "{report}");
    assert_eq!(accessibility["fix"]["privileged"], false, "{report}");

    let screen = issues
        .iter()
        .find(|i| i["id"] == "desktop.screen-recording-grant-missing")
        .unwrap_or_else(|| panic!("no screen recording issue: {report}"));
    assert_eq!(screen["fix"]["action"], "fix-screen-recording", "{report}");
}

/// An unreachable daemon leaves the grants `unknown`; it is never reported as a
/// denied grant.
#[test]
fn unreachable_daemon_reports_unknown_grants_never_denied() {
    let sandbox = Sandbox::new();
    let script = sandbox.script(json!({ "daemon": "unreachable" }));
    let output = sandbox.ah(Some(&script), &["health", "--checks", "desktop", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_stdout(&output);
    let ids: Vec<&str> = report["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"daemon.unreachable"), "{ids:?}");
    assert!(
        !ids.iter().any(|id| id.contains("grant-missing")),
        "{ids:?}"
    );
    assert_eq!(report["checks"][0]["status"], "unknown", "{report}");
}

/// A check never starts a stopped daemon.
#[test]
fn desktop_check_with_no_daemon_reports_not_running_and_starts_nothing() {
    let sandbox = Sandbox::new();
    let script = sandbox.script(json!({ "daemon": "not-running" }));
    let output = sandbox.ah(Some(&script), &["health", "--checks", "desktop", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_stdout(&output);
    let ids: Vec<&str> = report["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"daemon.not-running"), "{ids:?}");
    let calls = sandbox.calls();
    assert!(
        !has_call(&calls, "start"),
        "the check started the daemon: {calls:?}"
    );
    assert!(
        !has_call(&calls, "request"),
        "the check requested a grant: {calls:?}"
    );
}

// ---------------------------------------------------------------------------
// fix-daemon (D4)
// ---------------------------------------------------------------------------

#[test]
fn fix_daemon_restarts_a_daemon_of_another_build() {
    let sandbox = Sandbox::new();
    let script = sandbox.script(json!({ "daemon": "running", "build": "other" }));
    let output = sandbox.ah(Some(&script), &["health", "fix-daemon", "--yes", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_stdout(&output);
    assert_eq!(report["outcome"], "restarted", "{report}");
    assert_eq!(report["changes"][0]["action"], "restart-daemon", "{report}");
    let names: Vec<String> = sandbox
        .calls()
        .iter()
        .map(|c| c["call"].as_str().unwrap().to_string())
        .collect();
    let stop = names.iter().position(|n| n == "stop");
    let start = names.iter().position(|n| n == "start");
    assert!(
        stop.is_some() && start.is_some() && stop < start,
        "{names:?}"
    );
}

#[test]
fn fix_daemon_is_a_no_op_for_the_current_build() {
    let sandbox = Sandbox::new();
    let script = sandbox.script(json!({ "daemon": "running", "build": "same" }));
    let output = sandbox.ah(Some(&script), &["health", "fix-daemon", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_stdout(&output);
    assert_eq!(report["outcome"], "already-current", "{report}");
    let names: Vec<String> = sandbox
        .calls()
        .iter()
        .map(|c| c["call"].as_str().unwrap().to_string())
        .collect();
    assert!(
        !names.contains(&"stop".to_string()) && !names.contains(&"start".to_string()),
        "{names:?}"
    );
}

/// DMI-AREQ1 decision D6: a daemon of this build that launchd did not start
/// is handed over to one launchd starts (the hot-upgrade hand-over), not
/// stopped, and not reported as current.
#[test]
fn fix_daemon_hands_over_a_current_daemon_launchd_did_not_start() {
    let sandbox = Sandbox::new();
    let script = sandbox.script(json!({ "daemon": "running", "build": "same", "launchd": false }));
    let output = sandbox.ah(Some(&script), &["health", "fix-daemon", "--yes", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_stdout(&output);
    assert_eq!(report["outcome"], "restarted", "{report}");
    assert_eq!(report["changes"][0]["outcome"], "done", "{report}");
    let names: Vec<String> = sandbox
        .calls()
        .iter()
        .map(|c| c["call"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        names,
        vec!["hand-over".to_string()],
        "handed over, nothing stopped: {names:?}"
    );
}

/// Without `--yes` and without a terminal a running daemon is not stopped.
#[test]
fn fix_daemon_without_yes_stops_nothing() {
    let sandbox = Sandbox::new();
    let script = sandbox.script(json!({ "daemon": "running", "build": "other" }));
    let output = sandbox.ah(Some(&script), &["health", "fix-daemon", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!has_call(&sandbox.calls(), "stop"), "{:?}", sandbox.calls());
}

/// With `--json` the explanations stay off stdout, which is one JSON object.
#[test]
fn json_stdout_is_one_object_with_no_question_text() {
    let sandbox = Sandbox::new();
    let script = sandbox.script(json!({
        "daemon": "running", "accessibility": "denied", "screen_recording": "granted",
        "on_request": { "accessibility": "prompt-raised" },
    }));
    let output = sandbox.ah(
        Some(&script),
        &["health", "fix-accessibility", "--json", "--yes"],
    );
    let _ = json_stdout(&output);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("[y/N]"));
}

/// Linux has no desktop grant daemon: `fix-daemon` is not applicable there, as
/// the other fix actions are (`specs/CLI/repo.md` § "ah health fix-daemon": exit
/// codes and JSON follow `fix-accessibility`). It exits 0 and restarts nothing,
/// with or without `--yes`.
#[cfg(target_os = "linux")]
#[test]
fn fix_daemon_is_not_applicable_on_linux() {
    let sandbox = Sandbox::new();
    for args in [
        &["health", "fix-daemon", "--json"][..],
        &["health", "fix-daemon", "--json", "--yes"][..],
    ] {
        let output = sandbox.ah(None, args);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report = json_stdout(&output);
        assert_eq!(report["outcome"], "not-applicable", "{report}");
        assert_eq!(report["changes"], json!([]), "{report}");
    }
}
