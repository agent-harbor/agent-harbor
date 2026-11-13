// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end tests for `ah credentials scan --browsers` (Credential-Automation
//! M20; spec `specs/CLI/credentials.md` § "ah credentials scan").
//!
//! # Design
//!
//! Each test builds a small fake home in a temp dir — a Chrome user-data
//! directory with two profiles (real `Local State` / `Preferences` JSON and a
//! real SQLite `cookies` table with dummy values) and a Firefox profile root
//! (`profiles.ini`, `prefs.js`, `cookies.sqlite`) — and runs the real `ah`
//! binary against it with `--browser-home` or `AH_PERSONAL_BROWSER_HOME`.
//! `HOME` and `XDG_CONFIG_HOME` are pointed at a *different*, empty temp dir,
//! so if the override were ignored the scan would find nothing rather than the
//! machine's real browsers. Expiries are set a year ahead of the wall clock
//! because the binary scans at `Utc::now()`.
//!
//! The detection logic itself is covered exhaustively by
//! `crates/browser-credentials-migration/tests/browser_scan.rs`; these tests
//! verify the CLI wiring: flag/env precedence, the JSON document, the human
//! table, and the argument errors.
//!
//! # Mocks
//!
//! None: real binary, real files, real SQLite. All identities are invented
//! (`*@example.test`) and every cookie value is a dummy marker that the tests
//! assert never appears in the output.
//!
//! Each test writes the command's stdout/stderr to a unique log file and
//! prints its path and size only on failure.

#![allow(clippy::disallowed_methods)] // the failure path prints the log file path and size

use ah_process_output::ReliableOutput;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

const VALUE_MARKER: &str = "fixture-cookie-value";
const CHROMIUM_EPOCH_OFFSET: i64 = 11_644_473_600;

struct FailureLog(PathBuf);

impl FailureLog {
    fn write(test_name: &str, output: &Output) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-credentials-scan-{test_name}-{}.log",
            std::process::id()
        ));
        let mut content = output.stdout.clone();
        content.extend_from_slice(b"\n--- stderr ---\n");
        content.extend_from_slice(&output.stderr);
        std::fs::write(&path, content).expect("write test log");
        Self(path)
    }
}

impl Drop for FailureLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.0).map(|m| m.len()).unwrap_or(0);
            println!("ah output log: {} ({size} bytes)", self.0.display());
        }
    }
}

/// Where the scan looks for browser `id` under a fixture `home`, per OS.
///
/// Written out independently of the library's location table (rather than
/// asking the library) so a wrong table entry fails the test instead of
/// moving the fixture along with it. Source of truth:
/// `specs/Credential-Minting-and-Sync.md` § "Browser Scan".
fn browser_dir(home: &Path, id: &str) -> PathBuf {
    #[cfg(target_os = "macos")]
    let relative = match id {
        "chrome" => "Library/Application Support/Google/Chrome",
        "chromium" => "Library/Application Support/Chromium",
        "edge" => "Library/Application Support/Microsoft Edge",
        "brave" => "Library/Application Support/BraveSoftware/Brave-Browser",
        "firefox" => "Library/Application Support/Firefox",
        other => panic!("no fixture location for {other}"),
    };
    #[cfg(target_os = "windows")]
    let relative = match id {
        "chrome" => "AppData/Local/Google/Chrome/User Data",
        "chromium" => "AppData/Local/Chromium/User Data",
        "edge" => "AppData/Local/Microsoft/Edge/User Data",
        "brave" => "AppData/Local/BraveSoftware/Brave-Browser/User Data",
        "firefox" => "AppData/Roaming/Mozilla/Firefox",
        other => panic!("no fixture location for {other}"),
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let relative = match id {
        "chrome" => ".config/google-chrome",
        "chromium" => ".config/chromium",
        "edge" => ".config/microsoft-edge",
        "brave" => ".config/BraveSoftware/Brave-Browser",
        "firefox" => ".mozilla/firefox",
        other => panic!("no fixture location for {other}"),
    };
    home.join(relative)
}

fn write_json(path: &Path, value: &Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

fn year_ahead() -> i64 {
    chrono::Utc::now().timestamp() + 365 * 86_400
}

fn chromium_cookies(db_path: &Path, cookies: &[(&str, &str)]) {
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE cookies (creation_utc INTEGER NOT NULL, host_key TEXT NOT NULL,
            top_frame_site_key TEXT NOT NULL DEFAULT '', name TEXT NOT NULL,
            value TEXT NOT NULL DEFAULT '', encrypted_value BLOB NOT NULL DEFAULT x'',
            path TEXT NOT NULL DEFAULT '/', expires_utc INTEGER NOT NULL DEFAULT 0,
            is_secure INTEGER NOT NULL DEFAULT 1, is_httponly INTEGER NOT NULL DEFAULT 1,
            last_access_utc INTEGER NOT NULL DEFAULT 0, has_expires INTEGER NOT NULL DEFAULT 1,
            is_persistent INTEGER NOT NULL DEFAULT 1, priority INTEGER NOT NULL DEFAULT 1,
            samesite INTEGER NOT NULL DEFAULT -1, source_scheme INTEGER NOT NULL DEFAULT 2,
            source_port INTEGER NOT NULL DEFAULT 443);",
    )
    .unwrap();
    let expires_utc = (year_ahead() + CHROMIUM_EPOCH_OFFSET) * 1_000_000;
    for (host, name) in cookies {
        conn.execute(
            "INSERT INTO cookies (creation_utc, host_key, name, value, encrypted_value, expires_utc)
             VALUES (0, ?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                host,
                name,
                VALUE_MARKER,
                format!("v10{VALUE_MARKER}").into_bytes(),
                expires_utc
            ],
        )
        .unwrap();
    }
}

/// Build the fixture home: Chrome `Default` (claude) + `Profile 1` (chatgpt,
/// gmail), and one Firefox profile (claude).
fn build_fixture(home: &Path) {
    let chrome = browser_dir(home, "chrome");
    write_json(
        &chrome.join("Local State"),
        &json!({ "profile": { "info_cache": {
            "Default": { "name": "Personal", "user_name": "alice@example.test" },
            "Profile 1": { "name": "Work", "user_name": "bob@example.test" }
        } } }),
    );
    write_json(&chrome.join("Default/Preferences"), &json!({}));
    chromium_cookies(
        &chrome.join("Default/Network/Cookies"),
        &[(".claude.ai", "sessionKey")],
    );
    write_json(&chrome.join("Profile 1/Preferences"), &json!({}));
    chromium_cookies(
        &chrome.join("Profile 1/Network/Cookies"),
        &[
            (".chatgpt.com", "__Secure-next-auth.session-token"),
            ("mail.google.com", "OSID"),
        ],
    );

    let firefox = browser_dir(home, "firefox");
    let profile = firefox.join("abcd1234.default-release");
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(
        firefox.join("profiles.ini"),
        "[Profile0]\nName=default-release\nIsRelative=1\nPath=abcd1234.default-release\nDefault=1\n",
    )
    .unwrap();
    std::fs::write(
        profile.join("prefs.js"),
        "user_pref(\"services.sync.username\", \"carol@example.test\");\n",
    )
    .unwrap();
    let conn = Connection::open(profile.join("cookies.sqlite")).unwrap();
    conn.execute_batch(
        "CREATE TABLE moz_cookies (id INTEGER PRIMARY KEY, originAttributes TEXT NOT NULL DEFAULT '',
            name TEXT, value TEXT, host TEXT, path TEXT, expiry INTEGER, lastAccessed INTEGER,
            creationTime INTEGER, isSecure INTEGER, isHttpOnly INTEGER);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO moz_cookies (name, value, host, path, expiry) VALUES ('sessionKey', ?1, '.claude.ai', '/', ?2)",
        rusqlite::params![VALUE_MARKER, year_ahead()],
    )
    .unwrap();
}

/// The `ah` binary with `HOME`/`XDG_CONFIG_HOME`/`AH_HOME` pointed at an
/// empty decoy directory and no inherited browser-home override.
fn ah(decoy_home: &Path) -> Command {
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
    cmd.env("HOME", decoy_home)
        .env("XDG_CONFIG_HOME", decoy_home.join(".config"))
        .env("AH_HOME", decoy_home.join(".ah"))
        .env_remove("AH_PERSONAL_BROWSER_HOME");
    cmd
}

#[test]
fn e2e_credentials_scan_browsers_json_reports_profiles_and_sessions() {
    let fixture = TempDir::new().unwrap();
    let decoy = TempDir::new().unwrap();
    build_fixture(fixture.path());

    let output = ah(decoy.path())
        .args([
            "credentials",
            "scan",
            "--browsers",
            "--json",
            "--browser-home",
        ])
        .arg(fixture.path())
        .reliable_output()
        .expect("run ah");
    let _log = FailureLog::write("json", &output);
    assert!(output.status.success(), "ah failed: {:?}", output.status);
    let stdout = String::from_utf8(output.stdout.clone()).unwrap();
    assert!(!stdout.contains(VALUE_MARKER), "a cookie value leaked");

    let report: Value = serde_json::from_str(&stdout).expect("JSON output");
    assert_eq!(report["schema"], "ah-browser-scan/v1");
    assert_eq!(report["browserHome"], json!(fixture.path()));
    let browsers = report["browsers"].as_array().unwrap();
    assert_eq!(browsers.len(), 2, "{stdout}");

    let chrome = &browsers[0];
    assert_eq!(chrome["id"], "chrome");
    let profiles = chrome["profiles"].as_array().unwrap();
    assert_eq!(profiles[0]["dir"], "Default");
    assert_eq!(profiles[0]["displayName"], "Personal");
    assert_eq!(profiles[0]["email"], "alice@example.test");
    assert_eq!(profiles[0]["isDefault"], true);
    assert_eq!(profiles[0]["sessions"][0]["service"], "claude");
    assert_eq!(profiles[0]["sessions"][0]["state"], "active");
    assert_eq!(profiles[0]["sessions"][0]["migratability"], "migratable");
    assert_eq!(profiles[1]["dir"], "Profile 1");
    assert_eq!(profiles[1]["email"], "bob@example.test");
    let services: Vec<&str> = profiles[1]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["service"].as_str().unwrap())
        .collect();
    assert_eq!(services, vec!["chatgpt", "gmail"]);
    assert_eq!(profiles[1]["sessions"][1]["category"], "webmail");

    let firefox = &browsers[1];
    assert_eq!(firefox["id"], "firefox");
    assert_eq!(firefox["profiles"][0]["email"], "carol@example.test");
    assert_eq!(firefox["profiles"][0]["sessions"][0]["service"], "claude");
}

#[test]
fn e2e_credentials_scan_browsers_table_uses_env_override() {
    let fixture = TempDir::new().unwrap();
    let decoy = TempDir::new().unwrap();
    build_fixture(fixture.path());

    let output = ah(decoy.path())
        .env("AH_PERSONAL_BROWSER_HOME", fixture.path())
        .args(["credentials", "scan", "--browsers"])
        .reliable_output()
        .expect("run ah");
    let _log = FailureLog::write("table", &output);
    assert!(output.status.success(), "ah failed: {:?}", output.status);
    let stdout = String::from_utf8(output.stdout.clone()).unwrap();
    assert!(!stdout.contains(VALUE_MARKER), "a cookie value leaked");

    let lines: Vec<&str> = stdout.lines().collect();
    assert!(lines[0].starts_with("BROWSER"), "{stdout}");
    assert!(lines[0].contains("MIGRATABILITY"), "{stdout}");
    let row = |needle: &[&str]| lines.iter().any(|line| needle.iter().all(|n| line.contains(n)));
    assert!(
        row(&[
            "Google Chrome",
            "Default *",
            "alice@example.test",
            "claude",
            "active"
        ]),
        "{stdout}"
    );
    assert!(
        row(&["Profile 1", "bob@example.test", "chatgpt", "ai-provider"]),
        "{stdout}"
    );
    assert!(
        row(&["Profile 1", "gmail", "webmail", "device-bound"]),
        "{stdout}"
    );
    assert!(
        row(&["Firefox", "carol@example.test", "claude"]),
        "{stdout}"
    );
    assert!(!stdout.contains("issues:"), "{stdout}");
}

#[test]
fn e2e_credentials_scan_flag_wins_over_env_and_errors_are_reported() {
    let fixture = TempDir::new().unwrap();
    let decoy = TempDir::new().unwrap();
    build_fixture(fixture.path());

    // The flag points at an empty home; the env var at the fixture. The flag
    // wins, so nothing is found.
    let empty = TempDir::new().unwrap();
    let output = ah(decoy.path())
        .env("AH_PERSONAL_BROWSER_HOME", fixture.path())
        .args([
            "credentials",
            "--json",
            "scan",
            "--browsers",
            "--browser-home",
        ])
        .arg(empty.path())
        .reliable_output()
        .expect("run ah");
    let _log = FailureLog::write("precedence", &output);
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).expect("JSON output");
    assert_eq!(report["browsers"], json!([]));
    assert_eq!(report["browserHome"], json!(empty.path()));

    let missing = ah(decoy.path())
        .args(["credentials", "scan", "--browsers", "--browser-home"])
        .arg(fixture.path().join("does-not-exist"))
        .reliable_output()
        .expect("run ah");
    let _log = FailureLog::write("missing-home", &missing);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("does not exist"));

    let no_source = ah(decoy.path())
        .args(["credentials", "scan"])
        .reliable_output()
        .expect("run ah");
    let _log = FailureLog::write("no-source", &no_source);
    assert!(!no_source.status.success());
    assert!(String::from_utf8_lossy(&no_source.stderr).contains("pass --browsers"));
}
