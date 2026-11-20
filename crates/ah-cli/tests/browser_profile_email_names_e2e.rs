// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HBR1 (`milestones/2026-10-18-History-Backfill-Robustness.milestones.org`):
//! every managed browser profile name works end to end, and `ah credentials
//! push` never drops a profile silently.
//!
//! Both tests drive the real `ah` binary against real files: real Chromium
//! cookie databases, a real vault on each simulated device, the real chat
//! history store. Two boundaries are stood in for, each because the real thing
//! cannot run deterministically in a test:
//!
//! - **The vault relay** ([`common/mock_vault_relay.rs`]): the platform's blind
//!   ciphertext store lives in the commercial workspace behind Postgres and
//!   platform auth. The stand-in implements the same object endpoints and
//!   optimistic concurrency, and only ever sees ciphertext.
//! - **The Electron automation host** (`AH_ELECTRON_PATH`): the real host reads
//!   conversations from chatgpt.com with a signed-in account, which a test can
//!   neither reach nor own. The stand-in speaks the host's real stdio JSON-RPC
//!   (`ready`, `listConversationEnvelopes`, `fetchConversations`, `shutdown`),
//!   and refuses a request unless
//!   it names the email-named profile's directory, so the backfill only passes
//!   when the name reached the automation layer intact. Everything after the
//!   RPC (session storage, cursors, the report) is the production code.
//!
//! Fixtures use invented identities only (`alice.example@example.test`).

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use browser_credentials_migration::{
    Cookie, CookieExpiry, CookieReader, CookieValue, CookieWriter, SameSite,
    chromium::ChromiumCookieStore,
};
use serde_json::Value;
use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/isolated_keychain.rs"]
mod isolated_keychain;
#[path = "common/source_chrome.rs"]
mod source_chrome;
use failure_log::FailureLog;

#[path = "common/mock_vault_relay.rs"]
mod mock_vault_relay;
use mock_vault_relay::{MockVaultRelay, write_session};

const SUITE: &str = "browser-profile-email-names";
const PASSPHRASE: &str = "email-named-profiles-passphrase";
/// A profile named after an (invented) account email address.
const EMAIL_PROFILE: &str = "alice.example@example.test";
/// The ChatGPT session cookie value the source browser holds.
const SESSION_TOKEN: &str = "email-profile-session-token-0123456789";
const CONVERSATION_ID: &str = "conv-email-profile-0001";

/// One simulated device: its own home, credentials, vault, browser profiles,
/// chat history store, and (optionally) an installed source browser.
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

    /// Run `ah <args>`, record the output in `log`, and return it.
    fn run(&self, log: &mut FailureLog, label: &str, args: &[&str]) -> Output {
        self.run_command(log, label, self.command(args))
    }

    fn run_command(&self, log: &mut FailureLog, label: &str, mut command: Command) -> Output {
        let output = command.reliable_output().expect("spawn ah");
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

    /// Install a source "Google Chrome" whose `Default` profile is signed in to
    /// ChatGPT, where `ah browser-profiles import-cookies` discovers it.
    fn install_source_chrome(&self) {
        let default_profile = source_chrome::default_profile(&self.home());
        std::fs::create_dir_all(&default_profile).expect("mkdir chrome profile");
        ChromiumCookieStore::new(&default_profile)
            .write_cookies(&[session_cookie(".chatgpt.com", SESSION_TOKEN)])
            .expect("write source cookies");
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

    /// Write a managed profile directly: `metadata.json` naming
    /// `metadata_name`, plus a cookie database holding `cookies`.
    fn write_profile(&self, dir_name: &str, metadata_name: &str, cookies: &[Cookie]) {
        let profile_dir = self.profiles_dir().join(dir_name);
        let chromium_default = profile_dir.join("browsers/chromium/Default");
        std::fs::create_dir_all(&chromium_default).expect("mkdir profile");
        let now = chrono::Utc::now();
        agent_browser_profiles::ProfileMetadata {
            schema_version: agent_browser_profiles::CURRENT_SCHEMA_VERSION,
            profile_name: metadata_name.to_string(),
            created_at: now,
            updated_at: now,
            created_by: vec!["hbr1-test".to_string()],
            ..Default::default()
        }
        .write_to(profile_dir.join("metadata.json"))
        .expect("write metadata");
        if !cookies.is_empty() {
            ChromiumCookieStore::new(&chromium_default)
                .write_cookies(cookies)
                .expect("write profile cookies");
        }
    }
}

fn session_cookie(domain: &str, value: &str) -> Cookie {
    let now = chrono::Utc::now().timestamp();
    Cookie {
        domain: domain.to_string(),
        name: "__Secure-next-auth.session-token".to_string(),
        path: "/".to_string(),
        value: CookieValue::Plaintext(value.to_string()),
        expires: CookieExpiry::AtUnixSeconds(now + 86_400),
        secure: true,
        http_only: true,
        same_site: SameSite::Lax,
        created: now,
        last_accessed: now,
    }
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// The invented ChatGPT account the stand-in host reports with every result.
/// The real host reports the session's provider account id on every result
/// and a sweep records nothing without one
/// (`specs/Chat-History-Sync-State.md` §4.1.1; HBR8). The shape is ChatGPT's,
/// `user-` and 24 alphanumerics (`is_valid_provider_account_id`).
const PROVIDER_ACCOUNT_ID: &str = "user-EmailNamedProfile00000aa";

/// Write the stand-in Electron automation host (see the module docs). It only
/// answers requests whose `profilePath` is `profile_dir`, in one session as
/// the real host does (`specs/Chat-History-Sync-State.md` §5.7): the listing
/// (`listConversationEnvelopes`: one conversation, then an empty archived
/// listing) and the read of that conversation (`fetchConversations`), read
/// as through its endpoint, so with a source capture (a page-scraped one
/// would make the sweep `partial`, §6.6 of the domain spec).
fn write_fake_automation_host(dir: &Path, profile_dir: &Path) -> PathBuf {
    let host = dir.join("fake-automation-host");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' '{{"jsonrpc":"2.0","method":"ready"}}'
while IFS= read -r request; do
  case "$request" in
    *'"method":"shutdown"'*) exit 0 ;;
    *'"method":"listConversationEnvelopes"'*|*'"method":"fetchConversations"'*) ;;
    *) exit 11 ;;
  esac
  case "$request" in
    *'"profilePath":"{profile}"'*) ;;
    *) exit 12 ;;
  esac
  id="$(printf '%s\n' "$request" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')"
  test -n "$id" || exit 13
  case "$request" in
    *'"method":"fetchConversations"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"providerAccountId":"{account}","threads":[{{"id":"{conv}","title":"Email-named profile","turns":[{{"role":"user","content":"hello from an email-named profile"}},{{"role":"assistant","content":"stored for the email-named profile"}}],"source":{{"provider":"chatgpt","schema":"chatgpt.backend-api.conversation/v1","capturedAt":"2026-10-18T09:00:00Z","body":"{{}}"}}}}],"empty":[],"failures":[],"deferred":[]}}}}\n' "$id"
      ;;
    *'"archived":true'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"providerAccountId":"{account}","items":[],"end":true,"total":0,"listingSource":"api"}}}}\n' "$id"
      ;;
    *)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"providerAccountId":"{account}","accountEmail":"{email}","contexts":["default"],"items":[{{"id":"{conv}","title":"Email-named profile","updatedAt":"2026-10-18T08:00:00.000Z","archived":false,"accountContext":"default"}}],"end":true,"total":1,"listingSource":"api"}}}}\n' "$id"
      ;;
  esac
done
"#,
        profile = profile_dir.display(),
        email = EMAIL_PROFILE,
        conv = CONVERSATION_ID,
        account = PROVIDER_ACCOUNT_ID,
    );
    ah_test_process_tree::write_executable(&host, script).expect("write fake automation host");
    host
}

/// A profile named like an email address can be created, imported into,
/// pushed to a test vault, pulled on a second test device, and backfilled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_profile_email_names_accepted_everywhere() {
    let mut log = FailureLog::new(SUITE, "browser_profile_email_names_accepted_everywhere");
    let relay = MockVaultRelay::start().await;
    let device_a = Device::new();
    let device_b = Device::new();

    // --- Device A: create the profile and import the source browser's cookies.
    device_a.install_source_chrome();
    let created = device_a.run_json(
        &mut log,
        "create",
        &["browser-profiles", "--json", "create", EMAIL_PROFILE],
    );
    assert_eq!(created["name"], EMAIL_PROFILE);
    let imported = device_a.run_json(
        &mut log,
        "import-cookies",
        &[
            "browser-profiles",
            "--json",
            "import-cookies",
            "--profile",
            EMAIL_PROFILE,
            "--from",
            "Google Chrome:Default",
            "--services",
            "ChatGPT",
        ],
    );
    assert_eq!(imported["target"], EMAIL_PROFILE);
    assert!(
        imported["cookies_written"].as_u64().unwrap_or(0) >= 1,
        "import-cookies must write the ChatGPT session cookie: {imported}"
    );

    // --- Device A: push the profile into the vault relay.
    device_a.enroll(&mut log, &relay, "device-a");
    let pushed = device_a.run_json(
        &mut log,
        "push",
        &["credentials", "--json", "push", "--server", &relay.base_url],
    );
    let object_id = ah_vault::object_id(EMAIL_PROFILE, "browser-profile");
    let label = format!("{EMAIL_PROFILE}/browser-profile");
    assert!(
        strings(&pushed["pushed"]).contains(&object_id),
        "push must upload {object_id}: {pushed}"
    );
    assert!(
        strings(&pushed["registry"]["sealed"]).contains(&label),
        "push must seal {label}: {pushed}"
    );
    assert!(
        strings(&pushed["registry"]["skipped"]).is_empty(),
        "nothing may be skipped: {pushed}"
    );

    // --- Device B: pull, and the profile appears under the same name.
    device_b.join_vault_of(&device_a, &relay);
    let pulled = device_b.run_json(
        &mut log,
        "pull",
        &["credentials", "--json", "pull", "--server", &relay.base_url],
    );
    assert!(
        strings(&pulled["registry"]["materialized"]).contains(&label),
        "pull must materialize {label}: {pulled}"
    );
    let profile_dir_b = device_b.profiles_dir().join(EMAIL_PROFILE);
    let cookies_b = ChromiumCookieStore::new(profile_dir_b.join("browsers/chromium/Default"))
        .read_cookies(&[".chatgpt.com"])
        .expect("read pulled cookies");
    assert!(
        cookies_b
            .iter()
            .any(|c| c.value == CookieValue::Plaintext(SESSION_TOKEN.to_string())),
        "the pulled profile must hold the source session cookie: {cookies_b:?}"
    );
    let listed = device_b.run_json(&mut log, "list", &["browser-profiles", "--json", "list"]);
    let profile = listed["profiles"]
        .as_array()
        .and_then(|profiles| profiles.iter().find(|p| p["name"] == EMAIL_PROFILE))
        .unwrap_or_else(|| panic!("device B must list {EMAIL_PROFILE}: {listed}"));
    assert!(
        strings(&profile["services"]).contains(&"ChatGPT".to_string()),
        "the pulled profile must verify as signed in to ChatGPT: {profile}"
    );

    // --- Device B: a later pull keeps the profile it already has. The vault
    // object id spells the name with '_' for '@', so a pull that looked for the
    // directory under the id's spelling would re-materialize the stale vault
    // copy over a session refreshed on this device.
    let chromium_b = ChromiumCookieStore::new(profile_dir_b.join("browsers/chromium/Default"));
    // A refresh extends the session's expiry, as a provider re-login does.
    let mut refreshed = session_cookie(".chatgpt.com", "refreshed-on-device-b");
    refreshed.expires = CookieExpiry::AtUnixSeconds(chrono::Utc::now().timestamp() + 7 * 86_400);
    chromium_b.write_cookies(&[refreshed]).expect("refresh the session on device B");
    let repulled = device_b.run_json(
        &mut log,
        "re-pull",
        &["credentials", "--json", "pull", "--server", &relay.base_url],
    );
    assert!(
        !strings(&repulled["registry"]["materialized"]).contains(&label),
        "an unchanged object must not be materialized over the local profile: {repulled}"
    );
    let cookies_b = chromium_b.read_cookies(&[".chatgpt.com"]).expect("read cookies");
    assert!(
        cookies_b
            .iter()
            .any(|c| c.value == CookieValue::Plaintext("refreshed-on-device-b".to_string())),
        "the re-pull must keep device B's refreshed session: {cookies_b:?}"
    );

    // --- Device B: backfill the profile's ChatGPT history.
    let host = write_fake_automation_host(device_b.root.path(), &profile_dir_b);
    let mut backfill = device_b.command(&[
        "chat-history",
        "backfill",
        "--service",
        "chatgpt",
        "--browser-profile",
        EMAIL_PROFILE,
        "--timeout",
        "30",
        "--json",
    ]);
    backfill
        .env("AH_ELECTRON_PATH", &host)
        // The stand-in host never draws, so no compositor is needed.
        .env("WAYLAND_DISPLAY", "ah-test-wayland");
    let output = device_b.run_command(&mut log, "backfill", backfill);
    assert!(
        output.status.success(),
        "backfill failed (see the test log)"
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("backfill json");
    let sweep = &report["sweeps"][0];
    assert_eq!(sweep["profileName"], EMAIL_PROFILE, "{report}");
    assert_eq!(sweep["status"], "ok", "{report}");
    assert_eq!(sweep["syncedCount"], 1, "{report}");

    let sessions = device_b.run(
        &mut log,
        "chat-history list",
        &[
            "chat-history",
            "list",
            "--browser-profile",
            EMAIL_PROFILE,
            "--json",
        ],
    );
    assert!(
        sessions.status.success(),
        "chat-history list failed (see the test log)"
    );
    assert!(
        String::from_utf8_lossy(&sessions.stdout).contains(CONVERSATION_ID),
        "the backfilled conversation must be stored under {EMAIL_PROFILE}"
    );

    relay.stop().await;
}

/// A profile that cannot be reconciled is named in the output, and the command
/// exits non-zero; the profiles that could be sealed are still uploaded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn credentials_push_reports_skipped_profiles() {
    let mut log = FailureLog::new(SUITE, "credentials_push_reports_skipped_profiles");
    let relay = MockVaultRelay::start().await;
    let device = Device::new();
    device.enroll(&mut log, &relay, "device-a");

    // Negative control: a healthy profile and one with no cookies yet push
    // cleanly; the empty one is an advisory, not a failure.
    device.write_profile(
        "good-profile",
        "good-profile",
        &[session_cookie(".chatgpt.com", "good-profile-token")],
    );
    device.write_profile("fresh-profile", "fresh-profile", &[]);
    let clean = device.run_json(
        &mut log,
        "clean push",
        &["credentials", "--json", "push", "--server", &relay.base_url],
    );
    assert!(
        strings(&clean["pushed"]).contains(&ah_vault::object_id("good-profile", "browser-profile")),
        "{clean}"
    );
    assert!(strings(&clean["registry"]["skipped"]).is_empty(), "{clean}");
    assert!(
        strings(&clean["registry"]["warnings"])
            .iter()
            .any(|w| w.starts_with("fresh-profile/browser-profile: nothing to push")),
        "{clean}"
    );

    // A profile whose metadata cannot be read, and one whose vault object id
    // collides with an email-named profile ('@' and '_' map alike).
    let broken = device.profiles_dir().join("broken-profile");
    std::fs::create_dir_all(broken.join("browsers/chromium/Default")).expect("mkdir broken");
    std::fs::write(broken.join("metadata.json"), "{ not json").expect("write broken metadata");
    device.write_profile(
        "carol@example.test",
        "carol@example.test",
        &[session_cookie(".chatgpt.com", "carol-token")],
    );
    device.write_profile(
        "carol_example.test",
        "carol_example.test",
        &[session_cookie(".chatgpt.com", "carol-underscore-token")],
    );

    let output = device.run(
        &mut log,
        "push with unpushable profiles",
        &["credentials", "--json", "push", "--server", &relay.base_url],
    );
    assert!(
        !output.status.success(),
        "push must exit non-zero when a profile was skipped (see the test log)"
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("push json");
    let skipped = strings(&report["registry"]["skipped"]);
    assert!(
        skipped
            .iter()
            .any(|s| s.starts_with("broken-profile/browser-profile: cannot load profile metadata")),
        "the unreadable profile must be named with its reason: {skipped:?}"
    );
    assert!(
        skipped.iter().any(|s| s.starts_with("carol_example.test/browser-profile: ")
            && s.contains("already used by profile 'carol@example.test'")),
        "the colliding profile must be named with its reason: {skipped:?}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("2 browser profile(s) were not pushed")
            && stderr.contains("broken-profile/browser-profile")
            && stderr.contains("carol_example.test/browser-profile"),
        "stderr must name every skipped profile (see the test log)"
    );
    // The profile that could be sealed was still uploaded.
    assert!(
        strings(&report["pushed"]).contains(&ah_vault::object_id(
            "carol@example.test",
            "browser-profile"
        )),
        "{report}"
    );

    relay.stop().await;
}

/// `ah chat-history backfill --browser-profile all` names every directory under
/// the profiles dir that it cannot sweep, with the reason, and exits non-zero
/// once the valid profiles have been swept, as `credentials push` does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backfill_all_reports_invalid_profile_dirs() {
    let mut log = FailureLog::new(SUITE, "backfill_all_reports_invalid_profile_dirs");
    let device = Device::new();
    // Two valid profiles make this a multi-profile sweep, whose cookie
    // pre-check settles both without starting the automation host (neither
    // holds ChatGPT cookies).
    device.write_profile(EMAIL_PROFILE, EMAIL_PROFILE, &[]);
    device.write_profile("work-profile", "work-profile", &[]);
    let backfill_all = [
        "chat-history",
        "backfill",
        "--service",
        "chatgpt",
        "--browser-profile",
        "all",
        "--json",
    ];

    // Negative control: only valid directories, so nothing is skipped.
    let clean = device.run_json(&mut log, "clean backfill", &backfill_all);
    let swept: Vec<&str> = clean["sweeps"]
        .as_array()
        .expect("sweeps array")
        .iter()
        .filter_map(|s| s["profileName"].as_str())
        .collect();
    assert_eq!(swept, [EMAIL_PROFILE, "work-profile"], "{clean}");
    assert_eq!(clean["skippedProfiles"], serde_json::json!([]), "{clean}");

    // Directories whose names profile creation would reject.
    for bad in ["Work Profile", "-leading-dash"] {
        std::fs::create_dir_all(device.profiles_dir().join(bad)).expect("mkdir bad profile");
    }

    let output = device.run(&mut log, "backfill with invalid dirs", &backfill_all);
    assert!(
        !output.status.success(),
        "backfill must exit non-zero when a profile directory was skipped (see the test log)"
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("backfill json");
    let skipped: Vec<(String, String)> = report["skippedProfiles"]
        .as_array()
        .expect("skippedProfiles array")
        .iter()
        .map(|s| {
            (
                s["profileName"].as_str().unwrap_or_default().to_string(),
                s["reason"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    let names: Vec<&str> = skipped.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["-leading-dash", "Work Profile"], "{report}");
    assert!(
        skipped.iter().all(|(n, r)| r.contains("invalid profile name") && r.contains(n)),
        "each skipped directory must carry its reason: {report}"
    );
    // The valid profiles were still swept.
    assert_eq!(
        report["sweeps"].as_array().map(Vec::len),
        Some(2),
        "{report}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("2 browser profile directories were not backfilled")
            && stderr.contains("Work Profile: invalid profile name")
            && stderr.contains("-leading-dash: invalid profile name"),
        "stderr must name every skipped directory (see the test log)"
    );

    // Text mode names each one as the sweep starts.
    let text = device.run(
        &mut log,
        "text backfill with invalid dirs",
        &backfill_all[..backfill_all.len() - 1],
    );
    assert!(!text.status.success(), "text-mode backfill must also fail");
    assert!(
        String::from_utf8_lossy(&text.stderr)
            .contains("Skipping browser profile directory 'Work Profile': invalid profile name"),
        "text mode must name the skipped directory (see the test log)"
    );
}
