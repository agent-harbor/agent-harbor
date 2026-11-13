// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah breakage-reports` (`specs/Breakage-Ingestion-API.md`
//! § `ah breakage-reports`, § Retention and deletion), milestone BI5b.
//!
//! Every case runs the real `ah` binary in a namespace of its own
//! (`common/private_daemon.rs`: `AH_HOME`, the pid file, the sockets, plus
//! `HOME` and the XDG directories), so the developer's own configuration,
//! state directory and daemon are never read or touched. The configuration
//! is a real `$AH_HOME/config.toml`, the installation file and the local log
//! are real files in `$XDG_STATE_HOME/agent-harbor/breakage-reports`, and no
//! daemon is started: `enable` and `disable` talk to the ingest endpoint
//! directly and never start one.
//!
//! # Mocks
//!
//! The ingest service is the loopback fixture server of BI5
//! (`crates/ah-breakage-report/tests/client_common/mod.rs`, included here by
//! path): `agent-harbor` crates may not depend on the `platform` service
//! (spec § Placement), so a small HTTP server on a real loopback socket
//! answers the registration (`201` with a token assembled at run time from a
//! seeded generator) and the deletion (`204`), and applies the real
//! validator to any report. Its justification is in that file's header; the
//! real-service leg is BI7. Nothing else is replaced.
//!
//! **The administrator's pin.** The system configuration path is fixed per
//! platform (`/etc/agent-harbor/config.toml`, …) and has no override, and a
//! test must not write it. `config-core` registers an `enforced` array from
//! every layer through the same code (`enforcement_from_layer`; the lowest
//! pinner wins), and `ah breakage-reports` reads the resulting
//! `Provenance::enforced` set exactly as `ah daemon remote-tasks` does, so
//! the pin is declared in the user file here. What is tested is the refusal
//! for a pinned `enabled = false`, not which file declared it.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
#[path = "../../ah-breakage-report/tests/client_common/mod.rs"]
mod client_common;
#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ah_breakage_report::client::{LocalLog, LogOutcome};
use client_common::{Fixture, INSTALLATION_SELF_PATH, INSTALLATIONS_PATH, ManualTimer, hour};
use failure_log::FailureLog;
use private_daemon::PrivateDaemon;
use serde_json::Value;

/// The refusal `run_remote_tasks` gives for an enforced key.
const ENFORCED_MESSAGE: &str =
    "cannot change 'breakage-reports.enabled': it is enforced by system configuration";

/// One namespace: the configuration, the state directory, a transcript of
/// every command's output.
struct Namespace {
    root: tempfile::TempDir,
    daemon: PrivateDaemon,
    log: FailureLog,
    transcript: String,
}

impl Namespace {
    fn new(name: &str) -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let home = root.path().join("ah");
        std::fs::create_dir_all(&home).expect("AH_HOME");
        Self {
            daemon: PrivateDaemon::new(&home),
            root,
            log: FailureLog::new("breakage_reports_cli", name),
            transcript: String::new(),
        }
    }

    fn config_path(&self) -> PathBuf {
        self.daemon.home().join("config.toml")
    }

    fn write_config(&self, text: &str) {
        std::fs::write(self.config_path(), text).expect("write the user configuration");
    }

    fn config(&self) -> toml::Value {
        let text = std::fs::read_to_string(self.config_path()).expect("read the configuration");
        text.parse().expect("valid TOML")
    }

    fn state_dir(&self) -> PathBuf {
        self.root.path().join("xdg-state/agent-harbor/breakage-reports")
    }

    fn installation_file(&self) -> PathBuf {
        self.state_dir().join("installation.json")
    }

    /// `ah <args>` in this namespace.
    async fn ah(&mut self, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        self.daemon.configure(&mut command);
        let root = self.root.path();
        command
            .current_dir(root)
            .env("HOME", root.join("h"))
            .env("XDG_CONFIG_HOME", root.join("xdg-config"))
            .env("XDG_STATE_HOME", root.join("xdg-state"))
            .env("XDG_DATA_HOME", root.join("xdg-data"))
            .env("XDG_CACHE_HOME", root.join("xdg-cache"))
            .env_remove("AH_DISABLE_BREAKAGE_REPORTS")
            .env_remove("DO_NOT_TRACK")
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("ALL_PROXY")
            .env("RUST_LOG", "debug")
            .args(args);
        let output = tokio::task::spawn_blocking(move || command.reliable_output())
            .await
            .expect("join")
            .expect("run ah");
        let label = format!("ah {}", args.join(" "));
        self.log.output(&label, &output);
        self.transcript.push_str(&String::from_utf8_lossy(&output.stdout));
        self.transcript.push_str(&String::from_utf8_lossy(&output.stderr));
        output
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("stdout is not JSON ({error}): {}", stdout(output)))
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_bi5b_cli_enable_refused_when_enforced() {
    let timer = ManualTimer::at(hour("2026-10-23T14:00:00Z"));
    let fixture = Fixture::start(timer).await;
    let mut ns = Namespace::new("test_bi5b_cli_enable_refused_when_enforced");
    ns.write_config(&format!(
        "enforced = [\"breakage-reports.enabled\"]\n\n[breakage-reports]\nenabled = false\n\
         endpoint = \"{}\"\n",
        fixture.endpoint()
    ));
    let before = std::fs::read_to_string(ns.config_path()).expect("config");

    let output = ns.ah(&["breakage-reports", "enable", "--yes"]).await;
    assert!(
        !output.status.success(),
        "enable must fail: {}",
        stdout(&output)
    );
    assert!(
        stderr(&output).contains(ENFORCED_MESSAGE),
        "the enforced-by-system message: {}",
        stderr(&output)
    );
    assert!(!ns.installation_file().exists(), "no receipt is written");
    assert!(
        fixture.requests().is_empty(),
        "no registration is attempted"
    );
    assert_eq!(
        std::fs::read_to_string(ns.config_path()).expect("config"),
        before,
        "the configuration is not written"
    );

    let output = ns.ah(&["--json", "breakage-reports", "status"]).await;
    assert!(output.status.success(), "status: {}", stderr(&output));
    let status = json(&output);
    assert_eq!(status["state"], "off");
    assert_eq!(status["reason"], "enforced_off", "{status}");
    assert_eq!(status["enabled_enforced"], true);
    assert_eq!(status["consent"], Value::Null);
    assert_eq!(status["daemon"]["reachable"], false);

    // Positive control: the same namespace without the pin enables.
    ns.write_config(&format!(
        "[breakage-reports]\nendpoint = \"{}\"\n",
        fixture.endpoint()
    ));
    let output = ns.ah(&["breakage-reports", "enable", "--yes"]).await;
    assert!(
        output.status.success(),
        "unpinned enable: {}",
        stderr(&output)
    );
    assert!(ns.installation_file().exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_bi5b_cli_enable_disable_round_trip() {
    let timer = ManualTimer::at(hour("2026-10-23T14:00:00Z"));
    let mut fixture = Fixture::start(timer).await;
    let mut ns = Namespace::new("test_bi5b_cli_enable_disable_round_trip");
    ns.write_config(&format!(
        "[breakage-reports]\nendpoint = \"{}\"\n",
        fixture.endpoint()
    ));

    // Off before consent.
    let output = ns.ah(&["--json", "breakage-reports", "status"]).await;
    assert_eq!(
        json(&output)["reason"],
        "not_enabled",
        "{}",
        stdout(&output)
    );

    // Without --yes and without a terminal, nothing happens.
    let output = ns.ah(&["breakage-reports", "enable"]).await;
    assert!(
        !output.status.success(),
        "no confirmation: {}",
        stdout(&output)
    );
    assert!(
        stdout(&output).contains("Send breakage reports?"),
        "the consent text is shown"
    );
    assert!(!ns.installation_file().exists());
    assert!(fixture.requests().is_empty());

    // enable --yes: registers, writes the 0600 file with the receipt, sets enabled.
    let output = ns.ah(&["breakage-reports", "enable", "--yes"]).await;
    assert!(output.status.success(), "enable: {}", stderr(&output));
    assert!(
        stdout(&output).contains("Agent Harbor can send breakage reports"),
        "the versioned consent text is shown"
    );
    let registrations: Vec<_> = fixture
        .requests()
        .into_iter()
        .filter(|request| request.path == INSTALLATIONS_PATH)
        .collect();
    assert_eq!(registrations.len(), 1, "one registration");
    assert_eq!(registrations[0].body, b"{\"schema_version\":1}");
    assert_eq!(
        mode(&ns.installation_file()),
        0o600,
        "the credential file is private"
    );
    assert_eq!(mode(&ns.state_dir()), 0o700, "its directory too");
    let record: Value =
        serde_json::from_str(&std::fs::read_to_string(ns.installation_file()).expect("read"))
            .expect("json");
    assert_eq!(record["consent"]["text_version"], 1, "{record:?}");
    assert_eq!(
        ns.config()["breakage-reports"]["enabled"].as_bool(),
        Some(true)
    );

    let output = ns.ah(&["--json", "breakage-reports", "status"]).await;
    let status = json(&output);
    assert_eq!(status["state"], "on", "{status}");
    assert_eq!(status["reason"], Value::Null);
    assert_eq!(status["consent"]["current"], true);

    // A local log line, as the daemon's sender writes it.
    LocalLog::new(ns.state_dir())
        .append(
            hour("2026-10-23T15:00:00Z"),
            &LogOutcome::Accepted,
            b"{\"schema_version\":1}",
        )
        .expect("append a log line");
    let output = ns.ah(&["breakage-reports", "log"]).await;
    assert!(
        stdout(&output).contains("\"outcome\":\"accepted\""),
        "{}",
        stdout(&output)
    );

    // disable: DELETE self with the token, the file and the log removed,
    // enabled = false.
    let output = ns.ah(&["breakage-reports", "disable"]).await;
    assert!(output.status.success(), "disable: {}", stderr(&output));
    assert!(
        stdout(&output).contains("The installation was deleted on the service."),
        "{}",
        stdout(&output)
    );
    let issued = fixture.issued_tokens();
    let deletions: Vec<_> = fixture
        .requests()
        .into_iter()
        .filter(|request| request.method == "DELETE" && request.path == INSTALLATION_SELF_PATH)
        .collect();
    assert_eq!(deletions.len(), 1, "DELETE self");
    assert_eq!(
        deletions[0].authorization.as_deref(),
        Some(format!("Bearer {}", issued[0]).as_str()),
        "with the installation's token"
    );
    assert!(
        !ns.installation_file().exists(),
        "the credential file is removed"
    );
    assert!(
        !ns.state_dir().join("log.jsonl").exists(),
        "the log is removed"
    );
    assert_eq!(
        ns.config()["breakage-reports"]["enabled"].as_bool(),
        Some(false)
    );

    // Offline: enable again, stop the service, disable.
    let output = ns.ah(&["breakage-reports", "enable", "--yes"]).await;
    assert!(
        output.status.success(),
        "second enable: {}",
        stderr(&output)
    );
    assert!(ns.installation_file().exists());
    let requests_before_stop = fixture.requests().len();
    fixture.stop();
    let output = ns.ah(&["breakage-reports", "disable"]).await;
    assert!(
        output.status.success(),
        "offline disable: {}",
        stderr(&output)
    );
    assert!(
        stdout(&output).contains("The service-side installation was not deleted"),
        "says the service row was not deleted: {}",
        stdout(&output)
    );
    assert!(
        !ns.installation_file().exists(),
        "the local credential is still removed"
    );
    assert_eq!(
        ns.config()["breakage-reports"]["enabled"].as_bool(),
        Some(false)
    );
    assert_eq!(
        fixture.requests().len(),
        requests_before_stop,
        "nothing reached it"
    );

    let output = ns.ah(&["--json", "breakage-reports", "status"]).await;
    assert_eq!(json(&output)["reason"], "not_enabled");

    // The tokens never appear in stdout, stderr, the logs the commands wrote
    // or anything else left in the namespace (the installation file, which
    // holds the token, has been deleted).
    let issued = fixture.issued_tokens();
    assert_eq!(issued.len(), 2);
    let mut scanned = ns.transcript.clone();
    for file in files_under(ns.root.path()) {
        scanned.push_str(&String::from_utf8_lossy(
            &std::fs::read(&file).unwrap_or_default(),
        ));
    }
    let leaks: usize = issued
        .iter()
        .flat_map(|token| token.split('.').skip(1))
        .map(|part| scanned.matches(part).count())
        .sum();
    ns.log.note(&format!(
        "privacy scan: {} bytes of command output and namespace files, {leaks} occurrence(s) \
         of an issued token part",
        scanned.len()
    ));
    assert!(
        ns.transcript.contains("Breakage reporting is disabled."),
        "positive control"
    );
    assert_eq!(
        leaks, 0,
        "an installation token reached the output or a log"
    );
}

/// `preview --example` prints a sample the service accepts at the time it is
/// printed (BI7 review: the spec example's fixed hour, 2026-10-23T14:00:00Z,
/// is refused as `timestamp_out_of_range` from 7 days later). The bytes on
/// stdout are validated by the contract's own validator against the system
/// clock, which is what the service runs on arrival.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_bi7_cli_preview_example_validates_now() {
    use ah_breakage_report::{Clock as _, SystemClock, hour_start, parse_window_start};

    let mut ns = Namespace::new("test_bi7_cli_preview_example_validates_now");
    let before = hour_start(SystemClock.now_unix());
    let plain = ns.ah(&["breakage-reports", "preview", "--example"]).await;
    let json_output = ns.ah(&["--json", "breakage-reports", "preview", "--example"]).await;
    let after = hour_start(SystemClock.now_unix());
    assert!(plain.status.success(), "{}", stderr(&plain));
    assert!(json_output.status.success(), "{}", stderr(&json_output));

    let bytes = plain.stdout.strip_suffix(b"\n").expect("one line").to_vec();
    let validated = ah_breakage_report::validate_report(&bytes)
        .unwrap_or_else(|rejection| panic!("the service would refuse the sample: {rejection}"));
    assert_eq!(
        validated.to_json_bytes().expect("serialize"),
        bytes,
        "canonical bytes"
    );
    let report: Value = serde_json::from_slice(&bytes).expect("JSON");
    let window = parse_window_start(report["window_start"].as_str().expect("window_start"))
        .expect("a whole hour");
    // The two differ only across an hour boundary during the test.
    assert!(
        window == before || window == after,
        "not the current hour: {report}"
    );

    let body = json(&json_output);
    assert_eq!(body["example"], true);
    let reports = body["reports"].as_array().expect("reports");
    assert_eq!(reports.len(), 1);
    ah_breakage_report::validate_report(reports[0].as_str().expect("a string").as_bytes())
        .expect("the --json sample validates too");
}

/// At a fixed time 30 days after the spec example's hour, the sample is
/// dated that hour and still validates; every other member is the spec's
/// example (§ Report contract v1, Example).
#[test]
fn test_bi7_example_report_is_dated_the_hour_it_is_printed_in() {
    use ah_cli::breakage_reports_cmd::example_report_at;

    let spec_hour = hour("2026-10-23T14:00:00Z");
    let later = spec_hour + 30 * 86_400 + 25 * 60;
    let bytes = example_report_at(later).expect("valid 30 days later");
    ah_breakage_report::validate_report_at(&bytes, later).expect("valid at that time");
    let mut report: Value = serde_json::from_slice(&bytes).expect("JSON");
    assert_eq!(report["window_start"], "2026-11-22T14:00:00Z");

    let mut spec: Value =
        serde_json::from_slice(&example_report_at(spec_hour + 600).expect("valid")).expect("JSON");
    assert_eq!(spec["window_start"], "2026-10-23T14:00:00Z");
    // Only the hour differs from the spec example.
    report.as_object_mut().expect("object").remove("window_start");
    spec.as_object_mut().expect("object").remove("window_start");
    assert_eq!(report, spec);
    assert_eq!(report["subsystem"], "account-limits");
    assert_eq!(report["occurrences"], 10);
}

/// Every regular file below `dir`.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                Ok(kind) if kind.is_file() => files.push(entry.path()),
                _ => {}
            }
        }
    }
    files
}
