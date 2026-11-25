// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[badges]` keys (`specs/Configuration.md` § "`[badges]` Section";
//! badge milestone M6, operator decision D7) are daemon-wide: honoured only
//! from trusted scopes by the policy floor `ah config --explain-security`
//! renders, and read by the daemon only from the system, managed and user
//! files (the shared machine-wide reader, `ah_config_types::host_section`,
//! which `[repository-fetcher]` uses too).
//!
//! Configuration is read by the real `config-core` loader from real files in
//! a temporary directory.
//!
//! # Mocks
//!
//! One stand-in, as in `tests/repository_fetcher.rs`: the workspace-file,
//! database, environment and command-line layers are built in the test
//! rather than loaded, because loading them needs an enrolled workspace, the
//! daemon's database or the process's own environment and argv. They are
//! handed to the same reader with the scope tags and tiers `config-core`
//! gives those layers (`Scope::policy_tag`).

use std::time::Duration;

use ah_config_types::badges::{BadgesConfig, BadgesLayer, resolve_badges};
use ah_config_types::policy_floor::{
    ConfigScopeTier, Constraint, KeyRequest, Monotonicity, ScopeRef, SecurityCriticalKey,
    SecurityValue, SessionPolicy, apply_policy_floor,
};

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
    let resolved = config_core::load_all_with_policy(
        &paths,
        None,
        &[],
        config_core::FileLayerPolicy::RejectInvalid,
    )?;
    Ok(Loaded {
        _dir: dir,
        resolved,
    })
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
    let loaded = load(
        "[badges]\nmerge-detector-lookback = \"60d\"\n",
        "[badges]\nmerge-detector-interval = \"2m\"\n",
        "[badges]\nmerge-detector-interval = \"10s\"\nmerge-detector-lookback = \"1d\"\n",
    )
    .expect("the configuration loads");

    // `--explain-security`: the repository's values are ignored and reported;
    // the trusted values stand.
    let (effective, constraint) =
        floor_row(&loaded, SecurityCriticalKey::BadgesMergeDetectorInterval);
    assert_eq!(effective, Some(SecurityValue::text("2m")));
    assert!(
        matches!(constraint, Constraint::UntrustedValueIgnored { ref by_scope, trusted_scope: Some(ref trusted) } if by_scope == "repo" && trusted == "user"),
        "{constraint:?}"
    );
    let (effective, constraint) =
        floor_row(&loaded, SecurityCriticalKey::BadgesMergeDetectorLookback);
    assert_eq!(effective, Some(SecurityValue::text("60d")));
    assert!(
        matches!(constraint, Constraint::UntrustedValueIgnored { ref by_scope, trusted_scope: Some(ref trusted) } if by_scope == "repo" && trusted == "system"),
        "{constraint:?}"
    );

    // The daemon's reader: the system and user files apply; the
    // repository's values, and those of a workspace file (enrolled or not),
    // a database layer, the environment and the command line, are ignored
    // and listed (the reader logs them).
    let mut all = layers(&loaded);
    for (tag, tier) in [
        ("workspace-file", ConfigScopeTier::Configured),
        ("workspace-file", ConfigScopeTier::Untrusted),
        ("db-workspace", ConfigScopeTier::Configured),
        ("db-org", ConfigScopeTier::Configured),
        ("environment", ConfigScopeTier::InvokingUser),
        ("cli-config", ConfigScopeTier::InvokingUser),
        ("command-line", ConfigScopeTier::InvokingUser),
    ] {
        all.push(BadgesLayer {
            scope: ScopeRef::new(tag, tier),
            section: toml::from_str("merge-detector-interval = \"15s\"").expect("valid"),
        });
    }
    let resolved = resolve_badges(&all).expect("valid");
    assert_eq!(
        resolved.settings.merge_detector_interval,
        Some(Duration::from_secs(120))
    );
    assert_eq!(
        resolved.settings.merge_detector_lookback,
        Some(Duration::from_secs(60 * 86_400))
    );
    let mut scopes: Vec<&str> =
        resolved.ignored.iter().map(|ignored| ignored.scope.as_str()).collect();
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
            "workspace-file",
        ],
        "{:?}",
        resolved.ignored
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
