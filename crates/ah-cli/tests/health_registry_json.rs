// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GA8 / HLTH-AREQ1 (`specs/CLI/repo.md` § "Check registry and issues"): the
//! real `ah` binary runs the registry checks and prints their contract.
//!
//! Hermetic: `HOME`, the XDG directories, the runtime directory, the daemon's
//! PID file and its control socket are all temporary, so no test reaches this
//! host's daemon, keychain or agent credentials. The daemon check is shown to
//! read the PID file only: the control socket is a Unix listener the test owns,
//! and no connection may arrive on it.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

use ah_process_output::ReliableOutput;
use std::collections::BTreeSet;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::Value;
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

    fn pid_file(&self) -> PathBuf {
        self.root.path().join("run/server.pid")
    }

    fn control_sock(&self) -> PathBuf {
        self.root.path().join("run/server.sock")
    }

    fn ah(&self, args: &[&str]) -> Output {
        self.ah_with(args, |_| {})
    }

    /// [`Self::ah`] with the command adjusted by `adjust` before it runs.
    fn ah_with(&self, args: &[&str], adjust: impl FnOnce(&mut Command)) -> Output {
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
            .env("AH_DAEMON_PID_FILE", self.pid_file())
            .env("AH_DAEMON_CONTROL_SOCK", self.control_sock())
            .env_remove("AH_DESKTOP_SUBSTRATE")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null());
        adjust(&mut command);
        command.reliable_output().expect("spawn ah")
    }
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "stdout is not JSON ({error}); status {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn keys(value: &Value) -> BTreeSet<String> {
    value.as_object().expect("an object").keys().cloned().collect()
}

fn issue_ids(value: &Value) -> Vec<String> {
    value["issues"]
        .as_array()
        .expect("issues is an array")
        .iter()
        .map(|issue| issue["id"].as_str().expect("issue id").to_string())
        .collect()
}

/// `--checks` prints exactly `{schemaVersion, checks, issues}`, and each check
/// is `{id, status}`: no credential, agent or file-system key rides along.
#[test]
fn checks_flag_prints_the_registry_contract_and_nothing_else() {
    let sandbox = Sandbox::new();
    let output = sandbox.ah(&["health", "--checks", "desktop", "--json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json(&output);

    let expected: BTreeSet<String> = ["schemaVersion", "checks", "issues"]
        .iter()
        .map(|key| key.to_string())
        .collect();
    assert_eq!(keys(&report), expected, "{report}");
    assert_eq!(report["schemaVersion"], 1, "{report}");

    let checks = report["checks"].as_array().expect("checks is an array");
    assert_eq!(checks.len(), 1, "only the named check runs: {report}");
    assert_eq!(checks[0]["id"], "desktop", "{report}");
    assert!(checks[0]["status"].is_string(), "{report}");
    assert_eq!(
        keys(&checks[0]),
        ["id", "status"].iter().map(|k| k.to_string()).collect()
    );
}

/// `--checks all` runs every registry entry, in registry order.
#[test]
fn checks_all_runs_every_registry_entry() {
    let sandbox = Sandbox::new();
    let output = sandbox.ah(&["health", "--checks", "all", "--json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json(&output);
    let ids: Vec<&str> = report["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .map(|check| check["id"].as_str().expect("id"))
        .collect();
    assert_eq!(
        ids,
        [
            "desktop",
            "daemon",
            "proxy-trust",
            "inbox",
            "automation-host",
            "snapshot-daemon",
            "session-trust"
        ],
        "{report}"
    );
}

/// An unknown check id is a usage error, not an empty run.
#[test]
fn checks_rejects_an_unknown_check_id() {
    let sandbox = Sandbox::new();
    let output = sandbox.ah(&["health", "--checks", "no-such-check", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The full report gains the additive `desktop_automation` and `issues` keys
/// and keeps every existing key.
#[test]
fn full_json_gains_desktop_automation_and_issues_and_keeps_its_keys() {
    let sandbox = Sandbox::new();
    let output = sandbox.ah(&[
        "health",
        "--json",
        "--supported-agents",
        "none",
        "--skip-fs",
        "--skip-browser-profiles",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json(&output);
    for key in [
        "credentials",
        "fuse",
        "environment",
        "local_state",
        "proxy_trust",
        "desktop_automation",
        "issues",
    ] {
        assert!(report.get(key).is_some(), "missing {key}: {report}");
    }
    let section = &report["desktop_automation"];
    for key in ["host", "executionMode", "substrate", "capabilities"] {
        assert!(
            section.get(key).is_some(),
            "desktop_automation.{key}: {section}"
        );
    }
    assert!(report["issues"].is_array(), "{report}");
}

/// `--skip-desktop` omits the desktop section; the issues array stays.
#[test]
fn skip_desktop_omits_the_desktop_section() {
    let sandbox = Sandbox::new();
    let output = sandbox.ah(&[
        "health",
        "--json",
        "--supported-agents",
        "none",
        "--skip-fs",
        "--skip-browser-profiles",
        "--skip-desktop",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json(&output);
    assert!(report.get("desktop_automation").is_none(), "{report}");
    assert!(report["issues"].is_array(), "{report}");
}

/// The desktop check reads the grants from the daemon when there is one, and
/// on Linux it reports the capability entries of this host. Nothing in it
/// starts a daemon: after the run the PID file is still absent.
#[test]
fn desktop_check_never_starts_the_daemon() {
    let sandbox = Sandbox::new();
    let output = sandbox.ah(&["health", "--checks", "desktop", "--json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !sandbox.pid_file().exists(),
        "the check created a daemon PID file"
    );
    assert!(
        !sandbox.control_sock().exists(),
        "the check created a control socket"
    );
}

/// The daemon check compares the PID file with this build and dials nothing.
/// The control socket is a listener owned by the test; no connection may
/// arrive on it.
#[test]
fn daemon_check_reads_the_pid_file_and_connects_to_nothing() {
    let sandbox = Sandbox::new();
    let listener = UnixListener::bind(sandbox.control_sock()).expect("bind the fixture socket");
    listener.set_nonblocking(true).expect("nonblocking");
    // A PID that is not alive: the fixture describes a daemon that is gone.
    let fixture = serde_json::json!({
        "pid": 4_000_000u32,
        "version": "0.0.0-fixture",
        "started_at": "2026-01-01T00:00:00Z",
        "control_sock": sandbox.control_sock(),
    });
    std::fs::write(sandbox.pid_file(), fixture.to_string()).expect("write fixture");

    let output = sandbox.ah(&["health", "--checks", "daemon", "--json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json(&output);
    assert_eq!(report["checks"][0]["id"], "daemon", "{report}");

    assert!(
        listener.accept().is_err(),
        "the daemon check dialled the control socket"
    );
    let still = std::fs::read_to_string(sandbox.pid_file()).expect("the fixture is untouched");
    assert_eq!(
        still,
        fixture.to_string(),
        "the daemon check rewrote the PID file"
    );
    let _ = issue_ids(&report);
}

// ---------------------------------------------------------------------------
// The automation-host check (BPP-M2p; specs/Packaging.md § Package Hierarchy:
// "`ah health` lists the same"). The sandbox's activation store is empty or
// holds a stand-in app, PATH holds only `ldd`, and no display variable is
// set, so the developer's own desktop session and installs cannot decide
// the outcome. The stand-in app is a copy of a real executable given one
// NEEDED entry no host has (patchelf), so the real loader reports it.
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn headless_sandbox_command(sandbox: &Sandbox, command: &mut Command) {
    let bin = sandbox.root.path().join("bin");
    std::fs::create_dir_all(&bin).expect("mkdir bin");
    let ldd = which::which("ldd").expect("ldd on PATH");
    let link = bin.join("ldd");
    if !link.exists() {
        std::os::unix::fs::symlink(ldd, &link).expect("link ldd");
    }
    command
        .env("PATH", &bin)
        .env("AH_ACTIVATION_STORE", sandbox.root.path().join("store"))
        .env_remove("AH_ELECTRON_PATH")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .current_dir(sandbox.root.path());
}

#[cfg(target_os = "linux")]
fn issue<'a>(report: &'a Value, id: &str) -> &'a Value {
    report["issues"]
        .as_array()
        .expect("issues")
        .iter()
        .find(|issue| issue["id"] == id)
        .unwrap_or_else(|| panic!("no {id} issue: {report}"))
}

#[cfg(target_os = "linux")]
#[test]
fn automation_host_check_names_the_missing_app_and_sway() {
    let sandbox = Sandbox::new();
    let output = sandbox.ah_with(
        &["health", "--checks", "automation-host", "--json"],
        |cmd| headless_sandbox_command(&sandbox, cmd),
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json(&output);
    assert_eq!(report["checks"][0]["id"], "automation-host", "{report}");
    assert_eq!(report["checks"][0]["status"], "warning", "{report}");
    let app = issue(&report, "automation-host.app-missing");
    assert!(
        app["detail"].as_str().unwrap().contains("agent-harbor package"),
        "{app}"
    );
    let sway = issue(&report, "automation-host.sway-missing");
    assert!(
        sway["summary"].as_str().unwrap().contains("`sway`"),
        "{sway}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn automation_host_check_names_a_missing_library_and_sway() {
    let patchelf = which::which("patchelf").expect("patchelf on PATH (the dev shell has it)");
    let sandbox = Sandbox::new();
    let app = sandbox
        .root
        .path()
        .join("store/current/opt/agent-harbor/electron/agent-harbor-gui");
    std::fs::create_dir_all(app.parent().unwrap()).expect("mkdir app");
    let ls = std::fs::canonicalize(which::which("ls").expect("ls")).expect("ls path");
    std::fs::copy(ls, &app).expect("copy ls");
    // The store copy is read-only; patchelf rewrites the file in place.
    std::fs::set_permissions(&app, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("chmod app");
    let status = Command::new(patchelf)
        .args(["--add-needed", "libah-test-missing.so.7"])
        .arg(&app)
        .status()
        .expect("patchelf");
    assert!(status.success());

    let output = sandbox.ah_with(
        &["health", "--checks", "automation-host", "--json"],
        |cmd| headless_sandbox_command(&sandbox, cmd),
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json(&output);
    let library = issue(&report, "automation-host.library-missing");
    assert!(
        library["summary"].as_str().unwrap().contains("libah-test-missing.so.7"),
        "{library}"
    );
    issue(&report, "automation-host.sway-missing");
    assert!(
        !issue_ids(&report).contains(&"automation-host.app-missing".to_string()),
        "{report}"
    );
}
