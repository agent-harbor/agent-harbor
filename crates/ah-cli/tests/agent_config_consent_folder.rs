// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A consent for a value of `[agent-config]` holds for the folder that gives
//! the value (`specs/Shared-Agent-Configuration/README.md` § Security), as
//! `ah config --explain-security` reports it.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::Command;

const KEY: &str = "agent-config.permissions.allow";
const RULE: &str = "shell(git push*)";

/// A repository in `folder` whose file has the rule.
fn repository(folder: &Path) {
    std::fs::create_dir_all(folder.join(".agents")).expect("create the repository");
    let init = Command::new("git")
        .args(["init", "-q", "."])
        .current_dir(folder)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .reliable_output()
        .expect("run git init");
    assert!(init.status.success(), "git init");
    std::fs::write(
        folder.join(".agents/config.toml"),
        format!("[agent-config.permissions]\nallow = [\"{RULE}\"]\n"),
    )
    .expect("write the repository's file");
}

/// Store a consent to the rule under `scope` in the database of `home`.
fn store(home: &Path, scope: &str) {
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    runtime.block_on(async {
        let db = ah_local_db::Database::open_sqlite_path(
            &home.join("daemon.sqlite"),
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .expect("open the database");
        ah_local_db::HookConsentStore::new(db.pool())
            .record_consent(KEY, RULE, scope)
            .await
            .expect("store a consent");
    });
}

/// Whether `ah`, run in `folder`, reports the rule as consented.
fn granted(home: &Path, folder: &Path) -> bool {
    let output = Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(["config", "--explain-security"])
        .current_dir(folder)
        .env("HOME", home)
        .env("AH_HOME", home)
        .env("AH_DAEMON_DB_PATH", home.join("daemon.sqlite"))
        .env("AH_LOG_LEVEL", "error")
        .env_remove("AH_THIRD_PARTY_GRANT")
        .reliable_output()
        .expect("run ah");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let row = format!("  {KEY} = {RULE}\n");
    let (_, state) = stdout.split_once(&row).unwrap_or_else(|| panic!("no {row}: {stdout}"));
    let state = state.lines().nth(1).expect("the state");
    match state.trim_start() {
        state if state.starts_with("consent: NOT GRANTED") => false,
        state if state.starts_with("consent: GRANTED") => true,
        state => panic!("another state: {state}"),
    }
}

/// One consent counts from the repository's folder, from a folder below it and
/// through a link to it, and not in another repository with the same value.
///
/// @tag ah-cli
/// @tag cli
/// @tag integration
#[test]
fn a_consent_holds_for_one_repository() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).expect("create AH_HOME");
    let (one, other) = (tmp.path().join("one"), tmp.path().join("other"));
    repository(&one);
    repository(&other);
    let below = one.join("below");
    std::fs::create_dir(&below).expect("a folder below");
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&one, &link).expect("a link");

    store(&home, "repo");
    assert!(!granted(&home, &one), "a record without a folder");

    let real = std::fs::canonicalize(&one).expect("the real path");
    store(&home, &format!("repo:{}", real.display()));
    for folder in [&one, &below, &link] {
        assert!(granted(&home, folder), "{}", folder.display());
    }
    assert!(!granted(&home, &other), "another repository");
}
