// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The production binary must drive Slint's real Linux appearance watcher.
//!
//! The independent fixture supplies real Xvfb and D-Bus, observes a viewable
//! native window and the watcher's actual portal request, and cleans up its
//! owned processes. It never selects Slint's testing backend or opens audio.
//! Preview task content is a fixture; no task is submitted and no UI/transport
//! behavior is mocked. Complete per-process logs are retained by the fixture.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::Command;

#[test]
fn test_linux_preview_drives_real_dbus_watcher_without_runtime_panic() {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/background_linux_dbus_runtime.py");
    let output = Command::new("python3")
        .arg(fixture)
        .arg(env!("CARGO_BIN_EXE_ah-background"))
        .reliable_output()
        .expect("run the real private-desktop fixture through the dev shell");
    assert!(
        output.status.success(),
        "real Linux bootstrap failed\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
