// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M4: the model-tier defaults that ship in ah-lib
//! (`ah-lib/agent-config/model-tiers.toml`) are the lowest layer of
//! `agent-config.model-tiers`, and every configured layer overrides them
//! (`specs/Shared-Agent-Configuration/Session-Settings.md` § Model and
//! reasoning effort; `specs/Configuration.md` § "Configuration Layers and
//! Precedence", layer 14).
//!
//! No mocks: the shipped asset is read from the repository's `ah-lib/` and
//! checked by the production parser, the layers go through the real loader
//! (`load_all_with_injected`) and the section through the real resolver. The
//! user's own file is a real file in a temporary directory.

use std::path::PathBuf;

use ah_config_types::agent_config::NoConsent;
use ah_config_types::agent_config::defaults::{
    BUILTIN_MODEL_TIERS_ASSET, builtin_model_tiers_document,
};
use ah_config_types::policy_floor::SessionPolicy;
use config_core::{InjectedLayer, Scope, load_all_with_injected, paths::Paths};

/// The built-in defaults layer as the CLI injects it, from the shipped asset.
fn builtin_layer() -> InjectedLayer {
    let asset = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../ah-lib")
        .join(BUILTIN_MODEL_TIERS_ASSET);
    let text = std::fs::read_to_string(&asset).expect("the shipped asset");
    let document = builtin_model_tiers_document(&text).expect("the shipped asset is valid");
    InjectedLayer::with_fragment(Scope::BuiltIn, document, "built-in defaults (ah-lib)")
}

#[test]
fn shipped_model_tiers_are_the_lowest_layer() {
    let dir = tempfile::tempdir().expect("tempdir");
    let user = dir.path().join("config.toml");
    std::fs::write(
        &user,
        "[agent-config.model-tiers.fast]\nclaude = \"sonnet\"\n",
    )
    .expect("user config");
    let paths = Paths {
        system: dir.path().join("no-system.toml"),
        user,
        repo: None,
        repo_user: None,
        cli_config: None,
    };
    let resolved =
        load_all_with_injected(&paths, None, &[builtin_layer()]).expect("the layers load");
    let resolution = resolved.agent_config(SessionPolicy::UNRESTRICTED, &NoConsent);
    assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);

    // The user's file overrides the shipped value.
    let fast = &resolution.model_tiers["fast"]["claude"];
    assert_eq!(fast.value, "sonnet");
    assert_eq!(fast.layer.scope.tag, "user");

    // A value the user does not set is the shipped one, from the built-in
    // layer, which is labelled as such rather than as a database fragment.
    let strongest = &resolution.model_tiers["strongest"]["claude"];
    assert_eq!(strongest.value, "opus");
    assert_eq!(strongest.layer.scope.tag, "built-in");
    assert_eq!(
        strongest.layer.to_string(),
        "built-in layer (built-in defaults (ah-lib))"
    );
}
