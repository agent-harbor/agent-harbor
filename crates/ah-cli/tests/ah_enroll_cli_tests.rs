// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream); nothing here
// runs on Windows in practice, so gate the whole test target on unix
// to keep the Windows workspace build green.
#![cfg(unix)]

//! M9 verification tests for the `ah enroll` CLI surface.
//!
//! Tests:
//! - `ah_enroll_install_writes_toml_entry`
//! - `ah_enroll_uninstall_wipes_identity_materials`

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use tempfile::tempdir;

fn ah_bin() -> PathBuf {
    PathBuf::from(assert_cmd::cargo::cargo_bin!("ah"))
}

fn state_subdir(root: &std::path::Path) -> PathBuf {
    root.join("agent-harbor").join("enrollment-daemon")
}

#[test]
fn ah_enroll_install_writes_toml_entry() {
    let xdg_state = tempdir().expect("tempdir");
    let xdg_runtime = tempdir().expect("tempdir");

    // Initial install.
    let output = Command::new(ah_bin())
        .args([
            "enroll",
            "install",
            "--remote-server",
            "https://x.example",
            "--name",
            "x",
        ])
        .env("XDG_STATE_HOME", xdg_state.path())
        .env("XDG_RUNTIME_DIR", xdg_runtime.path())
        .output()
        .expect("ah enroll install must run");
    assert!(
        output.status.success(),
        "install failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let toml_path = state_subdir(xdg_state.path()).join("enrollments.toml");
    assert!(
        toml_path.exists(),
        "enrollments.toml not created at {}",
        toml_path.display()
    );

    let body = fs::read_to_string(&toml_path).expect("read toml");
    assert!(body.contains("name = \"x\""), "expected name entry: {body}");
    assert!(
        body.contains("remote-server = \"https://x.example\""),
        "expected remote-server entry: {body}"
    );

    // Mode 0640 + owned by calling user (Unix).
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::metadata(&toml_path).expect("stat");
        let mode = meta.permissions().mode() & 0o777;
        assert_eq!(mode, 0o640, "expected mode 0640, got 0o{:o}", mode);
        // SAFETY: getuid is always safe.
        let my_uid = unsafe { libc::getuid() };
        assert_eq!(meta.uid(), my_uid, "expected owner to be calling uid");
    }

    // Idempotent update: same --name, different URL ⇒ entry replaced
    // (still exactly one entry).
    let output = Command::new(ah_bin())
        .args([
            "enroll",
            "install",
            "--remote-server",
            "https://y.example",
            "--name",
            "x",
        ])
        .env("XDG_STATE_HOME", xdg_state.path())
        .env("XDG_RUNTIME_DIR", xdg_runtime.path())
        .output()
        .expect("ah enroll install (update) must run");
    assert!(output.status.success(), "second install failed");

    let body = fs::read_to_string(&toml_path).expect("read toml");
    let entry_count = body.matches("name = \"x\"").count();
    assert_eq!(entry_count, 1, "duplicate entry detected on update: {body}");
    assert!(
        body.contains("remote-server = \"https://y.example\""),
        "URL was not updated: {body}"
    );
    assert!(
        !body.contains("https://x.example"),
        "old URL leaked into toml: {body}"
    );
}

#[test]
fn ah_enroll_uninstall_wipes_identity_materials() {
    let xdg_state = tempdir().expect("tempdir");
    let xdg_runtime = tempdir().expect("tempdir");

    // Install two enrollments so we can verify only the targeted one
    // is wiped.
    for (name, url) in [("x", "https://x.example"), ("y", "https://y.example")] {
        let output = Command::new(ah_bin())
            .args(["enroll", "install", "--remote-server", url, "--name", name])
            .env("XDG_STATE_HOME", xdg_state.path())
            .env("XDG_RUNTIME_DIR", xdg_runtime.path())
            .output()
            .expect("ah enroll install must run");
        assert!(
            output.status.success(),
            "install '{}' failed: {}",
            name,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let state = state_subdir(xdg_state.path());
    let x_dir = state.join("x");
    let y_dir = state.join("y");
    fs::create_dir_all(&x_dir).expect("mkdir x");
    fs::create_dir_all(&y_dir).expect("mkdir y");
    let x_sentinel = x_dir.join("identity.crt");
    let y_sentinel = y_dir.join("identity.crt");
    fs::write(&x_sentinel, b"-----X-----").expect("write x sentinel");
    fs::write(&y_sentinel, b"-----Y-----").expect("write y sentinel");

    // Uninstall x.
    let output = Command::new(ah_bin())
        .args(["enroll", "uninstall", "x"])
        .env("XDG_STATE_HOME", xdg_state.path())
        .env("XDG_RUNTIME_DIR", xdg_runtime.path())
        .output()
        .expect("ah enroll uninstall must run");
    assert!(
        output.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // (1) TOML entry gone.
    let toml_path = state.join("enrollments.toml");
    let body = fs::read_to_string(&toml_path).expect("read toml");
    assert!(
        !body.contains("name = \"x\""),
        "x entry not removed from toml: {body}"
    );
    assert!(
        body.contains("name = \"y\""),
        "y entry was wiped too: {body}"
    );

    // (2) per-enrollment subdir for x fully removed.
    assert!(
        !x_dir.exists(),
        "per-enrollment dir for x still present at {}",
        x_dir.display()
    );

    // (3) other enrollments' subdirs untouched.
    assert!(
        y_sentinel.exists(),
        "y sentinel was wiped at {}",
        y_sentinel.display()
    );
}
