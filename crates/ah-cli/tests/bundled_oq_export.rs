// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The packaged `ah` names the `oq` bundled beside it in `AH_OQ_BIN` for the
//! processes it starts (`crates/ah-cli/src/bundled_oq.rs`,
//! `ah-lib/specs/Milestones-Files.md` § "Declarative Org-Document Schema &
//! oq").
//!
//! Each case lays out a package directory the way the packages do: the real
//! `ah` test binary (hard-linked, so no copy of a large file is made) with,
//! or without, an `oq` file beside it. It then runs `ah exec --no-daemon` on a
//! real Node script that prints the `AH_OQ_BIN` it inherited, which is exactly
//! how an ah-lib workflow sees the value. Nothing is mocked: the `oq` file is
//! only located, never run, so its content does not matter. Requires `node` on
//! `PATH` (the dev shell provides it).

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;

use ah_process_output::ReliableOutput as _;

/// A package directory holding a hard link to the real `ah` test binary.
///
/// Created beside the binary so the hard link stays on one filesystem.
fn package_dir(with_oq: bool) -> (tempfile::TempDir, PathBuf) {
    let built = PathBuf::from(env!("CARGO_BIN_EXE_ah"));
    let parent = built.parent().expect("the ah binary has a directory");
    let dir = tempfile::Builder::new()
        .prefix("bundled-oq-package-")
        .tempdir_in(parent)
        .expect("package tempdir");
    let ah = dir.path().join("ah");
    std::fs::hard_link(&built, &ah).expect("hard-link the ah test binary");
    if with_oq {
        std::fs::write(dir.path().join("oq"), b"#!/bin/sh\nexit 0\n").expect("write oq");
    }
    (dir, ah)
}

/// Run `<ah> exec --no-daemon probe.js` and return the `AH_OQ_BIN` it saw.
fn inherited_oq_bin(ah: &Path, configured: Option<&str>) -> String {
    let home = tempfile::tempdir().expect("home");
    let probe = home.path().join("probe.js");
    std::fs::write(
        &probe,
        "console.log('AH_OQ_BIN=' + (process.env.AH_OQ_BIN ?? '<unset>'));\n",
    )
    .expect("write probe");
    let mut command = Command::new(ah);
    command
        .args(["exec", "--no-daemon"])
        .arg(&probe)
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join("config"))
        .env("XDG_STATE_HOME", home.path().join("state"))
        .env("XDG_DATA_HOME", home.path().join("data"))
        .env("XDG_CACHE_HOME", home.path().join("cache"))
        .env_remove("AH_OQ_BIN");
    if let Some(value) = configured {
        command.env("AH_OQ_BIN", value);
    }
    let output = command.reliable_output().expect("run ah exec");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "ah exec failed ({}):\nstdout:\n{stdout}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("AH_OQ_BIN="))
        .unwrap_or_else(|| panic!("the probe printed no AH_OQ_BIN line:\n{stdout}"))
        .to_string()
}

#[test]
fn a_workflow_inherits_the_oq_bundled_beside_ah() {
    let (dir, ah) = package_dir(true);
    assert_eq!(
        inherited_oq_bin(&ah, None),
        dir.path().join("oq").to_string_lossy()
    );
}

#[test]
fn a_blank_ah_oq_bin_is_replaced_by_the_bundled_oq() {
    let (dir, ah) = package_dir(true);
    assert_eq!(
        inherited_oq_bin(&ah, Some("  ")),
        dir.path().join("oq").to_string_lossy()
    );
}

#[test]
fn the_operator_ah_oq_bin_reaches_the_workflow_unchanged() {
    let (_dir, ah) = package_dir(true);
    assert_eq!(
        inherited_oq_bin(&ah, Some("/operator/choice/oq")),
        "/operator/choice/oq"
    );
}

#[test]
fn without_a_bundled_oq_nothing_is_set() {
    let (_dir, ah) = package_dir(false);
    assert_eq!(inherited_oq_bin(&ah, None), "<unset>");
}
