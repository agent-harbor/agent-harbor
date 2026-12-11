// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Emergency Kit recovery key in diagnostics (`ah_vault::recovery`,
//! `specs/Platform-Login-and-Credential-Sync.md`): the key is shown once, as
//! its Emergency Kit string, and never again. Debug output of the key, and of
//! a whole Emergency Kit, names the type so a log line stays readable, and
//! never carries the key's bytes.

use std::path::PathBuf;

use ah_vault::{RecoveryConfig, RecoveryKey};
use ah_vault_crypto::SymmetricKey;

fn log_file(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-recovery-key-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

#[test]
fn debug_output_names_the_recovery_key_and_never_its_bytes() {
    let log = log_file("debug_output_names_the_recovery_key_and_never_its_bytes");
    let key = RecoveryKey::generate();
    let secret = key.to_emergency_kit_string();

    let shown = format!("{key:?}");
    assert!(shown.starts_with("RecoveryKey"), "names the type: {shown}");
    assert!(!shown.contains(&secret), "never the key: {shown}");
    let pretty = format!("{key:#?}");
    assert!(
        pretty.starts_with("RecoveryKey"),
        "names the type: {pretty}"
    );
    assert!(!pretty.contains(&secret), "never the key: {pretty}");

    // An Emergency Kit's Debug output shows its public id and the redacted
    // key, so a kit logged by mistake still leaks nothing.
    let (_config, kit) = RecoveryConfig::create(&SymmetricKey::generate(), 0).expect("kit");
    let kit_secret = kit.recovery_key.to_emergency_kit_string();
    let kit_shown = format!("{kit:?}");
    assert!(
        kit_shown.contains(&kit.key_id),
        "shows the public id: {kit_shown}"
    );
    assert!(
        kit_shown.contains("RecoveryKey"),
        "names the key's type: {kit_shown}"
    );
    assert!(
        !kit_shown.contains(&kit_secret),
        "never the key: {kit_shown}"
    );

    std::fs::write(&log, format!("{shown}\n{kit_shown}\n")).expect("log");
}
