// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX3 verification: the monotonic policy floor over security-critical Extension
//! grants.
//!
//! Drives the REAL `config-core` layering for `[extensions] default` across a user
//! (trusted floor) and a repo (untrusted workspace) scope, then composes the
//! effective layered default under the monotonic floor
//! (`ah_cli::extensions_resolve`), classifying Extension privilege via the real
//! `ah_extensions` model. It asserts that a lower-trust repo scope may remove an
//! Extension and add a repo-appropriate (non-privileged) one, but that a privileged
//! Extension the user/org floor withholds is CLAMPED — removals always win, grants
//! do not.

use std::collections::HashMap;
use std::fs;

use ah_cli::extensions_resolve::{
    compose_layered_default_with_floor, layered_default_contributions, resolve_extras,
};
use ah_extensions::Extension;
use config_core::{load_all, paths::Paths};

/// Build the set of test Extensions keyed by name, with realistic manifests so the
/// privilege classifier reflects the real `ah_extensions` rule (privileged iff it
/// carries a credential, MCP server, or plugin).
fn test_extras() -> HashMap<String, Extension> {
    let mut map = HashMap::new();

    // Privileged: credential + MCP server (the figma-wireframing shape). The
    // user floor grants it.
    map.insert(
        "figma-wireframing".to_string(),
        Extension::from_str(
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
        Extension::from_str(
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
        Extension::from_str(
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
        Extension::from_str(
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

    // User scope (trusted floor): grants two privileged Extensions.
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

    // The repo's removal of the user's Extension is honored (removals always win).
    assert!(
        !composed.effective.contains(&"user-only-extra".to_string()),
        "the repo removal must be honored: {:?}",
        composed.effective
    );

    // The permitted privileged Extension (in the user floor) and the repo's
    // non-privileged addition both survive.
    assert_eq!(
        composed.effective,
        vec!["figma-wireframing".to_string(), "repo-skill".to_string()],
        "floor keeps the floor-permitted privileged Extension and the repo-appropriate addition"
    );

    // A diagnostic is produced, naming the scope + Extension + reason.
    assert_eq!(composed.clamped.len(), 1, "exactly one clamp diagnostic");
    let diag = &composed.clamped[0];
    assert_eq!(diag.extra, "sneaky-cred");
    assert_eq!(diag.scope, config_core::Scope::Repo);
    assert!(
        diag.reason.contains("sneaky-cred") && diag.reason.contains("repo"),
        "diagnostic names the scope + Extension: {}",
        diag.reason
    );

    // Full pipeline: a per-task `--without` on the launch command removes a
    // floor-permitted Extension after the merge (removals always win at this layer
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

/// Write `<store>/<name>/extension.toml` (with `body` after the identity keys)
/// and a skill file, as `ah extensions add` leaves an installed Extension.
fn install_extension(store: &std::path::Path, name: &str, body: &str) {
    let dir = store.join(name);
    fs::create_dir_all(dir.join("skills")).unwrap();
    fs::write(
        dir.join("extension.toml"),
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"floor fixture {name}\"\n\n\
             [[skills]]\npath = \"skills/{name}.md\"\n\n{body}"
        ),
    )
    .unwrap();
    fs::write(
        dir.join("skills").join(format!("{name}.md")),
        format!("# {name}\n"),
    )
    .unwrap();
}

/// A credential-bearing (privileged) Extension's extra manifest tables.
const CREDENTIAL: &str = "[[credentials]]\nname = \"token\"\nkind = \"bearer_token\"\n\
                          inject_as = { env = \"FLOOR_TOKEN\" }\n";

/// Regression (Enabled-Practices EP1 review): the monotonic floor binds the
/// per-Extension enablement key exactly as it binds the `[extensions] default`
/// list. A repository's `.agents/config.toml` writing
/// `[extensions.<name>] enabled = true` for a privileged Extension no trusted
/// scope enables or lists is refused at launch resolution, naming the key, the
/// scope and the Extension — while the same file may enable a skills-only
/// Extension, re-assert a privileged one the user scope enabled, and disable
/// anything.
///
/// Real `config-core` layering over real files and a real on-disk store; the
/// entitlement source is the in-memory one because no Extension here is paid.
#[test]
fn verify_repo_enablement_key_cannot_self_grant_a_privileged_extension() {
    use ah_cli::agent::extensions_launch::{DirExtensionStore, resolve_launch_enablement};
    use ah_extensions::{InMemoryEntitlementSource, RevocationList};

    let temp = tempfile::TempDir::new().unwrap();
    let log_path = temp.path().join("floor-enablement-key.log");
    let mut log = String::new();
    let store_root = temp.path().join("store");
    install_extension(&store_root, "sneaky-cred", CREDENTIAL);
    install_extension(&store_root, "user-granted", CREDENTIAL);
    install_extension(&store_root, "repo-skill", "");
    let store = DirExtensionStore::new(vec![store_root]);

    let repo_config = temp.path().join("repo/.agents/config.toml");
    fs::create_dir_all(repo_config.parent().unwrap()).unwrap();
    let user_config = temp.path().join("user.toml");
    let paths = Paths {
        system: temp.path().join("system.toml"), // absent
        user: user_config.clone(),
        repo: Some(repo_config.clone()),
        repo_user: None,
        cli_config: None,
    };
    let resolve = |user: &str, repo: &str, log: &mut String| {
        fs::write(&user_config, user).unwrap();
        fs::write(&repo_config, repo).unwrap();
        let resolved = load_all(&paths, None).unwrap();
        let per_scope = layered_default_contributions(&resolved.provenance);
        let outcome = resolve_launch_enablement(
            &resolved.json,
            &per_scope,
            &resolved.provenance,
            &[],
            &[],
            &store,
            &RevocationList::empty(),
            &InMemoryEntitlementSource::new(),
            None,
            &|scope| format!("{} scope", scope.policy_tag()),
        )
        .map(|launch| launch.enablement.session_extras)
        .map_err(|error| format!("{error:#}"));
        log.push_str(&format!("user:\n{user}\nrepo:\n{repo}\n=> {outcome:?}\n\n"));
        fs::write(&log_path, log.as_bytes()).unwrap();
        outcome
    };
    let fail = |what: &str| -> String { format!("{what} (log: {})", log_path.display()) };

    // The self-grant through the key is refused, naming key, scope and name.
    let user = "[extensions.user-granted]\nenabled = true\n";
    let repo = "[extensions.sneaky-cred]\nenabled = true\n\
                [extensions.repo-skill]\nenabled = true\n\
                [extensions.user-granted]\nenabled = true\n";
    let error = resolve(user, repo, &mut log).expect_err(&fail("the self-grant is refused"));
    assert!(
        error.contains("1 Extension grant(s) withheld by the monotonic policy floor")
            && error.contains(
                "extensions.sneaky-cred.enabled: repo scope may not enable privileged \
                 Extension 'sneaky-cred'"
            ),
        "{}",
        fail(&error)
    );
    assert!(
        !error.contains("'user-granted'") && !error.contains("'repo-skill'"),
        "only the unpermitted privileged grant is named: {}",
        fail(&error)
    );

    // A trusted `false` is not a grant: the repository still may not flip it.
    let user_false = "[extensions.sneaky-cred]\nenabled = false\n\
                      [extensions.user-granted]\nenabled = true\n";
    let error = resolve(user_false, repo, &mut log).expect_err(&fail(
        "a trusted false does not permit the repository's true",
    ));
    assert!(error.contains("'sneaky-cred'"), "{}", fail(&error));

    // Control: without the self-grant the same repository file resolves — a
    // skills-only Extension and a re-asserted user grant are within the floor.
    let repo_ok = "[extensions.repo-skill]\nenabled = true\n\
                   [extensions.user-granted]\nenabled = true\n";
    assert_eq!(
        resolve(user, repo_ok, &mut log).unwrap_or_else(|e| panic!("{}", fail(&e))),
        vec!["repo-skill".to_string(), "user-granted".to_string()]
    );

    // A trusted scope's `[extensions] default` list permits the key too.
    let user_lists = "[extensions]\ndefault = [\"sneaky-cred\", \"user-granted\"]\n";
    assert!(
        resolve(user_lists, repo, &mut log)
            .unwrap_or_else(|e| panic!("{}", fail(&e)))
            .contains(&"sneaky-cred".to_string()),
        "{}",
        fail("a trusted list grant permits the repository key")
    );

    // Narrowing is free: the repository disables the user's privileged grant.
    let repo_off = "[extensions.user-granted]\nenabled = false\n";
    assert_eq!(
        resolve(user, repo_off, &mut log).unwrap_or_else(|e| panic!("{}", fail(&e))),
        Vec::<String>::new()
    );
}
