// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CRED-AREQ10 (`specs/Credential-Automation.md`): a process identifiable as
//! a test/automation harness must be refused before it resolves the
//! OS-default, on-device credential-storage path, unless a narrow override
//! says it means to.
//!
//! The crate's own unit tests (`ah_credentials::config::tests`) prove the
//! guard's logic in-process. This file proves the same refusal holds across
//! a **real OS process boundary**: it spawns
//! [`cred_areq10_test_harness_probe`][probe], a tiny sibling binary of this
//! crate whose only job is to call
//! `CredentialsConfig::default().storage_dir()` and report the outcome, with
//! a controlled environment — the shape of the real incident (an automated
//! harness invoking `ah` as a subprocess without redirecting `HOME`/`AH_HOME`
//! away from the real default).
//!
//! [probe]: ../src/bin/cred_areq10_test_harness_probe.rs
//!
//! Every test here points `HOME` at its own [`tempfile::TempDir`] — never at
//! this machine's actual home — so even the "not refused" cases never touch
//! a real `~/.config/agent-harbor`; nothing here can touch the developer's
//! real home because the guard it is proving never performs any filesystem
//! I/O of its own (`storage_dir()` only computes a path).

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::Command;

use ah_credentials::config::{
    REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV, REAL_CREDENTIAL_STORE_TEST_OVERRIDE_SENTINEL,
};

/// The probe binary built alongside this crate (`Cargo` populates this at
/// compile time for any bin target of the same package).
const PROBE: &str = env!("CARGO_BIN_EXE_cred_areq10_test_harness_probe");

/// A probe run's outcome: whether it was refused, and its combined output
/// (for assertions on the refusal message).
struct ProbeRun {
    refused: bool,
    output: String,
}

/// Run the probe with a from-scratch environment: only the variables named
/// in `vars` are set, everything else the test's own process happens to have
/// (`AH_HOME`, a leaked `AH_TEST_HARNESS`/`AH_DEV_MODE`, this machine's own
/// `NEXTEST` from cargo-nextest, etc.) is cleared first. This is what makes
/// each scenario below an exact, reproducible claim about which markers
/// trip the guard, rather than an accident of whatever happens to be
/// ambient in the test process's own environment.
fn run_probe(home: &Path, vars: &[(&str, &str)]) -> ProbeRun {
    let mut command = Command::new(PROBE);
    command.env_clear();
    // A bare `HOME` is enough for `dirs::config_dir()` to resolve on Linux
    // and macOS; Windows additionally needs `USERPROFILE`/`APPDATA`, carried
    // over here so the probe does not fail to resolve *any* directory at
    // all on that platform (a different failure from the one under test).
    command.env("HOME", home);
    #[cfg(windows)]
    {
        command.env("USERPROFILE", home);
        command.env("APPDATA", home.join("AppData").join("Roaming"));
    }
    for (key, value) in vars {
        command.env(key, value);
    }
    let output = command.reliable_output().expect("spawn the CRED-AREQ10 test-harness probe");
    let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
    combined.push_str(&String::from_utf8_lossy(&output.stderr));
    ProbeRun {
        refused: !output.status.success(),
        output: combined,
    }
}

/// Scenario (a): `NEXTEST=1` (the marker cargo-nextest sets on every test
/// process, inherited by any `ah` subprocess a test harness drives) with
/// nothing redirecting the credential-storage path must be refused, naming
/// the requirement and the override that lifts it.
#[test]
fn real_subprocess_under_nextest_marker_is_refused() {
    let home = tempfile::TempDir::new().expect("create temp HOME");
    let run = run_probe(home.path(), &[("NEXTEST", "1")]);
    assert!(
        run.refused,
        "expected a refusal; probe said: {}",
        run.output
    );
    assert!(
        run.output.contains("CRED-AREQ10"),
        "refusal must name the requirement; got: {}",
        run.output
    );
    assert!(
        run.output.contains(REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV),
        "refusal must name the override; got: {}",
        run.output
    );
    assert!(
        !home.path().join(".config").join("agent-harbor").exists(),
        "a refused resolution must not have created anything on disk"
    );
}

/// The same proof for the explicit `AH_TEST_HARNESS` marker
/// `scripts/run-test-suite.sh` (and non-Rust harnesses) export.
#[test]
fn real_subprocess_under_ah_test_harness_marker_is_refused() {
    let home = tempfile::TempDir::new().expect("create temp HOME");
    let run = run_probe(home.path(), &[("AH_TEST_HARNESS", "1")]);
    assert!(
        run.refused,
        "expected a refusal; probe said: {}",
        run.output
    );
}

/// Scenario (b): an ordinary interactive dev-shell environment
/// (`AH_DEV_MODE=1`, no test-harness marker) must NOT be refused — dev mode
/// and "running under an automated harness" are different facts.
#[test]
fn real_subprocess_in_an_interactive_dev_shell_is_not_refused() {
    let home = tempfile::TempDir::new().expect("create temp HOME");
    let run = run_probe(home.path(), &[("AH_DEV_MODE", "1")]);
    assert!(
        !run.refused,
        "a dev-shell invocation must not be refused; probe said: {}",
        run.output
    );
    assert!(
        run.output.starts_with("OK:"),
        "expected a resolved path; got: {}",
        run.output
    );
}

/// Scenario (c): the narrow override only lifts the guard when set to its
/// exact sentinel. A merely truthy value a harness's ambient environment
/// might set by accident must not satisfy it.
#[test]
fn real_subprocess_override_requires_its_exact_sentinel() {
    let home = tempfile::TempDir::new().expect("create temp HOME");

    let truthy = run_probe(
        home.path(),
        &[
            ("NEXTEST", "1"),
            (REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV, "1"),
        ],
    );
    assert!(
        truthy.refused,
        "a merely truthy override value must not lift the guard; probe said: {}",
        truthy.output
    );

    let exact = run_probe(
        home.path(),
        &[
            ("NEXTEST", "1"),
            (
                REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV,
                REAL_CREDENTIAL_STORE_TEST_OVERRIDE_SENTINEL,
            ),
        ],
    );
    assert!(
        !exact.refused,
        "the exact sentinel must lift the guard; probe said: {}",
        exact.output
    );
}
