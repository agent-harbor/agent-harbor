// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hermetic integration tests for the read-only personal-browser scan
//! (`browser_credentials_migration::scan`, behind `ah credentials scan
//! --browsers`; Credential-Automation M20, spec
//! `specs/Credential-Minting-and-Sync.md` § "Browser Scan").
//!
//! # Design
//!
//! Each test builds a complete fake home directory in a temp dir — the real
//! on-disk formats, not stand-ins:
//!
//! - Chromium-family trees where the OS keeps Chrome and Brave (on Linux
//!   `<home>/.config/google-chrome` and `<home>/.config/BraveSoftware/Brave-Browser`;
//!   see `browser_dir` for macOS and Windows): a `Local State` JSON with
//!   `profile.info_cache`, per-profile `Preferences` JSON with
//!   `account_info`, and real SQLite cookie databases with Chromium's
//!   `cookies` schema at both the modern `Network/Cookies` and the legacy
//!   `Cookies` location. Cookie rows carry real names, hosts and Chromium
//!   epoch expiries; their values are dummy strings and dummy `v10` blobs.
//! - A Firefox tree (on Linux `<home>/.mozilla/firefox`): `profiles.ini` with an
//!   `[Install…]` section, `prefs.js` with `services.sync.username`, and
//!   `cookies.sqlite` with the `moz_cookies` schema.
//!
//! The scan is pointed at the fake home with `BrowserLocations::under_home`
//! (the library side of `--browser-home`), so the real browser directories of
//! the machine running the test are never read. The clock is a fixed
//! instant so expiry verdicts are deterministic. Every identity in the
//! fixtures is invented (`*@example.test`).
//!
//! # Mocks
//!
//! None. The scan runs its real discovery, its real JSON/INI parsing and its
//! real hardened SQLite reads against real files. The only test-specific
//! device is the FIFO tripwire in
//! `test_scan_never_opens_password_stores_or_reads_cookie_values`: the
//! password-store files are created as named pipes, because a FIFO is the
//! one file type whose *opening* is observable from outside the process
//! (an `open(O_WRONLY|O_NONBLOCK)` on a FIFO succeeds only while some reader
//! has it open). That proves the never-open guarantee for every code path,
//! including ones that would swallow a read error.
//!
//! # Scenarios
//!
//! - `test_scan_discovers_multi_profile_identities_and_provider_sessions`
//!   (the M20 verification entry): three Chrome profiles signed into distinct
//!   invented accounts resolve directory names, display names and emails
//!   (from `Local State`, with `Preferences` fallback), and their
//!   provider/web-mail sessions with active/expired state and migratability;
//!   a Brave install without `Local State` and a Firefox install with two
//!   profiles are reported alongside; malformed `Preferences` is an issue,
//!   not a failure; no cookie value reaches the report.
//! - `test_scan_never_opens_password_stores_or_reads_cookie_values`: the
//!   tripwire above for `Login Data`, `Login Data For Account`,
//!   `logins.json`, `key4.db`, `signons.sqlite` and `signedInUser.json`.
//! - `test_scan_reads_cookie_metadata_without_value_columns`: a cookie
//!   table that has no `value`/`encrypted_value` columns at all still scans,
//!   proving the queries never reference value columns.
//! - `test_scan_reports_unreadable_metadata_as_issues`: garbage `Local
//!   State`, a non-database cookie store and an oversized `Preferences` are
//!   reported as issues while the rest of the scan completes.
//! - `test_scan_never_writes_into_browser_directories`: the whole fixture
//!   tree (including a WAL-mode Firefox `cookies.sqlite` left without
//!   `-wal`/`-shm` files, as a closed Firefox leaves it) is byte-for-byte
//!   unchanged by a scan: no file is created, removed or modified.

#![allow(clippy::disallowed_methods)] // the failure path prints the log file path and size

use browser_credentials_migration::BrowserLocations;
use browser_credentials_migration::scan::{
    BrowserScanReport, DetectionConfidence, ScannedProfile, ServiceCategory, SessionState,
    scan_browsers,
};
use browser_credentials_migration::session::Migratability;
use chrono::{DateTime, TimeZone as _, Utc};
use rusqlite::Connection;
use serde_json::json;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// Fixed scan clock: 2027-01-15T08:00:00Z.
const NOW: i64 = 1_800_000_000;
/// 30 days after [`NOW`].
const FUTURE: i64 = NOW + 30 * 86_400;
/// 30 days before [`NOW`].
const PAST: i64 = NOW - 30 * 86_400;
/// Seconds between 1601-01-01 and 1970-01-01 (Chromium's epoch offset).
const CHROMIUM_EPOCH_OFFSET: i64 = 11_644_473_600;
/// Every fixture cookie value starts with this marker; it must never appear
/// in a scan report.
const VALUE_MARKER: &str = "fixture-cookie-value";

fn now() -> DateTime<Utc> {
    Utc.timestamp_opt(NOW, 0).single().expect("valid fixed instant")
}

// ---------------------------------------------------------------------------
// Test logging (one log file per test, path printed only on failure)
// ---------------------------------------------------------------------------

/// Writes the test's full output to a unique log file and prints its path and
/// size if the test panics.
struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-browser-scan-{test_name}-{}-{}.log",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        Self { path }
    }

    fn record(&self, report: &BrowserScanReport) -> String {
        let text = serde_json::to_string_pretty(report).expect("report serializes");
        std::fs::write(&self.path, &text).expect("write test log");
        text
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            println!("scan report log: {} ({size} bytes)", self.path.display());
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

// ---------------------------------------------------------------------------
// Fixture builders
// ---------------------------------------------------------------------------

fn write_json(path: &Path, value: &serde_json::Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

/// A cookie row for a fixture store: `(host, name, expiry_unix_or_0)`.
type FixtureCookie<'a> = (&'a str, &'a str, i64);

/// Create a Chromium `cookies` database (current schema, v24) at `db_path`
/// holding `cookies` with dummy values.
fn chromium_cookie_db(db_path: &Path, cookies: &[FixtureCookie<'_>]) {
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE cookies (
            creation_utc INTEGER NOT NULL,
            host_key TEXT NOT NULL,
            top_frame_site_key TEXT NOT NULL DEFAULT '',
            name TEXT NOT NULL,
            value TEXT NOT NULL DEFAULT '',
            encrypted_value BLOB NOT NULL DEFAULT x'',
            path TEXT NOT NULL DEFAULT '/',
            expires_utc INTEGER NOT NULL DEFAULT 0,
            is_secure INTEGER NOT NULL DEFAULT 1,
            is_httponly INTEGER NOT NULL DEFAULT 1,
            last_access_utc INTEGER NOT NULL DEFAULT 0,
            has_expires INTEGER NOT NULL DEFAULT 1,
            is_persistent INTEGER NOT NULL DEFAULT 1,
            priority INTEGER NOT NULL DEFAULT 1,
            samesite INTEGER NOT NULL DEFAULT -1,
            source_scheme INTEGER NOT NULL DEFAULT 2,
            source_port INTEGER NOT NULL DEFAULT 443,
            last_update_utc INTEGER NOT NULL DEFAULT 0,
            source_type INTEGER NOT NULL DEFAULT 0,
            has_cross_site_ancestor INTEGER NOT NULL DEFAULT 0,
            UNIQUE (host_key, top_frame_site_key, name, path, source_scheme, source_port)
        );
        CREATE TABLE meta (key TEXT NOT NULL UNIQUE PRIMARY KEY, value TEXT);
        INSERT INTO meta VALUES ('version', '24');",
    )
    .unwrap();
    for (i, (host, name, expiry)) in cookies.iter().enumerate() {
        let expires_utc = if *expiry == 0 {
            0
        } else {
            (expiry + CHROMIUM_EPOCH_OFFSET) * 1_000_000
        };
        // Half the rows carry a plaintext dummy, half a dummy `v10` blob, so
        // both value columns hold the marker.
        let (value, blob): (String, Vec<u8>) = if i % 2 == 0 {
            (format!("{VALUE_MARKER}-{i}"), Vec::new())
        } else {
            (String::new(), format!("v10{VALUE_MARKER}-{i}").into_bytes())
        };
        conn.execute(
            "INSERT INTO cookies (creation_utc, host_key, name, value, encrypted_value, expires_utc)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                (NOW - 86_400 + CHROMIUM_EPOCH_OFFSET) * 1_000_000,
                host,
                name,
                value,
                blob,
                expires_utc
            ],
        )
        .unwrap();
    }
}

/// Create a Firefox `moz_cookies` database at `db_path`.
fn firefox_cookie_db(db_path: &Path, cookies: &[FixtureCookie<'_>]) {
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE moz_cookies (
            id INTEGER PRIMARY KEY,
            originAttributes TEXT NOT NULL DEFAULT '',
            name TEXT,
            value TEXT,
            host TEXT,
            path TEXT,
            expiry INTEGER,
            lastAccessed INTEGER,
            creationTime INTEGER,
            isSecure INTEGER,
            isHttpOnly INTEGER,
            inBrowserElement INTEGER DEFAULT 0,
            sameSite INTEGER DEFAULT 0,
            rawSameSite INTEGER DEFAULT 0,
            schemeMap INTEGER DEFAULT 0
        );",
    )
    .unwrap();
    for (i, (host, name, expiry)) in cookies.iter().enumerate() {
        conn.execute(
            "INSERT INTO moz_cookies (host, name, value, path, expiry, lastAccessed,
                                      creationTime, isSecure, isHttpOnly)
             VALUES (?1, ?2, ?3, '/', ?4, ?5, ?5, 1, 1)",
            rusqlite::params![
                host,
                name,
                format!("{VALUE_MARKER}-ff-{i}"),
                expiry,
                (NOW - 86_400) * 1_000_000
            ],
        )
        .unwrap();
    }
}

/// Paths of the files the scan must never open, as placed by
/// [`build_fixture_home`]. Only the Unix FIFO-tripwire test reads them.
#[cfg_attr(not(unix), allow(dead_code))]
struct ForbiddenFiles(Vec<PathBuf>);

/// Build the multi-browser fixture home. `make_forbidden` creates each
/// password/key-store file (a regular file, or a FIFO tripwire).
fn build_fixture_home(home: &Path, make_forbidden: &dyn Fn(&Path)) -> ForbiddenFiles {
    let mut forbidden = Vec::new();
    let mut forbid = |path: PathBuf| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        make_forbidden(&path);
        forbidden.push(path);
    };

    // --- Google Chrome: three signed-in profiles -------------------------
    let chrome = browser_dir(home, "chrome");
    write_json(
        &chrome.join("Local State"),
        &json!({
            "profile": {
                "last_used": "Profile 1",
                "info_cache": {
                    "Default": { "name": "Personal", "user_name": "alice@example.test" },
                    // Signed-out cache entry: the email falls back to Preferences.
                    "Profile 1": { "name": "Work — Claude #2", "user_name": "" },
                    "Profile 2": { "name": "Grok", "user_name": "carol@example.test" }
                }
            }
        }),
    );

    let default = chrome.join("Default");
    write_json(
        &default.join("Preferences"),
        &json!({
            "profile": { "name": "Personal" },
            "account_info": [
                { "email": "alice@example.test", "full_name": "Alice Example", "gaia": "1" },
                { "email": "alice.secondary@example.test", "gaia": "2" }
            ]
        }),
    );
    chromium_cookie_db(
        &default.join("Network/Cookies"),
        &[
            (".claude.ai", "sessionKey", FUTURE),
            ("claude.ai", "anthropic-device-id", FUTURE),
            (".google.com", "SID", FUTURE),
            (".google.com", "__Secure-1PSID", FUTURE),
            ("mail.google.com", "OSID", FUTURE),
            // Analytics on chatgpt.com is not a ChatGPT session.
            (".chatgpt.com", "_ga", FUTURE),
        ],
    );
    forbid(default.join("Login Data"));
    forbid(default.join("Login Data For Account"));

    let work = chrome.join("Profile 1");
    write_json(
        &work.join("Preferences"),
        &json!({
            "profile": { "name": "Work — Claude #2" },
            "account_info": [ { "email": "bob@example.test" } ]
        }),
    );
    // Legacy `Cookies` location (pre-Network/ Chromium).
    chromium_cookie_db(
        &work.join("Cookies"),
        &[
            (".chatgpt.com", "__Secure-next-auth.session-token", FUTURE),
            (".claude.ai", "sessionKey", PAST),
            // Browser-session cookie (no expiry) on Outlook, plus a second name.
            ("outlook.office.com", "DefaultAnchorMailbox", 0),
            (".login.live.com", "MSPAuth", FUTURE),
        ],
    );
    forbid(work.join("Login Data"));

    let grok = chrome.join("Profile 2");
    std::fs::create_dir_all(&grok).unwrap();
    std::fs::write(grok.join("Preferences"), b"{ this is not json").unwrap();
    chromium_cookie_db(
        &grok.join("Network/Cookies"),
        &[("grok.com", "sso", FUTURE)],
    );
    forbid(grok.join("Login Data"));

    // A profile directory without a cookie store is not a scannable profile.
    std::fs::create_dir_all(chrome.join("Profile 3")).unwrap();
    write_json(&chrome.join("Profile 3/Preferences"), &json!({}));

    // --- Brave: no Local State --------------------------------------------
    let brave = browser_dir(home, "brave");
    write_json(
        &brave.join("Default/Preferences"),
        &json!({ "profile": { "name": "Brave Person" }, "account_info": [] }),
    );
    chromium_cookie_db(
        &brave.join("Default/Network/Cookies"),
        &[("account.proton.me", "AUTH-0123456789abcdef", FUTURE)],
    );
    forbid(brave.join("Default/Login Data"));

    // --- Firefox: two profiles, Install-section default ------------------
    let firefox = browser_dir(home, "firefox");
    std::fs::create_dir_all(&firefox).unwrap();
    std::fs::write(
        firefox.join("profiles.ini"),
        "[Install4F96D1932A9F858E]\nDefault=abcd1234.default-release\nLocked=1\n\n\
         [Profile1]\nName=work\nIsRelative=1\nPath=wxyz5678.work\nDefault=1\n\n\
         [Profile0]\nName=default-release\nIsRelative=1\nPath=abcd1234.default-release\n\n\
         [General]\nStartWithLastProfile=1\nVersion=2\n",
    )
    .unwrap();
    let ff_default = firefox.join("abcd1234.default-release");
    firefox_cookie_db(
        &ff_default.join("cookies.sqlite"),
        &[
            (".claude.ai", "sessionKey", FUTURE),
            ("app.fastmail.com", "fm_pref", FUTURE),
        ],
    );
    std::fs::write(
        ff_default.join("prefs.js"),
        "// Mozilla User Preferences\n\
         user_pref(\"browser.startup.homepage\", \"about:home\");\n\
         user_pref(\"services.sync.username\", \"dave@example.test\");\n",
    )
    .unwrap();
    forbid(ff_default.join("logins.json"));
    forbid(ff_default.join("key4.db"));
    forbid(ff_default.join("signons.sqlite"));
    forbid(ff_default.join("signedInUser.json"));

    let ff_work = firefox.join("wxyz5678.work");
    firefox_cookie_db(&ff_work.join("cookies.sqlite"), &[]);
    forbid(ff_work.join("logins.json"));

    ForbiddenFiles(forbidden)
}

fn regular_secret_file(path: &Path) {
    std::fs::write(path, format!("{VALUE_MARKER}-password-store")).unwrap();
}

fn profile<'a>(report: &'a BrowserScanReport, browser: &str, dir: &str) -> &'a ScannedProfile {
    report
        .browsers
        .iter()
        .filter(|b| b.id == browser)
        .flat_map(|b| b.profiles.iter())
        .find(|p| p.dir == dir)
        .unwrap_or_else(|| panic!("profile {browser}/{dir} missing from the scan"))
}

fn services(profile: &ScannedProfile) -> Vec<(&str, SessionState)> {
    profile.sessions.iter().map(|s| (s.service.as_str(), s.state)).collect()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn test_scan_discovers_multi_profile_identities_and_provider_sessions() {
    let log = TestLog::new("multi-profile");
    let home = TempDir::new().unwrap();
    build_fixture_home(home.path(), &regular_secret_file);

    let report = scan_browsers(&BrowserLocations::under_home(home.path()), now());
    let text = log.record(&report);

    assert_eq!(report.schema, "ah-browser-scan/v1");
    assert_eq!(report.browser_home.as_deref(), Some(home.path()));
    let ids: Vec<&str> = report.browsers.iter().map(|b| b.id.as_str()).collect();
    assert_eq!(ids, vec!["chrome", "brave", "firefox"], "{text}");

    // Chrome: three profiles with cookie stores (Profile 3 has none).
    let chrome = &report.browsers[0];
    assert_eq!(chrome.family, "chromium");
    assert!(chrome.issues.is_empty(), "{:?}", chrome.issues);
    let dirs: Vec<&str> = chrome.profiles.iter().map(|p| p.dir.as_str()).collect();
    assert_eq!(dirs, vec!["Default", "Profile 1", "Profile 2"]);

    let personal = profile(&report, "chrome", "Default");
    assert_eq!(personal.display_name.as_deref(), Some("Personal"));
    assert_eq!(personal.email.as_deref(), Some("alice@example.test"));
    assert_eq!(
        personal.account_emails,
        vec!["alice@example.test", "alice.secondary@example.test"]
    );
    assert!(personal.is_default);
    assert!(personal.issues.is_empty(), "{:?}", personal.issues);
    assert_eq!(
        services(personal),
        vec![
            ("claude", SessionState::Active),
            ("gemini", SessionState::Active),
            ("gmail", SessionState::Active),
        ]
    );
    let claude = &personal.sessions[0];
    assert_eq!(claude.category, ServiceCategory::AiProvider);
    assert_eq!(claude.confidence, DetectionConfidence::SessionCookie);
    assert_eq!(claude.cookie_names, vec!["sessionKey"]);
    assert_eq!(claude.hosts, vec![".claude.ai"]);
    assert_eq!(claude.expires_at, Utc.timestamp_opt(FUTURE, 0).single());
    assert_eq!(claude.migratability, Migratability::Migratable);
    let gmail = &personal.sessions[2];
    assert_eq!(gmail.category, ServiceCategory::Webmail);
    assert_eq!(gmail.migratability, Migratability::DeviceBound);
    assert_eq!(
        personal.sessions[1].migratability,
        Migratability::DeviceBound
    );

    let work = profile(&report, "chrome", "Profile 1");
    assert_eq!(work.display_name.as_deref(), Some("Work — Claude #2"));
    // info_cache has no email; Preferences account_info supplies it.
    assert_eq!(work.email.as_deref(), Some("bob@example.test"));
    assert!(!work.is_default);
    assert_eq!(
        services(work),
        vec![
            ("claude", SessionState::Expired),
            ("chatgpt", SessionState::Active),
            ("outlook", SessionState::Active),
        ]
    );
    let outlook = &work.sessions[2];
    assert_eq!(
        outlook.cookie_names,
        vec!["DefaultAnchorMailbox", "MSPAuth"]
    );
    // The session cookie has no expiry; the latest explicit one is reported.
    assert_eq!(outlook.expires_at, Utc.timestamp_opt(FUTURE, 0).single());

    let grok = profile(&report, "chrome", "Profile 2");
    assert_eq!(grok.display_name.as_deref(), Some("Grok"));
    assert_eq!(grok.email.as_deref(), Some("carol@example.test"));
    assert_eq!(services(grok), vec![("grok", SessionState::Active)]);
    assert_eq!(grok.issues.len(), 1, "{:?}", grok.issues);
    assert!(
        grok.issues[0].contains("Preferences is not valid JSON"),
        "{:?}",
        grok.issues
    );

    // Brave: Local State missing is an installation issue; identity falls
    // back to Preferences.
    let brave = &report.browsers[1];
    assert_eq!(brave.issues.len(), 1, "{:?}", brave.issues);
    assert!(
        brave.issues[0].contains("Local State is missing"),
        "{:?}",
        brave.issues
    );
    let brave_default = profile(&report, "brave", "Default");
    assert_eq!(brave_default.display_name.as_deref(), Some("Brave Person"));
    assert_eq!(brave_default.email, None);
    assert_eq!(
        services(brave_default),
        vec![("proton", SessionState::Active)]
    );

    // Firefox: profiles.ini names, Install-section default, prefs.js email.
    let firefox = &report.browsers[2];
    assert_eq!(firefox.family, "firefox");
    let ff_default = profile(&report, "firefox", "abcd1234.default-release");
    assert_eq!(ff_default.display_name.as_deref(), Some("default-release"));
    assert_eq!(ff_default.email.as_deref(), Some("dave@example.test"));
    assert!(ff_default.is_default);
    assert_eq!(
        services(ff_default),
        vec![
            ("claude", SessionState::Active),
            ("fastmail", SessionState::Active)
        ]
    );
    assert_eq!(
        ff_default.sessions[1].confidence,
        DetectionConfidence::HostCookies
    );
    let ff_work = profile(&report, "firefox", "wxyz5678.work");
    // `Default=1` is legacy and loses to the [Install…] section.
    assert!(!ff_work.is_default);
    assert_eq!(ff_work.email, None);
    assert!(ff_work.sessions.is_empty());
    assert!(ff_work.issues.is_empty(), "{:?}", ff_work.issues);

    // No cookie value (plaintext or encrypted) and nothing from a password
    // store reaches the report.
    assert!(
        !text.contains(VALUE_MARKER),
        "a cookie value leaked into the report"
    );
}

#[cfg(unix)]
#[test]
fn test_scan_never_opens_password_stores_or_reads_cookie_values() {
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let log = TestLog::new("never-opens");
    let home = TempDir::new().unwrap();
    let forbidden = build_fixture_home(home.path(), &|path: &Path| {
        let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: `c_path` is a valid NUL-terminated path for the call's duration.
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo {}", path.display());
    });
    assert!(
        forbidden.0.len() >= 9,
        "fixture should plant every forbidden file"
    );

    // The tripwire: opening a FIFO's write end with O_NONBLOCK fails with
    // ENXIO unless a reader has it open. A reader opening it blocks until a
    // writer appears, so a scan that opened one would sit inside `open`
    // until the poller saw it — no open can slip between polls. Opening the
    // write end then unblocks the reader, so the test reports instead of
    // hanging.
    let stop = Arc::new(AtomicBool::new(false));
    let paths = forbidden.0.clone();
    let poller = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut opened: Vec<PathBuf> = Vec::new();
            loop {
                let stopping = stop.load(Ordering::SeqCst);
                for path in &paths {
                    let attempt = std::fs::OpenOptions::new()
                        .write(true)
                        .custom_flags(libc::O_NONBLOCK)
                        .open(path);
                    if attempt.is_ok() && !opened.contains(path) {
                        opened.push(path.clone());
                    }
                }
                if stopping {
                    return opened;
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        })
    };

    let report = scan_browsers(&BrowserLocations::under_home(home.path()), now());
    stop.store(true, Ordering::SeqCst);
    let opened = poller.join().expect("tripwire thread");
    let text = log.record(&report);

    assert!(
        opened.is_empty(),
        "the scan opened password/key stores it must never read: {opened:?}"
    );
    assert!(
        !text.contains(VALUE_MARKER),
        "a cookie value leaked into the report"
    );
    // The scan itself still worked with the tripwires in place.
    assert_eq!(
        services(profile(&report, "chrome", "Default")),
        vec![
            ("claude", SessionState::Active),
            ("gemini", SessionState::Active),
            ("gmail", SessionState::Active),
        ]
    );
}

#[test]
fn test_scan_reads_cookie_metadata_without_value_columns() {
    let log = TestLog::new("no-value-columns");
    let home = TempDir::new().unwrap();
    let profile_dir = browser_dir(home.path(), "chromium").join("Default");
    std::fs::create_dir_all(profile_dir.join("Network")).unwrap();
    // A cookie table with no `value` and no `encrypted_value` column: any
    // query that referenced either would fail and the session would vanish.
    let conn = Connection::open(profile_dir.join("Network/Cookies")).unwrap();
    conn.execute_batch(
        "CREATE TABLE cookies (host_key TEXT NOT NULL, name TEXT NOT NULL,
                               expires_utc INTEGER NOT NULL);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO cookies VALUES ('.cursor.com', 'WorkosCursorSessionToken', ?1)",
        [(FUTURE + CHROMIUM_EPOCH_OFFSET) * 1_000_000],
    )
    .unwrap();
    drop(conn);
    write_json(
        &browser_dir(home.path(), "chromium").join("Local State"),
        &json!({ "profile": { "info_cache": { "Default": { "name": "Cursor", "user_name": "erin@example.test" } } } }),
    );
    write_json(&profile_dir.join("Preferences"), &json!({}));

    let report = scan_browsers(&BrowserLocations::under_home(home.path()), now());
    log.record(&report);

    let cursor = profile(&report, "chromium", "Default");
    assert!(cursor.issues.is_empty(), "{:?}", cursor.issues);
    assert_eq!(cursor.email.as_deref(), Some("erin@example.test"));
    assert_eq!(services(cursor), vec![("cursor", SessionState::Active)]);
}

#[test]
fn test_scan_reports_unreadable_metadata_as_issues() {
    let log = TestLog::new("unreadable-metadata");
    let home = TempDir::new().unwrap();
    let edge = browser_dir(home.path(), "edge");
    std::fs::create_dir_all(&edge).unwrap();
    std::fs::write(edge.join("Local State"), [0xff, 0xfe, 0x00, 0x01]).unwrap();

    // Default: a cookie store that is not a database.
    std::fs::create_dir_all(edge.join("Default")).unwrap();
    std::fs::write(
        edge.join("Default/Cookies"),
        b"not a sqlite database ".repeat(200),
    )
    .unwrap();
    write_json(
        &edge.join("Default/Preferences"),
        &json!({ "profile": { "name": "Edge" } }),
    );

    // Profile 1: an oversized Preferences file (sparse, so it costs no disk).
    std::fs::create_dir_all(edge.join("Profile 1")).unwrap();
    let prefs = std::fs::File::create(edge.join("Profile 1/Preferences")).unwrap();
    prefs
        .set_len(browser_credentials_migration::MAX_METADATA_FILE_BYTES + 1)
        .unwrap();
    chromium_cookie_db(
        &edge.join("Profile 1/Network/Cookies"),
        &[(".claude.ai", "sessionKey", FUTURE)],
    );

    let report = scan_browsers(&BrowserLocations::under_home(home.path()), now());
    log.record(&report);

    let edge_report = &report.browsers[0];
    assert_eq!(edge_report.id, "edge");
    assert_eq!(edge_report.issues.len(), 1, "{:?}", edge_report.issues);
    assert!(edge_report.issues[0].contains("Local State is not valid UTF-8"));

    let broken = profile(&report, "edge", "Default");
    assert_eq!(broken.display_name.as_deref(), Some("Edge"));
    assert!(broken.sessions.is_empty());
    assert!(
        broken.issues.iter().any(|i| i.starts_with("cookie store unreadable")),
        "{:?}",
        broken.issues
    );

    let oversized = profile(&report, "edge", "Profile 1");
    assert!(
        oversized.issues.iter().any(|i| i.contains("is larger than")),
        "{:?}",
        oversized.issues
    );
    assert_eq!(services(oversized), vec![("claude", SessionState::Active)]);
}

/// Every entry under `root` with its type, length and modification time, so
/// two snapshots differ when anything was created, removed or written.
fn tree_snapshot(
    root: &Path,
) -> std::collections::BTreeMap<PathBuf, (bool, u64, std::time::SystemTime)> {
    let mut entries = std::collections::BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let metadata = entry.metadata().unwrap();
            if metadata.is_dir() {
                pending.push(entry.path());
            }
            entries.insert(
                entry.path(),
                (
                    metadata.is_dir(),
                    metadata.len(),
                    metadata.modified().unwrap(),
                ),
            );
        }
    }
    entries
}

#[test]
fn test_scan_never_writes_into_browser_directories() {
    let log = TestLog::new("never-writes");
    let home = TempDir::new().unwrap();
    build_fixture_home(home.path(), &regular_secret_file);
    // Firefox keeps `cookies.sqlite` in WAL mode, and a closed browser leaves
    // no `-wal`/`-shm` behind. A reader that honoured the WAL by creating those
    // files would write into the profile.
    let ff_cookies =
        browser_dir(home.path(), "firefox").join("abcd1234.default-release/cookies.sqlite");
    let conn = Connection::open(&ff_cookies).unwrap();
    let mode: String = conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0)).unwrap();
    assert_eq!(mode, "wal");
    drop(conn);
    assert!(!ff_cookies.with_extension("sqlite-wal").exists());
    assert!(!ff_cookies.with_extension("sqlite-shm").exists());

    let before = tree_snapshot(home.path());
    let report = scan_browsers(&BrowserLocations::under_home(home.path()), now());
    let text = log.record(&report);
    let after = tree_snapshot(home.path());

    assert_eq!(
        services(profile(&report, "firefox", "abcd1234.default-release")),
        vec![
            ("claude", SessionState::Active),
            ("fastmail", SessionState::Active)
        ],
        "{text}"
    );
    let created: Vec<&PathBuf> = after.keys().filter(|path| !before.contains_key(*path)).collect();
    assert!(created.is_empty(), "the scan created files: {created:?}");
    assert_eq!(before, after, "the scan modified the browser directories");
}
