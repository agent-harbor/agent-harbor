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
//!   JSON-RPC (`ready`, `listConversationEnvelopes`, `fetchConversations`,
//!   `shutdown`, one host session per sweep since HBR6) and answers with the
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
//! page-scraped fallback is reported `partial`. Since HBR6 their stand-in host
//! is the scripted one of `common/sync_host.rs`, which answers the listing
//! pages and every read from scripted answers (`throttleStop`,
//! `listingSource`, threads with or without `source`) and records every
//! request it receives, so the tests assert on what the CLI sent (the reads,
//! `requestSpacingMs`, `throttledEarlier`) and on whether a host was started
//! at all. How the real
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

use ah_process_output::ReliableOutput;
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
#[path = "common/history_db.rs"]
mod history_db;
#[path = "common/isolated_keychain.rs"]
mod isolated_keychain;
#[path = "common/source_chrome.rs"]
mod source_chrome;
use failure_log::FailureLog;

#[path = "common/mock_vault_relay.rs"]
mod mock_vault_relay;
use mock_vault_relay::{MockVaultRelay, write_session};

#[path = "common/sync_host.rs"]
mod sync_host;
use sync_host::{
    Conv, SyncHost, failure_answer, invented_account_id, invented_account_key, thread_answer,
    whole_page,
};

const SUITE: &str = "chat-history-backfill-outcomes";
const PASSPHRASE: &str = "backfill-outcomes-passphrase";
/// A Gemini profile imported from the source browser; the source-browser
/// cases. Its Google session is device-bound (DBSC), so it never reaches the
/// vault (`specs/Credential-Minting-and-Sync.md`, sync policy by tier).
const DANA: &str = "dana.example@example.test";
/// A ChatGPT profile refreshed on another device and pushed; the vault case.
/// ChatGPT's session cookie is not device-bound, so the profile syncs.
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
        // macOS keeps the history key in the login Keychain only; give this
        // home one of its own (see the module).
        isolated_keychain::provision(&device.home());
        std::fs::create_dir_all(device.profiles_dir()).expect("mkdir profiles");
        // A pre-provisioned chat history master key: on Linux it keeps the
        // store off the Secret Service, which a headless test host may not
        // have; on macOS the first `ah` imports it into the test keychain.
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
        source_chrome::default_profile(&self.home())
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
            // The OS store is this test's own (`isolated_keychain`): a test
            // run may use it only when the harness says so.
            .env(ah_local_db::TEST_ISOLATED_OS_STORE_ENV, "1")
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
        let output = self.command(args).reliable_output().expect("spawn ah");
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
        let output = command.reliable_output().expect("spawn ah backfill");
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

/// A ChatGPT cookie created at `created` (Unix seconds).
fn chatgpt_cookie(name: &str, created: i64) -> Cookie {
    Cookie {
        domain: ".chatgpt.com".to_string(),
        ..google_cookie(name, created)
    }
}

/// A ChatGPT sign-in: its one session cookie
/// (`specs/Encrypted-Chat-History-Database.md` §6.5 "Stale sessions").
fn chatgpt_session(created: i64) -> Vec<Cookie> {
    vec![chatgpt_cookie("__Secure-next-auth.session-token", created)]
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
    ah_test_process_tree::write_executable(&host, script).expect("write stand-in automation host");
    host
}

/// Stand-in host answering per profile directory, in one session per sweep
/// as the real host does, with the wire shapes of
/// `listConversationEnvelopes` and `fetchConversations`
/// (`specs/Chat-History-Sync-State.md` §5.7): a signed-out page (`-32003`), a
/// signed-in account with no conversations, a failed listing (`-32603`), a
/// sweep with one unreadable conversation, and a rate-limited one; each
/// signed-in result carries its account's provider account id (HBR8, §4.1.1).
const OUTCOMES_HOST: &str = r#"#!/bin/sh
printf '%s\n' '{"jsonrpc":"2.0","method":"ready"}'
while IFS= read -r request; do
  case "$request" in
    *'"method":"shutdown"'*) exit 0 ;;
    *'"method":"listConversationEnvelopes"'*) kind=list ;;
    *'"method":"fetchConversations"'*) kind=fetch ;;
    *) exit 11 ;;
  esac
  id="$(printf '%s\n' "$request" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')"
  test -n "$id" || exit 13
  case "$request" in
    *'/signed-out-profile"'*)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32003,"message":"Signed out of gemini: the conversation listing came back empty and the sign-in page is showing","data":{"provider":"gemini","loginStatus":{"status":"not_authenticated"},"listing":"empty"}}}\n' "$id"
      ;;
    *'/listing-failed"'*)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32603,"message":"Listing gemini conversations failed: no conversation rows and no MaZiqc answer (login status=authenticated)","data":{"provider":"gemini"}}}\n' "$id"
      ;;
    *'/empty-account"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"providerAccountId":"100000000000000000001","accountEmail":"empty.example@example.test","contexts":["default"],"items":[],"end":true,"listingSource":"api"}}\n' "$id"
      ;;
    *'/partial-account"'*)
      if [ "$kind" = list ]; then
        printf '{"jsonrpc":"2.0","id":%s,"result":{"providerAccountId":"100000000000000000002","accountEmail":"partial.example@example.test","contexts":["default"],"items":[{"id":"c-partial-1","archived":false,"accountContext":"default"},{"id":"c-partial-2","archived":false,"accountContext":"default"}],"end":true,"listingSource":"api"}}\n' "$id"
      else
        case "$request" in
          *'"id":"c-partial-1"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"providerAccountId":"100000000000000000002","threads":[{"id":"c-partial-1","title":"Readable","turns":[{"role":"user","content":"question one"},{"role":"assistant","content":"answer one"}]}],"empty":[],"failures":[],"deferred":[]}}\n' "$id"
            ;;
          *)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"providerAccountId":"100000000000000000002","threads":[],"empty":[],"failures":[{"id":"c-partial-2","status":500,"kind":"server","error":"HTTP 500"}],"deferred":[]}}\n' "$id"
            ;;
        esac
      fi
      ;;
    *'/throttled-account"'*)
      if [ "$kind" = list ]; then
        printf '{"jsonrpc":"2.0","id":%s,"result":{"providerAccountId":"100000000000000000003","accountEmail":"throttled.example@example.test","contexts":["default"],"items":[{"id":"c-thr-1","archived":false,"accountContext":"default"},{"id":"c-thr-2","archived":false,"accountContext":"default"},{"id":"c-thr-3","archived":false,"accountContext":"default"}],"end":true,"listingSource":"api"}}\n' "$id"
      else
        case "$request" in
          *'"id":"c-thr-1"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"providerAccountId":"100000000000000000003","threads":[{"id":"c-thr-1","title":"Read before the limit","turns":[{"role":"user","content":"question two"},{"role":"assistant","content":"answer two"}]}],"empty":[],"failures":[],"deferred":[]}}\n' "$id"
            ;;
          *'"id":"c-thr-2"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"providerAccountId":"100000000000000000003","threads":[],"empty":[],"failures":[{"id":"c-thr-2","status":429,"kind":"client","error":"HTTP 429"}],"deferred":[]}}\n' "$id"
            ;;
          *)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"providerAccountId":"100000000000000000003","threads":[],"empty":[],"failures":[{"id":"c-thr-3","status":403,"kind":"forbidden","error":"HTTP 403"}],"deferred":[]}}\n' "$id"
            ;;
        esac
      fi
      ;;
    *) exit 12 ;;
  esac
done
"#;

/// Stand-in host for a signed-out profile, whatever its name and provider:
/// it answers for the provider the listing request names.
const SIGNED_OUT_HOST: &str = r#"#!/bin/sh
printf '%s\n' '{"jsonrpc":"2.0","method":"ready"}'
while IFS= read -r request; do
  case "$request" in
    *'"method":"shutdown"'*) exit 0 ;;
    *'"method":"listConversationEnvelopes"'*) ;;
    *) exit 11 ;;
  esac
  id="$(printf '%s\n' "$request" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')"
  test -n "$id" || exit 13
  provider="$(printf '%s\n' "$request" | sed -n 's/.*"provider":"\([a-z]*\)".*/\1/p')"
  test -n "$provider" || exit 14
  printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32003,"message":"Signed out of %s: the sign-in page is showing","data":{"provider":"%s"}}}\n' "$id" "$provider" "$provider"
done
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

    /// Backfill a signed-out `provider` profile and return its `staleness`
    /// block.
    fn staleness(
        &self,
        log: &mut FailureLog,
        label: &str,
        host: &Path,
        relay: &MockVaultRelay,
        provider: &str,
        profile: &str,
    ) -> Value {
        let output = self.backfill(
            log,
            label,
            host,
            &[
                "--service",
                provider,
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
///
/// The vault case is a ChatGPT profile: a Google session is device-bound
/// (DBSC) and `ah credentials push` refuses it
/// (`specs/Credential-Minting-and-Sync.md`, sync policy by tier), so a Gemini
/// profile never has a vault copy to be newer. The Gemini profile covers the
/// source-browser cases and asserts that refusal.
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

    // --- Device A: ERIN, a ChatGPT profile written directly; push both.
    // Besides the session, the profile holds a non-session ChatGPT cookie
    // (`oai-did`, which the site re-sets all the time) newer than any session
    // cookie in this test, so only a comparison of session cookies sees the
    // vault copy below as newer; comparing every cookie would call ERIN
    // current.
    let mut erin_cookies = chatgpt_session(base);
    erin_cookies.push(chatgpt_cookie("oai-did", base + 3_600));
    device_a.write_profile(ERIN, &erin_cookies);
    device_a.enroll(&mut log, &relay, "device-a");
    let pushed = device_a.run_json(
        &mut log,
        "push from A",
        &["credentials", "--json", "push", "--server", &relay.base_url],
    );
    assert!(
        strings(&pushed["pushed"]).contains(&ah_vault::object_id(ERIN, "browser-profile")),
        "{pushed}"
    );
    // DANA's Google session is device-bound: refused, never sealed.
    assert!(
        !strings(&pushed["pushed"]).contains(&ah_vault::object_id(DANA, "browser-profile")),
        "{pushed}"
    );
    let dana_refused = format!("{DANA}/browser-profile: device-bound (DBSC) session");
    assert!(
        strings(&pushed["registry"]["refused"])
            .iter()
            .any(|r| r.starts_with(&dana_refused)),
        "{pushed}"
    );

    // --- Case 1, not stale: every copy of DANA's session is as old as the
    // profile's, so the account itself is signed out. The only copy is the
    // source browser's; the vault holds none.
    let current = device_a.staleness(&mut log, "dana current", &host, &relay, "gemini", DANA);
    assert_eq!(current["state"], "current", "{current}");
    assert_eq!(current["newerCopies"], serde_json::json!([]), "{current}");
    assert!(
        strings(&current["notes"]).contains(&"vault: it holds no copy of this profile".to_string()),
        "{current}"
    );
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
    device_b.write_profile_cookies(ERIN, &chatgpt_session(refreshed_at));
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
    let stale_vault =
        device_a.staleness(&mut log, "erin vault newer", &host, &relay, "chatgpt", ERIN);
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
            "chatgpt",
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
        stdout.contains(&format!("chatgpt/{ERIN}: not-authenticated"))
            && stdout.contains(&format!("session is stale for profile '{ERIN}'"))
            && stdout.contains("refresh with: ah credentials pull"),
        "text mode must name the stale profile and its refresh (see the test log)"
    );

    device_a.run_json(
        &mut log,
        "pull on A",
        &["credentials", "--json", "pull", "--server", &relay.base_url],
    );
    let after_pull =
        device_a.staleness(&mut log, "erin after pull", &host, &relay, "chatgpt", ERIN);
    assert_eq!(after_pull["state"], "current", "{after_pull}");

    // --- Case 3, the source browser is newer: Chrome rotated DANA's cookie.
    let rotated_at = base + 600;
    ChromiumCookieStore::new(&source)
        .write_cookies(&[google_cookie("__Secure-1PSIDTS", rotated_at)])
        .expect("rotate the source session cookie");
    let stale_source =
        device_a.staleness(&mut log, "dana source newer", &host, &relay, "gemini", DANA);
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
    let refreshed =
        device_a.staleness(&mut log, "dana after import", &host, &relay, "gemini", DANA);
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
/// The stand-in host of the HBR3 and HBR6 tests: `common/sync_host.rs`
/// says what it speaks and how it is scripted. It logs every request and
/// every start, so the tests assert on what the CLI sent (the reads,
/// `requestSpacingMs`, `throttledEarlier`) and on whether a host was started
/// at all. How the real host produces those fields against a throttling
/// server is covered in real Chromium by
/// `chatgpt_reads_paced_and_honour_retry_after`
/// (`electron-app/src/main/browser-automation/adapters/__tests__/chat-history-paced-reads.test.ts`).
fn scripted_host(device: &Device) -> SyncHost {
    SyncHost::new(device.root.path())
}

/// Script `profile`'s listing: the conversations `ids` (newest first, a
/// minute apart), in one page, signed in as `email`, from the endpoint or
/// (`page`) from the page.
fn list(host: &SyncHost, profile: &str, email: &str, ids: &[&str], page: bool) {
    host.clear_listing(profile);
    let newest = chrono::DateTime::parse_from_rfc3339("2026-10-15T12:00:00Z")
        .expect("time")
        .with_timezone(&Utc);
    let convs: Vec<Conv> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| Conv::new(id, newest - chrono::Duration::minutes(i as i64)))
        .collect();
    let mut first = whole_page(&convs);
    if page {
        first["listingSource"] = Value::from("page");
    }
    first["accountEmail"] = Value::from(email);
    first["contexts"] = serde_json::json!(["default"]);
    host.answer_list(profile, "first", &first);
    host.sign_in(profile, email);
    host.answer_list(profile, "default-0-start", &whole_page(&convs));
    host.answer_list(profile, "default-1-start", &whole_page(&[]));
}

/// The ids read in the run since the last [`SyncHost::new_run`].
fn reads(host: &SyncHost) -> Vec<String> {
    host.fetched_ids()
}

/// Rows of the device's chat history store, read directly (no decryption).
fn store_rows(device: &Device, sql: &str) -> Vec<Vec<Option<Vec<u8>>>> {
    // The sessions are in `history.sqlite`, the sync state in
    // `daemon.sqlite` (SDS3); the view sees both.
    let daemon = device.home().join("daemon.sqlite");
    let db = history_db::open_history_view(
        &daemon,
        &device.root.path().join("chat-history.master.key"),
        true,
    );
    let sql = history_db::history_sql(&daemon, sql);
    let mut statement = db.prepare(&sql).expect("prepare store query");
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
/// inside the window starts no browser, and the run after it reads exactly
/// what is not captured (a page-scraped row included) and clears the window.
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
    let host = scripted_host(&device);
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
    let template = thread_answer("chatgpt", "__ID__", "answer about __ID__", true);
    host.answer_fetch_default("resume-profile", &template);

    // --- Run 0: conv-0006 is stored page-scraped (no source capture).
    list(&host, "resume-profile", DANA, &["conv-0006"], false);
    host.answer_fetch(
        "resume-profile",
        "conv-0006",
        &thread_answer("chatgpt", "conv-0006", "scraped answer", false),
    );
    host.new_run();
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
        host.requests()[0].1["requestSpacingMs"],
        1234,
        "config key must reach the host"
    );
    assert!(captured_ids(&device, "chatgpt").is_empty());
    host.clear_fetch("resume-profile", "conv-0006");

    // --- Run 1: two conversations are captured, then the host stops as
    // throttled; the rest is deferred (the page-scraped conv-0006 included).
    list(&host, "resume-profile", DANA, &all, false);
    host.new_run();
    host.throttle_after(2, 2);
    let run1 = device.run_json_with_host(
        &mut log,
        "run 1 (throttled)",
        &host.path,
        &sweep_args("resume-profile", &["--request-spacing-ms", "250"]),
    );
    let swept = sweep(&run1, "resume-profile");
    assert_eq!(swept["outcome"], "throttled", "{run1}");
    assert_eq!(swept["deferredCount"], 4, "{run1}");
    assert_eq!(swept["syncedCount"], 2, "{run1}");
    assert_eq!(swept["failedCount"], 0, "{run1}");
    let retry_not_before = swept["retryNotBefore"].as_str().expect("retryNotBefore").to_string();
    assert_eq!(
        throttled_until(&device, "chatgpt", "resume-profile").as_deref(),
        Some(retry_not_before.as_str())
    );
    assert_eq!(
        reads(&host),
        ["conv-0001", "conv-0002", "conv-0003"],
        "no read may follow a throttle stop"
    );
    let requests = host.requests();
    assert!(
        requests.iter().all(|(_, p)| p["requestSpacingMs"] == 250),
        "{requests:?}"
    );
    assert_eq!(requests[0].1["throttledEarlier"], false);
    assert_eq!(captured_ids(&device, "chatgpt"), ["conv-0001", "conv-0002"]);

    // --- Run 2, inside the window: reported throttled, no host started.
    let starts_before = host.starts();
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
    assert_eq!(waiting["deferredCount"], 4, "{run2}");
    assert_eq!(
        host.starts(),
        starts_before,
        "a sweep inside its throttle window starts no host"
    );

    // --- Run 3, after the window: what is not captured is read, nothing else.
    let window_end = chrono::DateTime::parse_from_rfc3339(&retry_not_before)
        .expect("retryNotBefore is RFC 3339")
        .with_timezone(&Utc);
    while Utc::now() <= window_end {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    host.new_run();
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
    assert_eq!(
        reads(&host),
        ["conv-0003", "conv-0004", "conv-0005", "conv-0006"],
        "the captured conversations are not read again; the page-scraped conv-0006 is"
    );
    assert_eq!(captured_ids(&device, "chatgpt"), all);
    assert_eq!(throttled_until(&device, "chatgpt", "resume-profile"), None);

    // --- Run 4: --force reads every listed conversation again.
    host.new_run();
    device.run_json_with_host(
        &mut log,
        "run 4 (--force)",
        &host.path,
        &sweep_args("resume-profile", &["--force"]),
    );
    assert_eq!(reads(&host), all);

    // --- Negative control: a sweep never throttled records no window, and
    // the next run starts at once.
    list(&host, "calm-profile", ERIN, &["conv-calm-0001"], false);
    host.answer_fetch_default("calm-profile", &template);
    for attempt in ["calm run 1", "calm run 2"] {
        host.new_run();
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

    // --- A 429 in one read makes the next request send `throttledEarlier`.
    list(
        &host,
        "early-429-profile",
        "early.example@example.test",
        &["conv-e-0001", "conv-e-0002"],
        false,
    );
    host.answer_fetch_default("early-429-profile", &template);
    host.answer_fetch(
        "early-429-profile",
        "conv-e-0001",
        &failure_answer("conv-e-0001", 429, "client"),
    );
    host.new_run();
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
    let flags: Vec<(String, Value)> = host
        .requests()
        .into_iter()
        .map(|(m, p)| (m, p["throttledEarlier"].clone()))
        .collect();
    assert_eq!(
        flags,
        [
            ("listConversationEnvelopes".to_string(), Value::Bool(false)),
            ("listConversationEnvelopes".to_string(), Value::Bool(false)),
            ("fetchConversations".to_string(), Value::Bool(false)),
            ("fetchConversations".to_string(), Value::Bool(true)),
        ]
    );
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
    let host = scripted_host(&device);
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
    let json_args = |service, profile, extra: &[&'static str]| {
        let mut all = args(service, profile);
        all.push("--json");
        all.extend_from_slice(extra);
        all
    };

    // --- conv-0101 is captured first.
    list(&host, "page-profile", DANA, &["conv-0101"], false);
    host.answer_fetch(
        "page-profile",
        "conv-0101",
        &thread_answer("chatgpt", "conv-0101", "captured answer", true),
    );
    host.new_run();
    device.run_json_with_host(
        &mut log,
        "capture conv-0101",
        &host.path,
        &json_args("chatgpt", "page-profile", &[]),
    );
    let blobs_sql = "SELECT encrypted_payload_blob, encrypted_source_blob, content_hash \
                     FROM chat_sessions WHERE provider_conversation_id = 'conv-0101'";
    let before = store_rows(&device, blobs_sql);
    assert_eq!(before.len(), 1);
    assert!(
        before[0][1].is_some(),
        "conv-0101 must have a source capture"
    );

    // --- A sweep listed from the page, reading three scraped threads
    // (`--force`, so the captured conv-0101 is read again too).
    list(
        &host,
        "page-profile",
        DANA,
        &["conv-0101", "conv-0102", "conv-0103"],
        true,
    );
    for (id, answer) in [
        ("conv-0101", "scraped over a capture"),
        ("conv-0102", "scraped two"),
        ("conv-0103", "scraped three"),
    ] {
        host.answer_fetch(
            "page-profile",
            id,
            &thread_answer("chatgpt", id, answer, false),
        );
    }
    host.new_run();
    let report = device.run_json_with_host(
        &mut log,
        "page sweep",
        &host.path,
        &json_args("chatgpt", "page-profile", &["--force"]),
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
    // A new session's id carries its account (spec §6.4).
    let session = format!(
        "chatgpt:{}:conv-0101",
        invented_account_key("chatgpt", DANA)
    );
    let shown = device.run_json(
        &mut log,
        "show conv-0101",
        &["chat-history", "show", &session, "--json"],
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
    host.new_run();
    let mut text_args = args("chatgpt", "page-profile");
    text_args.push("--force");
    let text = device.backfill(&mut log, "page sweep (text)", &host.path, &text_args);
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
    list(
        &host,
        "gemini-profile",
        "gemini.example@example.test",
        &["c-gem-0001"],
        false,
    );
    host.answer_fetch(
        "gemini-profile",
        "c-gem-0001",
        &thread_answer("gemini", "c-gem-0001", "rendered page answer", false),
    );
    host.new_run();
    let report = device.run_json_with_host(
        &mut log,
        "gemini sweep",
        &host.path,
        &json_args("gemini", "gemini-profile", &[]),
    );
    let gem = sweep(&report, "gemini-profile");
    assert_eq!(gem["outcome"], "partial", "{report}");
    assert_eq!(gem["scrapedCount"], 1, "{report}");
    assert_eq!(gem["listingSource"], "api", "{report}");

    // --- Negative control: every thread captured is `ok` with nothing scraped.
    list(
        &host,
        "captured-profile",
        ERIN,
        &["conv-0201", "conv-0202"],
        false,
    );
    host.answer_fetch_default(
        "captured-profile",
        &thread_answer("chatgpt", "__ID__", "captured __ID__", true),
    );
    host.new_run();
    let report = device.run_json_with_host(
        &mut log,
        "captured sweep",
        &host.path,
        &json_args("chatgpt", "captured-profile", &[]),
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
    history_db::exec_on_store(
        &device.home().join("daemon.sqlite"),
        &device.root.path().join("chat-history.master.key"),
        sql,
    );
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
/// "integer overflow" whenever a query reads it then, as the write path does
/// when it checks the row it would write (`specs/Chat-History-Sync-State.md`
/// §6.4, in the write's own transaction). The column is not computed for the
/// old row when the session upsert replaces the payload (and so the hash), so
/// a store that ignored the failed check would store the scraped copy.
/// `--force` queues the captured row for a read again; it is also the run
/// where this check is the only guard.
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
    let host = scripted_host(&device);
    let args = [
        "--service",
        "chatgpt",
        "--browser-profile",
        "check-profile",
        "--request-spacing-ms",
        "0",
        "--json",
    ];

    list(&host, "check-profile", DANA, &["conv-0301"], false);
    host.answer_fetch(
        "check-profile",
        "conv-0301",
        &thread_answer("chatgpt", "conv-0301", "captured answer", true),
    );
    host.new_run();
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

    // The same conversation, page-scraped: a sweep which stored the copy
    // would end `partial` (scraped), not `error`.
    host.answer_fetch(
        "check-profile",
        "conv-0301",
        &thread_answer("chatgpt", "conv-0301", "scraped over a capture", false),
    );
    host.new_run();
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
        error.contains(&format!(
            "chatgpt:{}:conv-0301",
            invented_account_key("chatgpt", DANA)
        )) && error.contains("integer overflow"),
        "the error must name the session and the failed check's cause: {report}"
    );
    assert_eq!(
        reads(&host),
        ["conv-0301"],
        "no read may follow the failed check"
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
    let host = scripted_host(&device);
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
    host.answer_fetch_default(
        "window-profile",
        &thread_answer("chatgpt", "__ID__", "answer about __ID__", true),
    );
    let listed = || {
        list(&host, "window-profile", DANA, &["conv-0401"], false);
        host.new_run();
    };

    // A first sweep records the cursor row; it is then given an open window
    // and an undecodable deferred count.
    listed();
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
    listed();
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
    host.clear_listing("window-profile");
    host.new_run();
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
    listed();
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
/// only the sweep-outcome write does: every other write of the sweep still
/// succeeds, and the sweep ends `throttled` up to that write.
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
    let host = scripted_host(&device);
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

    // A first, unthrottled sweep (of an account with no conversations yet)
    // records the cursor row and its state.
    list(&host, "unrecorded-profile", DANA, &[], false);
    host.answer_fetch_default(
        "unrecorded-profile",
        &thread_answer("chatgpt", "__ID__", "answer before the stop", true),
    );
    host.new_run();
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

    // One conversation is captured, then the host stops as throttled.
    let throttled = || {
        list(&host, "unrecorded-profile", DANA, &listed, false);
        host.new_run();
        host.throttle_after(1, 600);
    };
    throttled();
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
    assert_eq!(
        reads(&host),
        ["conv-0501", "conv-0502"],
        "no read may follow the stop"
    );
    assert_eq!(
        store_rows(&device, state_sql),
        stored,
        "the refused write must leave the stored state as it was"
    );
    assert_eq!(captured_ids(&device, "chatgpt"), vec!["conv-0501"]);

    // Text mode: the sweep line names the reason (`store-error`, HBR7: the
    // reason stands in place of the error's text, which the JSON keeps), and
    // the run fails.
    // The account's window was recorded (it is a table of its own,
    // `specs/Chat-History-Sync-State.md` §4.2), so the sweep is forced.
    throttled();
    let output = device.backfill(
        &mut log,
        "throttled, window not recorded (text)",
        &host.path,
        &args(&["--ignore-throttle"]),
    );
    assert!(
        !output.status.success(),
        "the text-mode run must fail too (see the test log)"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.lines().any(|line| {
            line.starts_with("  chatgpt/unrecorded-profile: error (")
                && line.ends_with(" - store-error")
        }),
        "the text report must name the store-error reason (see the test log)"
    );
    assert_eq!(
        store_rows(&device, state_sql),
        stored,
        "the refused write must leave the stored state as it was"
    );
}

/// HBR7 and HBR8 (`specs/Encrypted-Chat-History-Database.md` §6.5 "Reasons",
/// `specs/Chat-History-Sync-State.md` §4.1.1, §7.1): every failing sweep carries the
/// reason of where its failure arose, in `backfill --json` (with
/// `timeoutSecs` where a limit applies) and in the profile's recorded
/// outcome columns. Each failure is produced by the scripted host of
/// `common/sync_host.rs` (a JSON-RPC error object, a host that never reports
/// ready, never answers, or exits, or a replacement host signed in to
/// another account) or by the real store refusing a write (a trigger), never
/// by the CLI's own code. The messages deliberately name
/// other reasons: the code decides.
#[test]
fn e2e_backfill_reports_reason_per_failure_origin() {
    let mut log = FailureLog::new(SUITE, "e2e_backfill_reports_reason_per_failure_origin");
    let device = Device::new();
    let host = scripted_host(&device);
    let mimic = "Not authenticated with chatgpt; the browser timed out (url=https://chatgpt.com/)";
    let unavailable = |stage: &str| {
        serde_json::json!({
            "code": -32006,
            "message": mimic,
            "data": { "stage": stage, "timeoutMs": 29_001, "provider": "chatgpt" },
        })
    };
    let profiles = [
        "p-signed-out",
        "p-launch",
        "p-attach",
        "p-page-load",
        "p-never-ready",
        "p-hang",
        "p-exit",
        "p-listing",
        "p-no-id",
        "p-changed",
        "p-ok",
        "p-store",
    ];
    for profile in profiles {
        device.write_profile(profile, &[]);
    }
    host.fail_profile(
        "p-signed-out",
        &serde_json::json!({ "code": -32003, "message": "the browser could not be started; timed out" }),
    );
    for stage in ["launch", "attach", "page-load"] {
        host.fail_profile(&format!("p-{stage}"), &unavailable(stage));
    }
    host.hang_profile("p-hang");
    host.exit_on_profile("p-exit");
    host.fail_profile(
        "p-listing",
        &serde_json::json!({ "code": -32603, "message": mimic }),
    );
    // HBR8 (§4.1.1): the host answers `-32007` for a session without a valid
    // account id; the profile's recorded email is no fallback.
    let no_id_meta = device.profiles_dir().join("p-no-id/metadata.json");
    let mut meta: Value =
        serde_json::from_str(&std::fs::read_to_string(&no_id_meta).expect("metadata"))
            .expect("json");
    meta["email"] = Value::from(DANA);
    meta["providerEmails"] = serde_json::json!({ "chatgpt": DANA, "claude": DANA });
    std::fs::write(&no_id_meta, meta.to_string()).expect("write metadata");
    host.fail_profile(
        "p-no-id",
        &serde_json::json!({
            "code": -32007,
            "message": mimic,
            "data": { "check": "chatgpt-user-id-missing", "provider": "chatgpt" },
        }),
    );
    // The account changes during the sweep: the host dies at the second
    // read, and its replacement reports another account.
    list(&host, "p-changed", DANA, &["conv-ch1", "conv-ch2"], false);
    host.answer_fetch_default(
        "p-changed",
        &thread_answer("chatgpt", "__ID__", "an answer", true),
    );
    list(&host, "p-ok", DANA, &["conv-ok1"], false);
    host.answer_fetch_default(
        "p-ok",
        &thread_answer("chatgpt", "__ID__", "an answer", true),
    );
    list(&host, "p-store", ERIN, &["conv-st1"], false);

    let mut run = |label: &str, profile: &str, extra_env: &[(&str, &str)], timeout: &str| {
        host.new_run();
        if profile == "p-changed" {
            host.sign_in_id_from_start(
                profile,
                "chatgpt",
                host.starts() + 2,
                &invented_account_id("chatgpt", ERIN),
            );
            host.exit_at_fetch(2);
        }
        let mut command = device.command(&[
            "chat-history",
            "backfill",
            "--timeout",
            timeout,
            "--request-spacing-ms",
            "0",
            "--service",
            "chatgpt",
            "--browser-profile",
            profile,
            "--json",
        ]);
        command
            .env("AH_ELECTRON_PATH", &host.path)
            .env("WAYLAND_DISPLAY", "ah-test-wayland");
        for (k, v) in extra_env {
            command.env(k, v);
        }
        let output = command.reliable_output().expect("spawn ah backfill");
        log.output(label, &output);
        output
    };

    let ok = run("p-ok", "p-ok", &[], "30");
    assert!(ok.status.success(), "the account sweeps (see the test log)");
    store_exec(
        &device,
        "CREATE TRIGGER invented_refusal BEFORE INSERT ON chat_sync_conversations \
         WHEN NEW.provider_conversation_id = 'conv-st1' \
         BEGIN SELECT RAISE(ABORT, 'invented store refusal'); END;",
    );

    // (profile, extra environment, --timeout, reason, timeoutSecs)
    type Case<'a> = (
        &'a str,
        &'a [(&'a str, &'a str)],
        &'a str,
        &'a str,
        Option<u64>,
    );
    let cases: Vec<Case<'_>> = vec![
        ("p-signed-out", &[], "30", "signed-out", None),
        ("p-launch", &[], "30", "browser-unreachable", Some(30)),
        ("p-attach", &[], "30", "browser-unreachable", Some(30)),
        ("p-page-load", &[], "30", "browser-unreachable", Some(30)),
        ("p-exit", &[], "30", "browser-unreachable", None),
        ("p-listing", &[], "30", "listing-failed", None),
        ("p-no-id", &[], "30", "account-id-unavailable", None),
        ("p-changed", &[], "30", "account-changed", None),
        ("p-store", &[], "30", "store-error", None),
        (
            "p-never-ready",
            &[("AH_ELECTRON_READY_TIMEOUT_SECS", "1")],
            "30",
            "browser-unreachable",
            Some(1),
        ),
        ("p-hang", &[], "1", "timed-out", Some(1)),
    ];
    for (profile, env, timeout, reason, limit) in cases {
        if profile == "p-never-ready" {
            host.never_ready(true);
        }
        let output = run(profile, profile, env, timeout);
        host.never_ready(false);
        let report = failed_report(&output, profile);
        let swept = sweep(&report, profile);
        let outcome = if reason == "signed-out" {
            "not-authenticated"
        } else {
            "error"
        };
        assert_eq!(swept["outcome"], outcome, "{profile}: {report}");
        assert_eq!(swept["reason"], reason, "{profile}: {report}");
        assert_eq!(
            swept["timeoutSecs"],
            serde_json::json!(limit),
            "{profile}: {report}"
        );
        let row = store_rows(
            &device,
            &format!(
                "SELECT last_reason, last_timeout_secs, last_outcome_at, last_error_detail, \
                 last_success_at, last_account_key FROM chat_backfill_cursors \
                 WHERE provider = 'chatgpt' AND profile_name = '{profile}'"
            ),
        );
        let row = row.first().unwrap_or_else(|| panic!("{profile}: no recorded outcome"));
        assert_eq!(text_of(&row[0]).as_deref(), Some(reason), "{profile}");
        assert_eq!(text_of(&row[1]), limit.map(|l| l.to_string()), "{profile}");
        assert!(text_of(&row[2]).is_some(), "{profile}: last_outcome_at");
        let detail = text_of(&row[3]).unwrap_or_default();
        assert!(
            !detail.is_empty() && !detail.contains('\n') && detail.chars().count() <= 300,
            "{profile}: {detail}"
        );
        assert_eq!(
            text_of(&row[4]),
            None,
            "{profile}: a failed sweep is not a success"
        );
        // Only the sweeps that obtained an account id (§4.1.1, §7.1) record
        // one: an account change keeps the id the sweep started with.
        let expected_key = match profile {
            "p-changed" => Some(invented_account_key("chatgpt", DANA)),
            "p-store" => Some(invented_account_key("chatgpt", ERIN)),
            _ => None,
        };
        assert_eq!(
            text_of(&row[5]),
            expected_key,
            "{profile}: last_account_key"
        );
    }
    // The successful sweep moved `last_success_at` and recorded its account.
    let ok_row = store_rows(
        &device,
        "SELECT last_reason, last_success_at, last_account_key FROM chat_backfill_cursors \
         WHERE profile_name = 'p-ok'",
    );
    assert_eq!(text_of(&ok_row[0][0]), None);
    assert!(text_of(&ok_row[0][1]).is_some());
    assert_eq!(
        text_of(&ok_row[0][2]),
        Some(invented_account_key("chatgpt", DANA))
    );
    // Nothing of ERIN's account was recorded: p-changed's replacement host
    // reported it, and p-store's first page, which would have recorded it,
    // was refused by the trigger and rolled back with it.
    assert!(
        store_rows(
            &device,
            &format!(
                "SELECT 1 FROM chat_accounts WHERE account_key = '{}'",
                invented_account_key("chatgpt", ERIN)
            ),
        )
        .is_empty(),
        "no account row for the other account"
    );
}
