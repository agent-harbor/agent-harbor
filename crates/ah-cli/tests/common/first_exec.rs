// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Paying a freshly built binary's first-exec cost before a startup bound.
//!
//! On macOS the first `exec` of a binary file the system has not seen yet is
//! held before `main` while the system evaluates the image (code-signature and
//! first-launch assessment). For a debug `ah` (~600 MB) that took 9.6 s on m3
//! at load average 36, measured on a fresh copy; the next exec of the same
//! file took 0.05 s. A test that starts such a binary right after the build
//! and gives its readiness a 10 s bound then fails before the binary has run a
//! line of its own code (the access point's log is empty). Executing each
//! binary once beforehand, under a generous bound of its own, takes that cost
//! out of the bound that is about the program.

#![allow(dead_code)]

use std::path::Path;
use std::time::Duration;

/// How long one warm-up exec may take before it counts as a hang.
const FIRST_EXEC_BOUND: Duration = Duration::from_secs(120);

/// Execute each of `binaries` once (`--version`, output discarded; the exit
/// status is irrelevant, only the exec is), so a readiness bound that follows
/// measures the program rather than the system's first look at its file.
pub async fn warm_up_first_exec(binaries: &[&Path]) -> anyhow::Result<()> {
    for binary in binaries {
        let mut command = tokio::process::Command::new(binary);
        command
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        match tokio::time::timeout(FIRST_EXEC_BOUND, command.status()).await {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                anyhow::bail!("cannot execute {}: {error}", binary.display())
            }
            Err(_) => anyhow::bail!(
                "{} did not exit within {FIRST_EXEC_BOUND:?} of its first exec",
                binary.display()
            ),
        }
    }
    Ok(())
}
