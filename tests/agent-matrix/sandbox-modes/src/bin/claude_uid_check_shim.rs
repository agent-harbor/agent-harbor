// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stub claude binary that faithfully mimics upstream Claude Code's
//! `--dangerously-skip-permissions` root-uid guard.
//!
//! The real check (from `cli.js` 2.x):
//! ```js
//! if ((q === "bypassPermissions" || K) &&
//!     process.platform !== "win32" &&
//!     typeof process.getuid === "function" &&
//!     process.getuid() === 0 &&
//!     process.env.IS_SANDBOX !== "1" &&
//!     process.env.CLAUDE_CODE_BUBBLEWRAP !== "1") {
//!   console.error("--dangerously-skip-permissions cannot be used with root/sudo privileges ...");
//!   process.exit(1);
//! }
//! ```
//!
//! This shim reproduces that exact contract so we can verify Agent Harbor's
//! sandbox wrapping sets one of the recognised opt-out env vars whenever it
//! launches claude with `--dangerously-skip-permissions`. Without that env
//! var, our user-namespace sandbox presents the process as UID 0 inside the
//! namespace and the real claude binary exits 1 within ~2 seconds — blocking
//! every `ah review` campaign that relied on the default sandbox profile.

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();

    let has_skip_perms = args.iter().any(|a| a == "--dangerously-skip-permissions");
    let has_print = args.iter().any(|a| a == "--print");

    // The real claude binary only honors --print + a positional prompt for
    // non-interactive runs; ah always pairs that with --dangerously-skip-permissions
    // for the launcher commands. Match that contract.
    if !has_skip_perms {
        eprintln!(
            "claude-uid-check-shim: missing --dangerously-skip-permissions in {:?}",
            args
        );
        return ExitCode::from(2);
    }
    if !has_print {
        eprintln!("claude-uid-check-shim: missing --print in {:?}", args);
        return ExitCode::from(2);
    }

    // The real claude binary explicitly bails out of the root-uid check on
    // Windows (`process.platform !== "win32"` in cli.js), so the shim does
    // the same — `nix::unistd::geteuid()` does not compile on Windows.
    #[cfg(unix)]
    let euid = nix::unistd::geteuid().as_raw();
    #[cfg(not(unix))]
    let euid: u32 = 0;

    let is_sandbox = std::env::var("IS_SANDBOX").ok().as_deref() == Some("1");
    let bubblewrap = std::env::var("CLAUDE_CODE_BUBBLEWRAP").ok().as_deref() == Some("1");

    #[cfg(unix)]
    {
        if euid == 0 && !is_sandbox && !bubblewrap {
            eprintln!(
                "--dangerously-skip-permissions cannot be used with root/sudo privileges for security reasons"
            );
            return ExitCode::from(1);
        }
    }

    println!(
        "claude-uid-check-shim: OK (euid={}, is_sandbox={}, bubblewrap={})",
        euid, is_sandbox, bubblewrap
    );
    ExitCode::SUCCESS
}
