// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HBR2 (`milestones/2026-10-18-History-Backfill-Robustness.milestones.org`):
//! `ah chat-history backfill` reports a typed outcome per `(provider,
//! profile)` sweep, and a signed-out sweep says whether the profile holds a
//! stale copy of the session and how to refresh it
//! (`specs/Encrypted-Chat-History-Database.md` §6.5).
//!
//! Both tests drive the real `ah` binary against real files: real Chromium
//! cookie databases (managed profiles and a source "Google Chrome"), a real
//! vault on each simulated device, the real chat history store. Two
//! boundaries are stood in for, each because the real thing cannot run
//! deterministically in a test:
//!
//! - **The Electron automation host** (`AH_ELECTRON_PATH`): the real host
//!   signs in to gemini.google.com with a real account, which a test can
//!   neither reach nor own. The stand-in speaks the host's real stdio
//!   JSON-RPC (`ready`, `backfillThreads`, `shutdown`) and answers with the
//!   wire shapes the host produces: the `-32003` / `-32603` errors and the
//!   `failures` list of `electron-app/src/main/automation-rpc.ts`. Which page
//!   state yields which answer is covered against real Chromium by the
//!   Playwright tests `gemini_verify_login_rejects_signed_out_page` and
//!   `backfill_outcomes_distinguish_signed_out_from_empty`. The signed-out
//!   message deliberately avoids the words the CLI used to match on, so these
//!   tests pass only when the outcome is decided from the JSON-RPC code.
//! - **The vault relay** ([`common/mock_vault_relay.rs`]): the platform's blind
//!   ciphertext store lives in the commercial workspace behind Postgres and
//!   platform auth. The stand-in implements the same object endpoints and
//!   optimistic concurrency, and only ever sees ciphertext.
//!
//! Fixtures use invented identities only (`dana.example@example.test`,
//! `erin.example@example.test`).

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use browser_credentials_migration::{
    Cookie, CookieExpiry, CookieValue, CookieWriter, SameSite, chromium::ChromiumCookieStore,
};
use chrono::{SecondsFormat, TimeZone, Utc};
use serde_json::Value;
use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/mock_vault_relay.rs"]
mod mock_vault_relay;
use mock_vault_relay::{MockVaultRelay, write_session};

const SUITE: &str = "chat-history-backfill-outcomes";
const PASSPHRASE: &str = "backfill-outcomes-passphrase";
/// Imported from the source browser; the source-browser cases.
const DANA: &str = "dana.example@example.test";
/// Refreshed on another device and pushed; the vault case.
const ERIN: &str = "erin.example@example.test";

/// One simulated device: its own home, credentials, vault, browser profiles
/// and chat history store.
struct Device {
    root: TempDir,
}

impl Device {
    fn new() -> Self {
        let device = Self {
            root: TempDir::new().expect("device tempdir"),
        };
        std::fs::create_dir_all(device.home()).expect("mkdir home");
        std::fs::create_dir_all(device.profiles_dir()).expect("mkdir profiles");
        // A pre-provisioned chat history master key keeps the store off the OS
        // keychain, which a headless test host may not have.
        std::fs::write(
            device.root.path().join("chat-history.master.key"),
            [7u8; 32],
        )
        .expect("write chat history key");
        device
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    fn profiles_dir(&self) -> PathBuf {
        self.root.path().join("browser-profiles")
    }

    fn credentials_dir(&self) -> PathBuf {
        self.home().join("credentials")
    }

    /// The `Default` profile of the source "Google Chrome", where
    /// `ah browser-profiles import-cookies` discovers it.
    fn source_chrome_profile(&self) -> PathBuf {
        self.home().join(".config/google-chrome/Default")
    }

    fn command(&self, args: &[&str]) -> Command {
        let home = self.home();
        let mut command = Command::new(assert_cmd::cargo::cargo_bin("ah"));
        command
            .args(args)
            .env("AH_HOME", &home)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("AGENT_BROWSER_PROFILES_DIR", self.profiles_dir())
            .env(
                "AH_CHAT_HISTORY_KEY_FILE",
                self.root.path().join("chat-history.master.key"),
            )
            .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
            .env("NO_COLOR", "1")
            .env_remove("AGENT_BROWSER_PROFILE")
            .env_remove("AH_DAEMON_DB_PATH")
            .env_remove("AH_ELECTRON_PATH")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL");
        command
    }

    fn run(&self, log: &mut FailureLog, label: &str, args: &[&str]) -> Output {
        let output = self.command(args).output().expect("spawn ah");
        log.output(label, &output);
        output
    }

    /// Run `ah <args>` and require success, returning its stdout parsed as JSON.
    fn run_json(&self, log: &mut FailureLog, label: &str, args: &[&str]) -> Value {
        let output = self.run(log, label, args);
        assert!(output.status.success(), "{label} failed (see the test log)");
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|e| panic!("{label}: stdout is not JSON ({e})"))
    }

    /// Run `ah chat-history backfill <args>` with the stand-in automation host.
    fn backfill(&self, log: &mut FailureLog, label: &str, host: &Path, args: &[&str]) -> Output {
        let mut all = vec!["chat-history", "backfill", "--timeout", "30"];
        all.extend_from_slice(args);
        let mut command = self.command(&all);
        command
            .env("AH_ELECTRON_PATH", host)
            // The stand-in host never draws, so no compositor is needed.
            .env("WAYLAND_DISPLAY", "ah-test-wayland");
        let output = command.output().expect("spawn ah backfill");
        log.output(label, &output);
        output
    }

    /// Create the vault on this device and point it at `relay`.
    fn enroll(&self, log: &mut FailureLog, relay: &MockVaultRelay, name: &str) {
        let output = self.run(
            log,
            "credentials init",
            &["credentials", "init", "--device-name", name],
        );
        assert!(
            output.status.success(),
            "credentials init failed (see the test log)"
        );
        write_session(&self.home(), &relay.base_url);
    }

    /// Give this device the vault `other` created, as device enrollment does.
    fn join_vault_of(&self, other: &Device, relay: &MockVaultRelay) {
        let vault_dir = self.credentials_dir().join("vault");
        std::fs::create_dir_all(&vault_dir).expect("mkdir vault");
        std::fs::copy(
            other.credentials_dir().join("vault/umk.json"),
            vault_dir.join("umk.json"),
        )
        .expect("share the wrapped UMK");
        write_session(&self.home(), &relay.base_url);
    }

    /// Write a managed profile directly: `metadata.json` plus a cookie database
    /// (both the `Default` and the root store, as a pull writes them).
    fn write_profile(&self, name: &str, cookies: &[Cookie]) {
        let profile_dir = self.profiles_dir().join(name);
        let chromium_default = profile_dir.join("browsers/chromium/Default");
        std::fs::create_dir_all(&chromium_default).expect("mkdir profile");
        let now = Utc::now();
        agent_browser_profiles::ProfileMetadata {
            schema_version: agent_browser_profiles::CURRENT_SCHEMA_VERSION,
            profile_name: name.to_string(),
            created_at: now,
            updated_at: now,
            created_by: vec!["hbr2-test".to_string()],
            ..Default::default()
        }
        .write_to(profile_dir.join("metadata.json"))
        .expect("write metadata");
        self.write_profile_cookies(name, cookies);
    }

    /// Upsert `cookies` into both of a managed profile's cookie stores.
    fn write_profile_cookies(&self, name: &str, cookies: &[Cookie]) {
        let chromium = self.profiles_dir().join(name).join("browsers/chromium");
        for dir in [chromium.join("Default"), chromium] {
            ChromiumCookieStore::new(&dir)
                .write_cookies(cookies)
                .expect("write profile cookies");
        }
    }
}

/// A Google sign-in cookie created at `created` (Unix seconds).
fn google_cookie(name: &str, created: i64) -> Cookie {
    Cookie {
        domain: ".google.com".to_string(),
        name: name.to_string(),
        path: "/".to_string(),
        value: CookieValue::Plaintext(format!("{name}-value-{created}")),
        expires: CookieExpiry::AtUnixSeconds(created + 30 * 86_400),
        secure: true,
        http_only: true,
        same_site: SameSite::Lax,
        created,
        last_accessed: created,
    }
}

fn google_session(created: i64) -> Vec<Cookie> {
    vec![
        google_cookie("SID", created),
        google_cookie("__Secure-1PSIDTS", created),
    ]
}

fn rfc3339(ts: i64) -> String {
    Utc.timestamp_opt(ts, 0)
        .single()
        .expect("valid timestamp")
        .to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// Write an executable stand-in automation host from `script`.
fn write_host(dir: &Path, name: &str, script: &str) -> PathBuf {
    let host = dir.join(name);
    std::fs::write(&host, script).expect("write stand-in automation host");
    let mut perms = std::fs::metadata(&host).expect("host metadata").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&host, perms).expect("chmod stand-in automation host");
    host
}

/// Stand-in host answering per profile directory, with the wire shapes of
/// `handleBackfillThreads`: a signed-out page (`-32003`), a signed-in account
/// with no conversations, a failed listing (`-32603`), a sweep with one
/// unreadable conversation, and a rate-limited one. A follow-up chunk (one
/// that skips ids) returns nothing new.
const OUTCOMES_HOST: &str = r#"#!/bin/sh
printf '%s\n' '{"jsonrpc":"2.0","method":"ready"}'
IFS= read -r request || exit 10
case "$request" in
  *'"method":"backfillThreads"'*) ;;
  *) exit 11 ;;
esac
id="$(printf '%s\n' "$request" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')"
test -n "$id" || exit 13
first=no
case "$request" in
  *'"skipSessionIds":[]'*) first=yes ;;
esac
case "$request" in
  *'/signed-out-profile"'*)
    printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32003,"message":"Signed out of gemini: the conversation listing came back empty and the sign-in page is showing","data":{"provider":"gemini","loginStatus":{"status":"not_authenticated"},"listing":"empty"}}}\n' "$id"
    ;;
  *'/listing-failed"'*)
    printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32603,"message":"Listing gemini conversations failed: no conversation rows and no MaZiqc answer (login status=authenticated)","data":{"provider":"gemini"}}}\n' "$id"
    ;;
  *'/empty-account"'*)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"provider":"gemini","discoveredThreads":[],"threads":[],"failures":[],"throttledCount":0}}\n' "$id"
    ;;
  *'/partial-account"'*)
    if [ "$first" = yes ]; then
      printf '{"jsonrpc":"2.0","id":%s,"result":{"provider":"gemini","discoveredThreads":[{"id":"c-partial-1"},{"id":"c-partial-2"}],"threads":[{"id":"c-partial-1","title":"Readable","turns":[{"role":"user","content":"question one"},{"role":"assistant","content":"answer one"}]}],"failures":[{"id":"c-partial-2","status":500,"error":"HTTP 500"}],"throttledCount":0}}\n' "$id"
    else
      printf '{"jsonrpc":"2.0","id":%s,"result":{"provider":"gemini","discoveredThreads":[{"id":"c-partial-1"},{"id":"c-partial-2"}],"threads":[],"failures":[],"throttledCount":0}}\n' "$id"
    fi
    ;;
  *'/throttled-account"'*)
    if [ "$first" = yes ]; then
      printf '{"jsonrpc":"2.0","id":%s,"result":{"provider":"gemini","discoveredThreads":[{"id":"c-thr-1"},{"id":"c-thr-2"},{"id":"c-thr-3"}],"threads":[{"id":"c-thr-1","title":"Read before the limit","turns":[{"role":"user","content":"question two"},{"role":"assistant","content":"answer two"}]}],"failures":[{"id":"c-thr-2","status":429,"error":"HTTP 429"},{"id":"c-thr-3","status":403,"error":"HTTP 403"}],"throttledCount":2}}\n' "$id"
    else
      printf '{"jsonrpc":"2.0","id":%s,"result":{"provider":"gemini","discoveredThreads":[{"id":"c-thr-1"},{"id":"c-thr-2"},{"id":"c-thr-3"}],"threads":[],"failures":[],"throttledCount":0}}\n' "$id"
    fi
    ;;
  *) exit 12 ;;
esac
while IFS= read -r _line; do :; done
"#;

/// Stand-in host for a signed-out profile, whatever its name.
const SIGNED_OUT_HOST: &str = r#"#!/bin/sh
printf '%s\n' '{"jsonrpc":"2.0","method":"ready"}'
IFS= read -r request || exit 10
case "$request" in
  *'"method":"backfillThreads"'*) ;;
  *) exit 11 ;;
esac
id="$(printf '%s\n' "$request" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')"
test -n "$id" || exit 13
printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32003,"message":"Signed out of gemini: the sign-in page is showing","data":{"provider":"gemini"}}}\n' "$id"
while IFS= read -r _line; do :; done
"#;

/// The sweep of `profile` in a backfill `--json` report.
fn sweep<'a>(report: &'a Value, profile: &str) -> &'a Value {
    report["sweeps"]
        .as_array()
        .and_then(|sweeps| sweeps.iter().find(|s| s["profileName"] == profile))
        .unwrap_or_else(|| panic!("no sweep for {profile}: {report}"))
}

/// Every sweep carries a typed outcome, in `--json` and in text mode: a
/// signed-out profile is `not-authenticated` (decided from the JSON-RPC code),
/// a signed-in account with no conversations is `ok` with zero, and unread
/// conversations make a sweep `partial` or `throttled` with their counts. A
/// failing single-profile run still prints its report, then exits non-zero.
#[test]
fn backfill_reports_typed_outcome_per_sweep() {
    let mut log = FailureLog::new(SUITE, "backfill_reports_typed_outcome_per_sweep");
    let device = Device::new();
    let now = Utc::now().timestamp();
    for profile in [
        "signed-out-profile",
        "empty-account",
        "listing-failed",
        "partial-account",
        "throttled-account",
    ] {
        // Google cookies, so the multi-profile sweep's cookie pre-check starts
        // the host for every profile.
        device.write_profile(profile, &google_session(now - 60));
    }
    let host = write_host(device.root.path(), "outcomes-host", OUTCOMES_HOST);

    // --- One signed-out profile: the report is printed, then the run fails.
    let output = device.backfill(
        &mut log,
        "signed-out --json",
        &host,
        &[
            "--service",
            "gemini",
            "--browser-profile",
            "signed-out-profile",
            "--json",
        ],
    );
    assert!(
        !output.status.success(),
        "a signed-out single-profile run must exit non-zero (see the test log)"
    );
    let report: Value = serde_json::from_slice(&output.stdout)
        .expect("the JSON report must be printed even though the sweep failed");
    let signed_out = sweep(&report, "signed-out-profile");
    assert_eq!(signed_out["outcome"], "not-authenticated", "{report}");
    assert_eq!(signed_out["status"], "not-authenticated", "{report}");
    assert_eq!(signed_out["errorCode"], -32003, "{report}");
    assert_eq!(signed_out["syncedCount"], 0, "{report}");
    // No vault and no import provenance on this device: nothing to compare.
    assert_eq!(signed_out["staleness"]["state"], "unknown", "{report}");
    assert_eq!(
        signed_out["staleness"]["profile"], "signed-out-profile",
        "{report}"
    );
    let notes = strings(&signed_out["staleness"]["notes"]);
    assert!(
        notes.iter().any(|n| n.starts_with("vault: staleness unknown")),
        "{report}"
    );
    assert!(
        notes.iter().any(|n| n.contains("no sourceBrowserProfile recorded")),
        "{report}"
    );

    let text = device.backfill(
        &mut log,
        "signed-out text",
        &host,
        &[
            "--service",
            "gemini",
            "--browser-profile",
            "signed-out-profile",
        ],
    );
    assert!(
        !text.status.success(),
        "text mode must fail too (see the test log)"
    );
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(
        stdout.contains("gemini/signed-out-profile: not-authenticated")
            && stdout.contains("staleness unknown for profile 'signed-out-profile'"),
        "text mode must print the typed outcome (see the test log)"
    );
    assert!(
        String::from_utf8_lossy(&text.stderr)
            .contains("backfill of gemini/signed-out-profile ended not-authenticated"),
        "the failure must name the sweep and its outcome (see the test log)"
    );

    // --- A multi-profile sweep reports every outcome and exits 0.
    let report = device.run_json_with_host(
        &mut log,
        "multi-profile --json",
        &host,
        &[
            "--service",
            "gemini",
            "--browser-profile",
            "empty-account,listing-failed,partial-account,throttled-account",
            "--json",
        ],
    );
    let empty = sweep(&report, "empty-account");
    assert_eq!(empty["outcome"], "ok", "{report}");
    assert_eq!(empty["discoveredCount"], 0, "{report}");
    assert_eq!(empty["syncedCount"], 0, "{report}");
    assert_eq!(empty["failedCount"], 0, "{report}");
    assert!(empty.get("staleness").is_none(), "{report}");

    let failed = sweep(&report, "listing-failed");
    assert_eq!(failed["outcome"], "error", "{report}");
    assert_eq!(failed["errorCode"], -32603, "{report}");
    let failed_error = failed["error"].as_str().unwrap_or_default();
    assert!(
        failed_error.contains("Listing gemini conversations failed"),
        "{report}"
    );

    let partial = sweep(&report, "partial-account");
    assert_eq!(partial["outcome"], "partial", "{report}");
    assert_eq!(partial["discoveredCount"], 2, "{report}");
    assert_eq!(partial["syncedCount"], 1, "{report}");
    assert_eq!(partial["failedCount"], 1, "{report}");
    assert_eq!(partial["throttledCount"], 0, "{report}");
    assert_eq!(partial["skippedExistingCount"], 0, "{report}");

    let throttled = sweep(&report, "throttled-account");
    assert_eq!(throttled["outcome"], "throttled", "{report}");
    assert_eq!(throttled["syncedCount"], 1, "{report}");
    assert_eq!(throttled["failedCount"], 2, "{report}");
    assert_eq!(throttled["throttledCount"], 2, "{report}");
}

impl Device {
    /// [`Device::backfill`] that must succeed, returning the `--json` report.
    fn run_json_with_host(
        &self,
        log: &mut FailureLog,
        label: &str,
        host: &Path,
        args: &[&str],
    ) -> Value {
        let output = self.backfill(log, label, host, args);
        assert!(output.status.success(), "{label} failed (see the test log)");
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|e| panic!("{label}: stdout is not JSON ({e})"))
    }

    /// Backfill a signed-out profile and return its `staleness` block.
    fn staleness(
        &self,
        log: &mut FailureLog,
        label: &str,
        host: &Path,
        relay: &MockVaultRelay,
        profile: &str,
    ) -> Value {
        let output = self.backfill(
            log,
            label,
            host,
            &[
                "--service",
                "gemini",
                "--browser-profile",
                profile,
                "--vault-server",
                &relay.base_url,
                "--json",
            ],
        );
        assert!(
            !output.status.success(),
            "{label}: a signed-out run must exit non-zero (see the test log)"
        );
        let report: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|e| panic!("{label}: stdout is not JSON ({e})"));
        let sweep = sweep(&report, profile);
        assert_eq!(sweep["outcome"], "not-authenticated", "{label}: {report}");
        sweep["staleness"].clone()
    }
}

/// A signed-out sweep names a stale session and the refresh that fixes it:
/// when the vault holds a newer push of the profile (another device refreshed
/// it), when the source browser holds a newer session (it rotated its
/// cookies), and not when every copy is as old as the profile's. Running the
/// printed refresh makes the session current again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backfill_names_stale_session_to_refresh() {
    let mut log = FailureLog::new(SUITE, "backfill_names_stale_session_to_refresh");
    let relay = MockVaultRelay::start().await;
    let device_a = Device::new();
    let device_b = Device::new();
    let host = write_host(device_a.root.path(), "signed-out-host", SIGNED_OUT_HOST);
    let base = Utc::now().timestamp() - 7_200;

    // --- Device A: a source Chrome signed in to Google, imported into DANA.
    let source = device_a.source_chrome_profile();
    std::fs::create_dir_all(&source).expect("mkdir source chrome profile");
    ChromiumCookieStore::new(&source)
        .write_cookies(&google_session(base))
        .expect("write source cookies");
    device_a.run_json(
        &mut log,
        "create dana",
        &["browser-profiles", "--json", "create", DANA],
    );
    device_a.run_json(
        &mut log,
        "import dana",
        &[
            "browser-profiles",
            "--json",
            "import-cookies",
            "--profile",
            DANA,
            "--from",
            "Google Chrome:Default",
            "--services",
            "Gemini",
        ],
    );
    let metadata: Value = serde_json::from_str(
        &std::fs::read_to_string(device_a.profiles_dir().join(DANA).join("metadata.json"))
            .expect("read dana metadata"),
    )
    .expect("dana metadata is JSON");
    let provenance = &metadata["sourceBrowserProfile"];
    assert_eq!(provenance["browserId"], "Google Chrome", "{metadata}");
    assert_eq!(provenance["displayName"], "Default", "{metadata}");
    let recorded_dir = provenance["profileDir"].as_str().expect("profileDir string");
    assert_eq!(
        std::fs::canonicalize(recorded_dir).expect("recorded profileDir exists"),
        std::fs::canonicalize(&source).expect("source profile exists"),
        "{metadata}"
    );
    assert_eq!(provenance["browserFamily"], "chromium", "{metadata}");

    // --- Device A: ERIN, written directly; push both to the vault. Besides
    // the session, the profile holds a non-session Google cookie (`NID`, which
    // a browser re-sets all the time) newer than any session cookie in this
    // test, so only a comparison of session cookies sees the vault copy below
    // as newer; comparing every cookie would call ERIN current.
    let mut erin_cookies = google_session(base);
    erin_cookies.push(google_cookie("NID", base + 3_600));
    device_a.write_profile(ERIN, &erin_cookies);
    device_a.enroll(&mut log, &relay, "device-a");
    let pushed = device_a.run_json(
        &mut log,
        "push from A",
        &["credentials", "--json", "push", "--server", &relay.base_url],
    );
    for name in [DANA, ERIN] {
        let id = ah_vault::object_id(name, "browser-profile");
        assert!(strings(&pushed["pushed"]).contains(&id), "{pushed}");
    }

    // --- Case 1, not stale: every copy of DANA's session is as old as the
    // profile's, so the account itself is signed out.
    let current = device_a.staleness(&mut log, "dana current", &host, &relay, DANA);
    assert_eq!(current["state"], "current", "{current}");
    assert_eq!(current["newerCopies"], serde_json::json!([]), "{current}");
    assert_eq!(
        current["profileNewestSessionCookieAt"],
        rfc3339(base),
        "{current}"
    );

    // --- Device B refreshes ERIN and pushes it.
    device_b.join_vault_of(&device_a, &relay);
    device_b.run_json(
        &mut log,
        "pull on B",
        &["credentials", "--json", "pull", "--server", &relay.base_url],
    );
    let refreshed_at = base + 1_200;
    device_b.write_profile_cookies(ERIN, &google_session(refreshed_at));
    let pushed_b = device_b.run_json(
        &mut log,
        "push from B",
        &["credentials", "--json", "push", "--server", &relay.base_url],
    );
    assert!(
        strings(&pushed_b["pushed"]).contains(&ah_vault::object_id(ERIN, "browser-profile")),
        "{pushed_b}"
    );

    // --- Case 2, the vault is newer: A's ERIN is stale; pull refreshes it.
    let stale_vault = device_a.staleness(&mut log, "erin vault newer", &host, &relay, ERIN);
    assert_eq!(stale_vault["state"], "stale", "{stale_vault}");
    assert_eq!(stale_vault["profile"], ERIN, "{stale_vault}");
    let copies = stale_vault["newerCopies"].as_array().expect("newerCopies");
    assert_eq!(copies.len(), 1, "{stale_vault}");
    assert_eq!(copies[0]["copy"], "vault", "{stale_vault}");
    assert_eq!(
        copies[0]["newestSessionCookieAt"],
        rfc3339(refreshed_at),
        "{stale_vault}"
    );
    assert_eq!(
        copies[0]["refreshCommand"], "ah credentials pull",
        "{stale_vault}"
    );

    let text = device_a.backfill(
        &mut log,
        "erin vault newer (text)",
        &host,
        &[
            "--service",
            "gemini",
            "--browser-profile",
            ERIN,
            "--vault-server",
            &relay.base_url,
        ],
    );
    assert!(
        !text.status.success(),
        "text mode must fail too (see the test log)"
    );
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(
        stdout.contains(&format!("gemini/{ERIN}: not-authenticated"))
            && stdout.contains(&format!("session is stale for profile '{ERIN}'"))
            && stdout.contains("refresh with: ah credentials pull"),
        "text mode must name the stale profile and its refresh (see the test log)"
    );

    device_a.run_json(
        &mut log,
        "pull on A",
        &["credentials", "--json", "pull", "--server", &relay.base_url],
    );
    let after_pull = device_a.staleness(&mut log, "erin after pull", &host, &relay, ERIN);
    assert_eq!(after_pull["state"], "current", "{after_pull}");

    // --- Case 3, the source browser is newer: Chrome rotated DANA's cookie.
    let rotated_at = base + 600;
    ChromiumCookieStore::new(&source)
        .write_cookies(&[google_cookie("__Secure-1PSIDTS", rotated_at)])
        .expect("rotate the source session cookie");
    let stale_source = device_a.staleness(&mut log, "dana source newer", &host, &relay, DANA);
    assert_eq!(stale_source["state"], "stale", "{stale_source}");
    let copies = stale_source["newerCopies"].as_array().expect("newerCopies");
    assert_eq!(copies.len(), 1, "{stale_source}");
    assert_eq!(copies[0]["copy"], "source-browser", "{stale_source}");
    assert_eq!(
        copies[0]["newestSessionCookieAt"],
        rfc3339(rotated_at),
        "{stale_source}"
    );
    assert_eq!(
        copies[0]["refreshCommand"],
        format!(
            "ah browser-profiles import-cookies --profile {DANA} --from \"Google Chrome:Default\""
        ),
        "{stale_source}"
    );

    // The printed refresh (run here without a shell) makes DANA current again.
    device_a.run_json(
        &mut log,
        "refresh dana",
        &[
            "browser-profiles",
            "--json",
            "import-cookies",
            "--profile",
            DANA,
            "--from",
            "Google Chrome:Default",
        ],
    );
    let refreshed = device_a.staleness(&mut log, "dana after import", &host, &relay, DANA);
    assert_eq!(refreshed["state"], "current", "{refreshed}");
    assert_eq!(
        refreshed["profileNewestSessionCookieAt"],
        rfc3339(rotated_at),
        "{refreshed}"
    );

    relay.stop().await;
}
