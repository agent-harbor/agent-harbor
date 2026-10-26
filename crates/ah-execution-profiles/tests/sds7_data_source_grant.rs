// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS7: the `data-sources` grant of execution profiles
//! (`specs/Sensitive-Data-Sources.md` § "Session availability", condition 1):
//! intersected across every layer that sets it, validated against the
//! data-source vocabulary, a **closed** grant (unset grants nothing), narrowed
//! for children, and revoked at dispatch when the profile no longer grants it.
//!
//! # Mocks
//!
//! None. Profiles enter as configuration layers through the real loader
//! (`config_core::load_all_with_injected`); the resolver, merge rules,
//! narrowing, validation and admission are the production ones.

use std::path::PathBuf;

use ah_config_types::execution_profiles::ExecutionProfileBody;
use ah_execution_profiles::admission::{SealInputs, revoked_grants, seal};
use ah_execution_profiles::narrow::{ParentUsage, narrow_child};
use ah_execution_profiles::{ExecutionProfileCatalog, LaunchSettings, resolve_contract};
use ah_rest_api_contract::DiagnosticCode;
use config_core::{InjectedLayer, Scope, load_all_with_injected, paths::Paths};
use serde_json::{Value, json};

fn no_files() -> Paths {
    Paths {
        system: PathBuf::from("/nonexistent/agent-harbor/system.toml"),
        user: PathBuf::from("/nonexistent/agent-harbor/user.toml"),
        repo: None,
        repo_user: None,
        cli_config: None,
    }
}

fn layer(scope: Scope, profiles: Value) -> InjectedLayer {
    InjectedLayer::with_fragment(
        scope,
        json!({ "execution-profiles": profiles }),
        "execution-profiles",
    )
}

/// The profile `triage` as the given layers resolve it.
fn triage(layers: &[InjectedLayer]) -> ah_execution_profiles::ResolvedProfile {
    let config = load_all_with_injected(&no_files(), None, layers)
        .expect("layers load")
        .sandbox_effective_config();
    ExecutionProfileCatalog::from_config(&config)
        .resolve("triage")
        .expect("defined")
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

fn body(value: Value) -> ExecutionProfileBody {
    serde_json::from_value(value).expect("a valid profile body")
}

/// Layers intersect: a source only one layer grants is not granted; a layer
/// that does not set the grant does not constrain it; an unknown source name
/// is a diagnostic that makes the contract unlaunchable.
#[test]
fn test_data_sources_grant_intersects_across_layers() {
    let profile = triage(&[
        layer(
            Scope::DbOrg,
            json!({ "triage": { "data-sources": ["llm-chat-history", "directory:finance", "email"] } }),
        ),
        layer(
            Scope::DbTeam,
            json!({ "triage": { "data-sources": ["llm-chat-history", "session-history", "email"] } }),
        ),
        layer(
            Scope::User,
            json!({ "triage": { "description": "no grant here" } }),
        ),
    ]);
    assert!(profile.diagnostics.is_empty(), "{:?}", profile.diagnostics);
    let contract = resolve_contract(&LaunchSettings {
        profile: Some(profile),
        ..LaunchSettings::default()
    });
    assert!(contract.is_launchable(), "{:?}", contract.diagnostics);
    assert_eq!(
        contract.body().data_sources,
        Some(strings(&["llm-chat-history", "email"])),
        "only what every setting layer grants"
    );
    let sealed = seal(&contract, &SealInputs::default()).expect("seals");
    let mut held = sealed.contract.grants.data_sources.clone().expect("held");
    held.sort();
    assert_eq!(
        held,
        strings(&["email", "llm-chat-history"]),
        "the sealed contract records the grant the executor mints the token from"
    );

    // Unset everywhere: nothing is granted.
    let profile = triage(&[layer(
        Scope::DbTeam,
        json!({ "triage": { "description": "none" } }),
    )]);
    let contract = resolve_contract(&LaunchSettings {
        profile: Some(profile),
        ..LaunchSettings::default()
    });
    assert_eq!(contract.body().data_sources, None);

    // An unknown source is refused, naming it (since SDS10 `endpoint:<name>` is
    // a source; an invalid endpoint name is not).
    let profile = triage(&[layer(
        Scope::DbTeam,
        json!({ "triage": { "data-sources": ["llm-chat-history", "endpoint:Analytics", "endpoint:analytics-db"] } }),
    )]);
    let refused: Vec<_> = profile
        .diagnostics
        .iter()
        .filter(|d| d.field == "data-sources" && d.code == DiagnosticCode::InvalidValue)
        .collect();
    assert_eq!(refused.len(), 1, "{:?}", profile.diagnostics);
    assert!(refused[0].message.contains("endpoint:Analytics"));
    let contract = resolve_contract(&LaunchSettings {
        profile: Some(profile),
        ..LaunchSettings::default()
    });
    assert!(!contract.is_launchable());
}

/// A child narrows from its parent: a subset is honoured, anything else widens;
/// and because the grant is closed, a parent granted no data source has none
/// to hand down (unlike `capabilities`, where an unset parent is
/// unconstrained). An unset child inherits the parent's grant.
#[test]
fn test_data_sources_grant_narrows_for_children() {
    let parent = body(json!({ "data-sources": ["llm-chat-history", "directory:finance"] }));
    let child = narrow_child(
        &parent,
        ParentUsage::default(),
        &body(json!({ "data-sources": ["directory:finance"] })),
    )
    .expect("a subset narrows");
    assert_eq!(child.data_sources, Some(strings(&["directory:finance"])));

    let inherited = narrow_child(&parent, ParentUsage::default(), &body(json!({})))
        .expect("an unset child inherits");
    assert_eq!(inherited.data_sources, parent.data_sources);

    let widening = narrow_child(
        &parent,
        ParentUsage::default(),
        &body(json!({ "data-sources": ["llm-chat-history", "email"] })),
    )
    .expect_err("email is outside the parent's grant");
    assert!(
        widening
            .iter()
            .any(|d| d.field == "data-sources" && d.code == DiagnosticCode::WidensParent),
        "{widening:?}"
    );

    let ungranted_parent = body(json!({ "capabilities": ["issues.read"] }));
    let widening = narrow_child(
        &ungranted_parent,
        ParentUsage::default(),
        &body(json!({ "data-sources": ["llm-chat-history"] })),
    )
    .expect_err("a parent granted nothing hands down nothing");
    assert!(
        widening
            .iter()
            .any(|d| d.field == "data-sources" && d.message.contains("granted no data-sources")),
        "{widening:?}"
    );
    // Negative control: the same child capability is fine, because an unset
    // `capabilities` grant is unconstrained, not empty.
    narrow_child(
        &body(json!({})),
        ParentUsage::default(),
        &body(json!({ "capabilities": ["issues.read"] })),
    )
    .expect("an unset open grant does not constrain the child");
    let empty = narrow_child(&ungranted_parent, ParentUsage::default(), &body(json!({})))
        .expect("nothing asked");
    assert_eq!(empty.data_sources, None);
}

/// At dispatch a contract holding a source the profile no longer grants is
/// refused for that source, including when the profile no longer sets the
/// grant at all (unset grants nothing).
#[test]
fn test_a_revoked_data_source_grant_refuses_dispatch() {
    let profile = triage(&[layer(
        Scope::DbTeam,
        json!({ "triage": { "data-sources": ["llm-chat-history", "email"] } }),
    )]);
    let contract = resolve_contract(&LaunchSettings {
        profile: Some(profile),
        ..LaunchSettings::default()
    });
    let sealed = seal(&contract, &SealInputs::default()).expect("seals");
    let now = body(json!({ "data-sources": ["llm-chat-history"] }));
    let revoked = revoked_grants(&sealed.contract, Some(&now));
    assert_eq!(revoked.len(), 1, "{revoked:?}");
    assert_eq!(revoked[0].field, "data-sources");
    assert!(revoked[0].message.contains("email"));
    let unset = revoked_grants(&sealed.contract, Some(&body(json!({}))));
    assert!(
        unset
            .iter()
            .any(|d| d.field == "data-sources" && d.message.contains("llm-chat-history")),
        "{unset:?}"
    );
    // Negative control: the same grant still holds.
    let same = body(json!({ "data-sources": ["email", "llm-chat-history"] }));
    assert!(
        revoked_grants(&sealed.contract, Some(&same))
            .iter()
            .all(|d| d.field != "data-sources")
    );
}
