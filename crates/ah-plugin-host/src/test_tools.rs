// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture tools for this crate's unit tests, resolved from the test
//! process's `PATH`.
//!
//! `/bin/sh` is the only program POSIX pins to a fixed path. Everything else
//! — `true`, `sleep`, the rest of coreutils — need not live under `/bin` or
//! `/usr/bin` at all: a NixOS host ships `/bin/sh` and nothing more, and
//! macOS has `/bin/sleep` but no `/bin/true`. A test that needs a real
//! executable other than the shell therefore looks it up on `PATH`, the same
//! way the fixture shells already resolve theirs (`reaper::tests::exec_of`).
//!
//! Absence is an error, never a skip: these tools come from the dev shell, so
//! a missing one is a broken environment rather than an unsupported host.

use std::path::PathBuf;

/// The path of the executable `name` on this process's `PATH`.
pub(crate) fn tool(name: &str) -> Result<PathBuf, String> {
    let path = std::env::var_os("PATH").ok_or("PATH is unset")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(name))
        .find(|candidate| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(candidate)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
        .ok_or_else(|| format!("no executable {name} on PATH"))
}
