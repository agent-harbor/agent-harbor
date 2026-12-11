// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether this process may reach the OS keyring, read from its own
//! environment (`ah_vault::os_keyring_refusal`, `specs/Credentials-Management.md`
//! §"Under a test run"): outside a test run it may; under one (`NEXTEST` or
//! `AH_TEST_HARNESS` set and not `0`, or a non-empty `AH_TEST_SUITE_RUN_ID`)
//! it is refused unless the test opts in with `AH_TEST_OS_KEYRING`, and
//! `install_native_keystore` fails with that refusal before it reaches any
//! store.
//!
//! The rule itself is driven through given values in `unlock_backends.rs`;
//! this drives the process-environment reader. A test can only change that
//! environment process-wide, so this binary holds exactly one test: nothing
//! else in the process reads the variables while they change.

use std::ffi::OsString;
use std::path::PathBuf;

use ah_vault::{VaultError, install_native_keystore, os_keyring_refusal};

/// Every variable the refusal reads.
const VARIABLES: [&str; 5] = [
    "NEXTEST",
    "AH_TEST_HARNESS",
    "AH_TEST_SUITE_RUN_ID",
    "AH_TEST_OS_KEYRING",
    "AH_TEST_ISOLATED_OS_STORE",
];

fn log_file(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-os-keyring-refusal-env-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

/// Make `vars` the only ones of [`VARIABLES`] set in the process environment.
fn set_only(vars: &[(&str, &str)]) {
    for name in VARIABLES {
        std::env::remove_var(name);
    }
    for (name, value) in vars {
        std::env::set_var(name, value);
    }
}

#[test]
fn the_process_environment_decides_the_os_keyring_refusal() {
    let log = log_file("the_process_environment_decides_the_os_keyring_refusal");
    let saved: Vec<(&str, Option<OsString>)> =
        VARIABLES.iter().map(|name| (*name, std::env::var_os(name))).collect();
    let mut record = String::new();

    set_only(&[]);
    assert_eq!(
        os_keyring_refusal(),
        None,
        "outside a test run nothing is refused"
    );

    for marker in [
        ("AH_TEST_HARNESS", "1"),
        ("NEXTEST", "1"),
        ("AH_TEST_SUITE_RUN_ID", "run-7"),
    ] {
        set_only(&[marker]);
        let reason = os_keyring_refusal()
            .unwrap_or_else(|| panic!("{marker:?} is a test run and must be refused"));
        assert!(
            reason.contains("AH_TEST_OS_KEYRING=1"),
            "{marker:?}: {reason}"
        );
        match install_native_keystore() {
            Err(VaultError::Keystore(refusal)) => assert_eq!(refusal, reason, "{marker:?}"),
            other => panic!("{marker:?}: the native store must be refused, got {other:?}"),
        }
        record.push_str(&format!("{marker:?}: refused\n"));
    }

    set_only(&[("AH_TEST_HARNESS", "1"), ("AH_TEST_OS_KEYRING", "1")]);
    assert_eq!(os_keyring_refusal(), None, "a test that opts in may use it");

    for (name, value) in saved {
        match value {
            Some(value) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        }
    }
    std::fs::write(&log, record).expect("log");
}
