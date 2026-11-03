// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The mandatory base prompt of each delivery tier.
//!
//! `specs/Configuration.md` § "Planned Changes: Enabled Practices" adds two keys
//! of their own, `prompts.base-lite-prompt` and `prompts.base-full-prompt`. They
//! are file-reference values with no per-role form: every role's assembled
//! prompt starts with the base prompt of its tier. They are deliberately **not**
//! `prompts.lite-prompt` / `prompts.full-prompt`, which already replace the
//! role prompt ([`crate::role::resolve_role`]); folding the base into those
//! would let a role prompt override remove the platform rules the base carries.
//!
//! The base prompt carries the platform security boundaries, configuration
//! pins and workflow protocol rules — the milestone closure gate among them —
//! that no Extension may remove. A base that resolves to a missing or empty
//! asset therefore refuses the launch rather than assembling a prompt without
//! it.

use ah_lib_loader::AhLib;
use anyhow::Context as _;

use crate::includes::{expand_includes, load_reference};

/// The configuration key naming the `lite` tier's base prompt.
pub const BASE_LITE_PROMPT_KEY: &str = "prompts.base-lite-prompt";
/// The configuration key naming the `full` tier's base prompt.
pub const BASE_FULL_PROMPT_KEY: &str = "prompts.base-full-prompt";
/// The built-in `lite` base prompt.
pub const DEFAULT_BASE_LITE_PROMPT: &str = "ah-lib://AH-lite-system-prompt.md";
/// The built-in `full` base prompt.
pub const DEFAULT_BASE_FULL_PROMPT: &str = "ah-lib://AH-full-system-prompt.md";

/// The configuration key of `tier`'s base prompt (`lite` or `full`).
#[must_use]
pub fn base_prompt_key(tier: &str) -> &'static str {
    if tier == "full" {
        BASE_FULL_PROMPT_KEY
    } else {
        BASE_LITE_PROMPT_KEY
    }
}

/// The reference `tier`'s base prompt resolves to in the merged configuration
/// document: the configured value, else the built-in default.
#[must_use]
pub fn base_prompt_reference(config: &serde_json::Value, tier: &str) -> String {
    let leaf = base_prompt_key(tier).trim_start_matches("prompts.");
    config
        .get("prompts")
        .and_then(|prompts| prompts.get(leaf))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| {
            if tier == "full" {
                DEFAULT_BASE_FULL_PROMPT.to_string()
            } else {
                DEFAULT_BASE_LITE_PROMPT.to_string()
            }
        })
}

/// Load `tier`'s base prompt through the ah-lib overlay chain, with its include
/// markers expanded, and answer `(reference, text)`.
///
/// # Errors
///
/// Refuses a reference that cannot be loaded, an include that cannot be
/// expanded, and a base that is empty after expansion: each would launch an
/// agent without the rules the base prompt exists to carry.
pub fn load_base_prompt(
    config: &serde_json::Value,
    tier: &str,
    ah_lib: &AhLib,
) -> anyhow::Result<(String, String)> {
    let reference = base_prompt_reference(config, tier);
    let key = base_prompt_key(tier);
    let raw = load_reference(&reference, ah_lib)
        .with_context(|| format!("the {tier} base prompt ({key} = '{reference}') is missing"))?;
    let text = expand_includes(&raw, ah_lib).with_context(|| {
        format!("the {tier} base prompt ({key} = '{reference}') could not be assembled")
    })?;
    anyhow::ensure!(
        !text.trim().is_empty(),
        "the {tier} base prompt ({key} = '{reference}') is empty; the base prompt carries the \
         platform rules every session must receive, so the launch is refused"
    );
    Ok((reference, text))
}
