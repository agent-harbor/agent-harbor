// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GA8 / D2 (`specs/CLI/desktop.md` § "ah desktop doctor (deprecated)"): the
//! deprecated alias keeps its stdout and exit status, writes its notice to
//! stderr only, and `--request-permissions` reaches the same grant request as
//! `ah health fix-accessibility`. This test is deleted with the alias in GA9.
//!
//! Linux only for the stdout comparisons: the Linux capability report is the
//! one this host can produce. The request path runs on any platform through
//! the debug-build grant seam (`AH_TEST_HEALTH_FAKE_GRANTS`, see
//! `health_desktop_grants.rs` for its justification).

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

use ah_process_output::ReliableOutput;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use tempfile::TempDir;

// `NOTICE` and `stdout_json` below are used only by the three
// `#[cfg(target_os = "linux")]` tests -- the stdout comparisons the module
// doc explains are Linux-only. Ungated they are dead on every other
// platform, and `-D warnings` makes that `error: could not compile ah-cli
// (test "desktop_doctor_alias")`, which fails the workspace clippy hook and
// so blocks every commit from a macOS worktree, whatever it touched.
#[cfg(target_os = "linux")]
const NOTICE: &str = "ah desktop doctor is deprecated";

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

    fn ah(&self, args: &[&str], fake: Option<PathBuf>) -> Output {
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
            .env("AH_DESKTOP_SUBSTRATE", "native")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null());
        if let Some(path) = fake {
            command.env("AH_TEST_HEALTH_FAKE_GRANTS", path);
        }
        command.reliable_output().expect("spawn ah")
    }

    /// A debug-seam script whose calls are logged to `calls.jsonl`.
    fn fake(&self, mut script: Value) -> (PathBuf, PathBuf) {
        let calls = self.root.path().join("calls.jsonl");
        script["calls_log"] = json!(calls);
        let path = self.root.path().join("grants.json");
        std::fs::write(&path, script.to_string()).expect("write script");
        (path, calls)
    }
}

#[cfg(target_os = "linux")]
fn stdout_json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "stdout is not JSON ({error}):\n{}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

/// The JSON report is unchanged on stdout, exits 0, and the notice is on
/// stderr only.
#[cfg(target_os = "linux")]
#[test]
fn doctor_json_keeps_stdout_and_exit_status_and_notices_on_stderr() {
    let sandbox = Sandbox::new();
    let output = sandbox.ah(&["desktop", "doctor", "--json"], None);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = stdout_json(&output);
    assert_eq!(report["substrate"], "native", "{report}");
    for key in ["host", "executionMode", "capabilities"] {
        assert!(report.get(key).is_some(), "{report}");
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("deprecated"),
        "the notice reached stdout: {stdout}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(NOTICE), "no notice on stderr: {stderr}");
    assert!(
        stderr.contains("ah health"),
        "the notice does not name ah health: {stderr}"
    );
}

/// The text report keeps its stdout and the notice is on stderr.
#[cfg(target_os = "linux")]
#[test]
fn doctor_text_keeps_stdout_and_notices_on_stderr() {
    let sandbox = Sandbox::new();
    let output = sandbox.ah(&["desktop", "doctor"], None);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Desktop Automation Doctor"), "{stdout}");
    assert!(!stdout.contains(NOTICE), "{stdout}");
    assert!(String::from_utf8_lossy(&output.stderr).contains(NOTICE));
}

/// The alias's `desktop_automation` section equals `ah health`'s, the same check
/// run through the same registry (D2: "runs the same desktop check").
#[cfg(target_os = "linux")]
#[test]
fn doctor_json_equals_the_health_desktop_section() {
    let sandbox = Sandbox::new();
    let doctor = stdout_json(&sandbox.ah(&["desktop", "doctor", "--json"], None));
    let health = sandbox.ah(
        &[
            "health",
            "--json",
            "--supported-agents",
            "none",
            "--skip-fs",
            "--skip-browser-profiles",
        ],
        None,
    );
    let health = stdout_json(&health);
    assert_eq!(
        health["desktop_automation"], doctor,
        "the two surfaces disagree"
    );
}

/// `--request-permissions` raises the same request `ah health fix-accessibility`
/// does, through the same grant service, and says so on stderr.
#[test]
fn request_permissions_reaches_the_fix_accessibility_request() {
    let sandbox = Sandbox::new();
    let (script, calls) = sandbox.fake(json!({
        "daemon": "running", "eligible": true, "accessibility": "denied", "screen_recording": "granted",
        "on_request": { "accessibility": "prompt-raised" },
    }));
    let output = sandbox.ah(
        &["desktop", "doctor", "--request-permissions"],
        Some(script),
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("fix-accessibility"), "{stderr}");
    let log = std::fs::read_to_string(calls).unwrap_or_default();
    let requests: Vec<&str> = log.lines().filter(|line| line.contains("\"request\"")).collect();
    assert_eq!(requests.len(), 1, "{log}");
    assert!(requests[0].contains("accessibility"), "{log}");
}
