// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end tests for `ah credentials import --from-browser` (Credential-
//! Automation M20; spec `specs/CLI/credentials.md` § "ah credentials import
//! --from-browser" and `specs/Browser-Session-Migration.md` § "Collector B").
//!
//! # Design
//!
//! Each test builds a fake personal-browser home — a Chrome user-data directory
//! with two profiles (`Default` and `Profile 1`), each signed into a *distinct*
//! account for the same provider (`claude`), with a real SQLite `cookies` table
//! holding **plaintext** cookie values so the import's decrypt-to-cleartext path
//! is deterministic on every OS (no keystore and no `v10` AES key are needed for
//! a basic-mode store). It then runs the real `ah` binary with
//! `--browser-home` pointed at that home, `AH_HOME` and
//! `AGENT_BROWSER_PROFILES_DIR` pointed at a separate output tree, and `HOME`
//! pointed at an empty decoy so the machine's real browser profiles and real
//! credentials are never touched.
//!
//! The planning and slug logic is unit-tested in
//! `browser-credentials-migration` (`import::tests`); these tests verify the CLI
//! wiring and the on-disk result: two distinct accounts, two distinct managed
//! Agent Browser Profiles (the `default` profile is never clobbered), the
//! imported cookies landing in each profile's Chromium store, the recorded
//! `sourceBrowserProfile` provenance, and that `--refresh` re-reads that source.
//!
//! # Mocks
//!
//! None: the real binary, real files and real SQLite. Every identity is
//! invented (`*@example.test`) and the session cookie value is a marker the
//! tests assert reaches the managed profile (proving the session moved) but not
//! stdout (proving the report never prints a cookie value).

#![allow(clippy::disallowed_methods)] // the failure path prints the log file path and size

use ah_process_output::ReliableOutput;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

#[path = "common/chromium_v10_fixture.rs"]
mod chromium_v10_fixture;

/// The plaintext session-cookie value planted in the source profiles. It must
/// reach the managed profile's cookie store, and must never appear in stdout.
const COOKIE_VALUE: &str = "import-session-value";
const CHROMIUM_EPOCH_OFFSET: i64 = 11_644_473_600;

struct FailureLog(PathBuf);

impl FailureLog {
    fn write(test_name: &str, output: &Output) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-credentials-import-{test_name}-{}.log",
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

/// The Chrome user-data directory under a fixture `home`, per OS. Source of
/// truth: `specs/Credential-Minting-and-Sync.md` § "Browser Scan".
fn chrome_dir(home: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    let relative = "Library/Application Support/Google/Chrome";
    #[cfg(target_os = "windows")]
    let relative = "AppData/Local/Google/Chrome/User Data";
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let relative = ".config/google-chrome";
    home.join(relative)
}

fn write_json(path: &Path, value: &Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

fn year_ahead() -> i64 {
    chrono::Utc::now().timestamp() + 365 * 86_400
}

/// A Chromium `cookies` table holding plaintext cookie values (basic / no
/// OSCrypt), so the import reads them without any keystore.
fn chromium_cookies_plaintext(db_path: &Path, cookies: &[(&str, &str, &str)]) {
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(db_path).unwrap();
    conn.execute_batch(
        "DROP TABLE IF EXISTS cookies;
         CREATE TABLE cookies (creation_utc INTEGER NOT NULL, host_key TEXT NOT NULL,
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
    for (host, name, value) in cookies {
        conn.execute(
            "INSERT INTO cookies (creation_utc, host_key, name, value, encrypted_value, expires_utc)
             VALUES (0, ?1, ?2, ?3, x'', ?4)",
            rusqlite::params![host, name, value, expires_utc],
        )
        .unwrap();
    }
}

/// Build a Chrome home with two profiles signed into distinct Claude accounts.
fn build_two_claude_profiles(home: &Path) {
    let chrome = chrome_dir(home);
    write_json(
        &chrome.join("Local State"),
        &json!({ "profile": { "info_cache": {
            "Default": { "name": "Personal", "user_name": "alice@example.test" },
            "Profile 1": { "name": "Work", "user_name": "bob@example.test" }
        } } }),
    );
    write_json(&chrome.join("Default/Preferences"), &json!({}));
    chromium_cookies_plaintext(
        &chrome.join("Default/Network/Cookies"),
        &[(".claude.ai", "sessionKey", COOKIE_VALUE)],
    );
    write_json(&chrome.join("Profile 1/Preferences"), &json!({}));
    chromium_cookies_plaintext(
        &chrome.join("Profile 1/Network/Cookies"),
        &[(".claude.ai", "sessionKey", COOKIE_VALUE)],
    );
}

/// The `ah` binary with `HOME`/`XDG_CONFIG_HOME`/`AH_HOME` on a decoy and the
/// managed profiles directory under `profiles_dir`.
fn ah(decoy_home: &Path, ah_home: &Path, profiles_dir: &Path) -> Command {
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
    cmd.env("HOME", decoy_home)
        .env("XDG_CONFIG_HOME", decoy_home.join(".config"))
        .env("XDG_DATA_HOME", decoy_home.join(".local/share"))
        .env("AH_HOME", ah_home)
        .env("AGENT_BROWSER_PROFILES_DIR", profiles_dir)
        .env_remove("AH_PERSONAL_BROWSER_HOME");
    cmd
}

/// Find a managed profile's Chromium cookie store (Default or root).
fn profile_cookie_store(profiles_dir: &Path, slug: &str) -> Option<PathBuf> {
    let base = profiles_dir.join(slug).join("browsers").join("chromium");
    [base.join("Default").join("Cookies"), base.join("Cookies")]
        .into_iter()
        .find(|candidate| candidate.is_file())
}

/// Read the plaintext value of a `(host, name)` cookie from a managed store.
fn read_cookie_value(store: &Path, host: &str, name: &str) -> Option<String> {
    let conn = Connection::open(store).ok()?;
    conn.query_row(
        "SELECT value FROM cookies WHERE host_key = ?1 AND name = ?2",
        rusqlite::params![host, name],
        |row| row.get::<_, String>(0),
    )
    .ok()
}

#[test]
fn e2e_import_all_profiles_creates_distinct_accounts_and_profiles() {
    let fixture = TempDir::new().unwrap();
    let decoy = TempDir::new().unwrap();
    let ah_home = TempDir::new().unwrap();
    let profiles = TempDir::new().unwrap();
    build_two_claude_profiles(fixture.path());

    let output = ah(decoy.path(), ah_home.path(), profiles.path())
        .args([
            "credentials",
            "import",
            "--from-browser",
            "--all-profiles",
            "--json",
            "--browser-home",
        ])
        .arg(fixture.path())
        .reliable_output()
        .expect("run ah");
    let _log = FailureLog::write("all-profiles", &output);
    assert!(output.status.success(), "ah failed: {:?}", output.status);

    let stdout = String::from_utf8(output.stdout.clone()).unwrap();
    assert!(
        !stdout.contains(COOKIE_VALUE),
        "a cookie value leaked to stdout"
    );
    let doc: Value = serde_json::from_str(&stdout).expect("JSON report");
    assert_eq!(doc["schema"], "ah-browser-import/v1");

    let results = doc["results"].as_array().expect("results array");
    let imported: Vec<&Value> = results.iter().filter(|r| r["status"] == "imported").collect();
    assert_eq!(imported.len(), 2, "two profiles imported: {stdout}");

    let accounts: Vec<&str> = imported.iter().map(|r| r["account"].as_str().unwrap()).collect();
    assert!(
        accounts.contains(&"claude-personal"),
        "accounts: {accounts:?}"
    );
    assert!(accounts.contains(&"claude-work"), "accounts: {accounts:?}");
    assert_ne!(accounts[0], accounts[1], "accounts must be distinct");

    // Two distinct managed profiles exist, each holding the session cookie, and
    // the reserved `default` profile was never created.
    for slug in ["claude-personal", "claude-work"] {
        let store = profile_cookie_store(profiles.path(), slug)
            .unwrap_or_else(|| panic!("no cookie store for {slug}"));
        assert_eq!(
            read_cookie_value(&store, ".claude.ai", "sessionKey").as_deref(),
            Some(COOKIE_VALUE),
            "{slug} did not get the imported session cookie"
        );
        // Provenance recorded for --refresh.
        let metadata: Value = serde_json::from_slice(
            &std::fs::read(profiles.path().join(slug).join("metadata.json")).unwrap(),
        )
        .unwrap();
        assert!(
            metadata["sourceBrowserProfile"]["profileDir"].is_string(),
            "{slug} missing sourceBrowserProfile provenance"
        );
    }
    assert!(
        !profiles.path().join("default").exists(),
        "the default profile must never be created by a bulk import"
    );

    // The accounts are in the registry.
    let registry =
        std::fs::read_to_string(ah_home.path().join("credentials").join("accounts.toml"))
            .expect("accounts.toml written");
    assert!(registry.contains("claude-personal"), "registry: {registry}");
    assert!(registry.contains("claude-work"), "registry: {registry}");
}

#[test]
fn e2e_import_seals_a_distinct_session_bundle_per_profile_into_the_vault() {
    // The milestone's whole point is "seals distinct session bundles", so the
    // vault path must be exercised, not just the local profile writes: this
    // test unlocks a hermetic vault and asserts that each imported
    // `(profile, provider)` pair lands as its own sealed object whose plaintext
    // actually carries the moved session cookie.
    const PASSPHRASE: &str = "correct horse battery staple";

    let fixture = TempDir::new().unwrap();
    let decoy = TempDir::new().unwrap();
    let ah_home = TempDir::new().unwrap();
    let profiles = TempDir::new().unwrap();
    build_two_claude_profiles(fixture.path());

    // Initialize the vault under the exact credentials directory the CLI
    // resolves from `AH_HOME` (`<AH_HOME>/credentials`), so the import opens the
    // same vault this test created.
    let creds_dir = ah_home.path().join("credentials");
    std::fs::create_dir_all(&creds_dir).unwrap();
    {
        let mut vault = ah_vault::Vault::open(&creds_dir);
        vault
            .create_first_device(PASSPHRASE, "import-test-device")
            .expect("create hermetic vault");
    }

    let output = ah(decoy.path(), ah_home.path(), profiles.path())
        .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
        .args([
            "credentials",
            "import",
            "--from-browser",
            "--all-profiles",
            "--json",
            "--browser-home",
        ])
        .arg(fixture.path())
        .reliable_output()
        .expect("run ah");
    let _log = FailureLog::write("vault-seal", &output);
    assert!(output.status.success(), "ah failed: {:?}", output.status);

    let stdout = String::from_utf8(output.stdout.clone()).unwrap();
    assert!(
        !stdout.contains(COOKIE_VALUE),
        "a cookie value leaked to stdout"
    );
    let doc: Value = serde_json::from_str(&stdout).expect("JSON report");
    let imported: Vec<&Value> = doc["results"]
        .as_array()
        .expect("results array")
        .iter()
        .filter(|r| r["status"] == "imported")
        .collect();
    assert_eq!(imported.len(), 2, "two profiles imported: {stdout}");

    // Every imported pair reports a distinct, non-null vault object (not the
    // "not sealed yet" best-effort fallback that a vault-less run would give).
    let mut reported_objects: Vec<String> = Vec::new();
    for r in &imported {
        let obj = r["vaultObject"].as_str().unwrap_or_else(|| {
            panic!("imported pair has no vaultObject (seal did not happen): {stdout}")
        });
        reported_objects.push(obj.to_string());
    }
    reported_objects.sort();
    reported_objects.dedup();
    assert_eq!(
        reported_objects.len(),
        2,
        "each imported pair must seal a DISTINCT vault object: {stdout}"
    );

    // The sealed objects exist in the vault and their decrypted plaintext holds
    // the moved session cookie — proving a real session bundle was sealed, one
    // per imported `(profile, provider)` pair, under the per-account object id.
    let mut vault = ah_vault::Vault::open(&creds_dir);
    vault.unlock(PASSPHRASE).expect("unlock vault");
    for slug in ["claude-personal", "claude-work"] {
        let id = ah_vault::object_id(slug, "browser-profile");
        assert!(
            reported_objects.contains(&id),
            "the report must name the vault object {id}: {reported_objects:?}"
        );
        let sealed = vault
            .read_sealed_object(&id)
            .expect("read sealed object")
            .unwrap_or_else(|| panic!("vault holds no sealed session for {slug}"));
        let plaintext = vault.open_sealed_object(&sealed).expect("open sealed session");
        let text = String::from_utf8_lossy(&plaintext);
        assert!(
            text.contains(COOKIE_VALUE),
            "the sealed session for {slug} must carry the imported cookie value"
        );
    }
}

#[test]
fn e2e_import_selector_and_refresh_round_trip() {
    let fixture = TempDir::new().unwrap();
    let decoy = TempDir::new().unwrap();
    let ah_home = TempDir::new().unwrap();
    let profiles = TempDir::new().unwrap();
    build_two_claude_profiles(fixture.path());

    // Import exactly one profile with the `Browser:Profile` selector.
    let output = ah(decoy.path(), ah_home.path(), profiles.path())
        .args([
            "credentials",
            "import",
            "--from-browser",
            "Chrome:Default",
            "--json",
            "--browser-home",
        ])
        .arg(fixture.path())
        .reliable_output()
        .expect("run ah");
    let _log = FailureLog::write("selector", &output);
    assert!(output.status.success(), "ah failed: {:?}", output.status);
    let doc: Value = serde_json::from_str(&String::from_utf8(output.stdout).unwrap()).unwrap();
    let imported: Vec<&Value> = doc["results"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["status"] == "imported")
        .collect();
    assert_eq!(imported.len(), 1, "exactly one profile imported");
    assert_eq!(imported[0]["account"], "claude-personal");
    assert!(
        !profiles.path().join("claude-work").exists(),
        "the unselected profile must not be imported"
    );

    // Change the source cookie, then --refresh re-reads it into the managed profile.
    let chrome = chrome_dir(fixture.path());
    chromium_cookies_plaintext(
        &chrome.join("Default/Network/Cookies"),
        &[(".claude.ai", "sessionKey", "refreshed-session-value")],
    );
    let output = ah(decoy.path(), ah_home.path(), profiles.path())
        .args([
            "credentials",
            "import",
            "--from-browser",
            "--refresh",
            "--json",
        ])
        .reliable_output()
        .expect("run ah");
    let _log = FailureLog::write("refresh", &output);
    assert!(
        output.status.success(),
        "refresh failed: {:?}",
        output.status
    );
    let doc: Value = serde_json::from_str(&String::from_utf8(output.stdout).unwrap()).unwrap();
    assert!(
        doc["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["account"] == "claude-personal" && r["status"] == "refreshed"),
        "the profile was not refreshed: {doc}"
    );
    let store = profile_cookie_store(profiles.path(), "claude-personal").unwrap();
    assert_eq!(
        read_cookie_value(&store, ".claude.ai", "sessionKey").as_deref(),
        Some("refreshed-session-value"),
        "refresh did not update the managed profile's cookie"
    );
}

/// Read `(creation_utc, last_access_utc)` of a `(host, name)` cookie from a
/// managed store, in Chromium's microseconds since 1601.
fn read_cookie_times(store: &Path, host: &str, name: &str) -> Option<(i64, i64)> {
    let conn = Connection::open(store).ok()?;
    conn.query_row(
        "SELECT creation_utc, last_access_utc FROM cookies WHERE host_key = ?1 AND name = ?2",
        rusqlite::params![host, name],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
    )
    .ok()
}

/// Regression for `issues/2026-10-22-imported-browser-cookies-carry-a-null-
/// creation-time-and-restart-chromiums-network-service.org`: the source cookies
/// here carry `creation_utc = 0` (as a capture without a creation time does),
/// and a real Chromium restarts its network service on such a cookie. The import
/// and the refresh must therefore write an import-time stamp, never zero. Fails
/// if `bundle_cookies` goes back to `created: 0`.
#[test]
fn e2e_imported_and_refreshed_cookies_carry_a_nonzero_creation_time() {
    let fixture = TempDir::new().unwrap();
    let decoy = TempDir::new().unwrap();
    let ah_home = TempDir::new().unwrap();
    let profiles = TempDir::new().unwrap();
    build_two_claude_profiles(fixture.path());

    // The fixture really has the null creation time the bug needs.
    let source = chrome_dir(fixture.path()).join("Default/Network/Cookies");
    assert_eq!(
        read_cookie_times(&source, ".claude.ai", "sessionKey"),
        Some((0, 0))
    );

    let before = (chrono::Utc::now().timestamp() + CHROMIUM_EPOCH_OFFSET) * 1_000_000;
    let output = ah(decoy.path(), ah_home.path(), profiles.path())
        .args([
            "credentials",
            "import",
            "--from-browser",
            "Chrome:Default",
            "--browser-home",
        ])
        .arg(fixture.path())
        .reliable_output()
        .expect("run ah");
    let _log = FailureLog::write("creation-time-import", &output);
    assert!(
        output.status.success(),
        "import failed: {:?}",
        output.status
    );
    let store = profile_cookie_store(profiles.path(), "claude-personal").unwrap();
    let assert_stamped = |phase: &str| {
        let (created, accessed) = read_cookie_times(&store, ".claude.ai", "sessionKey")
            .unwrap_or_else(|| panic!("{phase}: cookie missing"));
        let after = (chrono::Utc::now().timestamp() + CHROMIUM_EPOCH_OFFSET) * 1_000_000;
        for (label, value) in [("creation_utc", created), ("last_access_utc", accessed)] {
            assert!(
                (before - 1_000_000..=after + 1_000_000).contains(&value),
                "{phase}: {label} {value} is not an import-time stamp in [{before}, {after}]"
            );
        }
    };
    assert_stamped("import");

    let output = ah(decoy.path(), ah_home.path(), profiles.path())
        .args(["credentials", "import", "--from-browser", "--refresh"])
        .reliable_output()
        .expect("run ah");
    let _log2 = FailureLog::write("creation-time-refresh", &output);
    assert!(
        output.status.success(),
        "refresh failed: {:?}",
        output.status
    );
    assert_stamped("refresh");
}

/// Copy a directory tree (the test's way to clone a managed profile).
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Regression for the chunk-2 review fix: `--refresh` matched a refreshed
/// profile directory to its outcome with `dir.ends_with(slug)`, so the profile
/// `work` was attributed the sealed object of `claude-work` (its directory sorts
/// first and also ends with `work`). The directory's final path component must
/// equal the slug. Both profiles exist here, both are refreshed and sealed, and
/// each outcome must name ITS OWN object. Fails with the old suffix matching.
#[test]
fn e2e_refresh_attributes_each_sealed_object_to_its_own_profile_not_a_suffix_match() {
    const PASSPHRASE: &str = "correct horse battery staple";
    let fixture = TempDir::new().unwrap();
    let decoy = TempDir::new().unwrap();
    let ah_home = TempDir::new().unwrap();
    let profiles = TempDir::new().unwrap();
    build_two_claude_profiles(fixture.path());
    let creds_dir = ah_home.path().join("credentials");
    std::fs::create_dir_all(&creds_dir).unwrap();
    ah_vault::Vault::open(&creds_dir)
        .create_first_device(PASSPHRASE, "refresh-test-device")
        .expect("create hermetic vault");

    let output = ah(decoy.path(), ah_home.path(), profiles.path())
        .args([
            "credentials",
            "import",
            "--from-browser",
            "Chrome:Profile 1",
            "--browser-home",
        ])
        .arg(fixture.path())
        .reliable_output()
        .expect("run ah");
    let _log = FailureLog::write("suffix-import", &output);
    assert!(
        output.status.success(),
        "import failed: {:?}",
        output.status
    );

    // A second managed profile whose NAME is a proper suffix of the first's:
    // `work` next to `claude-work`, same recorded source.
    copy_dir(
        &profiles.path().join("claude-work"),
        &profiles.path().join("work"),
    );
    let metadata_path = profiles.path().join("work/metadata.json");
    let mut metadata: Value =
        serde_json::from_slice(&std::fs::read(&metadata_path).unwrap()).unwrap();
    metadata["profileName"] = json!("work");
    std::fs::write(&metadata_path, serde_json::to_vec(&metadata).unwrap()).unwrap();

    let output = ah(decoy.path(), ah_home.path(), profiles.path())
        .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
        .args([
            "credentials",
            "import",
            "--from-browser",
            "--refresh",
            "--json",
        ])
        .reliable_output()
        .expect("run ah");
    let _log2 = FailureLog::write("suffix-refresh", &output);
    assert!(
        output.status.success(),
        "refresh failed: {:?}",
        output.status
    );
    let doc: Value = serde_json::from_slice(&output.stdout).expect("JSON report");
    let refreshed: Vec<&Value> = doc["results"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["status"] == "refreshed")
        .collect();
    let accounts: Vec<&str> = refreshed.iter().filter_map(|r| r["account"].as_str()).collect();
    assert_eq!(accounts.len(), 2, "both profiles must be refreshed: {doc}");
    for slug in ["claude-work", "work"] {
        let result = refreshed
            .iter()
            .find(|r| r["account"] == slug)
            .unwrap_or_else(|| panic!("{slug} not refreshed: {doc}"));
        assert_eq!(
            result["vaultObject"],
            json!(ah_vault::object_id(slug, "browser-profile")),
            "{slug} was attributed another profile's sealed object: {doc}"
        );
    }
}

#[test]
fn e2e_import_without_selection_errors() {
    let decoy = TempDir::new().unwrap();
    let ah_home = TempDir::new().unwrap();
    let profiles = TempDir::new().unwrap();
    let fixture = TempDir::new().unwrap();

    let output = ah(decoy.path(), ah_home.path(), profiles.path())
        .args(["credentials", "import", "--from-browser", "--browser-home"])
        .arg(fixture.path())
        .reliable_output()
        .expect("run ah");
    let _log = FailureLog::write("no-selection", &output);
    assert!(!output.status.success(), "a run with no source must fail");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("nothing selected") || stderr.contains("--all-profiles"),
        "stderr: {stderr}"
    );
}

// ---------------------------------------------------------------------------
// Names, emails and the single keystore unlock (M20 test
// `test_multi_profile_browser_import_seals_distinct_session_bundles_and_mints_tokens`)
// ---------------------------------------------------------------------------

/// Like [`chromium_cookies_plaintext`] but every value is stored only as an
/// encrypted `v10` blob (empty `value` column), as a real Chrome does, so the
/// import must resolve the keystore key to read it.
fn chromium_cookies_encrypted(db_path: &Path, cookies: &[(&str, &str, &str)]) {
    chromium_cookies_plaintext(db_path, &[]);
    let expires_utc = (year_ahead() + CHROMIUM_EPOCH_OFFSET) * 1_000_000;
    chromium_v10_fixture::insert_encrypted_cookies(db_path, expires_utc, cookies);
}

#[test]
fn e2e_import_resolves_names_emails_and_unlocks_the_keystore_once() {
    // Closes two clauses of the M20 milestone test that the other tests here do
    // not assert: (a) the import report carries each Chromium profile's human
    // name and signed-in email, resolved from `Local State`, and (b) the OS
    // browser keystore is unlocked once for the whole installation, not once per
    // profile. Both profiles hold ONLY encrypted cookies, each under its own
    // value, so the import cannot succeed without resolving the key, and the
    // moved value proves each profile was decrypted and routed to its own
    // managed profile.
    const PERSONAL_VALUE: &str = "personal-session-value";
    const WORK_VALUE: &str = "work-session-value";

    let fixture = TempDir::new().unwrap();
    let decoy = TempDir::new().unwrap();
    let ah_home = TempDir::new().unwrap();
    let profiles = TempDir::new().unwrap();
    build_two_claude_profiles(fixture.path());
    let chrome = chrome_dir(fixture.path());
    chromium_cookies_encrypted(
        &chrome.join("Default/Network/Cookies"),
        &[(".claude.ai", "sessionKey", PERSONAL_VALUE)],
    );
    chromium_cookies_encrypted(
        &chrome.join("Profile 1/Network/Cookies"),
        &[(".claude.ai", "sessionKey", WORK_VALUE)],
    );

    let output = ah(decoy.path(), ah_home.path(), profiles.path())
        .env(
            chromium_v10_fixture::SAFE_STORAGE_PASSWORD_ENV,
            chromium_v10_fixture::SAFE_STORAGE_PASSWORD,
        )
        .args([
            "credentials",
            "import",
            "--from-browser",
            "--all-profiles",
            "--json",
            "--browser-home",
        ])
        .arg(fixture.path())
        .reliable_output()
        .expect("run ah");
    let _log = FailureLog::write("names-keystore", &output);
    assert!(output.status.success(), "ah failed: {:?}", output.status);

    let stdout = String::from_utf8(output.stdout.clone()).unwrap();
    for secret in [PERSONAL_VALUE, WORK_VALUE] {
        assert!(!stdout.contains(secret), "a cookie value leaked to stdout");
    }
    let doc: Value = serde_json::from_str(&stdout).expect("JSON report");

    // (b) Two profiles were decrypted, the key was resolved exactly once.
    assert_eq!(
        doc["keystoreUnlocks"],
        json!(1),
        "the keystore must be unlocked once per run, not once per profile: {stdout}"
    );

    // (a) Each outcome row names its own profile and signed-in account.
    let results = doc["results"].as_array().expect("results array");
    for (slug, dir, name, email, value) in [
        (
            "claude-personal",
            "Default",
            "Personal",
            "alice@example.test",
            PERSONAL_VALUE,
        ),
        (
            "claude-work",
            "Profile 1",
            "Work",
            "bob@example.test",
            WORK_VALUE,
        ),
    ] {
        let row = results
            .iter()
            .find(|r| r["account"] == slug)
            .unwrap_or_else(|| panic!("no outcome row for {slug}: {stdout}"));
        assert_eq!(row["status"], "imported", "{slug}: {stdout}");
        assert_eq!(row["profile"], dir, "{slug} source directory: {stdout}");
        assert_eq!(
            row["profileName"], name,
            "{slug} human profile name: {stdout}"
        );
        assert_eq!(row["email"], email, "{slug} signed-in email: {stdout}");

        let store = profile_cookie_store(profiles.path(), slug)
            .unwrap_or_else(|| panic!("no cookie store for {slug}"));
        assert_eq!(
            read_cookie_value(&store, ".claude.ai", "sessionKey").as_deref(),
            Some(value),
            "{slug} did not get its own decrypted session cookie"
        );
    }
    assert!(
        !profiles.path().join("default").exists(),
        "the default profile must never be created by a bulk import"
    );
}
