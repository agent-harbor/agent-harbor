// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Contracts of `ah_config_types::secret_shielding`: when a
//! `[secret-shielding]` table asks the LLM proxy for nothing
//! (`SecretShieldingConfig::is_noop`, "True when no shielding is requested
//! and nothing would be loaded").
//!
//! `specs/Configuration.md` § "Outbound Secret Shielding" gives the keys
//! (`mode` is `off` | `on` | `strict`; `secrets[]` are the known-value sources
//! the proxy loads at session start), `specs/Outbound-Secret-Shielding.md`
//! § "Modes" says `off` is no shielding, and the module documents `off` as
//! the default mode.

use ah_config_types::secret_shielding::SecretShieldingConfig;

/// One `[secret-shielding]` table body, parsed as a configuration file
/// writes it.
fn table(body: &str) -> SecretShieldingConfig {
    toml::from_str(body).expect("a valid [secret-shielding] table")
}

/// A table that requests no shielding and declares no source is a no-op:
/// the empty table (the mode defaults to `off`), an explicit
/// `mode = "off"`, and a `[[secrets]]` group that names no file, variable
/// or value (`SecretShieldingConfig::is_noop`; `specs/Outbound-Secret-Shielding.md`
/// § "Modes": `off` is no shielding).
#[test]
fn a_table_that_asks_for_nothing_is_a_noop() {
    let mut log = crate::TestLog::new("a_table_that_asks_for_nothing_is_a_noop");
    for body in [
        "",
        "mode = \"off\"",
        "mode = \"off\"\npatterns = false\n\n[[secrets]]\nmin-length = 8\n",
    ] {
        let config = table(body);
        log.record("table", body);
        log.record("parsed", &config);
        log.record("is_noop", config.is_noop());
        assert!(
            config.is_noop(),
            "{body:?} requests no shielding and loads nothing, so it is a no-op"
        );
    }
}

/// A table that asks the proxy for anything is not a no-op: a mode that
/// shields (`on` is best-effort, `strict` fail-closed), or a declared
/// known-value source, even under `mode = "off"`, since a source is
/// something to load (`SecretShieldingConfig::is_noop`: "nothing would be
/// loaded"; `specs/Configuration.md` § "Outbound Secret Shielding": the
/// proxy loads the declared secret strings at session start).
#[test]
fn a_shielding_mode_or_a_declared_source_is_not_a_noop() {
    let mut log = crate::TestLog::new("a_shielding_mode_or_a_declared_source_is_not_a_noop");
    for body in [
        "mode = \"on\"",
        "mode = \"strict\"",
        "mode = \"strict\"\n\n[[secrets]]\nfrom-env = [\"DATABASE_URL\"]\n",
        "mode = \"off\"\n\n[[secrets]]\nfrom-files = [\".env\"]\n",
    ] {
        let config = table(body);
        log.record("table", body);
        log.record("parsed", &config);
        log.record("is_noop", config.is_noop());
        assert!(
            !config.is_noop(),
            "{body:?} asks the proxy to shield or to load a source, so it is not a no-op"
        );
    }
}
