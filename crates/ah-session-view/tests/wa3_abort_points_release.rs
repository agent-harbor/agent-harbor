// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA3 `test_preparation_abort_points_absent_from_release_builds`.
//!
//! The preparer's abort points live in `src/abort_points.rs`, a module that
//! depends on `std` only so that this test can compile *that exact file* with
//! the real `rustc` in both configurations the preparer is built in: a
//! release build (`-C debug-assertions=off -C opt-level=3`) and a test build
//! (`-C debug-assertions=on`). Each build is a small program that passes
//! every stage's abort point and then prints `SURVIVED`.
//!
//! - Release: the binary contains neither the hook nor the name of its
//!   control variable, and with the control set to every stage it survives.
//! - Test build (negative control): the binary contains the control's name,
//!   and it dies with SIGABRT at the requested stage.
//!
//! No mocks: a real compiler and real processes.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use ah_process_output::ReliableOutput as _;
use std::path::{Path, PathBuf};
use std::process::Command;

const CONTROL: &str = "AH_SESSION_VIEW_TEST_ABORT_AT";

/// Compile the abort-point module into a program in `dir` with `flags`.
fn compile(dir: &Path, name: &str, flags: &[&str]) -> PathBuf {
    let module = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/abort_points.rs");
    let main = dir.join(format!("{name}.rs"));
    std::fs::write(
        &main,
        format!(
            "#[path = {module:?}]\nmod abort_points;\n\
             fn main() {{\n\
                 for stage in abort_points::STAGES {{ abort_points::abort_point(stage); }}\n\
                 println!(\"SURVIVED\");\n\
             }}\n"
        ),
    )
    .unwrap();
    let binary = dir.join(name);
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let output = Command::new(rustc)
        .args(["--edition", "2024", "--crate-type", "bin"])
        .args(flags)
        .arg("-o")
        .arg(&binary)
        .arg(&main)
        .reliable_output()
        .expect("run rustc");
    assert!(
        output.status.success(),
        "rustc {flags:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    binary
}

fn contains(binary: &Path, needle: &str) -> bool {
    let bytes = std::fs::read(binary).unwrap();
    bytes.windows(needle.len()).any(|window| window == needle.as_bytes())
}

#[test]
fn test_preparation_abort_points_absent_from_release_builds() {
    let dir = tempfile::TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let stages = ["cloned", "parked", "verified"];

    let release = compile(
        dir.path(),
        "release",
        &["-C", "opt-level=3", "-C", "debug-assertions=off"],
    );
    assert!(
        !contains(&release, CONTROL),
        "a release build must not name the abort-point control"
    );
    for stage in stages {
        let output = Command::new(&release).env(CONTROL, stage).reliable_output().unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("SURVIVED"),
            "release build stopped at {stage}: {:?}",
            output.status
        );
    }

    // Negative control: a test build has the hook and stops where asked.
    let debug = compile(dir.path(), "debug", &["-C", "debug-assertions=on"]);
    assert!(
        contains(&debug, CONTROL),
        "a test build carries the abort-point control"
    );
    for stage in stages {
        let output = Command::new(&debug).env(CONTROL, stage).reliable_output().unwrap();
        use std::os::unix::process::ExitStatusExt as _;
        assert_eq!(
            output.status.signal(),
            Some(6),
            "test build at {stage}: {:?}",
            output.status
        );
        assert!(!String::from_utf8_lossy(&output.stdout).contains("SURVIVED"));
    }
    let output = Command::new(&debug).reliable_output().unwrap();
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("SURVIVED"),
        "no control: no abort"
    );
}
