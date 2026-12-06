// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[agent-config]` defaults that ship in ah-lib
//! (`specs/Shared-Agent-Configuration/Session-Settings.md` § Model and
//! reasoning effort: "Defaults ship in `ah-lib`").
//!
//! Today that is one asset, [`BUILTIN_MODEL_TIERS_ASSET`]: what the model
//! tiers `fast`, `balanced` and `strongest` mean for each agent whose model
//! names are grounded. The configuration loader reads it through the ah-lib
//! overlay chain and merges it into the built-in defaults layer
//! (`config_core::Scope::BuiltIn`, `specs/Configuration.md` § "Configuration
//! Layers and Precedence"), the lowest precedence of all, so any configured
//! `agent-config.model-tiers.<tier>.<agent>` overrides it.
//!
//! This module only parses and checks the asset; reading it is the caller's,
//! so the check is testable without an ah-lib and the shipped file is
//! checked by the same code that loads it.

use super::AGENT_CONFIG_SECTION;
use super::schema::AgentConfigSection;
use super::validate::section_faults;

/// The ah-lib path of the shipped model-tier defaults
/// (`ah-lib://agent-config/model-tiers.toml`).
pub const BUILTIN_MODEL_TIERS_ASSET: &str = "agent-config/model-tiers.toml";

/// The one table [`BUILTIN_MODEL_TIERS_ASSET`] may set.
const MODEL_TIERS_KEY: &str = "model-tiers";

/// Parse the shipped model-tier defaults into the JSON document of a
/// configuration layer: `{"agent-config": {"model-tiers": {…}}}`.
///
/// The asset is refused unless it sets `agent-config.model-tiers` and nothing
/// else, and its values pass the section's own validation (known tiers, agent
/// names `--agent` accepts, non-empty models): a built-in layer is trusted,
/// so it must not be a way to ship any other default unreviewed.
pub fn builtin_model_tiers_document(text: &str) -> Result<serde_json::Value, String> {
    let parsed: toml::Value =
        toml::from_str(text).map_err(|error| format!("not valid TOML: {error}"))?;
    let document = serde_json::to_value(parsed).map_err(|error| error.to_string())?;
    let root = document.as_object().ok_or("the document is not a table")?;
    if root.keys().any(|key| key != AGENT_CONFIG_SECTION) {
        return Err(format!("only `{AGENT_CONFIG_SECTION}` may be set"));
    }
    let Some(section) = root.get(AGENT_CONFIG_SECTION) else {
        return Err(format!(
            "`{AGENT_CONFIG_SECTION}.{MODEL_TIERS_KEY}` is not set"
        ));
    };
    let table = section.as_object().ok_or("`agent-config` is not a table")?;
    if table.keys().any(|key| key != MODEL_TIERS_KEY) {
        return Err(format!(
            "only `{AGENT_CONFIG_SECTION}.{MODEL_TIERS_KEY}` may be set"
        ));
    }
    let typed: AgentConfigSection = serde_json::from_value(section.clone())
        .map_err(|_| "the model tiers do not match the configuration schema".to_string())?;
    if let Some((key, problem)) = section_faults(&typed).into_iter().next() {
        return Err(format!("{AGENT_CONFIG_SECTION}.{key}: {problem}"));
    }
    Ok(document)
}

#[cfg(test)]
mod tests {
    //! The asset check on literal documents and on the shipped file itself;
    //! nothing is mocked.
    use super::*;

    /// The shipped asset passes the check it is loaded with, and maps every
    /// tier for Claude Code.
    #[test]
    fn the_shipped_model_tiers_pass_their_check() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../ah-lib")
            .join(BUILTIN_MODEL_TIERS_ASSET);
        let text = std::fs::read_to_string(&path).expect("the shipped asset");
        let document = builtin_model_tiers_document(&text).expect("the shipped asset is valid");
        for tier in ["fast", "balanced", "strongest"] {
            assert!(
                document["agent-config"]["model-tiers"][tier]["claude"].is_string(),
                "{tier}: {document}"
            );
        }
    }

    /// Anything beyond `agent-config.model-tiers`, an unknown tier and an
    /// agent `--agent` does not accept are refused.
    #[test]
    fn only_valid_model_tiers_are_accepted() {
        let ok = "[agent-config.model-tiers.fast]\nclaude = \"haiku\"\n";
        assert!(builtin_model_tiers_document(ok).is_ok());
        for (bad, expected) in [
            ("[sandbox]\nmode = \"off\"\n", "only `agent-config`"),
            (
                "[agent-config]\neffort = \"low\"\n[agent-config.model-tiers.fast]\nclaude = \"haiku\"\n",
                "only `agent-config.model-tiers`",
            ),
            (
                "[agent-config.model-tiers.quick]\nclaude = \"haiku\"\n",
                "schema",
            ),
            (
                "[agent-config.model-tiers.fast]\nnot-an-agent = \"x\"\n",
                "model-tiers.fast",
            ),
            (
                "[agent-config.model-tiers.fast]\nclaude = \"\"\n",
                "model-tiers.fast.claude",
            ),
            (
                "title = \"x\"\n[agent-config.model-tiers.fast]\n",
                "only `agent-config`",
            ),
            ("not toml", "not valid TOML"),
        ] {
            let error = builtin_model_tiers_document(bad).expect_err(bad);
            assert!(error.contains(expected), "{bad:?}: {error}");
        }
    }
}
