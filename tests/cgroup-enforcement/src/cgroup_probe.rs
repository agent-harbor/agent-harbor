// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Platform dispatch for the in-sandbox evidence probe.
//!
//! The probe reads `/proc/self/cgroup`, creates mode-0600 evidence files and
//! classifies a helper's exit by POSIX signal number — all Unix-only. The
//! implementation therefore lives in `cgroup_probe_unix.rs` behind
//! `#[cfg(unix)]` (the `#[cfg]` + `#[path]` module idiom already used at
//! `crates/ah-recorder/src/lib.rs:22`), while `main` stays unconditional so
//! the `[[bin]]` target links on every host the repo-wide Clippy hook runs on
//! (`.pre-commit-config.yaml:177` lints `--workspace`).
//!
//! The non-Unix arm fails loudly. It must never exit 0: an E2E whose evidence
//! probe "succeeds" without writing any evidence would assert nothing.

use std::process::ExitCode;

// `eprintln!` is disallowed repo-wide (`specs/Public/Logging-Guidelines.md`);
// the direct-to-stderr form is what the Unix body already uses.
#[cfg(not(unix))]
use std::io::Write as _;

#[cfg(unix)]
#[path = "cgroup_probe_unix.rs"]
mod implementation;

fn main() -> ExitCode {
    #[cfg(unix)]
    {
        implementation::run()
    }
    #[cfg(not(unix))]
    {
        let _ = writeln!(
            std::io::stderr().lock(),
            "cgroup_probe (cgroup-enforcement-tests) is Unix-only: it depends on \
             /proc/self/cgroup, mode-0600 file creation and POSIX signal exit \
             statuses, none of which exist on this target"
        );
        ExitCode::FAILURE
    }
}
