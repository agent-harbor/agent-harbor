// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Every fixture in this crate that gives `ah` an `AH_HOME` of its own also
//! keeps the host's managed configuration layer away from it.
//!
//! On a host whose NixOS module installs a per-user managed file
//! (`/etc/agent-harbor/users/<user>.toml`), that file is read by every `ah`
//! the user runs, whatever `HOME`, `XDG_CONFIG_HOME` and `AH_HOME` say. When
//! it declares a fleet server, a test daemon signs in to that real server
//! with the host's declared API key and asks to enroll. That happened on
//! nixos-ci-bare-003 on 2026-11-26, from `launcher_acp_recorded_route.rs`,
//! whose fixture set every other isolation variable but not this one.
//!
//! The isolation is `private_daemon::MANAGED_CONFIG_ENV` naming a file that
//! does not exist (`private_daemon::no_managed_config` says why), either set
//! directly or through `private_daemon::private_daemon_env`, which includes
//! it. This test reads the crate's own test sources: a fixture that sets
//! `AH_HOME` without either fails here, on every host, rather than only on a
//! host that happens to have a managed file.
//!
//! No mocks: it reads the real source files of this crate.

use std::path::Path;

/// The marker a fixture sets `AH_HOME` with, and the two ways it may isolate
/// the managed layer.
const SETS_AH_HOME: &str = "\"AH_HOME\"";
const ISOLATES: [&str; 2] = ["MANAGED_CONFIG_ENV", "private_daemon_env"];

#[test]
fn every_fixture_with_its_own_ah_home_isolates_the_managed_config() {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let own_name = Path::new(file!()).file_name().expect("this file has a name").to_owned();
    let mut checked = 0;
    let mut missing = Vec::new();
    for entry in std::fs::read_dir(&tests).expect("read the crate's tests directory") {
        let path = entry.expect("read a tests directory entry").path();
        if path.extension().is_none_or(|ext| ext != "rs")
            || path.file_name() == Some(own_name.as_os_str())
        {
            continue;
        }
        let source = std::fs::read_to_string(&path).expect("read a test source");
        if !source.contains(SETS_AH_HOME) {
            continue;
        }
        checked += 1;
        if !ISOLATES.iter().any(|marker| source.contains(marker)) {
            missing.push(path.display().to_string());
        }
    }
    assert!(
        checked > 0,
        "found no fixture setting AH_HOME under {}; the marker {SETS_AH_HOME} is stale",
        tests.display()
    );
    assert!(
        missing.is_empty(),
        "these test files give `ah` its own AH_HOME but leave the host's managed \
         configuration layer reachable; set private_daemon::MANAGED_CONFIG_ENV to \
         private_daemon::absent_managed_config(..) (or use private_daemon_env): {missing:?}"
    );
}
