// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What `ah server key-custody` needs from the crate (`linux::daemon`;
//! `specs/Interactive-Login-Requests.md` APR-AREQ14, APR-AREQ15): the start
//! time polkit identifies a process by, a read key kept across restarts, and
//! the served user's uid.
//!
//! Run: `cargo nextest run -p ah-key-custody --test daemon_helpers`

#![cfg(target_os = "linux")]

use ah_key_custody::linux::daemon::{
    load_or_create_read_key, parse_start_time, process_start_time, uid_of,
};

/// polkit identifies a process by its pid and its start time, field 22 of
/// `/proc/<pid>/stat`, read after the command name, which may itself hold
/// spaces and parentheses. A malformed line gives nothing.
///
/// @tag ah-key-custody approvals
/// @spec specs/Interactive-Login-Requests.md#apr-areq14-the-linux-decision-helper-lives-inside-ah-key-custodys-broker-statusapproved
#[test]
fn the_start_time_is_field_22_after_the_command_name() {
    let fields_after_comm: Vec<String> = (3..=52).map(|n| n.to_string()).collect();
    let stat = format!("4242 (ah (decide) x) {}", fields_after_comm.join(" "));
    assert_eq!(parse_start_time(&stat), Some(22));
    assert_eq!(parse_start_time("4242 (ah) S 1"), None, "too short");
    assert_eq!(parse_start_time("garbage"), None);

    let own = process_start_time(std::process::id() as i32).expect("this process's start time");
    assert!(own > 0);
    assert!(process_start_time(i32::MAX).is_err(), "no such process");
}

/// The broker's read key is created once, `0600`, and the same key is read
/// back on the next start; a damaged key file is an error, not a new key.
///
/// @tag ah-key-custody approvals
/// @spec specs/Interactive-Login-Requests.md#apr-areq15-agent-harbors-nixos-module-installs-the-polkit-action-and-the-helper-enabled-per-host-statusapproved
#[test]
fn the_read_key_is_created_once_and_kept() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("read.key");
    let first = load_or_create_read_key(&path).expect("create");
    let mode = std::fs::metadata(&path).expect("key file").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let again = load_or_create_read_key(&path).expect("load");
    assert_eq!(first.mac(b"probe"), again.mac(b"probe"), "the same key");

    std::fs::write(&path, b"short").expect("damage it");
    assert!(
        load_or_create_read_key(&path).is_err(),
        "a damaged key is not replaced"
    );
}

/// The served user's uid is looked up by name; an unknown name is an error.
///
/// @tag ah-key-custody approvals
/// @spec specs/Interactive-Login-Requests.md#apr-areq15-agent-harbors-nixos-module-installs-the-polkit-action-and-the-helper-enabled-per-host-statusapproved
#[test]
fn the_served_user_is_looked_up_by_name() {
    assert_eq!(uid_of("root").expect("root"), 0);
    assert!(uid_of("no-such-user-ah-key-custody").is_err());
}
