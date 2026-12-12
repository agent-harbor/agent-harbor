// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[badges]` keys (`specs/Configuration.md` § "`[badges]` Section";
//! badge milestone M6, operator decision D7) are daemon-wide, `host` scope
//! (`ah_config_types::key_scopes`; CKS-M1): the loader takes them only from
//! the system, managed and user files and records a value any other layer
//! set, so the daemon's reader (`ah_config_types::host_section`, which
//! `[repository-fetcher]` uses too) and the policy floor
//! `ah config --explain-security` renders see only those files' values.
//!
//! No mocks: configuration is read by the real `config-core` loader from real
//! files in a temporary directory, and the workspace-file, database,
//! environment, `--config` and command-line layers are handed to the same
//! loader as the workspace-source resolver, the daemon's fragments store and
//! the CLI hand theirs.

use std::time::Duration;

use ah_config_types::badges::{BadgesConfig, BadgesLayer, resolve_badges};
use ah_config_types::policy_floor::{
    Constraint, KeyRequest, Monotonicity, ScopeRef, SecurityCriticalKey, SecurityValue,
    SessionPolicy, apply_policy_floor,
};
use serde_json::json;

/// Every key of the section, as `specs/Configuration.md` lists them.
const KEYS: [&str; 2] = [
    "badges.merge-detector-interval",
    "badges.merge-detector-lookback",
];

struct Loaded {
    _dir: tempfile::TempDir,
    resolved: config_core::Resolved,
}

type LoadError = Box<dyn std::error::Error + Send + Sync>;

/// The configuration of a system, user and repository file, loaded as the
/// CLI loads it (an invalid file refused).
fn load(system: &str, user: &str, repo: &str) -> Result<Loaded, LoadError> {
    load_with(system, user, repo, &[])
}

/// [`load`], with the layers no file of this test can be (a workspace file at
/// its enrolled revision, the database, environment, `--config` and
/// command-line layers) injected at their scopes, as the workspace-source
/// resolver, the daemon's fragments store and the CLI hand them to the loader.
fn load_with(
    system: &str,
    user: &str,
    repo: &str,
    others: &[(config_core::Scope, serde_json::Value)],
) -> Result<Loaded, LoadError> {
    let dir = tempfile::tempdir()?;
    let write = |name: &str, text: &str| -> std::io::Result<std::path::PathBuf> {
        let path = dir.path().join(name);
        std::fs::write(&path, text)?;
        Ok(path)
    };
    let paths = config_core::paths::Paths {
        system: write("system.toml", system)?,
        user: write("user.toml", user)?,
        repo: Some(write("repo.toml", repo)?),
        repo_user: None,
        cli_config: None,
    };
    use config_core::workspace_file::{
        EnrolledSource, LoadedRevision, SourceLocator, SourceRevision, WORKSPACE_FILE_PATH,
        WorkspaceFileLayer,
    };
    let mut injected = Vec::new();
    let mut workspace = None;
    for (scope, document) in others {
        if *scope == config_core::Scope::WorkspaceFile {
            // At its enrolled revision: the configured tier.
            let locator = SourceLocator {
                repository: ".".to_string(),
                path: WORKSPACE_FILE_PATH.to_string(),
            };
            let revision = SourceRevision::parse("0123456789abcdef0123456789abcdef01234567")?;
            workspace = Some(WorkspaceFileLayer {
                locator: locator.clone(),
                origin: "/workspace/.agents/workspace.toml".to_string(),
                contents: toml::to_string(document)?,
                loaded_revision: LoadedRevision::Commit(revision.clone()),
                enrolled: Some(EnrolledSource { locator, revision }),
            });
        } else {
            injected.push(config_core::InjectedLayer::new(*scope, document.clone()));
        }
    }
    let resolved = config_core::load_all_with_workspace_file(
        &paths,
        None,
        &injected,
        workspace.as_ref(),
        config_core::FileLayerPolicy::RejectInvalid,
    )?;
    Ok(Loaded {
        _dir: dir,
        resolved,
    })
}

/// Every scope but the system, managed and user files', with the tag the
/// loader records a refusal under.
const OTHER_SCOPES: [config_core::Scope; 6] = [
    config_core::Scope::WorkspaceFile,
    config_core::Scope::DbOrg,
    config_core::Scope::DbWorkspace,
    config_core::Scope::Env,
    config_core::Scope::CliConfig,
    config_core::Scope::Flags,
];

/// The `(key, scope)` of every value the loader refused by scope.
fn refused(loaded: &Loaded) -> Vec<(String, &'static str)> {
    let mut refused: Vec<(String, &'static str)> = loaded
        .resolved
        .provenance
        .scope_refusals
        .iter()
        .map(|refusal| (refusal.key.clone(), refusal.scope.policy_tag()))
        .collect();
    refused.sort();
    refused
}

fn layers(loaded: &Loaded) -> Vec<BadgesLayer> {
    loaded
        .resolved
        .layers
        .iter()
        .filter_map(|layer| {
            BadgesLayer::from_layer_document(
                ScopeRef::new(layer.scope.policy_tag(), layer.tier),
                &layer.json,
            )
            .expect("a schema-valid section parses")
        })
        .collect()
}

/// The floor's row of `key` over the resolution's provenance, as
/// `ah config --explain-security` computes it (each scope's string value).
fn floor_row(loaded: &Loaded, key: SecurityCriticalKey) -> (Option<SecurityValue>, Constraint) {
    let provenance = &loaded.resolved.provenance;
    let history = provenance
        .changes
        .get(key.dotted())
        .map(|changes| {
            changes
                .iter()
                .filter_map(|(scope, value)| {
                    let text = value.as_str()?;
                    Some((
                        provenance.policy_scope_ref(*scope),
                        SecurityValue::text(text),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let report = apply_policy_floor(&[KeyRequest { key, history }], SessionPolicy::UNRESTRICTED);
    let row = report.row(key).expect("the key was evaluated").clone();
    (row.effective, row.constraint)
}

#[test]
fn badges_keys_are_trusted_scopes_only_and_the_section_declares_exactly_them() {
    for dotted in KEYS {
        let key = SecurityCriticalKey::from_dotted(dotted)
            .unwrap_or_else(|| panic!("{dotted} is not a security-critical key"));
        assert_eq!(key.lattice(), Monotonicity::TrustedScopesOnly, "{dotted}");
    }
    let every: BadgesConfig =
        toml::from_str("merge-detector-interval = \"1m\"\nmerge-detector-lookback = \"90d\"")
            .expect("every documented key parses");
    use ah_config_types::host_section::HostSection as _;
    assert_eq!(every.set_keys(), KEYS.to_vec());
}

#[test]
fn badges_keys_from_a_repository_are_ignored_by_the_floor_and_the_daemon() {
    let others: Vec<(config_core::Scope, serde_json::Value)> = OTHER_SCOPES
        .iter()
        .map(|scope| {
            (
                *scope,
                json!({ "badges": { "merge-detector-interval": "15s" } }),
            )
        })
        .collect();
    let loaded = load_with(
        "[badges]\nmerge-detector-lookback = \"60d\"\n",
        "[badges]\nmerge-detector-interval = \"2m\"\n",
        "[badges]\nmerge-detector-interval = \"10s\"\nmerge-detector-lookback = \"1d\"\n",
        &others,
    )
    .expect("the configuration loads");

    // `--explain-security`: only the trusted values reach the floor.
    let (effective, constraint) =
        floor_row(&loaded, SecurityCriticalKey::BadgesMergeDetectorInterval);
    assert_eq!(effective, Some(SecurityValue::text("2m")));
    assert!(
        !matches!(constraint, Constraint::UntrustedValueIgnored { .. }),
        "{constraint:?}"
    );
    let (effective, _) = floor_row(&loaded, SecurityCriticalKey::BadgesMergeDetectorLookback);
    assert_eq!(effective, Some(SecurityValue::text("60d")));

    // The daemon's reader: the system and user files apply; the
    // repository's values, and those of a workspace file at its enrolled
    // revision, a database layer, the environment, `--config` and the
    // command line, are refused by the loader and recorded (it warns).
    let resolved = resolve_badges(&layers(&loaded)).expect("valid");
    assert_eq!(
        resolved.settings.merge_detector_interval,
        Some(Duration::from_secs(120))
    );
    assert_eq!(
        resolved.settings.merge_detector_lookback,
        Some(Duration::from_secs(60 * 86_400))
    );
    let mut scopes: Vec<&str> = refused(&loaded).into_iter().map(|(_, scope)| scope).collect();
    scopes.sort_unstable();
    assert_eq!(
        scopes,
        vec![
            "cli-config",
            "command-line",
            "db-org",
            "db-workspace",
            "environment",
            "repo",
            "repo",
            "workspace-file",
        ],
        "{:?}",
        refused(&loaded)
    );
}

#[test]
fn badges_values_are_checked_where_the_user_writes_them() {
    // Types and unknown keys are the schema's: the loader refuses the file.
    for user in [
        "[badges]\nmerge-detector-interval = 60\n",
        "[badges]\nmerge-detector-intervall = \"1m\"\n",
    ] {
        assert!(load("", user, "").is_err(), "{user} must not load");
    }
    // Bounds are the section's own validation, which every reader runs.
    for (user, key) in [
        (
            "[badges]\nmerge-detector-interval = \"9s\"\n",
            "badges.merge-detector-interval",
        ),
        (
            "[badges]\nmerge-detector-lookback = \"91d\"\n",
            "badges.merge-detector-lookback",
        ),
    ] {
        let loaded = load("", user, "").expect("schema-valid");
        let error = resolve_badges(&layers(&loaded)).expect_err(user);
        assert_eq!(error.key, key);
    }
}
