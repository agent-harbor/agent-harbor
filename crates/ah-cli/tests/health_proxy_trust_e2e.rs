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

use ah_process_output::ReliableOutput;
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
            .reliable_output()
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

/// Decisions Q102 and Q107, through the real binary: `fix-proxy-trust --yes`
/// against the debug build's fake macOS context
/// (`AH_TEST_PROXY_TRUST_FAKE_MACOS`: an in-memory key store and a scripted
/// `security` tool, so nothing reaches this host's keychain, Secret Service
/// or trust store). The trust change goes through the real mechanism: the
/// scripted `security` logs every argv it is given. A trust change nobody
/// can answer the authorization for, one macOS could not present the dialog
/// for, or one whose dialog is cancelled exits `1` and says why; a
/// successful one exits `0`.
#[test]
fn fix_proxy_trust_exits_non_zero_when_the_trust_change_fails() {
    let mut log = FailureLog::new(SUITE, "fix_proxy_trust_trust_change_fails");
    let at_the_screen =
        r#""session": { "gui_session": true, "console_uid": 501, "user_uid": 501 }"#;
    let cases = [
        (
            "ssh, another user at the screen",
            r#""session": { "ssh_env": true, "gui_session": false, "console_uid": 502, "user_uid": 501 }"#
                .to_string(),
            Some(1),
            Some("needs-console-user"),
            "the Mac's own screen",
        ),
        (
            "no user interaction was possible",
            format!(
                r#"{at_the_screen}, "trust_settings_error": "SecTrustSettingsSetTrustSettings: The authorization was denied since no user interaction was possible.""#
            ),
            Some(1),
            Some("interaction-not-possible"),
            "could not present the macOS trust-settings authorization",
        ),
        (
            "dialog cancelled",
            format!(
                r#"{at_the_screen}, "trust_settings_error": "SecTrustSettingsSetTrustSettings: The authorization was canceled by the user.""#
            ),
            Some(1),
            Some("authorization-canceled"),
            "was cancelled",
        ),
        (
            "trusted",
            at_the_screen.to_string(),
            Some(0),
            None,
            "Proxy trust: OK",
        ),
    ];
    for (label, script, code, reason, needle) in cases {
        let device = Device::new();
        let command_log = device.root.path().join("security-commands.jsonl");
        let script = format!(
            r#"{{ {script}, "command_log": {} }}"#,
            serde_json::to_string(&command_log).expect("path as JSON")
        );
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

        // The commands: `security` itself, as this user, the admin domain,
        // the login keychain, each word one argument; none at all when the
        // session cannot answer the dialog.
        let commands: Vec<Vec<String>> = std::fs::read_to_string(&command_log)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("an argv per line"))
            .collect();
        log.note(&format!("{label}: security commands {commands:?}"));
        if reason == Some("needs-console-user") {
            assert!(commands.is_empty(), "{label}: see the test log");
        } else {
            let add = commands
                .iter()
                .find(|argv| argv.get(1).is_some_and(|word| word == "add-trusted-cert"))
                .unwrap_or_else(|| panic!("{label}: no add-trusted-cert, see the test log"));
            assert_eq!(
                add[..add.len() - 1],
                [
                    "/usr/bin/security",
                    "add-trusted-cert",
                    "-d",
                    "-r",
                    "trustRoot",
                    "-p",
                    "ssl",
                    "-k",
                    "/Users/fake/Library/Keychains/login.keychain-db",
                ],
                "{label}"
            );
            assert!(
                commands.iter().all(|argv| argv[0] == "/usr/bin/security"),
                "{label}: only security runs, never sudo or osascript (see the test log)"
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

// ---- Decision Q105: the server's CA report is unavailable ----------------

/// A stand-in for the vouching server that answers every request with
/// `answer` (a complete HTTP response), the way a server whose WebUI catches
/// unknown paths answers with its page. Returns its base URL; the listener
/// thread lives as long as the test process.
fn stub_server(answer: String) -> String {
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind the stub server");
    let address = listener.local_addr().expect("stub address");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut request = [0_u8; 8192];
            let _ = stream.read(&mut request);
            let _ = stream.write_all(answer.as_bytes());
        }
    });
    format!("http://{address}")
}

fn http_answer(media_type: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {media_type}\r\nContent-Length: {}\r\nConnection: \
         close\r\n\r\n{body}",
        body.len()
    )
}

/// The page a WebUI's SPA fallback serves for an unknown path.
const SPA_PAGE: &str = "<!doctype html><html><head><title>Agent Harbor</title></head>\
                        <body><div id=\"app\"></div></body></html>";

/// A remote proxy CA: its PEM file and fingerprint.
struct RemoteCaFile {
    pem: String,
    sha256: String,
    path: PathBuf,
}

fn remote_ca_file(device: &Device, name: &str) -> RemoteCaFile {
    use llm_api_proxy::remote::ca;
    let names: Vec<ca::PublicName> = vec!["proxy.example.com".parse().expect("name")];
    let pem = ca::generate("Agent Harbor Remote LLM Proxy CA", &names).expect("CA").cert_pem;
    let sha256 = ca::inspect(&pem).expect("inspect").sha256;
    let path = device.root.path().join(format!("{name}.pem"));
    std::fs::write(&path, &pem).expect("write the CA");
    RemoteCaFile { pem, sha256, path }
}

/// A device enrolled with a remote LLM proxy vouched for by the server at
/// `server_url`, which Agent Harbor trusted `earlier` for, and which last
/// verified `cached` against the server's report (when given). Returns the
/// fake macOS script, under which every given CA starts trusted.
fn enrolled_device(
    device: &Device,
    server_url: &str,
    earlier: &RemoteCaFile,
    cached: Option<&RemoteCaFile>,
) -> PathBuf {
    use ah_cli::health::proxy_trust::CaRole;
    use ah_cli::health::proxy_trust::record::TrustRecord;
    use sha2::Digest as _;

    let key_file = device.root.path().join("server.apikey");
    std::fs::write(&key_file, "stub-api-key").expect("key file");
    std::fs::write(
        device.home().join("config.toml"),
        format!(
            "[servers.home]\nurl = \"{server_url}\"\nauth_mode = \"api_key\"\napi_key_file = \
             \"{}\"\nenabled = true\n\n[enrollment]\nstate-dir = \"{}\"\n\n[llm-proxy]\nurl = \
             \"https://proxy.example.com:18443\"\nserver = \"home\"\n",
            key_file.display(),
            device.root.path().join("enrollment-state").display()
        ),
    )
    .expect("config.toml");

    let state = device.llm_proxy_state();
    let mut record = TrustRecord::default();
    record.add(CaRole::Remote, &earlier.sha256, &earlier.pem);
    let mut trusted = vec![earlier.path.clone()];
    if let Some(cached) = cached {
        // The client's cache of the server's verified CA: one directory per
        // vouching server, named by the start of its URL's SHA-256.
        let key = hex::encode(sha2::Sha256::digest(server_url.as_bytes()));
        let dir = state.join(&key[..16]);
        std::fs::create_dir_all(&dir).expect("mkdir the cache");
        std::fs::write(dir.join("proxy-ca.pem"), &cached.pem).expect("cache the CA");
        record.add(CaRole::Remote, &cached.sha256, &cached.pem);
        trusted.push(cached.path.clone());
    }
    record.save(&TrustRecord::path_in(&state)).expect("trust record");

    let script = serde_json::json!({
        "session": { "gui_session": true, "console_uid": 501, "user_uid": 501 },
        "trusted": trusted,
        "command_log": security_command_log(device),
    });
    let script_path = device.root.path().join("fake-macos-trust.json");
    std::fs::write(&script_path, script.to_string()).expect("write the script");
    script_path
}

/// The file the scripted `security` of [`enrolled_device`] logs each argv to.
fn security_command_log(device: &Device) -> PathBuf {
    device.root.path().join("security-commands.jsonl")
}

/// The `security` commands the repair ran on `device`, one argv each.
fn security_commands(device: &Device) -> Vec<Vec<String>> {
    std::fs::read_to_string(security_command_log(device))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).expect("an argv per line"))
        .collect()
}

fn entry_for<'a>(checks: &'a Value, sha256: &str) -> Option<&'a Value> {
    checks.as_array()?.iter().find(|check| check["sha256"] == sha256)
}

fn has_change(report: &Value, action: &str) -> bool {
    report["changes"]
        .as_array()
        .is_some_and(|changes| changes.iter().any(|change| change["action"] == action))
}

/// The fleet regression: the server answers the CA report with its WebUI's
/// page. A remote CA Agent Harbor trusted earlier is not called replaced,
/// its trust is not offered for removal, the operator is told the report is
/// unavailable and why, and a run that had nothing else to fix exits `0`.
#[test]
fn an_unavailable_ca_report_keeps_the_trusted_remote_ca() {
    let mut log = FailureLog::new(
        SUITE,
        "an_unavailable_ca_report_keeps_the_trusted_remote_ca",
    );
    let hub = stub_server(http_answer("text/html; charset=utf-8", SPA_PAGE));
    let health = [
        "health",
        "--skip-fs",
        "--skip-browser-profiles",
        "--supported-agents",
        "none",
        "--check-agent-credentials",
        "skip",
    ];

    // The device never verified the CA it trusted (the operator's report).
    {
        let device = Device::new();
        let earlier = remote_ca_file(&device, "earlier");
        let script = enrolled_device(&device, &hub, &earlier, None);
        let env = [("AH_TEST_PROXY_TRUST_FAKE_MACOS", script.as_path())];

        let mut json_args = health.to_vec();
        json_args.push("--json");
        let output = device.run_with(&mut log, "health --json", &json_args, &env);
        assert!(output.status.success(), "see the test log");
        let report: Value = serde_json::from_slice(&output.stdout).expect("JSON");
        let entry = entry_for(&report["proxy_trust"], &earlier.sha256)
            .unwrap_or_else(|| panic!("the earlier CA is listed: see the test log"));
        assert!(entry.get("stale").is_none(), "not stale: {entry}");
        assert_eq!(entry["trusted"], true, "{entry}");
        assert!(
            entry["report_unavailable"].as_str().is_some_and(|reason| !reason.is_empty()),
            "{entry}"
        );
        let output = device.run_with(&mut log, "health", &health, &env);
        assert!(output.status.success(), "see the test log");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(!text.contains("(stale)"), "see the test log");
        assert!(
            text.contains("the server's CA report is unavailable ("),
            "see the test log"
        );

        let output = device.run_with(
            &mut log,
            "fix-proxy-trust --dry-run --json",
            &["health", "fix-proxy-trust", "--dry-run", "--json"],
            &env,
        );
        let report: Value = serde_json::from_slice(&output.stdout).expect("JSON");
        assert!(!has_change(&report, "untrust-stale-ca"), "see the test log");
        let entry = entry_for(&report["checks"], &earlier.sha256)
            .unwrap_or_else(|| panic!("the earlier CA is listed: see the test log"));
        assert!(entry.get("stale").is_none(), "{entry}");
        assert!(
            entry["report_unavailable"]
                .as_str()
                .is_some_and(|reason| reason.contains("text/html")),
            "{entry}"
        );
    }

    // The device verified a newer CA; the server cannot confirm it now.
    let device = Device::new();
    let earlier = remote_ca_file(&device, "earlier");
    let current = remote_ca_file(&device, "current");
    let script = enrolled_device(&device, &hub, &earlier, Some(&current));
    let env = [("AH_TEST_PROXY_TRUST_FAKE_MACOS", script.as_path())];
    let output = device.run_with(
        &mut log,
        "fix-proxy-trust --yes",
        &["health", "fix-proxy-trust", "--yes"],
        &env,
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("the server's CA report is unavailable (")
            && text.contains("text/html")
            && text.contains("Its trust is kept"),
        "see the test log"
    );
    assert!(!text.contains("Remove the trust"), "see the test log");
    assert_eq!(
        output.status.code(),
        Some(0),
        "nothing else needed fixing (see the test log)"
    );
    // No WARNING: that goes with exit 1 (decision Q102).
    assert!(
        text.contains("Proxy trust: OK, but the server's CA report is unavailable"),
        "see the test log"
    );

    let output = device.run_with(
        &mut log,
        "fix-proxy-trust --yes --json",
        &["health", "fix-proxy-trust", "--yes", "--json"],
        &env,
    );
    assert_eq!(output.status.code(), Some(0), "see the test log");
    let report: Value = serde_json::from_slice(&output.stdout).expect("JSON");
    assert!(!has_change(&report, "untrust-stale-ca"), "see the test log");
    // Nothing reached the trust settings or the login keychain (decisions
    // Q105 and Q107).
    let commands = security_commands(&device);
    log.note(&format!("security commands {commands:?}"));
    assert!(
        !commands.iter().any(|argv| argv
            .get(1)
            .is_some_and(|word| word == "remove-trusted-cert" || word == "delete-certificate")),
        "no removal command ran: see the test log"
    );
}

/// A valid report naming another CA still marks the CA trusted earlier
/// stale, and `--yes` removes its trust.
#[test]
fn a_valid_ca_report_naming_another_ca_removes_the_stale_trust() {
    let mut log = FailureLog::new(SUITE, "a_valid_ca_report_naming_another_ca");
    let device = Device::new();
    let earlier = remote_ca_file(&device, "earlier");
    let current = remote_ca_file(&device, "current");
    let registration = serde_json::json!({
        "url": "https://proxy.example.com:18443",
        "sha256": current.sha256,
        "not_after": "2027-10-29T00:00:00Z",
        "rotated_at": "2026-10-01T00:00:00Z",
        "name_constraints": { "permitted_dns": ["proxy.example.com"] },
        "updated_at": "2026-10-01T00:00:00Z",
    });
    let hub = stub_server(http_answer("application/json", &registration.to_string()));
    let script = enrolled_device(&device, &hub, &earlier, Some(&current));
    let env = [("AH_TEST_PROXY_TRUST_FAKE_MACOS", script.as_path())];

    let output = device.run_with(
        &mut log,
        "fix-proxy-trust --dry-run --json",
        &["health", "fix-proxy-trust", "--dry-run", "--json"],
        &env,
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("JSON");
    let entry = entry_for(&report["checks"], &earlier.sha256)
        .unwrap_or_else(|| panic!("the earlier CA is listed: see the test log"));
    assert_eq!(entry["stale"], true, "{entry}");
    assert!(has_change(&report, "untrust-stale-ca"), "see the test log");

    let output = device.run_with(
        &mut log,
        "fix-proxy-trust --yes --json",
        &["health", "fix-proxy-trust", "--yes", "--json"],
        &env,
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("JSON");
    let untrust = report["changes"]
        .as_array()
        .and_then(|changes| changes.iter().find(|change| change["action"] == "untrust-stale-ca"))
        .unwrap_or_else(|| panic!("a removal: see the test log"));
    assert_eq!(untrust["outcome"], "done", "{untrust}");
    assert_eq!(untrust["sha256"], earlier.sha256.as_str(), "{untrust}");
    assert_eq!(output.status.code(), Some(0), "see the test log");

    // The removal ran `security` as the user: the admin-domain trust
    // setting, then the login keychain's copy of exactly that CA, by its
    // SHA-1 (decision Q107).
    let commands = security_commands(&device);
    log.note(&format!("security commands {commands:?}"));
    let earlier_sha1 = ah_cli::health::proxy_trust::system_trust::sha1_hex(
        &ah_cli::health::proxy_trust::pem_to_der(&earlier.pem).expect("DER"),
    );
    assert!(
        commands.iter().all(|argv| argv[0] == "/usr/bin/security"),
        "only security runs: see the test log"
    );
    assert!(
        commands.iter().any(|argv| argv.get(1..3)
            == Some(&["remove-trusted-cert".to_string(), "-d".to_string()][..])),
        "the trust setting is removed: see the test log"
    );
    let deletions: Vec<&Vec<String>> = commands
        .iter()
        .filter(|argv| argv.get(1).is_some_and(|word| word == "delete-certificate"))
        .collect();
    let expected = vec![
        "/usr/bin/security".to_string(),
        "delete-certificate".to_string(),
        "-Z".to_string(),
        earlier_sha1,
        "/Users/fake/Library/Keychains/login.keychain-db".to_string(),
    ];
    assert_eq!(
        deletions,
        [&expected],
        "exactly the stale CA is deleted, from the login keychain (see the test log)"
    );
}
