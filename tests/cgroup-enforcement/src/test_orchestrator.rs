// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Platform dispatch for the strict cgroup enforcement E2E orchestrator.
//!
//! The orchestrator drives `systemd-run --user --scope`, inspects
//! `/sys/fs/cgroup`, owns a `setsid(2)` process boundary and reads POSIX signal
//! exit statuses — all Unix-only. The implementation therefore lives in
//! `test_orchestrator_unix.rs` behind `#[cfg(unix)]` (the `#[cfg]` + `#[path]`
//! module idiom already used at `crates/ah-recorder/src/lib.rs:22`), while
//! `main` stays unconditional so the `[[bin]]` target links on every host the
//! repo-wide Clippy hook runs on (`.pre-commit-config.yaml:177` lints
//! `--workspace`).
//!
//! The gate is `unix` rather than `target_os = "linux"` on purpose: macOS
//! compiles this code today, and the *runtime* Linux requirement is already
//! enforced by `run()`, which refuses with "cgroup enforcement E2E is
//! Linux-only". Narrowing the compile-time gate would silently drop ~1000
//! lines out of the macOS lint run.
//!
//! The non-Unix arm fails loudly. It must never exit 0: `enforcement_e2e.rs`
//! treats this process's exit status as the verdict for the whole E2E, so a
//! silently-successful stub would report enforcement that was never observed.

use std::process::ExitCode;

// `eprintln!` is disallowed repo-wide (`specs/Public/Logging-Guidelines.md`);
// the direct-to-stderr form is what the Unix body already uses.
#[cfg(not(unix))]
use std::io::Write as _;

#[cfg(unix)]
#[path = "test_orchestrator_unix.rs"]
mod implementation;

fn main() -> ExitCode {
    #[cfg(unix)]
    {
        implementation::run_all_cases()
    }
    #[cfg(not(unix))]
    {
        let _ = writeln!(
            std::io::stderr().lock(),
            "test_orchestrator (cgroup-enforcement-tests) is Unix-only: cgroup v2 \
             delegation, systemd transient scopes and setsid(2) process \
             boundaries do not exist on this target"
        );
        ExitCode::FAILURE
    }
}
