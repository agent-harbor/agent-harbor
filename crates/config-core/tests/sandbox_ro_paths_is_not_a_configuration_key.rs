// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ro-paths` is a per-launch setting (a REST task's `sandbox.ro-paths`, `ah
//! agent start --mount-ro`), not a configuration-file key: a configuration
//! layer that sets it is refused at load and names the key, rather than being
//! applied or silently ignored (`ah_config_types::sandbox::SandboxConfig::ro_paths`).
//!
//! Why: below a hidden path a read-only carve-out re-exposes what the hiding
//! covered, so a lower scope adding one would weaken a higher scope's
//! `blacklist-paths`, which the monotonic policy lattice
//! (`specs/Configuration.md`, security-critical keys) does not model.
//!
//! Driven through the real `parse_layer` load path with real TOML and the real
//! root schema. No mocks. Control: the same layer with `blacklist-paths`
//! loads, so the refusal is the key's and not the table's.

use config_core::{LayerFault, Scope, loader::parse_layer};

#[test]
fn a_configuration_layer_setting_ro_paths_is_refused_and_names_the_key() {
    for scope in [Scope::User, Scope::Repo] {
        let faults = parse_layer("[sandbox]\nro-paths = [\"/srv/traces\"]\n", scope)
            .expect_err("a configuration layer that sets ro-paths must be refused");
        let named = faults.iter().any(|fault| match fault {
            LayerFault::Key { key, problem } => key == "sandbox" && problem.contains("ro-paths"),
            _ => false,
        });
        assert!(
            named,
            "the fault names [sandbox] ro-paths ({scope:?}): {faults:?}"
        );
    }
    parse_layer(
        "[sandbox]\nblacklist-paths = [\"/srv/traces\"]\n",
        Scope::User,
    )
    .expect("control: blacklist-paths is a configuration key and loads");
}
