// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX3 verification: layered `[extras] default` resolution across config scopes.
//!
//! These tests mirror `sandbox_config_precedence.rs`: they drive the real
//! `config-core` `load_all` layering and assert the resolved effective set AND
//! provenance for the `[extras] default` key. They verify the deliverable that a
//! repo-scope `[extras] default` is inherited by every workspace including that
//! repo (Repo scope IS the workspace-inheritance mechanism) and merges with
//! user/system defaults by the documented precedence.
//!
//! The security dimension (the monotonic policy floor over privileged Extra
//! grants) is verified separately in `crates/ah-cli`
//! (`verify_extra_grant_obeys_monotonic_floor`), because privilege
//! classification requires `ah-extras`, on which `ah-config-types` deliberately
//! does not depend.

use ah_config_types::extras::ExtrasConfig;
use config_core::provenance::Scope;
use config_core::{load_all, paths::Paths};
use std::fs;

/// A repo-scope `[extras] default` is inherited by every workspace including
/// that repo, and merges with user/system defaults by the documented precedence
/// (arrays replace wholesale; the highest-precedence scope that sets the key
/// wins). Asserts both the resolved effective set and `provenance.winner`.
#[test]
fn verify_repo_default_extras_apply_across_workspaces() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let repo_root = temp_dir.path().join("repo");
    fs::create_dir(&repo_root).unwrap();

    // System scope: an org baseline default.
    let system_config_path = temp_dir.path().join("system_config.toml");
    fs::write(
        &system_config_path,
        r#"
[extras]
default = ["org-baseline"]
"#,
    )
    .unwrap();

    // User scope: the user's personal default.
    let user_config_path = temp_dir.path().join("user_config.toml");
    fs::write(
        &user_config_path,
        r#"
[extras]
default = ["figma-wireframing", "user-fav"]
"#,
    )
    .unwrap();

    // Repo scope: `<repo>/.agents/config.toml` — the workspace-inheritance
    // layer. Any workspace that includes this repo inherits this default.
    let repo_config_path = repo_root.join(".agents").join("config.toml");
    fs::create_dir_all(repo_config_path.parent().unwrap()).unwrap();
    fs::write(
        &repo_config_path,
        r#"
[extras]
default = ["figma-wireframing", "spec-review"]
"#,
    )
    .unwrap();

    // Resolve as a workspace rooted at the repo (repo path drives the Repo /
    // RepoUser layers, exactly as any workspace including the repo would).
    let paths = Paths {
        system: system_config_path,
        user: user_config_path,
        repo: Some(repo_config_path),
        repo_user: None,
        cli_config: None,
    };

    let resolved = load_all(&paths, None).unwrap();

    // The repo-scope default wins wholesale (arrays replace on merge) — this is
    // what every workspace including the repo inherits.
    let extras: ExtrasConfig = config_core::extract::get_at(&resolved.json, "extras").unwrap();
    assert_eq!(
        extras.default,
        Some(vec![
            "figma-wireframing".to_string(),
            "spec-review".to_string()
        ]),
        "repo-scope [extras] default should be the inherited effective set"
    );

    // Provenance attributes the winning scope to Repo.
    assert_eq!(
        resolved.provenance.winner.get("extras.default"),
        Some(&Scope::Repo),
        "the repo scope should be the winner for extras.default"
    );

    // The full ordered per-scope contribution history is recorded (System <
    // User < Repo), giving the monotonic-floor resolver the per-scope visibility
    // it needs despite arrays merging wholesale.
    let history = resolved
        .provenance
        .changes
        .get("extras.default")
        .expect("extras.default change history should be recorded");
    let scopes: Vec<Scope> = history.iter().map(|(s, _)| *s).collect();
    assert_eq!(scopes, vec![Scope::System, Scope::User, Scope::Repo]);
}

/// Without a repo scope, the highest file-based scope that sets the key wins by
/// the documented precedence (user over system).
#[test]
fn verify_user_default_extras_win_over_system_without_repo() {
    let temp_dir = tempfile::TempDir::new().unwrap();

    let system_config_path = temp_dir.path().join("system_config.toml");
    fs::write(
        &system_config_path,
        r#"
[extras]
default = ["org-baseline"]
"#,
    )
    .unwrap();

    let user_config_path = temp_dir.path().join("user_config.toml");
    fs::write(
        &user_config_path,
        r#"
[extras]
default = ["figma-wireframing", "user-fav"]
"#,
    )
    .unwrap();

    let paths = Paths {
        system: system_config_path,
        user: user_config_path,
        repo: None,
        repo_user: None,
        cli_config: None,
    };

    let resolved = load_all(&paths, None).unwrap();
    let extras: ExtrasConfig = config_core::extract::get_at(&resolved.json, "extras").unwrap();
    assert_eq!(
        extras.default,
        Some(vec![
            "figma-wireframing".to_string(),
            "user-fav".to_string()
        ]),
        "user-scope [extras] default should win over system when no repo scope sets it"
    );
    assert_eq!(
        resolved.provenance.winner.get("extras.default"),
        Some(&Scope::User)
    );
}

/// Verification that canonical `[extensions] default` resolves across scopes identically.
#[test]
fn verify_repo_default_extensions_apply_across_workspaces() {
    use ah_config_types::extensions::ExtensionsConfig;

    let temp_dir = tempfile::TempDir::new().unwrap();
    let repo_root = temp_dir.path().join("repo");
    fs::create_dir(&repo_root).unwrap();

    let system_config_path = temp_dir.path().join("system_config.toml");
    fs::write(
        &system_config_path,
        r#"
[extensions]
default = ["org-baseline"]
"#,
    )
    .unwrap();

    let user_config_path = temp_dir.path().join("user_config.toml");
    fs::write(
        &user_config_path,
        r#"
[extensions]
default = ["figma-wireframing", "user-fav"]
"#,
    )
    .unwrap();

    let repo_config_path = repo_root.join(".agents").join("config.toml");
    fs::create_dir_all(repo_config_path.parent().unwrap()).unwrap();
    fs::write(
        &repo_config_path,
        r#"
[extensions]
default = ["figma-wireframing", "spec-review"]
"#,
    )
    .unwrap();

    let paths = Paths {
        system: system_config_path,
        user: user_config_path,
        repo: Some(repo_config_path),
        repo_user: None,
        cli_config: None,
    };

    let resolved = load_all(&paths, None).unwrap();
    let extensions: ExtensionsConfig =
        config_core::extract::get_at(&resolved.json, "extensions").unwrap();
    assert_eq!(
        extensions.default,
        Some(vec![
            "figma-wireframing".to_string(),
            "spec-review".to_string()
        ]),
        "repo-scope [extensions] default should be the inherited effective set"
    );
    assert_eq!(
        resolved.provenance.winner.get("extensions.default"),
        Some(&Scope::Repo)
    );
}
