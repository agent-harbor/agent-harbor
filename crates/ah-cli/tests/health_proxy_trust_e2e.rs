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
        self.run_with(log, label, args, &[])
    }

    /// [`Device::run`] with `env` set besides.
    fn run_with(
        &self,
        log: &mut FailureLog,
        label: &str,
        args: &[&str],
        env: &[(&str, &std::path::Path)],
    ) -> Output {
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
            // Only serve-remote's record tells this `ah` about a credential.
            .env_remove(ah_proxy_ca_custody::CREDENTIALS_DIRECTORY_ENV)
            .env("NO_COLOR", "1")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .envs(env.iter().copied())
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

/// Decision Q62: `serve-remote` loaded its key from the systemd credential
/// (recorded in `ca-key-source.json`). The real `ah` reports the key in the
/// credential and, while the key file the credential was made from remains,
/// names the deletion and the command that reads the credential before it
/// (the record alone deletes nothing); once the file is gone the entry
/// passes.
#[cfg(unix)]
#[test]
fn health_reports_a_serve_remote_key_in_a_systemd_credential() {
    use std::os::unix::fs::PermissionsExt as _;
    let mut log = FailureLog::new(
        SUITE,
        "health_reports_a_serve_remote_key_in_a_systemd_credential",
    );
    let device = Device::new();
    let dir = device.legacy_serve_remote();
    let dir_arg = dir.to_string_lossy().into_owned();

    // What serve-remote does in a unit loading the credential: a stand-in
    // for the unit's credentials directory (0700, the key at 0400).
    let credentials = device.root.path().join("credentials");
    std::fs::create_dir_all(&credentials).expect("mkdir");
    std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let credential = ah_proxy_ca_custody::SystemdCredential::in_dir(&credentials);
    std::fs::copy(dir.join("ca-key.pem"), credential.path()).expect("copy key");
    std::fs::set_permissions(credential.path(), std::fs::Permissions::from_mode(0o400))
        .expect("chmod");
    let state = CaStateDir::new(&dir).with_systemd_credential(Some(credential));
    let ca = state.load(&["localhost".parse().expect("public name")]).expect("load");
    state.record_key_source(&ca).expect("record");

    let args = [
        "health",
        "fix-proxy-trust",
        "--json",
        "--dry-run",
        "--proxy-state-dir",
        dir_arg.as_str(),
    ];
    let output = device.run(&mut log, "fix-proxy-trust with the file left", &args);
    assert_eq!(output.status.code(), Some(1), "see the test log");
    let report: Value = serde_json::from_slice(&output.stdout).expect("JSON on stdout");
    let entry = serve_remote_entry(&report["checks"]);
    assert_eq!(entry["key_storage"], "file", "{entry}");
    let changes = report["changes"].as_array().expect("changes");
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0]["action"], "delete-key-file", "{changes:?}");
    // The record alone is not proof that the credential still holds the
    // key: the deletion is named, with the command that reads the credential.
    assert_eq!(changes[0]["outcome"], "skipped", "{changes:?}");
    assert!(
        changes[0]["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("systemd-run --pty")),
        "{changes:?}"
    );
    assert!(
        dir.join("ca-key.pem").is_file(),
        "a dry run deletes nothing"
    );

    std::fs::remove_file(dir.join("ca-key.pem")).expect("remove the file");
    let output = device.run(
        &mut log,
        "health --json",
        &[
            "health",
            "--json",
            "--proxy-state-dir",
            dir_arg.as_str(),
            "--skip-fs",
            "--skip-browser-profiles",
            "--supported-agents",
            "none",
            "--check-agent-credentials",
            "skip",
        ],
    );
    assert!(output.status.success(), "see the test log");
    let report: Value = serde_json::from_slice(&output.stdout).expect("JSON on stdout");
    let entry = serve_remote_entry(&report["proxy_trust"]);
    assert_eq!(entry["key_storage"], "systemd-credential", "{entry}");
    assert_eq!(entry["problems"], serde_json::json!([]), "{entry}");
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("PRIVATE KEY"),
        "no key material is printed"
    );
}

/// Decision Q102, through the real binary: `fix-proxy-trust --yes` against
/// the debug build's fake macOS context (`AH_TEST_PROXY_TRUST_FAKE_MACOS`:
/// an in-memory key store and scripted trust settings, so nothing reaches
/// this host's keychain, Secret Service or trust store). A trust change
/// nobody can answer the authorization prompt for, or whose prompt is
/// cancelled, exits `1` and says why; a successful one exits `0`.
#[test]
fn fix_proxy_trust_exits_non_zero_when_the_trust_change_fails() {
    let mut log = FailureLog::new(SUITE, "fix_proxy_trust_trust_change_fails");
    let cases = [
        (
            "ssh, another user at the screen",
            r#"{ "session": { "ssh_env": true, "gui_session": false, "console_uid": 502, "user_uid": 501 } }"#,
            Some(1),
            Some("needs-console-user"),
            "the Mac's own screen",
        ),
        (
            "prompt cancelled",
            r#"{ "session": { "gui_session": true, "console_uid": 501, "user_uid": 501 },
                 "trust_error": { "code": -128, "output": "0:180: execution error: User canceled. (-128)" } }"#,
            Some(1),
            Some("authorization-canceled"),
            "was cancelled",
        ),
        (
            "trusted",
            r#"{ "session": { "gui_session": true, "console_uid": 501, "user_uid": 501 } }"#,
            Some(0),
            None,
            "Proxy trust: OK",
        ),
    ];
    for (label, script, code, reason, needle) in cases {
        let device = Device::new();
        let script_path = device.root.path().join("fake-macos-trust.json");
        std::fs::write(&script_path, script).expect("write the script");
        let env = [("AH_TEST_PROXY_TRUST_FAKE_MACOS", script_path.as_path())];

        let human = device.run_with(
            &mut log,
            label,
            &["health", "fix-proxy-trust", "--yes"],
            &env,
        );
        assert_eq!(human.status.code(), code, "{label} (see the test log)");
        let stdout = String::from_utf8_lossy(&human.stdout);
        assert!(stdout.contains(needle), "{label}: see the test log");
        if code == Some(1) {
            assert!(
                stdout.contains("Proxy trust: WARNING"),
                "{label}: see the test log"
            );
            // The reason is the last thing said.
            let last = stdout.trim_end().lines().last().unwrap_or_default();
            assert!(
                last.starts_with("Proxy trust not established:") && last.contains(needle),
                "{label}: see the test log"
            );
        }

        // Again, now with the device CA created by the first run.
        let json = device.run_with(
            &mut log,
            &format!("{label} --json"),
            &["health", "fix-proxy-trust", "--yes", "--json"],
            &env,
        );
        assert_eq!(
            json.status.code(),
            code,
            "{label} --json (see the test log)"
        );
        let report: Value = serde_json::from_slice(&json.stdout).expect("JSON on stdout");
        let changes = report["changes"].as_array().expect("changes");
        let trust = changes
            .iter()
            .find(|change| change["action"] == "trust-ca")
            .unwrap_or_else(|| panic!("{label}: a trust-ca change: {changes:?}"));
        match reason {
            Some(reason) => {
                assert_eq!(trust["outcome"], "failed", "{label}: {trust}");
                assert_eq!(trust["reason"], reason, "{label}: {trust}");
            }
            None => {
                assert_eq!(trust["outcome"], "done", "{label}: {trust}");
                assert!(trust.get("reason").is_none(), "{label}: {trust}");
            }
        }
    }
}
