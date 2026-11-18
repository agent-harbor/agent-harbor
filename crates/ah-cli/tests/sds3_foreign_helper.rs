// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS3: in a process that must not parse foreign databases (the daemon),
//! every operation on one runs in `ah foreign-helper <operation>`
//! (`ah_foreign_helper`; `specs/Encrypted-Chat-History-Database.md`
//! § "Page-level encryption of the history database (SDS2, SDS3)", "Foreign
//! opens leave the daemon").
//!
//! This test process stands in for the daemon: it declares isolation and
//! installs this build's real `ah` as its helper, as the daemon's startup
//! does, then drives the routed operations: Cursor's auth read, a Chromium
//! cookie store's write and read, the `v11` probe and the profile cookie
//! check. Each must give its in-process answer, and the process-wide
//! `ah_foreign_sqlite::isolation` record must show that this process opened
//! no foreign database itself. The SQLite files are invented fixtures in
//! temporary directories; no browser's or agent's real store is read.

use ah_foreign_helper::{ForeignHelper, install_for_process, require_isolation};
use ah_foreign_sqlite::isolation::has_opened_foreign_database;
use browser_credentials_migration::chromium::ChromiumCookieStore;
use browser_credentials_migration::{
    Cookie, CookieExpiry, CookieReader, CookieValue, CookieWriter, SameSite,
};

fn fixture_cookie() -> Cookie {
    Cookie {
        domain: ".fixture.example".to_string(),
        name: "fixture_session".to_string(),
        value: CookieValue::Plaintext("fixture-value-4f1a".to_string()),
        path: "/".to_string(),
        expires: CookieExpiry::AtUnixSeconds(4_102_444_800),
        secure: true,
        http_only: true,
        same_site: SameSite::Lax,
        created: 1_767_225_600,
        last_accessed: 1_767_225_600,
    }
}

#[test]
fn an_isolated_process_runs_foreign_database_work_only_in_the_helper() {
    require_isolation();
    let ah = assert_cmd::cargo::cargo_bin("ah");
    assert!(install_for_process(ForeignHelper::with_program(&ah)));
    let scratch = tempfile::tempdir().expect("tempdir");

    // Cursor's state database: an invented `ItemTable` with two auth rows.
    let cursor_db = scratch.path().join("state.vscdb");
    {
        let conn = rusqlite::Connection::open(&cursor_db).expect("fixture");
        conn.execute_batch(
            "CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);
             INSERT INTO ItemTable VALUES ('cursorAuth/accessToken', 'fixture-token');
             INSERT INTO ItemTable VALUES ('cursorAuth/cachedEmail', 'fixture@example');
             INSERT INTO ItemTable VALUES ('other/key', 'ignored');",
        )
        .expect("fixture rows");
    }
    let auth = ah_agents::cursor::CursorAgent::extract_all_cursor_auth_data(&cursor_db)
        .expect("the helper reads the store");
    assert_eq!(auth.len(), 2);
    assert_eq!(
        auth.get("cursorAuth/accessToken").map(String::as_str),
        Some("fixture-token")
    );

    // A Chromium cookie store, written and read back through the helper.
    let profile = scratch.path().join("chromium-profile");
    std::fs::create_dir_all(&profile).expect("profile dir");
    let store = ChromiumCookieStore::new(&profile);
    let written = store.write_cookies(&[fixture_cookie()]).expect("the helper writes");
    assert_eq!(written, 1);
    let read = store.read_cookies(&["fixture.example"]).expect("the helper reads");
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].name, "fixture_session");
    assert!(
        !ah_browser_detect::chromium_store_uses_v11(&store.cookie_db_path())
            .expect("the helper probes the store")
    );

    // A profile with no cookie store yet.
    let empty = scratch.path().join("never-used-profile");
    let checks =
        agent_browser_profiles_utils::cookie_check::verify_profile_cookies(&empty, &["chatgpt"]);
    assert_eq!(checks.len(), 1);

    assert!(
        !has_opened_foreign_database(),
        "this process (the daemon's stand-in) must not have parsed a foreign database"
    );
}

#[test]
fn the_helper_refuses_an_unknown_operation() {
    let ah = assert_cmd::cargo::cargo_bin("ah");
    use ah_process_output::ReliableOutput;
    let output = std::process::Command::new(ah)
        .args(["foreign-helper", "no-such-operation"])
        .stdin(std::process::Stdio::null())
        .reliable_output()
        .expect("run ah");
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("unknown foreign-database operation"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
