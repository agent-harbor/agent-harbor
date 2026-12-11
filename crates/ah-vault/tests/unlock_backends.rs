// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which non-passphrase unlock backends a process may use
//! (`ah_vault::unlock`, `specs/Credentials-Management.md` §"Under a test
//! run", `specs/Platform-Login-and-Credential-Sync.md` § Unlock Paths):
//!
//! - under a test run (`NEXTEST` or `AH_TEST_HARNESS` set and not `0`, or a
//!   non-empty `AH_TEST_SUITE_RUN_ID`) the OS keyring is refused, unless the
//!   test opts in (`AH_TEST_OS_KEYRING` = `1`/`true`/`yes`/`on`) or the harness
//!   gave it a private store (`AH_TEST_ISOLATED_OS_STORE=1`);
//! - a build without the `tpm` feature never reports a TPM.
//!
//! The refusal is driven through `os_keyring_refusal_with` and a fake
//! environment, so the process environment is never changed.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

use ah_vault::os_keyring_refusal_with;

fn log_file(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-unlock-backends-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

/// The refusal for the fake environment `vars`.
fn refusal(vars: &[(&str, &str)]) -> Option<String> {
    let env: BTreeMap<String, OsString> = vars
        .iter()
        .map(|(name, value)| ((*name).to_string(), OsString::from(value)))
        .collect();
    os_keyring_refusal_with(|name| env.get(name).cloned())
}

#[test]
fn a_test_run_is_refused_the_os_keyring() {
    let log = log_file("a_test_run_is_refused_the_os_keyring");
    let mut record = String::new();

    // Outside a test run nothing is refused.
    assert_eq!(refusal(&[]), None);
    for vars in [
        &[("NEXTEST", "0")][..],
        &[("NEXTEST", "")][..],
        &[("AH_TEST_HARNESS", "0")][..],
        &[("AH_TEST_HARNESS", "")][..],
        &[("AH_TEST_SUITE_RUN_ID", "")][..],
    ] {
        assert_eq!(refusal(vars), None, "{vars:?} is not a test run");
    }

    // Each marker of a test run refuses it, with a reason naming the opt-in.
    for vars in [
        &[("NEXTEST", "1")][..],
        &[("AH_TEST_HARNESS", "1")][..],
        &[("AH_TEST_HARNESS", "yes")][..],
        &[("AH_TEST_SUITE_RUN_ID", "run-42")][..],
    ] {
        let reason = refusal(vars).unwrap_or_else(|| panic!("{vars:?} is a test run"));
        assert!(
            reason.contains("AH_TEST_OS_KEYRING=1"),
            "{vars:?}: {reason}"
        );
        record.push_str(&format!("{vars:?}: refused\n"));
    }
    std::fs::write(&log, record).expect("log");
}

#[test]
fn a_test_may_opt_in_or_be_given_a_private_store() {
    let log = log_file("a_test_may_opt_in_or_be_given_a_private_store");
    for opt_in in ["1", "true", "yes", "on", " TRUE ", "On"] {
        assert_eq!(
            refusal(&[("NEXTEST", "1"), ("AH_TEST_OS_KEYRING", opt_in)]),
            None,
            "AH_TEST_OS_KEYRING={opt_in:?} opts in"
        );
    }
    for not_opt_in in ["0", "no", "off", "", "2"] {
        assert!(
            refusal(&[("NEXTEST", "1"), ("AH_TEST_OS_KEYRING", not_opt_in)]).is_some(),
            "AH_TEST_OS_KEYRING={not_opt_in:?} does not opt in"
        );
    }
    assert_eq!(
        refusal(&[("AH_TEST_HARNESS", "1"), ("AH_TEST_ISOLATED_OS_STORE", "1")]),
        None,
        "a private store is allowed"
    );
    for not_isolated in ["0", "true", "", "yes"] {
        assert!(
            refusal(&[
                ("AH_TEST_HARNESS", "1"),
                ("AH_TEST_ISOLATED_OS_STORE", not_isolated)
            ])
            .is_some(),
            "AH_TEST_ISOLATED_OS_STORE={not_isolated:?} is not a private store"
        );
    }
    std::fs::write(&log, "opt-ins honoured\n").expect("log");
}

/// Without the `tpm` feature the TPM backend is not compiled in, so no TPM is
/// ever reported available and `auto` never resolves to it.
#[cfg(not(feature = "tpm"))]
#[test]
fn a_build_without_the_tpm_feature_reports_no_tpm() {
    use ah_vault::{CapabilityProbe as _, RealCapabilityProbe, UnlockMethod, tpm_available};

    let log = log_file("a_build_without_the_tpm_feature_reports_no_tpm");
    assert!(!tpm_available());
    let caps = RealCapabilityProbe.probe();
    assert!(!caps.tpm);
    assert!(caps.password, "the passphrase path is always available");
    assert_ne!(UnlockMethod::Auto.resolve_auto(&caps), UnlockMethod::Tpm);
    std::fs::write(&log, format!("{caps:?}\n")).expect("log");
}

/// A PCR selection is described the way `tpm2-tools` spells it (the bank,
/// then the ascending, de-duplicated indices), so the operator can re-read
/// the same PCRs by hand from a refusal message. Building and describing a
/// binding needs no TPM.
#[test]
fn a_pcr_selection_is_described_as_tpm2_tools_spells_it() {
    use ah_vault::{PcrBank, PcrBinding};

    let log = log_file("a_pcr_selection_is_described_as_tpm2_tools_spells_it");
    let cases = [
        (PcrBank::Sha256, &[7u8, 0, 4, 2, 4][..], "sha256:0,2,4,7"),
        (PcrBank::Sha384, &[23u8][..], "sha384:23"),
        (PcrBank::Sha512, &[1u8, 0][..], "sha512:0,1"),
    ];
    let mut record = String::new();
    for (bank, pcrs, spelled) in cases {
        let binding = PcrBinding::new(bank, pcrs).expect("a valid selection");
        assert_eq!(binding.describe(), spelled);
        record.push_str(&format!("{spelled}\n"));
    }
    std::fs::write(&log, record).expect("log");
}
