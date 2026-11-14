// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration origins for the snapshot, and the rule that no Extension sets
//! the base-prompt keys.

use config_core::Scope;
use config_core::provenance::Provenance;

use crate::base::{BASE_FULL_PROMPT_KEY, BASE_LITE_PROMPT_KEY};

/// The origin of a dotted configuration key in `provenance`, described by
/// `describe_scope` (the CLI's `--explain` wording, or the server's layer
/// names); `None` when no layer sets the key.
pub fn key_origin(
    provenance: &Provenance,
    describe_scope: &dyn Fn(Scope) -> String,
    key: &str,
) -> Option<String> {
    let scope = provenance.winner.get(key).copied()?;
    let mut origin = describe_scope(scope);
    if let Some(pinned) = provenance.pinned_by.get(key) {
        origin.push_str(&format!(" (pinned by {})", describe_scope(*pinned)));
    }
    Some(origin)
}

/// Refuse a configuration whose base-prompt key came from the built-in
/// Extensions' layer.
///
/// `specs/Enabled-Practices.md`: "no Extension can set the base-prompt keys".
/// The only configuration an Extension contributes is the
/// [`Scope::BuiltIn`] default-enablement layer, which writes only
/// `extensions.<name>.enabled`; this guard keeps it that way for the two keys
/// whose whole purpose is that practices cannot remove what they name.
///
/// # Errors
///
/// When either base-prompt key's winning layer is the built-in Extensions'.
pub fn refuse_extension_base_prompt(provenance: &Provenance) -> anyhow::Result<()> {
    for key in [BASE_LITE_PROMPT_KEY, BASE_FULL_PROMPT_KEY] {
        anyhow::ensure!(
            provenance.winner.get(key) != Some(&Scope::BuiltIn),
            "{key} is set by a built-in Extension's layer; no Extension can set the base prompt"
        );
    }
    Ok(())
}
