// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RLP-AREQ4 (`specs/Remote-LLM-Proxy.md`): the real `ah` binary reports a
//! proxy CA key kept in a file, and `ah health fix-proxy-trust` without a
//! terminal or with `--dry-run` explains the repair, changes nothing and
//! exits `1` (`specs/CLI/repo.md` § ah health fix-proxy-trust).
//!
//! Linux only, and isolated from the host: `HOME`, the XDG directories and
//! the runtime directory are temporary and no session bus is reachable, so
//! the binary can never reach this host's Secret Service (it then behaves as
//! on a host without one). The macOS paths are covered by the throwaway
//! keychain tests of `ah-macos-keychain` and `ah-proxy-ca-custody`, and the
//! repair logic by the fakes of `ah_cli::health::proxy_trust`.

#![cfg(target_os = "linux")]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

use std::path::PathBuf;
use std::process::{Command, Output};

use llm_api_proxy::remote::CaStateDir;
use serde_json::Value;
use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

const SUITE: &str = "health-proxy-trust";

struct Device {
    root: TempDir,
}

impl Device {
    fn new() -> Self {
        let device = Self {
            root: TempDir::new().expect("device tempdir"),
        };
        std::fs::create_dir_all(device.home()).expect("mkdir home");
        std::fs::create_dir_all(device.root.path().join("run")).expect("mkdir run");
        device
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    /// A `serve-remote` state directory as an earlier version left it: the
    /// key in `ca-key.pem`.
    fn legacy_serve_remote(&self) -> PathBuf {
        let dir = self.root.path().join("serve-remote");
        CaStateDir::new(&dir)
            .load_or_generate(&["localhost".parse().expect("public name")])
            .expect("legacy CA");
        dir
    }

    fn llm_proxy_state(&self) -> PathBuf {
        self.home().join(".local/state/agent-harbor/llm-proxy")
    }

    fn run(&self, log: &mut FailureLog, label: &str, args: &[&str]) -> Output {
        let home = self.home();
        let output = Command::new(assert_cmd::cargo::cargo_bin("ah"))
            .args(args)
            .env("AH_HOME", &home)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_RUNTIME_DIR", self.root.path().join("run"))
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env("NO_COLOR", "1")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .stdin(std::process::Stdio::null())
            .output()
            .expect("spawn ah");
        log.output(label, &output);
        output
    }
}

fn serve_remote_entry(checks: &Value) -> &Value {
    checks
        .as_array()
        .expect("an array of checks")
        .iter()
        .find(|check| check["ca"] == "serve-remote")
        .expect("a serve-remote entry")
}

#[test]
fn fix_proxy_trust_without_a_terminal_explains_and_changes_nothing() {
    let mut log = FailureLog::new(SUITE, "fix_proxy_trust_without_a_terminal");
    let device = Device::new();
    let dir = device.legacy_serve_remote();
    let dir_arg = dir.to_string_lossy().into_owned();

    for (label, extra) in [("no terminal", None), ("dry run", Some("--dry-run"))] {
        let mut args = vec![
            "health",
            "fix-proxy-trust",
            "--json",
            "--proxy-state-dir",
            &dir_arg,
        ];
        args.extend(extra);
        let output = device.run(&mut log, label, &args);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{label}: a failing check exits 1 (see the test log)"
        );
        let report: Value = serde_json::from_slice(&output.stdout).expect("JSON on stdout");
        let entry = serve_remote_entry(&report["checks"]);
        assert_eq!(entry["key_storage"], "file", "{label}: {entry}");
        assert!(
            entry["problems"].as_array().is_some_and(|problems| !problems.is_empty()),
            "{label}: {entry}"
        );
        let changes = report["changes"].as_array().expect("changes");
        assert!(
            changes.iter().any(|change| change["action"] == "move-key-to-os-store"
                && change["outcome"] == "skipped"),
            "{label}: {changes:?}"
        );
        assert!(
            changes.iter().all(|change| change["outcome"] == "skipped"),
            "{label}: {changes:?}"
        );
        assert!(
            dir.join("ca-key.pem").is_file(),
            "{label}: the key file is untouched"
        );
        assert!(
            !device.llm_proxy_state().join("device-ca").exists(),
            "{label}: no device CA on Linux"
        );
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !text.contains("PRIVATE KEY"),
            "{label}: no key material is printed"
        );
    }
}

#[test]
fn health_reports_a_proxy_ca_key_in_a_file_and_names_the_repair() {
    let mut log = FailureLog::new(SUITE, "health_reports_a_proxy_ca_key_in_a_file");
    let device = Device::new();
    let dir = device.legacy_serve_remote();
    let dir_arg = dir.to_string_lossy().into_owned();
    let common = [
        "health",
        "--proxy-state-dir",
        dir_arg.as_str(),
        "--skip-fs",
        "--skip-browser-profiles",
        "--supported-agents",
        "none",
        "--check-agent-credentials",
        "skip",
    ];

    let mut json_args = common.to_vec();
    json_args.push("--json");
    let output = device.run(&mut log, "health --json", &json_args);
    assert!(
        output.status.success(),
        "proxy trust never changes the exit status (see the test log)"
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("JSON on stdout");
    let entry = serve_remote_entry(&report["proxy_trust"]);
    assert_eq!(entry["key_storage"], "file", "{entry}");
    assert_eq!(entry["name_constrained"], true, "{entry}");
    assert_eq!(entry["trusted"], Value::Null, "{entry}");

    let output = device.run(&mut log, "health", &common);
    assert!(output.status.success(), "see the test log");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("Proxy trust: WARNING"), "see the test log");
    assert!(
        text.contains("ah health fix-proxy-trust"),
        "see the test log"
    );
}
