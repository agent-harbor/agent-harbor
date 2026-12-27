// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The operator's `[credentials] default-accounts` reaches the local launcher:
//! the "default mapping" step of account resolution
//! (`specs/Credentials-Management.md` § Account Resolution Algorithm, step 3;
//! `specs/Configuration.md` § `[credentials]`) reads it from the credentials
//! configuration every launch path builds.
//!
//! # Mocks
//!
//! None. One configuration file is written to the user configuration location
//! (`$AH_HOME/config.toml`) and read through
//! `ah_cli::agent::credential_selection::launcher_credentials_config`, the
//! function the launcher builds its credentials configuration with, which
//! loads the resolved configuration. The account names are invented. The
//! process environment is redirected to a temporary directory and restored;
//! the test is `serial(env)` for that reason.

use ah_cli::agent::credential_selection::launcher_credentials_config;

#[path = "common/env_restore.rs"]
mod env_restore;
use env_restore::EnvRestore;

/// Without a configuration file the launcher has no default account; with
/// one naming `main` for Codex, the launcher's configuration names it, and
/// only for Codex.
#[test]
#[serial_test::serial(env)]
fn the_launcher_reads_the_configured_default_accounts() {
    let home = tempfile::tempdir().expect("tempdir");
    let _env = EnvRestore::redirect(&[
        ("AH_HOME", Some(home.path())),
        ("XDG_CONFIG_HOME", Some(&home.path().join("xdg"))),
        ("HOME", Some(home.path())),
        ("AH_USER_CONFIG_LOCATION", None),
        ("_AH_INTERNAL_CREDENTIALS_STORAGE_PATH", None),
    ]);

    // Control: no configuration file, no default.
    let unconfigured = launcher_credentials_config().expect("the launcher's configuration loads");
    assert_eq!(unconfigured.default_account_for_agent("codex"), None);

    std::fs::write(
        home.path().join("config.toml"),
        "[credentials.default-accounts]\ncodex = \"main\"\n",
    )
    .expect("write the configuration");
    let configured = launcher_credentials_config().expect("the launcher's configuration loads");
    assert_eq!(
        configured.default_account_for_agent("codex"),
        Some("main"),
        "the configured default reaches the launcher"
    );
    assert_eq!(configured.default_account_for_agent("claude"), None);
}
