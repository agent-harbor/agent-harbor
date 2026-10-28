// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Locating a binary that belongs to another workspace package.
//!
//! Cargo sets `CARGO_BIN_EXE_<name>` only for the binary targets of the
//! package under test, so `ah-cli`'s tests get `ah` that way but not
//! `ah-fleetctl`, `ah-followerd` or `ah-access-pointd`. The test recipes
//! export the variable for those through `scripts/rust-test-binary-env.sh`
//! after building them; a bare `cargo nextest run -p ah-cli` does neither,
//! and `assert_cmd::cargo::cargo_bin`'s fallback then names a file in the
//! target directory that was never built, or one left over from an older
//! build whose help text no longer matches.
//!
//! Under nextest the `build-standalone-cli-binaries` setup script
//! (`.config/nextest.toml`) builds them once per run, outside the per-test
//! timeout, and exports `CARGO_BIN_EXE_<name>` (`-` spelled `_`). [`workspace_bin`] keeps that
//! exported path when there is one. Otherwise (a plain `cargo test`) it builds
//! the binary with `cargo build -p <package> --bin <name>` into the profile
//! directory the test executable runs from, the way
//! `ah-command-trace-e2e-tests`' `workspace_binary_path` does. Cargo's own
//! freshness check makes that a no-op when the binary is current and a
//! rebuild when it is stale, so the test never runs an outdated binary.

#![allow(dead_code)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;

/// The path of the `bin` binary of workspace package `package`, built if the
/// environment does not name it.
pub fn workspace_bin(bin: &str, package: &str) -> PathBuf {
    // Cargo's own spelling first (`scripts/rust-test-binary-env.sh` exports
    // that one too), then the nextest setup script's, whose environment file
    // takes no `-` in a key.
    for key in [
        format!("CARGO_BIN_EXE_{bin}"),
        format!("CARGO_BIN_EXE_{}", bin.replace('-', "_")),
    ] {
        if let Some(path) = std::env::var_os(key) {
            return PathBuf::from(path);
        }
    }

    static BUILT: Mutex<Option<HashMap<String, PathBuf>>> = Mutex::new(None);
    let mut built = BUILT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(path) = built.get_or_insert_with(HashMap::new).get(bin) {
        return path.clone();
    }

    // `<target>/<profile>/deps/<test>`: build into the same target directory
    // and profile, so the binary matches the code under test.
    let exe = std::env::current_exe().expect("current test executable");
    let profile_dir = exe
        .parent()
        .and_then(|deps| deps.parent())
        .expect("test executable lives in <target>/<profile>/deps");
    let target_dir = profile_dir.parent().expect("profile directory has a parent");
    let profile = match profile_dir.file_name().and_then(|n| n.to_str()) {
        Some("debug") | None => "dev".to_string(),
        Some(other) => other.to_string(),
    };

    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .args([
            "build",
            "--quiet",
            "-p",
            package,
            "--bin",
            bin,
            "--profile",
            &profile,
        ])
        .arg("--target-dir")
        .arg(target_dir)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .status()
        .unwrap_or_else(|e| panic!("run cargo build for {bin} (package {package}): {e}"));
    assert!(
        status.success(),
        "cargo build -p {package} --bin {bin} failed: {status}"
    );

    let path = profile_dir.join(format!("{bin}{}", std::env::consts::EXE_SUFFIX));
    assert!(
        path.is_file(),
        "cargo build -p {package} --bin {bin} succeeded but {} does not exist",
        path.display()
    );
    built.get_or_insert_with(HashMap::new).insert(bin.to_string(), path.clone());
    path
}
