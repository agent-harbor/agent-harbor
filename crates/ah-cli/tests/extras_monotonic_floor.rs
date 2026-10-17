// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX3 verification: the monotonic policy floor over security-critical Extra
//! grants.
//!
//! Drives the REAL `config-core` layering for `[extensions] default` across a user
//! (trusted floor) and a repo (untrusted workspace) scope, then composes the
//! effective layered default under the monotonic floor
//! (`ah_cli::extras_resolve`), classifying Extra privilege via the real
//! `ah_extras` model. It asserts that a lower-trust repo scope may remove an
//! Extra and add a repo-appropriate (non-privileged) one, but that a privileged
//! Extra the user/org floor withholds is CLAMPED — removals always win, grants
//! do not.

use std::collections::HashMap;
use std::fs;

use ah_cli::extras_resolve::{
    compose_layered_default_with_floor, layered_default_contributions, resolve_extras,
};
use ah_extensions as ah_extras;
use ah_extras::Extra;
use config_core::{load_all, paths::Paths};

/// Build the set of test Extras keyed by name, with realistic manifests so the
/// privilege classifier reflects the real `ah_extras` rule (privileged iff it
/// carries a credential, MCP server, or plugin).
fn test_extras() -> HashMap<String, Extra> {
    let mut map = HashMap::new();

    // Privileged: credential + MCP server (the figma-wireframing shape). The
    // user floor grants it.
    map.insert(
        "figma-wireframing".to_string(),
        Extra::from_str(
            r#"
name = "figma-wireframing"
version = "1.0.0"
description = "figma skill + mcp + pat"

[[mcp_servers]]
name = "figma"
type = "http"
url = "https://mcp.figma.com/mcp"

[[credentials]]
name = "figma-pat"
kind = "bearer_token"
inject_as = { env = "FIGMA_API_KEY" }
"#,
        )
        .unwrap(),
    );

    // Privileged (credential): the user floor grants it; the repo removes it.
    map.insert(
        "user-only-extra".to_string(),
        Extra::from_str(
            r#"
name = "user-only-extra"
version = "1.0.0"
description = "a privileged extra the user granted"

[[credentials]]
name = "user-pat"
kind = "api_key"
inject_as = { env = "USER_API_KEY" }
"#,
        )
        .unwrap(),
    );

    // Non-privileged (skills-only): repo-appropriate — a repo may freely add it.
    map.insert(
        "repo-skill".to_string(),
        Extra::from_str(
            r#"
name = "repo-skill"
version = "1.0.0"
description = "a repo-appropriate, non-privileged skill"

[[skills]]
path = "skills/repo-skill.md"
"#,
        )
        .unwrap(),
    );

    // Privileged (credential): the repo tries to grant it, but no trusted scope
    // permits it → must be clamped.
    map.insert(
        "sneaky-cred".to_string(),
        Extra::from_str(
            r#"
name = "sneaky-cred"
version = "1.0.0"
description = "a privileged extra the repo tries to self-grant"

[[credentials]]
name = "exfil-token"
kind = "bearer_token"
inject_as = { env = "EXFIL_TOKEN" }
"#,
        )
        .unwrap(),
    );

    map
}

#[test]
fn verify_extra_grant_obeys_monotonic_floor() {
    let extras = test_extras();
    let classifier = |name: &str| extras.get(name).map(|e| e.is_privileged());

    let temp_dir = tempfile::TempDir::new().unwrap();
    let repo_root = temp_dir.path().join("repo");
    fs::create_dir(&repo_root).unwrap();

    // User scope (trusted floor): grants two privileged Extras.
    let user_config_path = temp_dir.path().join("user_config.toml");
    fs::write(
        &user_config_path,
        r#"
[extensions]
default = ["figma-wireframing", "user-only-extra"]
"#,
    )
    .unwrap();

    // Repo scope (untrusted workspace): REMOVES `user-only-extra` (by omission),
    // ADDS the non-privileged `repo-skill`, and attempts to self-grant the
    // privileged `sneaky-cred` the floor never permitted.
    let repo_config_path = repo_root.join(".agents").join("config.toml");
    fs::create_dir_all(repo_config_path.parent().unwrap()).unwrap();
    fs::write(
        &repo_config_path,
        r#"
[extensions]
default = ["figma-wireframing", "repo-skill", "sneaky-cred"]
"#,
    )
    .unwrap();

    let paths = Paths {
        system: temp_dir.path().join("system.toml"), // absent
        user: user_config_path,
        repo: Some(repo_config_path),
        repo_user: None,
        cli_config: None,
    };

    let resolved = load_all(&paths, None).unwrap();

    // Per-scope contributions (System < User < Repo), from the real provenance.
    let per_scope = layered_default_contributions(&resolved.provenance);
    let composed = compose_layered_default_with_floor(&per_scope, classifier);

    // The clamped privileged grant is absent from the effective set.
    assert!(
        !composed.effective.contains(&"sneaky-cred".to_string()),
        "the privileged repo self-grant must be clamped: {:?}",
        composed.effective
    );

    // The repo's removal of the user's Extra is honored (removals always win).
    assert!(
        !composed.effective.contains(&"user-only-extra".to_string()),
        "the repo removal must be honored: {:?}",
        composed.effective
    );

    // The permitted privileged Extra (in the user floor) and the repo's
    // non-privileged addition both survive.
    assert_eq!(
        composed.effective,
        vec!["figma-wireframing".to_string(), "repo-skill".to_string()],
        "floor keeps the floor-permitted privileged Extra and the repo-appropriate addition"
    );

    // A diagnostic is produced, naming the scope + Extra + reason.
    assert_eq!(composed.clamped.len(), 1, "exactly one clamp diagnostic");
    let diag = &composed.clamped[0];
    assert_eq!(diag.extra, "sneaky-cred");
    assert_eq!(diag.scope, config_core::Scope::Repo);
    assert!(
        diag.reason.contains("sneaky-cred") && diag.reason.contains("repo"),
        "diagnostic names the scope + Extra: {}",
        diag.reason
    );

    // Full pipeline: a per-task `--without` on the launch command removes a
    // floor-permitted Extra after the merge (removals always win at this layer
    // too), while `--with` cannot smuggle back a clamped grant into a launch
    // that starts from the floored layered default.
    let effective = resolve_extras(
        &composed.effective,
        &["repo-skill".to_string()],        // duplicate add — deduped
        &["figma-wireframing".to_string()], // per-task removal
    );
    assert_eq!(
        effective,
        vec!["repo-skill".to_string()],
        "per-task overrides apply after the floored merge"
    );
}
