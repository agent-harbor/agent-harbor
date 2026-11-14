// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A minimal, dependency-free probe process for CRED-AREQ10's guard tests
//! (`crates/ah-credentials/tests/credential_store_test_harness_guard.rs`,
//! `specs/Credential-Automation.md`).
//!
//! This binary exists only so those tests can spawn a **real OS subprocess**
//! that calls `ah_credentials::CredentialsConfig::default().storage_dir()`
//! with nothing at all configured — the exact call shape three real `ah-cli`
//! production call sites use verbatim
//! (`ah-cli/src/daemon/runtime.rs`'s background vault-sync startup,
//! `ah-cli/src/session_cost.rs`'s `account_quotas`, and
//! `ah-cli/src/extras/options.rs`'s `open_vault`) — and observe the guard's
//! refusal across a genuine process boundary, the way the real incident's
//! non-interactive automated harness invoked `ah` as a subprocess. A unit
//! test calling `storage_dir()` in-process proves the guard's logic; this
//! proves the environment markers it reads (`NEXTEST`, `AH_TEST_HARNESS`,
//! the override sentinel) actually cross a `Command::spawn` boundary, which
//! is the part a purely in-process test cannot exercise.
//!
//! Never invoke this outside a test: it is not part of the `ah` product
//! surface and ships no stability guarantee.
//!
//! Prints `OK:<path>` and exits 0 on a resolved path, or `ERR:<message>` and
//! exits 1 on a refusal/error — a shape the test parses without needing any
//! further `ah-credentials` API surface in the child process.
#![allow(clippy::disallowed_methods)] // a test probe is allowed to print to stdout

fn main() {
    match ah_credentials::CredentialsConfig::default().storage_dir() {
        Ok(path) => {
            println!("OK:{}", path.display());
        }
        Err(error) => {
            println!("ERR:{error}");
            std::process::exit(1);
        }
    }
}
