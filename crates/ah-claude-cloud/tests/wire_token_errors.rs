// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The pure edges of the client's wire types, errors and token source that
//! the unit tests leave open (spec `specs/3rd-Party-Agents/Claude-Code-Web.md`
//! § Verified programmatic surface, "Passkeys and trusted devices"; § Request
//! shapes read from the 2.1.322 binary; § Access token): an epoch number at
//! 10^11, a `duplicate` that is not `true`, how deep the trusted-device
//! refusal is looked for, the redacted `CloudEnv` `Debug`, the read of the
//! process environment, and what a missing credentials file says.
//!
//! # Mocks
//!
//! * The process environment that [`CloudEnv::from_process`] reads is a
//!   child process's: this test binary run again on one ignored test, with an
//!   environment the parent sets. Changing the running test process's own
//!   environment would race the other tests' threads that read it. The child
//!   writes what it read to a file in a temp dir, and its output goes to a
//!   log file there, kept and named on failure.
//! * Credentials files and config dirs are temp dirs, and the token is
//!   invented. No test reads this host's `~/.claude` or its environment.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use ah_claude_cloud::api::{PostEventsAnswer, timestamp_ms};
use ah_claude_cloud::error::trusted_device_refusal;
use ah_claude_cloud::token::{BASE_URL_ENV, CONFIG_DIR_ENV, CREDENTIALS_FILE, OAUTH_TOKEN_ENV};
use ah_claude_cloud::{CloudEnv, TokenSource};
use serde_json::{Value, json};

/// An invented access token, searched for in `Debug` text.
const SECRET: &str = "sk-ant-oat01-CLDM2MARKER-wire-token-errors-0d1e";

/// `timestamp_ms` reads a number below 10^11 as epoch seconds and any other
/// number as epoch milliseconds (its doc comment): 10^11 itself is
/// milliseconds.
#[test]
fn an_epoch_number_from_ten_to_the_eleventh_up_is_milliseconds() {
    assert_eq!(timestamp_ms("99999999999"), Some(99_999_999_999_000));
    assert_eq!(timestamp_ms("100000000000"), Some(100_000_000_000));
}

/// `duplicate` is `true` only for JSON `true`: an explicit `false`, or a
/// value of another type, reads as absent, which means `false`
/// (`PostEventResult::duplicate` and the leniency rule of `api`), so a send
/// the server did not hold is never reported as a safe duplicate.
#[test]
fn duplicate_is_true_only_for_json_true() {
    let answer: PostEventsAnswer = serde_json::from_str(
        r#"{"results":[
            {"sequence_num":1,"duplicate":true},
            {"sequence_num":2,"duplicate":false},
            {"sequence_num":3,"duplicate":"true"},
            {"sequence_num":4,"duplicate":1},
            {"sequence_num":5,"duplicate":null},
            {"sequence_num":6}
        ]}"#,
    )
    .expect("a lenient answer reads");
    let duplicates: Vec<(Option<u64>, bool)> =
        answer.results.iter().map(|r| (r.sequence_num, r.duplicate)).collect();
    assert_eq!(
        duplicates,
        [
            (Some(1), true),
            (Some(2), false),
            (Some(3), false),
            (Some(4), false),
            (Some(5), false),
            (Some(6), false),
        ]
    );
}

/// The trusted-device refusal is recognised in a JSON string value at most
/// four levels deep, inside objects and arrays alike, and not deeper (spec
/// § Passkeys and trusted devices: "a JSON string value (at most four levels
/// deep)").
#[test]
fn trusted_device_refusal_is_read_four_levels_deep_and_no_deeper() {
    for (body, want) in [
        (r#"{"errors":["no_device_proof"]}"#, Some("no_device_proof")),
        (
            r#"{"errors":[{"code":"untrusted_device"}]}"#,
            Some("untrusted_device"),
        ),
        (
            r#"{"a":{"b":{"c":{"d":"untrusted_device"}}}}"#,
            Some("untrusted_device"),
        ),
        (r#"[[[["no_device_proof"]]]]"#, Some("no_device_proof")),
        (r#"{"a":{"b":{"c":{"d":{"e":"untrusted_device"}}}}}"#, None),
        (r#"{"a":{"b":{"c":{"d":["untrusted_device"]}}}}"#, None),
        (r#"[[[[["no_device_proof"]]]]]"#, None),
    ] {
        assert_eq!(trusted_device_refusal(body), want, "{body}");
    }
}

/// `CloudEnv`'s `Debug` shows the facts the token source and the base URL
/// depend on, and that a token is set, but never the token (spec § Access
/// token: the token never appears in `Debug` output).
#[test]
fn cloud_env_debug_shows_its_facts_and_redacts_the_token() {
    let env = CloudEnv {
        oauth_token: Some(SECRET.to_owned()),
        config_dir: Some("/accounts/acct-a".into()),
        home: Some("/home/someone".into()),
        base_url: Some("http://127.0.0.1:9".to_owned()),
    };
    let shown = format!("{env:?}");
    for fact in [
        "[redacted]",
        "/accounts/acct-a",
        "/home/someone",
        "http://127.0.0.1:9",
    ] {
        assert!(shown.contains(fact), "{fact} in {shown}");
    }
    assert!(!shown.contains(SECRET), "{shown}");
}

/// Where the parent asks [`from_process_child`] to write what it read.
const CHILD_REPORT_ENV: &str = "AH_CLAUDE_CLOUD_TEST_FROM_PROCESS_REPORT";

/// `CloudEnv::from_process` reads the process environment (its doc comment;
/// spec § Access token): `CLAUDE_CONFIG_DIR` and `AH_CLAUDE_CLOUD_BASE_URL`
/// when set, and an empty `CLAUDE_CODE_OAUTH_TOKEN` as unset. The read runs
/// in a child process, [`from_process_child`] (see the module's `# Mocks`).
#[test]
fn from_process_reads_the_process_environment() {
    let tmp = tempfile::Builder::new()
        .prefix("ah-claude-cloud-from-process-")
        .tempdir()
        .expect("temp dir");
    let config_dir = tmp.path().join("acct-a");
    let report_path = tmp.path().join("report.json");
    let log_path = tmp.path().join("child.log");
    let log = std::fs::File::create(&log_path).expect("log file");
    let status = Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--ignored", "--exact", "from_process_child"])
        .env(CHILD_REPORT_ENV, &report_path)
        .env(OAUTH_TOKEN_ENV, "")
        .env(CONFIG_DIR_ENV, &config_dir)
        .env(BASE_URL_ENV, "http://127.0.0.1:9")
        .stdin(Stdio::null())
        .stdout(log.try_clone().expect("log handle"))
        .stderr(log)
        .status()
        .expect("run this test binary again");
    if !status.success() || !report_path.is_file() {
        let size = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
        // Keep the log for the developer; a passing run removes it.
        let _ = tmp.keep();
        panic!(
            "the child read failed ({status}); log: {} ({size} bytes)",
            log_path.display()
        );
    }
    let report: Value =
        serde_json::from_str(&std::fs::read_to_string(&report_path).expect("the child's report"))
            .expect("a JSON report");
    assert_eq!(
        report,
        json!({
            "oauth_token_set": false,
            "config_dir": config_dir.display().to_string(),
            "base_url": "http://127.0.0.1:9",
        })
    );
}

/// The child half of [`from_process_reads_the_process_environment`]: reads
/// `CloudEnv::from_process()` and writes what it found (whether a token was
/// read, never a token). It does nothing without the parent's report path,
/// and a normal run skips it.
#[test]
#[ignore = "run as a child process by from_process_reads_the_process_environment"]
fn from_process_child() {
    let Some(report_path) = std::env::var_os(CHILD_REPORT_ENV) else {
        return;
    };
    let env = CloudEnv::from_process();
    let shown = |dir: Option<PathBuf>| dir.map(|d| d.display().to_string());
    let report = json!({
        "oauth_token_set": env.oauth_token.is_some(),
        "config_dir": shown(env.config_dir),
        "base_url": env.base_url,
    });
    std::fs::write(report_path, report.to_string()).expect("write the report");
}

/// A missing credentials file is `login_missing` naming where the token was
/// looked for: `CLAUDE_CODE_OAUTH_TOKEN` and the file (`CloudError::
/// LoginMissing`: neither the variable nor a credentials file is there).
#[test]
fn a_missing_credentials_file_names_where_the_token_was_looked_for() {
    let dir = tempfile::tempdir().expect("config dir");
    let file = dir.path().join(CREDENTIALS_FILE);
    let error = TokenSource::CredentialsFile(file.clone()).load_at(0).unwrap_err();
    assert_eq!(error.code(), "login_missing");
    let text = error.to_string();
    assert!(text.contains(OAUTH_TOKEN_ENV), "{text}");
    assert!(text.contains(&file.display().to_string()), "{text}");
}
