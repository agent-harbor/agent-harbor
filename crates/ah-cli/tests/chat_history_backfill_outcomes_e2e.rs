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
//! HBR3 (§6.6) adds two tests on the same boundaries: a throttled sweep
//! resumes on a later run without reading again what it captured, and a
//! page-scraped fallback is reported `partial`. Their stand-in host
//! ([`SCRIPTED_HOST`]) answers each chunk with a scripted `backfillThreads`
//! result (`throttleStop`, `deferred`, `listingSource`, threads with or
//! without `source`) and records every request it receives, so the tests
//! assert on what the CLI sent (skip set, `requestSpacingMs`,
//! `throttledEarlier`) and on whether a host was started at all. How the real
//! host produces those fields against a throttling server is covered in real
//! Chromium by `chatgpt_reads_paced_and_honour_retry_after`
//! (`electron-app/src/main/browser-automation/adapters/__tests__/chat-history-paced-reads.test.ts`).
//! The store, the key and the profiles are real; the tests read the store's
//! rows directly (sealed blobs, never decrypted) to check what was stored.
//! Two more tests make one store read fail and check that the sweep fails
//! closed. The failures are not mocked: the tests alter the real SQLite file
//! so that exactly that query raises a real SQLite or decode error.
//!
//! Fixtures use invented identities and conversation ids only
//! (`dana.example@example.test`, `erin.example@example.test`, `conv-0001`…).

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

// ---------------------------------------------------------------------------
// HBR3: resumable sweeps and reported fallbacks (§6.6)
// ---------------------------------------------------------------------------

/// Stand-in host whose answers the test scripts per chunk. Each start is
/// appended to `starts.log` and each `backfillThreads` request to
/// `requests.log` beside the script; chunk `n` of a run (counted in `chunk`,
/// which [`ScriptedHost::script`] resets) is answered with the `result`
/// object in `answers/<n>.json`. An unscripted chunk exits non-zero, so a
/// sweep that asks for more than the test expects fails.
const SCRIPTED_HOST: &str = r#"#!/bin/sh
dir="$(cd "$(dirname "$0")" && pwd)"
printf 'start\n' >> "$dir/starts.log"
printf '%s\n' '{"jsonrpc":"2.0","method":"ready"}'
IFS= read -r request || exit 10
case "$request" in
  *'"method":"backfillThreads"'*) ;;
  *) exit 11 ;;
esac
printf '%s\n' "$request" >> "$dir/requests.log"
id="$(printf '%s\n' "$request" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')"
test -n "$id" || exit 13
n="$(cat "$dir/chunk" 2>/dev/null || echo 0)"
printf '%s\n' "$((n + 1))" > "$dir/chunk"
answer="$dir/answers/$n.json"
test -f "$answer" || exit 12
printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$(cat "$answer")"
while IFS= read -r _line; do :; done
"#;

/// A [`SCRIPTED_HOST`] in its own directory.
struct ScriptedHost {
    dir: PathBuf,
    path: PathBuf,
}

impl ScriptedHost {
    fn new(device: &Device) -> Self {
        let dir = device.root.path().join("scripted-host");
        std::fs::create_dir_all(dir.join("answers")).expect("mkdir host answers");
        let path = write_host(&dir, "host", SCRIPTED_HOST);
        Self { dir, path }
    }

    /// Answer the next run's chunks with `chunks`, in order.
    fn script(&self, chunks: &[Value]) {
        let answers = self.dir.join("answers");
        std::fs::remove_dir_all(&answers).expect("clear host answers");
        std::fs::create_dir_all(&answers).expect("mkdir host answers");
        for (n, chunk) in chunks.iter().enumerate() {
            std::fs::write(answers.join(format!("{n}.json")), chunk.to_string())
                .expect("write host answer");
        }
        std::fs::write(self.dir.join("chunk"), "0\n").expect("reset chunk counter");
        let _ = std::fs::remove_file(self.dir.join("requests.log"));
    }

    /// The `params` of every `backfillThreads` request since the last [`Self::script`].
    fn requests(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.join("requests.log"))
            .unwrap_or_default()
            .lines()
            .map(|line| {
                let request: Value = serde_json::from_str(line).expect("request is JSON");
                request["params"].clone()
            })
            .collect()
    }

    /// How often the host was started in this test.
    fn starts(&self) -> usize {
        std::fs::read_to_string(self.dir.join("starts.log"))
            .unwrap_or_default()
            .lines()
            .count()
    }
}

/// A conversation in a `backfillThreads` result, with a source capture when
/// `captured` (as an endpoint read returns it) and without (page-scraped).
fn backfill_thread(provider: &str, id: &str, answer: &str, captured: bool) -> Value {
    let mut thread = serde_json::json!({
        "id": id,
        "title": format!("Invented {id}"),
        "turns": [
            { "role": "user", "content": format!("question about {id}") },
            { "role": "assistant", "content": answer },
        ],
    });
    if captured {
        thread["source"] = serde_json::json!({
            "provider": provider,
            "schema": format!("{provider}.invented-capture/v1"),
            "capturedAt": "2026-10-20T08:00:00Z",
            "body": format!("{{\"id\":\"{id}\",\"answer\":\"{answer}\"}}"),
        });
    }
    thread
}

fn backfill_result(discovered: &[&str], threads: Vec<Value>) -> Value {
    serde_json::json!({
        "provider": "chatgpt",
        "discoveredThreads": discovered.iter().map(|id| serde_json::json!({ "id": id })).collect::<Vec<_>>(),
        "threads": threads,
        "failures": [],
        "throttledCount": 0,
        "deferred": [],
        "listingSource": "api",
    })
}

/// Rows of the device's chat history store, read directly (no decryption).
fn store_rows(device: &Device, sql: &str) -> Vec<Vec<Option<Vec<u8>>>> {
    let db = rusqlite::Connection::open_with_flags(
        device.home().join("daemon.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open the chat history store");
    let mut statement = db.prepare(sql).expect("prepare store query");
    let columns = statement.column_count();
    statement
        .query_map([], |row| {
            (0..columns)
                .map(|i| {
                    Ok(match row.get_ref(i)? {
                        rusqlite::types::ValueRef::Null => None,
                        rusqlite::types::ValueRef::Text(t) | rusqlite::types::ValueRef::Blob(t) => {
                            Some(t.to_vec())
                        }
                        rusqlite::types::ValueRef::Integer(n) => Some(n.to_string().into_bytes()),
                        rusqlite::types::ValueRef::Real(r) => Some(r.to_string().into_bytes()),
                    })
                })
                .collect()
        })
        .expect("query the store")
        .map(|row| row.expect("store row"))
        .collect()
}

fn text_of(cell: &Option<Vec<u8>>) -> Option<String> {
    cell.as_ref().map(|bytes| String::from_utf8_lossy(bytes).into_owned())
}

/// The ids of the stored conversations of `provider` that have a source capture.
fn captured_ids(device: &Device, provider: &str) -> Vec<String> {
    store_rows(
        device,
        &format!(
            "SELECT provider_conversation_id FROM chat_sessions WHERE provider = '{provider}' \
             AND encrypted_source_blob IS NOT NULL ORDER BY provider_conversation_id"
        ),
    )
    .iter()
    .filter_map(|row| text_of(&row[0]))
    .collect()
}

/// `throttled_until` of the `(provider, profile)` cursor row (`None` when NULL or absent).
fn throttled_until(device: &Device, provider: &str, profile: &str) -> Option<String> {
    store_rows(
        device,
        &format!(
            "SELECT throttled_until FROM chat_backfill_cursors \
             WHERE provider = '{provider}' AND profile_name = '{profile}'"
        ),
    )
    .first()
    .and_then(|row| text_of(&row[0]))
}

/// A throttled sweep resumes on a later run without reading again what it
/// captured: the throttle stop ends the sweep and opens a window, a run
/// inside the window starts no browser, and the run after it skips exactly
/// the captured conversations (not a page-scraped one) and clears the window.
#[test]
fn backfill_resumes_after_throttle() {
    let mut log = FailureLog::new(SUITE, "backfill_resumes_after_throttle");
    let device = Device::new();
    for profile in ["resume-profile", "calm-profile", "early-429-profile"] {
        device.write_profile(profile, &google_session(Utc::now().timestamp() - 60));
    }
    // The configured spacing reaches the host; the flag overrides it below.
    std::fs::write(
        device.home().join("config.toml"),
        "[ask]\nbackfill-request-spacing-ms = 1234\n",
    )
    .expect("write config.toml");
    let host = ScriptedHost::new(&device);
    let sweep_args = |profile: &'static str, extra: &[&'static str]| {
        let mut args = vec![
            "--service",
            "chatgpt",
            "--browser-profile",
            profile,
            "--json",
        ];
        args.extend_from_slice(extra);
        args
    };
    let all = [
        "conv-0001",
        "conv-0002",
        "conv-0003",
        "conv-0004",
        "conv-0005",
        "conv-0006",
    ];

    // --- Run 0: conv-0006 is stored page-scraped (no source capture).
    host.script(&[
        backfill_result(
            &["conv-0006"],
            vec![backfill_thread(
                "chatgpt",
                "conv-0006",
                "scraped answer",
                false,
            )],
        ),
        backfill_result(&["conv-0006"], vec![]),
    ]);
    let seeded = device.run_json_with_host(
        &mut log,
        "run 0 (page-scraped seed)",
        &host.path,
        &sweep_args("resume-profile", &[]),
    );
    assert_eq!(
        sweep(&seeded, "resume-profile")["scrapedCount"],
        1,
        "{seeded}"
    );
    assert_eq!(
        host.requests()[0]["requestSpacingMs"],
        1234,
        "config key must reach the host"
    );
    assert!(captured_ids(&device, "chatgpt").is_empty());

    // --- Run 1: two conversations are captured, then the host stops as
    // throttled and defers the other three.
    let mut stopped = backfill_result(
        &all[..5],
        vec![
            backfill_thread("chatgpt", "conv-0001", "answer one", true),
            backfill_thread("chatgpt", "conv-0002", "answer two", true),
        ],
    );
    stopped["throttleStop"] = serde_json::json!({ "status": 429, "retryAfterSecs": 2 });
    stopped["deferred"] = serde_json::json!(["conv-0003", "conv-0004", "conv-0005"]);
    host.script(&[stopped]);
    let run1 = device.run_json_with_host(
        &mut log,
        "run 1 (throttled)",
        &host.path,
        &sweep_args("resume-profile", &["--request-spacing-ms", "250"]),
    );
    let swept = sweep(&run1, "resume-profile");
    assert_eq!(swept["outcome"], "throttled", "{run1}");
    assert_eq!(swept["deferredCount"], 3, "{run1}");
    assert_eq!(swept["syncedCount"], 2, "{run1}");
    assert_eq!(swept["failedCount"], 0, "{run1}");
    let retry_not_before = swept["retryNotBefore"].as_str().expect("retryNotBefore").to_string();
    assert_eq!(
        throttled_until(&device, "chatgpt", "resume-profile").as_deref(),
        Some(retry_not_before.as_str())
    );
    let requests = host.requests();
    assert_eq!(requests.len(), 1, "no chunk may follow a throttle stop");
    assert_eq!(
        requests[0]["skipSessionIds"],
        serde_json::json!([]),
        "{:?}",
        requests
    );
    assert_eq!(requests[0]["requestSpacingMs"], 250);
    assert_eq!(requests[0]["throttledEarlier"], false);
    assert_eq!(captured_ids(&device, "chatgpt"), ["conv-0001", "conv-0002"]);

    // --- Run 2, inside the window: reported throttled, no host started.
    let starts_before = host.starts();
    host.script(&[]);
    let run2 = device.run_json_with_host(
        &mut log,
        "run 2 (inside the window)",
        &host.path,
        &sweep_args("resume-profile", &[]),
    );
    let waiting = sweep(&run2, "resume-profile");
    assert_eq!(waiting["outcome"], "throttled", "{run2}");
    assert_eq!(
        waiting["retryNotBefore"],
        retry_not_before.as_str(),
        "{run2}"
    );
    assert_eq!(waiting["deferredCount"], 3, "{run2}");
    assert_eq!(
        host.starts(),
        starts_before,
        "a sweep inside its throttle window starts no host"
    );

    // --- Run 3, after the window: only the captured conversations are skipped.
    let window_end = chrono::DateTime::parse_from_rfc3339(&retry_not_before)
        .expect("retryNotBefore is RFC 3339")
        .with_timezone(&Utc);
    while Utc::now() <= window_end {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    host.script(&[
        backfill_result(
            &all,
            vec![
                backfill_thread("chatgpt", "conv-0003", "answer three", true),
                backfill_thread("chatgpt", "conv-0004", "answer four", true),
                backfill_thread("chatgpt", "conv-0005", "answer five", true),
                backfill_thread("chatgpt", "conv-0006", "captured answer", true),
            ],
        ),
        backfill_result(&all, vec![]),
    ]);
    let run3 = device.run_json_with_host(
        &mut log,
        "run 3 (resumed)",
        &host.path,
        &sweep_args("resume-profile", &[]),
    );
    assert_eq!(sweep(&run3, "resume-profile")["outcome"], "ok", "{run3}");
    assert_eq!(
        sweep(&run3, "resume-profile")["retryNotBefore"],
        Value::Null,
        "{run3}"
    );
    let requests = host.requests();
    assert_eq!(
        requests[0]["skipSessionIds"],
        serde_json::json!(["conv-0001", "conv-0002"]),
        "the skip set is the captured conversations, without the page-scraped conv-0006"
    );
    assert_eq!(captured_ids(&device, "chatgpt"), all);
    assert_eq!(throttled_until(&device, "chatgpt", "resume-profile"), None);

    // --- Run 4: --force sends an empty skip set.
    host.script(&[backfill_result(&all, vec![])]);
    device.run_json_with_host(
        &mut log,
        "run 4 (--force)",
        &host.path,
        &sweep_args("resume-profile", &["--force"]),
    );
    assert_eq!(host.requests()[0]["skipSessionIds"], serde_json::json!([]));

    // --- Negative control: a sweep never throttled records no window, and
    // the next run starts at once.
    for attempt in ["calm run 1", "calm run 2"] {
        host.script(&[backfill_result(&["conv-calm-0001"], vec![])]);
        let starts = host.starts();
        let calm = device.run_json_with_host(
            &mut log,
            attempt,
            &host.path,
            &sweep_args("calm-profile", &[]),
        );
        assert_eq!(sweep(&calm, "calm-profile")["outcome"], "ok", "{calm}");
        assert_eq!(host.starts(), starts + 1, "{attempt} must start the host");
        assert_eq!(throttled_until(&device, "chatgpt", "calm-profile"), None);
    }

    // --- A 429 in one chunk makes the next chunk send `throttledEarlier`.
    let mut refused = backfill_result(
        &["conv-e-0001", "conv-e-0002"],
        vec![backfill_thread(
            "chatgpt",
            "conv-e-0001",
            "early answer",
            true,
        )],
    );
    refused["failures"] =
        serde_json::json!([{ "id": "conv-e-0002", "status": 429, "error": "HTTP 429" }]);
    host.script(&[
        refused,
        backfill_result(&["conv-e-0001", "conv-e-0002"], vec![]),
    ]);
    let early = device.run_json_with_host(
        &mut log,
        "throttledEarlier",
        &host.path,
        &sweep_args("early-429-profile", &[]),
    );
    assert_eq!(
        sweep(&early, "early-429-profile")["outcome"],
        "throttled",
        "{early}"
    );
    let flags: Vec<Value> = host.requests().iter().map(|r| r["throttledEarlier"].clone()).collect();
    assert_eq!(flags, [Value::Bool(false), Value::Bool(true)]);
}

/// A page-scraped fallback is `partial` with its count, never `ok`, and its
/// copy never replaces a captured row.
#[test]
fn backfill_reports_page_scraped_fallback_as_partial() {
    let mut log = FailureLog::new(SUITE, "backfill_reports_page_scraped_fallback_as_partial");
    let device = Device::new();
    for profile in ["page-profile", "gemini-profile", "captured-profile"] {
        device.write_profile(profile, &google_session(Utc::now().timestamp() - 60));
    }
    let host = ScriptedHost::new(&device);
    let args = |service: &'static str, profile: &'static str| {
        vec![
            "--service",
            service,
            "--browser-profile",
            profile,
            "--request-spacing-ms",
            "0",
        ]
    };
    let json_args = |service, profile| {
        let mut all = args(service, profile);
        all.push("--json");
        all
    };

    // --- conv-0101 is captured first.
    host.script(&[
        backfill_result(
            &["conv-0101"],
            vec![backfill_thread(
                "chatgpt",
                "conv-0101",
                "captured answer",
                true,
            )],
        ),
        backfill_result(&["conv-0101"], vec![]),
    ]);
    device.run_json_with_host(
        &mut log,
        "capture conv-0101",
        &host.path,
        &json_args("chatgpt", "page-profile"),
    );
    let blobs_sql = "SELECT encrypted_payload_blob, encrypted_source_blob, content_hash \
                     FROM chat_sessions WHERE provider_conversation_id = 'conv-0101'";
    let before = store_rows(&device, blobs_sql);
    assert_eq!(before.len(), 1);
    assert!(
        before[0][1].is_some(),
        "conv-0101 must have a source capture"
    );

    // --- A sweep listed from the page, with three scraped threads.
    let page_sweep = || {
        let mut scraped = backfill_result(
            &["conv-0101", "conv-0102", "conv-0103"],
            vec![
                backfill_thread("chatgpt", "conv-0101", "scraped over a capture", false),
                backfill_thread("chatgpt", "conv-0102", "scraped two", false),
                backfill_thread("chatgpt", "conv-0103", "scraped three", false),
            ],
        );
        scraped["listingSource"] = Value::from("page");
        let mut done = backfill_result(&["conv-0101", "conv-0102", "conv-0103"], vec![]);
        done["listingSource"] = Value::from("page");
        host.script(&[scraped, done]);
    };
    page_sweep();
    let report = device.run_json_with_host(
        &mut log,
        "page sweep",
        &host.path,
        &json_args("chatgpt", "page-profile"),
    );
    let page = sweep(&report, "page-profile");
    assert_eq!(page["outcome"], "partial", "{report}");
    assert_eq!(page["scrapedCount"], 2, "{report}");
    assert_eq!(page["keptCapturedCount"], 1, "{report}");
    assert_eq!(page["syncedCount"], 2, "{report}");
    assert_eq!(page["listingSource"], "page", "{report}");
    assert_eq!(page["failedCount"], 0, "{report}");

    // The captured row is untouched, byte for byte (an overwrite reseals it
    // under a fresh nonce), and still reads back with its own turns.
    assert_eq!(store_rows(&device, blobs_sql), before);
    let shown = device.run_json(
        &mut log,
        "show conv-0101",
        &[
            "chat-history",
            "show",
            "chatgpt:page-profile:conv-0101",
            "--json",
        ],
    );
    assert_eq!(
        shown["payload"]["turns"][1]["content"], "captured answer",
        "{shown}"
    );
    let scraped_rows = store_rows(
        &device,
        "SELECT provider_conversation_id, encrypted_source_blob FROM chat_sessions \
         WHERE provider_conversation_id IN ('conv-0102', 'conv-0103') ORDER BY 1",
    );
    assert_eq!(scraped_rows.len(), 2);
    assert!(
        scraped_rows.iter().all(|row| row[1].is_none()),
        "scraped rows carry no capture"
    );

    // Text mode says so on the sweep line.
    page_sweep();
    let text = device.backfill(
        &mut log,
        "page sweep (text)",
        &host.path,
        &args("chatgpt", "page-profile"),
    );
    assert!(
        text.status.success(),
        "page sweep (text) failed (see the test log)"
    );
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(
        stdout.contains("chatgpt/page-profile: partial (") && stdout.contains("scraped=2"),
        "the text line must report the scraped count (see the test log)"
    );

    // --- An API listing with one Gemini-style thread read from the page.
    let mut gemini = backfill_result(
        &["c-gem-0001"],
        vec![backfill_thread(
            "gemini",
            "c-gem-0001",
            "rendered page answer",
            false,
        )],
    );
    gemini["provider"] = Value::from("gemini");
    host.script(&[gemini, backfill_result(&["c-gem-0001"], vec![])]);
    let report = device.run_json_with_host(
        &mut log,
        "gemini sweep",
        &host.path,
        &json_args("gemini", "gemini-profile"),
    );
    let gem = sweep(&report, "gemini-profile");
    assert_eq!(gem["outcome"], "partial", "{report}");
    assert_eq!(gem["scrapedCount"], 1, "{report}");
    assert_eq!(gem["listingSource"], "api", "{report}");

    // --- Negative control: every thread captured is `ok` with nothing scraped.
    host.script(&[
        backfill_result(
            &["conv-0201", "conv-0202"],
            vec![
                backfill_thread("chatgpt", "conv-0201", "one", true),
                backfill_thread("chatgpt", "conv-0202", "two", true),
            ],
        ),
        backfill_result(&["conv-0201", "conv-0202"], vec![]),
    ]);
    let report = device.run_json_with_host(
        &mut log,
        "captured sweep",
        &host.path,
        &json_args("chatgpt", "captured-profile"),
    );
    let ok = sweep(&report, "captured-profile");
    assert_eq!(ok["outcome"], "ok", "{report}");
    assert_eq!(ok["scrapedCount"], 0, "{report}");
    assert_eq!(ok["keptCapturedCount"], 0, "{report}");
    assert_eq!(ok["listingSource"], "api", "{report}");
}

// ---------------------------------------------------------------------------
// HBR3: a store read that fails never opens the way (§6.6 "Fails closed")
// ---------------------------------------------------------------------------

/// Run `sql` against the device's chat history store, writable. The tests
/// below use it to make one store read fail with a real SQLite error.
fn store_exec(device: &Device, sql: &str) {
    rusqlite::Connection::open(device.home().join("daemon.sqlite"))
        .expect("open the chat history store for writing")
        .execute_batch(sql)
        .expect("alter the chat history store");
}

/// Parse the `--json` report a failing single-sweep run still prints.
fn failed_report(output: &Output, label: &str) -> Value {
    assert!(
        !output.status.success(),
        "{label} must fail a single-sweep run (see the test log)"
    );
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("{label}: stdout is not JSON ({e})"))
}

/// A failed check for a stored capture never lets a page-scraped copy
/// replace the captured row: the sweep is `error`, naming the check, and the
/// row's sealed blobs are unchanged.
///
/// The check fails for real. `encrypted_source_blob` is renamed and replaced
/// by a virtual generated column of the same name whose value, while the row
/// holds its captured `content_hash`, is `abs(i64::MIN)`: SQLite raises
/// "integer overflow" whenever a query reads it then, as `has_session_source`
/// does. The column is not computed for the old row when the session upsert
/// replaces the payload (and so the hash), so a store that ignored the failed
/// check would store the scraped copy. `--force` keeps the sweep from reading
/// the captured ids first (that read fails on the same column and ends the
/// sweep before any thread); it is also the run where this check is the only
/// guard.
#[test]
fn backfill_keeps_captured_row_when_capture_check_fails() {
    let mut log = FailureLog::new(
        SUITE,
        "backfill_keeps_captured_row_when_capture_check_fails",
    );
    let device = Device::new();
    device.write_profile(
        "check-profile",
        &google_session(Utc::now().timestamp() - 60),
    );
    let host = ScriptedHost::new(&device);
    let args = [
        "--service",
        "chatgpt",
        "--browser-profile",
        "check-profile",
        "--request-spacing-ms",
        "0",
        "--json",
    ];

    host.script(&[
        backfill_result(
            &["conv-0301"],
            vec![backfill_thread(
                "chatgpt",
                "conv-0301",
                "captured answer",
                true,
            )],
        ),
        backfill_result(&["conv-0301"], vec![]),
    ]);
    device.run_json_with_host(&mut log, "capture conv-0301", &host.path, &args);
    let before = store_rows(
        &device,
        "SELECT encrypted_payload_blob, encrypted_source_blob, content_hash \
         FROM chat_sessions WHERE provider_conversation_id = 'conv-0301'",
    );
    assert_eq!(before.len(), 1);
    assert!(
        before[0][1].is_some(),
        "conv-0301 must have a source capture"
    );

    let captured_hash: String = before[0][2]
        .as_deref()
        .expect("content_hash")
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    store_exec(
        &device,
        &format!(
            "ALTER TABLE chat_sessions RENAME COLUMN encrypted_source_blob TO saved_source_blob;
             ALTER TABLE chat_sessions ADD COLUMN encrypted_source_blob BLOB GENERATED ALWAYS AS \
               (CASE WHEN content_hash = X'{captured_hash}' \
                THEN abs(-9223372036854775807 - 1) ELSE saved_source_blob END) VIRTUAL;"
        ),
    );

    // The same conversation, page-scraped. The second chunk is scripted so
    // that a sweep which stored the copy would go on and end `partial`.
    host.script(&[
        backfill_result(
            &["conv-0301"],
            vec![backfill_thread(
                "chatgpt",
                "conv-0301",
                "scraped over a capture",
                false,
            )],
        ),
        backfill_result(&["conv-0301"], vec![]),
    ]);
    let mut forced = args.to_vec();
    forced.push("--force");
    let output = device.backfill(&mut log, "scraped sweep, check fails", &host.path, &forced);
    let report = failed_report(&output, "scraped sweep, check fails");
    let swept = sweep(&report, "check-profile");
    assert_eq!(swept["outcome"], "error", "{report}");
    assert_eq!(swept["syncedCount"], 0, "{report}");
    assert_eq!(swept["scrapedCount"], 0, "{report}");
    assert_eq!(swept["keptCapturedCount"], 0, "{report}");
    let error = swept["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("chatgpt:check-profile:conv-0301 has a source capture")
            && error.contains("integer overflow"),
        "the error must name the failed check and its cause: {report}"
    );
    assert_eq!(
        host.requests().len(),
        1,
        "no chunk may follow the failed check"
    );

    // Byte for byte: an overwrite would reseal the payload under a fresh nonce.
    let after = store_rows(
        &device,
        "SELECT encrypted_payload_blob, saved_source_blob, content_hash \
         FROM chat_sessions WHERE provider_conversation_id = 'conv-0301'",
    );
    assert_eq!(after, before, "the captured row must be untouched");
}

/// A sweep state that cannot be read never lets a sweep skip its throttle
/// window: the sweep is `error`, naming the read, and no host is started.
/// `--ignore-throttle` sweeps anyway, with a warning, and a sweep that then
/// fails does not overwrite the unread state.
///
/// The read fails for real: the cursor row holds an open window and a
/// `deferred_count` that is text, not an integer, which SQLite keeps as text
/// (no numeric affinity applies) and the store cannot decode. The store's
/// other reads and writes of the row are unaffected.
#[test]
fn backfill_does_not_skip_unreadable_throttle_window() {
    let mut log = FailureLog::new(SUITE, "backfill_does_not_skip_unreadable_throttle_window");
    let device = Device::new();
    device.write_profile(
        "window-profile",
        &google_session(Utc::now().timestamp() - 60),
    );
    let host = ScriptedHost::new(&device);
    let args = |extra: &[&'static str]| {
        let mut all = vec![
            "--service",
            "chatgpt",
            "--browser-profile",
            "window-profile",
            "--request-spacing-ms",
            "0",
            "--json",
        ];
        all.extend_from_slice(extra);
        all
    };
    let listed = || backfill_result(&["conv-0401"], vec![]);

    // A first sweep records the cursor row; it is then given an open window
    // and an undecodable deferred count.
    host.script(&[listed()]);
    device.run_json_with_host(&mut log, "first sweep", &host.path, &args(&[]));
    let window =
        (Utc::now() + chrono::Duration::hours(1)).to_rfc3339_opts(SecondsFormat::Secs, true);
    store_exec(
        &device,
        &format!(
            "UPDATE chat_backfill_cursors SET throttled_until = '{window}', \
             last_outcome = 'throttled', deferred_count = 'invented-not-a-count' \
             WHERE provider = 'chatgpt' AND profile_name = 'window-profile'"
        ),
    );
    let state_sql = "SELECT throttled_until, last_outcome, deferred_count \
                     FROM chat_backfill_cursors \
                     WHERE provider = 'chatgpt' AND profile_name = 'window-profile'";
    let stored = store_rows(&device, state_sql);

    // Scripted so that a sweep which skipped the window would end `ok`.
    host.script(&[listed()]);
    let starts = host.starts();
    let output = device.backfill(&mut log, "unreadable state", &host.path, &args(&[]));
    let report = failed_report(&output, "unreadable state");
    let swept = sweep(&report, "window-profile");
    assert_eq!(swept["outcome"], "error", "{report}");
    let error = swept["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("Failed to read the backfill sweep state")
            && error.contains("--ignore-throttle"),
        "the error must name the failed read and the way past it: {report}"
    );
    assert_eq!(
        host.starts(),
        starts,
        "no host may start while the window is unknown"
    );
    assert_eq!(
        store_rows(&device, state_sql),
        stored,
        "a sweep not started records nothing"
    );

    // --ignore-throttle sweeps, warning; a failing sweep (the host answers no
    // chunk) leaves the unread state as it was.
    host.script(&[]);
    let output = device.backfill(
        &mut log,
        "ignore-throttle, host fails",
        &host.path,
        &args(&["--ignore-throttle"]),
    );
    let report = failed_report(&output, "ignore-throttle, host fails");
    assert_eq!(
        sweep(&report, "window-profile")["outcome"],
        "error",
        "{report}"
    );
    assert_eq!(
        host.starts(),
        starts + 1,
        "--ignore-throttle must start the host"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Failed to read the backfill sweep state"),
        "--ignore-throttle must warn that the state is unreadable (see the test log)"
    );
    assert_eq!(
        store_rows(&device, state_sql),
        stored,
        "a failed sweep must not overwrite a window it could not read"
    );

    // An `ok` sweep's state does not depend on the old one, so it replaces it.
    host.script(&[listed()]);
    let report = device.run_json_with_host(
        &mut log,
        "ignore-throttle, ok",
        &host.path,
        &args(&["--ignore-throttle"]),
    );
    assert_eq!(
        sweep(&report, "window-profile")["outcome"],
        "ok",
        "{report}"
    );
    assert_eq!(throttled_until(&device, "chatgpt", "window-profile"), None);
}

/// A throttle window that cannot be recorded never lets the next run hammer
/// the account: the sweep that was stopped as throttled is reported `error`,
/// its reason naming the throttle and the failed write, the report is still
/// printed (`--json` and text) and the run fails.
///
/// The write fails for real. Two triggers on `chat_backfill_cursors` raise
/// `RAISE(ABORT, …)` on an insert or update that sets `throttled_until`, which
/// only the sweep-outcome write does: the cursor bookkeeping each chunk writes
/// leaves `throttled_until` NULL, so it, and every other write of the sweep,
/// still succeeds, and the sweep ends `throttled` up to that write.
#[test]
fn backfill_reports_unrecordable_throttle_window_as_error() {
    let mut log = FailureLog::new(
        SUITE,
        "backfill_reports_unrecordable_throttle_window_as_error",
    );
    let device = Device::new();
    device.write_profile(
        "unrecorded-profile",
        &google_session(Utc::now().timestamp() - 60),
    );
    let host = ScriptedHost::new(&device);
    let args = |extra: &[&'static str]| {
        let mut all = vec![
            "--service",
            "chatgpt",
            "--browser-profile",
            "unrecorded-profile",
            "--request-spacing-ms",
            "0",
        ];
        all.extend_from_slice(extra);
        all
    };
    let listed = ["conv-0501", "conv-0502", "conv-0503"];

    // A first, unthrottled sweep records the cursor row and its state.
    host.script(&[backfill_result(&listed[..1], vec![])]);
    device.run_json_with_host(&mut log, "first sweep", &host.path, &args(&["--json"]));
    let state_sql = "SELECT throttled_until, last_outcome, deferred_count \
                     FROM chat_backfill_cursors \
                     WHERE provider = 'chatgpt' AND profile_name = 'unrecorded-profile'";
    let stored = store_rows(&device, state_sql);
    assert_eq!(
        stored,
        vec![vec![None, Some(b"ok".to_vec()), Some(b"0".to_vec())]],
        "the first sweep must record an ok state without a window"
    );
    store_exec(
        &device,
        "CREATE TRIGGER invented_refuse_window_insert BEFORE INSERT ON chat_backfill_cursors \
           WHEN NEW.throttled_until IS NOT NULL \
           BEGIN SELECT RAISE(ABORT, 'invented refusal of the throttle window'); END;
         CREATE TRIGGER invented_refuse_window_update BEFORE UPDATE ON chat_backfill_cursors \
           WHEN NEW.throttled_until IS NOT NULL \
           BEGIN SELECT RAISE(ABORT, 'invented refusal of the throttle window'); END;",
    );

    // One conversation is captured, then the host stops as throttled. No
    // second chunk is scripted, so a sweep that went on would fail otherwise.
    let throttled = || {
        let mut stopped = backfill_result(
            &listed,
            vec![backfill_thread(
                "chatgpt",
                "conv-0501",
                "answer before the stop",
                true,
            )],
        );
        stopped["throttleStop"] = serde_json::json!({ "status": 429, "retryAfterSecs": 600 });
        stopped["deferred"] = serde_json::json!(["conv-0502", "conv-0503"]);
        stopped
    };
    host.script(&[throttled()]);
    let output = device.backfill(
        &mut log,
        "throttled, window not recorded (--json)",
        &host.path,
        &args(&["--json"]),
    );
    let report = failed_report(&output, "throttled, window not recorded (--json)");
    let swept = sweep(&report, "unrecorded-profile");
    assert_eq!(swept["outcome"], "error", "{report}");
    assert_eq!(swept["status"], "error", "{report}");
    let error = swept["error"].as_str().unwrap_or_default();
    assert!(
        error.starts_with("throttled, but the throttle window could not be recorded: ")
            && error.contains("invented refusal of the throttle window"),
        "the error must name the throttle and the failed write with its cause: {report}"
    );
    // The sweep itself is reported as it ended.
    assert_eq!(swept["syncedCount"], 1, "{report}");
    assert_eq!(swept["deferredCount"], 2, "{report}");
    assert!(swept["retryNotBefore"].is_string(), "{report}");
    assert_eq!(host.requests().len(), 1, "no chunk may follow the stop");
    assert_eq!(
        store_rows(&device, state_sql),
        stored,
        "the refused write must leave the stored state as it was"
    );
    assert_eq!(captured_ids(&device, "chatgpt"), vec!["conv-0501"]);

    // Text mode: the sweep line shows the same reason, and the run fails.
    host.script(&[throttled()]);
    let output = device.backfill(
        &mut log,
        "throttled, window not recorded (text)",
        &host.path,
        &args(&[]),
    );
    assert!(
        !output.status.success(),
        "the text-mode run must fail too (see the test log)"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.lines().any(|line| {
            line.starts_with("  chatgpt/unrecorded-profile: error (")
                && line.contains(" - throttled, but the throttle window could not be recorded: ")
                && line.contains("invented refusal of the throttle window")
        }),
        "the text report must carry the error line (see the test log)"
    );
    assert_eq!(
        store_rows(&device, state_sql),
        stored,
        "the refused write must leave the stored state as it was"
    );
}
