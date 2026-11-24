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
        let home = self.root.path().join("home");
        Command::new(assert_cmd::cargo::cargo_bin("ah"))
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
            .stdin(Stdio::null())
            .reliable_output()
            .expect("spawn ah")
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
        ["desktop", "daemon", "proxy-trust", "inbox"],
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
