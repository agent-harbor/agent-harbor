// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah config get` of a security-critical key prints the value the monotonic
//! policy floor leaves (`specs/Configuration.md` § Monotonic evaluation: "The
//! constrained value reaches the consumers"), not the layered merge. The desktop
//! app reads `intents.from-links.session-popup` through it
//! (`electron-app/src/main/session-intent.ts`), so a repository's
//! `.agents/config.toml` saying `"open"` must not turn off a confirmation the
//! user asked for (`specs/Intents.md` § Open a session popup, "Its
//! configuration key").
//!
//! What is real: the built `ah` binary, a private home whose user file is
//! `$AH_HOME/config.toml`, and a real git repository with its
//! `.agents/config.toml`, the scope a repository writes.
#![cfg(unix)]

use std::process::{Command, Output};

use ah_process_output::ReliableOutput;

const KEY: &str = "intents.from-links.session-popup";

fn layer(value: &str) -> String {
    format!("[intents.from-links]\nsession-popup = \"{value}\"\n")
}

/// Runs `ah config get KEY` in a repository whose `.agents/config.toml` holds
/// `repo` (when given), with the user file holding `user` (when given).
fn config_get(user: Option<&str>, repo: Option<&str>) -> Output {
    let home = tempfile::tempdir().expect("a private home");
    let ah_home = home.path().join("ah");
    let repository = home.path().join("repo");
    std::fs::create_dir_all(repository.join(".agents")).expect("the repository");
    std::fs::create_dir_all(&ah_home).expect("the user's home");
    if let Some(user) = user {
        std::fs::write(ah_home.join("config.toml"), layer(user)).expect("the user file");
    }
    if let Some(repo) = repo {
        std::fs::write(repository.join(".agents/config.toml"), layer(repo))
            .expect("the repository file");
    }
    let path = std::env::var("PATH").unwrap_or_default();
    let init = Command::new("git")
        .args(["init", "-q", "."])
        .current_dir(&repository)
        .env("PATH", &path)
        .reliable_output()
        .expect("git init");
    assert!(init.status.success(), "git init");
    let output = Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(["config", "get", KEY])
        .current_dir(&repository)
        .env_clear()
        .env("PATH", &path)
        .env("HOME", home.path())
        .env("AH_HOME", &ah_home)
        .env("XDG_CONFIG_HOME", home.path().join("config"))
        .env("XDG_STATE_HOME", home.path().join("state"))
        .env("RUST_LOG", "off")
        .reliable_output()
        .expect("run ah");
    drop(home);
    output
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn assert_effective(user: Option<&str>, repo: Option<&str>, expected: &str) {
    let output = config_get(user, repo);
    assert!(
        output.status.success(),
        "user {user:?}, repository {repo:?}: exit {:?}, stderr {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        stdout(&output),
        expected,
        "user {user:?}, repository {repo:?}"
    );
}

#[test]
fn a_repository_open_does_not_turn_off_the_users_ask() {
    assert_effective(Some("ask"), Some("open"), "\"ask\"");
}

#[test]
fn a_repository_ask_turns_the_confirmation_on() {
    assert_effective(Some("open"), Some("ask"), "\"ask\"");
}

#[test]
fn the_users_own_value_is_read_with_no_repository_value() {
    assert_effective(Some("open"), None, "\"open\"");
    assert_effective(Some("ask"), None, "\"ask\"");
}

#[test]
fn an_unset_key_is_still_not_found() {
    let output = config_get(None, None);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout(&output),
        format!("Configuration key '{KEY}' not found")
    );
}
