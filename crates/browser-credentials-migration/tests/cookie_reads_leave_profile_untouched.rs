// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Every read of a browser's cookie store leaves the profile directory exactly
//! as it was (a closed issue, kept in git history:
//! `issues/2026-10-23-browser-cookie-readers-can-create-or-write-sqlite-side-files-in-browser-profiles.org`).
//!
//! A plain read-only SQLite connection to a WAL-mode database creates the
//! `-wal` and `-shm` files when they are missing and writes the WAL index into
//! an existing `-shm` (<https://www.sqlite.org/wal.html#readonly>). Firefox's
//! `cookies.sqlite` is a WAL database; Chromium's `Cookies` may be one. Each
//! test drives one public read of `ChromiumCookieStore` or
//! `FirefoxCookieStore` over a synthetic WAL-mode store in every state of
//! `ah_foreign_sqlite::test_support::SideFileState` (closed, stray empty side
//! files, a crashed writer's `-wal` and `-shm`) and asserts that no file in
//! the profile is created, removed, resized, rewritten or touched.
//!
//! The reads covered are the three `open_readonly()` paths of each store
//! (`read_cookies`, Chromium's `read_all_cookies`) and the shared metadata
//! read behind `ah credentials scan --browsers` (`read_cookie_metadata`).
//! Every row is invented; no real browser profile is read.

use std::path::Path;

use ah_foreign_sqlite::test_support::{TestLog, assert_reads_leave_store_untouched};
use browser_credentials_migration::CookieReader as _;
use browser_credentials_migration::chromium::ChromiumCookieStore;
use browser_credentials_migration::firefox::FirefoxCookieStore;

/// Chromium's `cookies` table, reduced to the columns the readers select, and
/// one invented row.
const CHROMIUM_STORE: &str = "
    CREATE TABLE cookies (
        creation_utc INTEGER NOT NULL,
        host_key TEXT NOT NULL,
        name TEXT NOT NULL,
        value TEXT NOT NULL,
        encrypted_value BLOB NOT NULL DEFAULT x'',
        path TEXT NOT NULL,
        expires_utc INTEGER NOT NULL,
        is_secure INTEGER NOT NULL,
        is_httponly INTEGER NOT NULL,
        last_access_utc INTEGER NOT NULL,
        samesite INTEGER NOT NULL DEFAULT -1
    );
    INSERT INTO cookies (creation_utc, host_key, name, value, path, expires_utc,
                         is_secure, is_httponly, last_access_utc)
    VALUES (13300000000000000, '.example.test', 'invented-session', 'invented-value',
            '/', 0, 1, 1, 13300000000000000);
";

/// Firefox's `moz_cookies` table, reduced to the columns the readers select,
/// and one invented row.
const FIREFOX_STORE: &str = "
    CREATE TABLE moz_cookies (
        id INTEGER PRIMARY KEY,
        name TEXT,
        value TEXT,
        host TEXT,
        path TEXT,
        expiry INTEGER,
        lastAccessed INTEGER,
        creationTime INTEGER,
        isSecure INTEGER,
        isHttpOnly INTEGER,
        sameSite INTEGER DEFAULT 0
    );
    INSERT INTO moz_cookies (name, value, host, path, expiry, lastAccessed,
                             creationTime, isSecure, isHttpOnly)
    VALUES ('invented-session', 'invented-value', '.example.test', '/', 0,
            1700000000000000, 1700000000000000, 1, 1);
";

fn assert_chromium_read_leaves_profile_untouched(
    name: &str,
    read: impl Fn(&ChromiumCookieStore) -> usize,
) {
    let mut log = TestLog::new(name);
    let root = tempfile::tempdir().expect("tempdir");
    // The modern location, `<profile>/Network/Cookies`.
    assert_reads_leave_store_untouched(
        root.path(),
        Path::new("Network/Cookies"),
        CHROMIUM_STORE,
        &mut log,
        |profile| {
            let rows = read(&ChromiumCookieStore::new(profile));
            assert_one_row(profile, rows);
        },
    );
}

fn assert_firefox_read_leaves_profile_untouched(
    name: &str,
    read: impl Fn(&FirefoxCookieStore) -> usize,
) {
    let mut log = TestLog::new(name);
    let root = tempfile::tempdir().expect("tempdir");
    assert_reads_leave_store_untouched(
        root.path(),
        Path::new("cookies.sqlite"),
        FIREFOX_STORE,
        &mut log,
        |profile| {
            let rows = read(&FirefoxCookieStore::new(profile));
            assert_one_row(profile, rows);
        },
    );
}

/// Every read must see the fixture's one row, so a read that failed or read
/// nothing cannot pass vacuously.
fn assert_one_row(profile: &Path, rows: usize) {
    assert_eq!(
        rows,
        1,
        "the read sees the fixture's row in {}",
        profile.display()
    );
}

#[test]
fn test_chromium_read_cookies_leaves_profile_untouched() {
    assert_chromium_read_leaves_profile_untouched("chromium_read_cookies", |store| {
        store.read_cookies(&["example.test"]).expect("read_cookies").len()
    });
}

#[test]
fn test_chromium_read_all_cookies_leaves_profile_untouched() {
    assert_chromium_read_leaves_profile_untouched("chromium_read_all_cookies", |store| {
        store.read_all_cookies().expect("read_all_cookies").len()
    });
}

#[test]
fn test_chromium_read_cookie_metadata_leaves_profile_untouched() {
    assert_chromium_read_leaves_profile_untouched("chromium_read_cookie_metadata", |store| {
        store.read_cookie_metadata().expect("read_cookie_metadata").len()
    });
}

#[test]
fn test_firefox_read_cookies_leaves_profile_untouched() {
    assert_firefox_read_leaves_profile_untouched("firefox_read_cookies", |store| {
        store.read_cookies(&["example.test"]).expect("read_cookies").len()
    });
}

#[test]
fn test_firefox_read_cookie_metadata_leaves_profile_untouched() {
    assert_firefox_read_leaves_profile_untouched("firefox_read_cookie_metadata", |store| {
        store.read_cookie_metadata().expect("read_cookie_metadata").len()
    });
}
