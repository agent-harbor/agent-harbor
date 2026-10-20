// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-command-relay --exec <program> -- <argv...>`: the per-command relay the
//! command-trace shim interposes between an agent and a command it runs when
//! the session can take hung commands over (see the library documentation).

#[cfg(unix)]
fn main() {
    ah_command_relay::relay::main()
}

#[cfg(not(unix))]
fn main() {
    // Written straight to standard error: this stub runs before any logging
    // exists, and `eprintln!` is disallowed (`specs/Logging-Guidelines.md`).
    use std::io::Write as _;
    let _ = std::io::stderr().write_all(b"ah-command-relay: the takeover transport is Unix-only\n");
    std::process::exit(126);
}
