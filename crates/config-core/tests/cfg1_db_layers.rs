// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CFG1 verification tests: database scopes in the precedence lattice,
//! generalized non-overridable pins (foundation-upward masking + pin-conflict
//! resolution), and provenance that records the pinning layer and owning
//! database fragment.
//!
//! Layers are supplied through `load_all_with_injected`'s `injected` parameter,
//! which tags each pre-built JSON document with any `Scope` — exercising the
//! source-agnostic injection path used for the database layers. File paths are
//! pointed at nonexistent locations so only the injected layers participate.

use config_core::{InjectedLayer, Scope, load_all_with_injected, paths::Paths};
use serde_json::json;
use std::path::PathBuf;

/// Paths that resolve to no on-disk config files.
fn empty_paths() -> Paths {
    Paths {
        system: PathBuf::from("/nonexistent/agent-harbor/system.toml"),
        user: PathBuf::from("/nonexistent/agent-harbor/user.toml"),
        repo: None,
        repo_user: None,
        cli_config: None,
    }
}

/// Ordinary merge honors the full precedence lattice, including the org/team,
/// workspace, and repo-database scopes at their specified positions:
/// `System < DbOrgTeam < User < DbWorkspace < Repo < DbRepo < RepoUser`.
#[test]
fn test_precedence_db_scopes_order() {
    let injected = vec![
        InjectedLayer::new(Scope::System, json!({ "a": "system", "e": "system" })),
        InjectedLayer::new(Scope::DbOrgTeam, json!({ "b": "orgteam", "e": "orgteam" })),
        InjectedLayer::new(Scope::User, json!({ "shared": "user" })),
        InjectedLayer::new(
            Scope::DbWorkspace,
            json!({ "c": "workspace", "f": "workspace" }),
        ),
        InjectedLayer::new(Scope::Repo, json!({ "shared": "repo", "f": "repo" })),
        // `g` is set by both DbRepo and RepoUser; RepoUser (higher) must win,
        // proving DbRepo < RepoUser.
        InjectedLayer::new(Scope::DbRepo, json!({ "d": "dbrepo", "g": "dbrepo" })),
        InjectedLayer::new(
            Scope::RepoUser,
            json!({ "shared": "repouser", "g": "repouser-ignored" }),
        ),
    ];

    let resolved = load_all_with_injected(&empty_paths(), None, &injected).unwrap();
    let j = &resolved.json;

    // Each key survives from the layer that set it.
    assert_eq!(j["a"], "system");
    assert_eq!(j["b"], "orgteam");
    assert_eq!(j["c"], "workspace");
    assert_eq!(j["d"], "dbrepo");

    // Database org/team beats the System file scope.
    assert_eq!(j["e"], "orgteam");
    // Repo beats the database workspace scope.
    assert_eq!(j["f"], "repo");
    // RepoUser beats the database repo scope.
    assert_eq!(j["g"], "repouser-ignored");
    // The most-immediate present layer wins the shared key.
    assert_eq!(j["shared"], "repouser");

    // Provenance reports the winning layer at each database position.
    let w = &resolved.provenance.winner;
    assert_eq!(w["a"], Scope::System);
    assert_eq!(w["b"], Scope::DbOrgTeam);
    assert_eq!(w["c"], Scope::DbWorkspace);
    assert_eq!(w["d"], Scope::DbRepo);
    assert_eq!(w["e"], Scope::DbOrgTeam);
    assert_eq!(w["f"], Scope::Repo);
    assert_eq!(w["g"], Scope::RepoUser);
    assert_eq!(w["shared"], Scope::RepoUser);
}

/// A key pinned by a lower layer survives against a conflicting value set by any
/// higher-precedence layer.
#[test]
fn test_pin_masks_higher_precedence_layers() {
    // The database org/team layer pins `policy`; a CLI flag (highest precedence)
    // tries to override it and must be masked out.
    let injected = vec![InjectedLayer::new(
        Scope::DbOrgTeam,
        json!({ "policy": "org", "enforced": ["policy"] }),
    )];
    let cli = json!({ "policy": "cli-attempt", "other": "ok" });

    let resolved = load_all_with_injected(&empty_paths(), Some(&cli), &injected).unwrap();

    // The pin wins over the higher-precedence flag layer.
    assert_eq!(resolved.json["policy"], "org");
    // Non-pinned keys from the higher layer still apply.
    assert_eq!(resolved.json["other"], "ok");

    assert_eq!(resolved.provenance.winner["policy"], Scope::DbOrgTeam);
    assert_eq!(resolved.provenance.pinned_by["policy"], Scope::DbOrgTeam);
    assert!(resolved.provenance.enforced.contains("policy"));
}

/// When two layers pin the same key, the more-foundational (lower-precedence)
/// pin wins; e.g. a System pin binds the org/team layer.
#[test]
fn test_pin_conflict_lower_scope_wins() {
    let injected = vec![
        InjectedLayer::new(
            Scope::System,
            json!({ "pin": "system", "enforced": ["pin"] }),
        ),
        InjectedLayer::new(
            Scope::DbOrgTeam,
            json!({ "pin": "orgteam", "enforced": ["pin"] }),
        ),
    ];

    let resolved = load_all_with_injected(&empty_paths(), None, &injected).unwrap();

    // The System pin (more foundational) binds the org/team layer.
    assert_eq!(resolved.json["pin"], "system");
    assert_eq!(resolved.provenance.winner["pin"], Scope::System);
    // The pin is attributed to the lowest pinner.
    assert_eq!(resolved.provenance.pinned_by["pin"], Scope::System);
}

/// Provenance reports the winning layer, the pinning layer, and the owning
/// fragment for a database-sourced value.
#[test]
fn test_provenance_records_pin_and_fragment_origin() {
    // The org/team `org` fragment owns and pins `org.policy`.
    let injected = vec![InjectedLayer::with_fragment(
        Scope::DbOrgTeam,
        json!({ "org": { "policy": "authoritative" }, "enforced": ["org.policy"] }),
        "org",
    )];
    // A higher-precedence flag tries to override the pinned key.
    let cli = json!({ "org": { "policy": "override-attempt" } });

    let resolved = load_all_with_injected(&empty_paths(), Some(&cli), &injected).unwrap();
    let prov = &resolved.provenance;

    // Value came from the database org/team layer and survived the pin.
    assert_eq!(resolved.json["org"]["policy"], "authoritative");
    // Winning layer.
    assert_eq!(prov.winner["org.policy"], Scope::DbOrgTeam);
    // Pinning layer.
    assert_eq!(prov.pinned_by["org.policy"], Scope::DbOrgTeam);
    // Owning fragment for the database-sourced value.
    assert_eq!(
        prov.fragment.get("org.policy").map(String::as_str),
        Some("org")
    );
}
