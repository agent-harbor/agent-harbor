// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The vault passphrase an unattended process reads from its own environment
//! (`specs/Self-Hosted-Fleet.md` §3.2.1, "Vault"; `ah_vault::environment`):
//! `AH_VAULT_PASSPHRASE` wins when it is non-empty, otherwise
//! `AH_VAULT_PASSPHRASE_FILE` names a file holding it, and with neither the
//! process has no passphrase and `require_passphrase_from_environment` says
//! why.
//!
//! The module's own tests drive the rules through given values; these drive
//! the three public readers through the real process environment. A test can
//! only change that environment process-wide, so this binary holds exactly one
//! test: nothing else in the process reads the variables while they change.
//! Every value here is a fake test value.

use std::path::PathBuf;

use ah_vault::{
    EnvironmentPassphraseSource, VAULT_PASSPHRASE_ENV, VAULT_PASSPHRASE_FILE_ENV,
    passphrase_from_environment, passphrase_from_environment_with_source,
    require_passphrase_from_environment,
};

fn log_file(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-environment-passphrase-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

/// What the three readers answer for the current process environment.
struct Answers {
    plain: Option<String>,
    sourced: Option<(String, EnvironmentPassphraseSource)>,
    required: Result<String, String>,
}

fn readers() -> Answers {
    Answers {
        plain: passphrase_from_environment(),
        sourced: passphrase_from_environment_with_source(),
        required: require_passphrase_from_environment(),
    }
}

#[test]
fn the_process_environment_supplies_the_vault_passphrase() {
    let log = log_file("the_process_environment_supplies_the_vault_passphrase");
    let mut record = String::new();
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("vault-passphrase");
    std::fs::write(&file, "fake passphrase from the file\n").expect("write the file");
    let missing = dir.path().join("no-such-file");

    // Neither variable: nothing is supplied, and the reason names both.
    std::env::remove_var(VAULT_PASSPHRASE_ENV);
    std::env::remove_var(VAULT_PASSPHRASE_FILE_ENV);
    let Answers {
        plain,
        sourced,
        required,
    } = readers();
    record.push_str(&format!("unset: {plain:?} {sourced:?} {required:?}\n"));
    assert_eq!(plain, None);
    assert_eq!(sourced, None);
    let reason = required.expect_err("no passphrase without either variable");
    assert!(
        reason.contains(VAULT_PASSPHRASE_ENV) && reason.contains(VAULT_PASSPHRASE_FILE_ENV),
        "the reason names both variables: {reason}"
    );

    // The file alone supplies it, its line terminator trimmed.
    std::env::set_var(VAULT_PASSPHRASE_FILE_ENV, &file);
    let Answers {
        plain,
        sourced,
        required,
    } = readers();
    record.push_str(&format!("file: {plain:?} {sourced:?} {required:?}\n"));
    assert_eq!(plain.as_deref(), Some("fake passphrase from the file"));
    assert_eq!(
        sourced,
        Some((
            "fake passphrase from the file".to_string(),
            EnvironmentPassphraseSource::File
        ))
    );
    assert_eq!(required.as_deref(), Ok("fake passphrase from the file"));

    // A non-empty variable wins over the file.
    std::env::set_var(VAULT_PASSPHRASE_ENV, "fake passphrase from the variable");
    let Answers {
        plain,
        sourced,
        required,
    } = readers();
    record.push_str(&format!("both: {plain:?} {sourced:?} {required:?}\n"));
    assert_eq!(plain.as_deref(), Some("fake passphrase from the variable"));
    assert_eq!(
        sourced,
        Some((
            "fake passphrase from the variable".to_string(),
            EnvironmentPassphraseSource::Variable
        ))
    );
    assert_eq!(required.as_deref(), Ok("fake passphrase from the variable"));

    // An empty variable falls through to the file.
    std::env::set_var(VAULT_PASSPHRASE_ENV, "");
    let Answers {
        plain,
        sourced,
        required,
    } = readers();
    record.push_str(&format!(
        "empty variable: {plain:?} {sourced:?} {required:?}\n"
    ));
    assert_eq!(plain.as_deref(), Some("fake passphrase from the file"));
    assert_eq!(
        sourced.map(|(_, source)| source),
        Some(EnvironmentPassphraseSource::File)
    );
    assert_eq!(required.as_deref(), Ok("fake passphrase from the file"));

    // A file that cannot be read supplies nothing, and the reason names it.
    std::env::remove_var(VAULT_PASSPHRASE_ENV);
    std::env::set_var(VAULT_PASSPHRASE_FILE_ENV, &missing);
    let Answers {
        plain,
        sourced,
        required,
    } = readers();
    record.push_str(&format!(
        "missing file: {plain:?} {sourced:?} {required:?}\n"
    ));
    assert_eq!(plain, None);
    assert_eq!(sourced, None);
    let reason = required.expect_err("an unreadable file supplies no passphrase");
    assert!(
        reason.contains(&missing.display().to_string()),
        "the reason names the file: {reason}"
    );

    std::env::remove_var(VAULT_PASSPHRASE_FILE_ENV);
    std::fs::write(&log, record).expect("log");
}
