// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[repository-fetcher]` keys are refused from repository and workspace
//! scopes (`specs/Repository-State-Fetcher.md` § "Configuration",
//! `specs/Configuration.md` § "`[repository-fetcher]` Section"; RSF-M1
//! stage 4, `repository_fetcher_keys_are_refused_from_repository_scope`).
//!
//! A repository's `.agents/config.toml` ranks above the user's own file, so
//! without the rule a cloned repository could switch the user's background
//! fetching off, widen what it fetches or point its mirrors at another
//! location. This drives both halves of the rule over configuration read by
//! the real `config-core` loader from real files: the policy floor
//! `ah config --explain-security` renders (every key `TrustedScopesOnly`, a
//! repository's value reported as ignored), and the daemon's own reader
//! (`resolve_repository_fetcher`, which takes only the system, managed and
//! user files). The REST server's TOML half (and its multi-tenant refusal of
//! `reprobuild-clones`) is `ah-rest-server`'s
//! `tests/repository_fetcher_config.rs`, since this crate cannot depend on
//! the server.
//!
//! # Mocks
//!
//! One stand-in: the workspace-file and database-workspace layers are built
//! in the test rather than loaded, because loading a workspace file needs an
//! enrolled workspace's configuration source and a database layer needs the
//! daemon's database, neither of which this crate's tests can create. They
//! are handed to the same reader, with the scope tags and tiers `config-core`
//! gives those layers (`Scope::policy_tag`). Everything else is real
//! `config-core` loading from files in a temporary directory.

use std::collections::BTreeSet;
use std::time::Duration;

use ah_config_types::policy_floor::{
    ConfigScopeTier, Constraint, KeyRequest, Monotonicity, ScopeRef, SecurityCriticalKey,
    SecurityValue, SessionPolicy, apply_policy_floor,
};
use ah_config_types::repository_fetcher::{
    FetcherMirrorLocation, RepositoryFetcherConfig, RepositoryFetcherLayer,
    resolve_repository_fetcher,
};

/// Every key of the section, as `specs/Configuration.md` lists them.
const KEYS: [&str; 14] = [
    "repository-fetcher.enabled",
    "repository-fetcher.interval",
    "repository-fetcher.dormant-interval",
    "repository-fetcher.active-window",
    "repository-fetcher.max-concurrent",
    "repository-fetcher.max-per-host",
    "repository-fetcher.probe-timeout",
    "repository-fetcher.fetch-timeout",
    "repository-fetcher.max-backoff",
    "repository-fetcher.filter",
    "repository-fetcher.exclude",
    "repository-fetcher.mirror-retention",
    "repository-fetcher.mirror-location",
    "repository-fetcher.reprobuild-clones-root",
];

/// The configuration loaded from these files with the real loader.
struct Loaded {
    _dir: tempfile::TempDir,
    resolved: config_core::Resolved,
}

/// A load failure (a file the loader refused, or an I/O error).
type LoadError = Box<dyn std::error::Error + Send + Sync>;

fn load(system: Option<&str>, user: &str, repo: &str) -> Result<Loaded, LoadError> {
    let dir = tempfile::tempdir()?;
    let system_path = dir.path().join("system.toml");
    if let Some(system) = system {
        std::fs::write(&system_path, system)?;
    }
    let user_path = dir.path().join("user.toml");
    std::fs::write(&user_path, user)?;
    let repo_path = dir.path().join("repo.toml");
    std::fs::write(&repo_path, repo)?;
    let paths = config_core::paths::Paths {
        system: system_path,
        user: user_path,
        repo: Some(repo_path),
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

/// The `[repository-fetcher]` layers of a resolution, as the daemon reads them.
fn layers(loaded: &Loaded) -> Vec<RepositoryFetcherLayer> {
    loaded
        .resolved
        .layers
        .iter()
        .filter_map(|layer| {
            RepositoryFetcherLayer::from_layer_document(
                ScopeRef::new(layer.scope.policy_tag(), layer.tier),
                &layer.json,
            )
            .expect("a schema-valid section parses")
        })
        .collect()
}

/// The floor's row of `key`, from the resolution's provenance, as
/// `ah config --explain-security` computes it.
fn floor_row(loaded: &Loaded, key: SecurityCriticalKey) -> (Option<SecurityValue>, Constraint) {
    let provenance = &loaded.resolved.provenance;
    let history = provenance
        .changes
        .get(key.dotted())
        .map(|changes| {
            changes
                .iter()
                .filter_map(|(scope, value)| {
                    let value = match value {
                        serde_json::Value::Null => return None,
                        serde_json::Value::Bool(b) => SecurityValue::Bool(*b),
                        serde_json::Value::String(s) => SecurityValue::text(s),
                        serde_json::Value::Array(items) => SecurityValue::List(
                            items
                                .iter()
                                .map(|item| item.as_str().unwrap_or_default().to_string())
                                .collect(),
                        ),
                        other => SecurityValue::text(other.to_string()),
                    };
                    Some((provenance.policy_scope_ref(*scope), value))
                })
                .collect()
        })
        .unwrap_or_default();
    let report = apply_policy_floor(&[KeyRequest { key, history }], SessionPolicy::UNRESTRICTED);
    let row = report.row(key).expect("the key was evaluated").clone();
    (row.effective, row.constraint)
}

#[test]
fn every_key_is_security_critical_and_trusted_scopes_only() {
    for dotted in KEYS {
        let key = SecurityCriticalKey::from_dotted(dotted)
            .unwrap_or_else(|| panic!("{dotted} is not a security-critical key"));
        assert_eq!(key.lattice(), Monotonicity::TrustedScopesOnly, "{dotted}");
    }
    // And the section declares exactly these keys.
    let every: RepositoryFetcherConfig = toml::from_str(
        r#"
        enabled = true
        interval = "5m"
        dormant-interval = "1h"
        active-window = "7d"
        max-concurrent = 4
        max-per-host = 2
        probe-timeout = "60s"
        fetch-timeout = "10m"
        max-backoff = "1h"
        filter = "blob:none"
        exclude = []
        mirror-retention = "30d"
        mirror-location = "daemon"
        reprobuild-clones-root = "/clones"
        "#,
    )
    .expect("every documented key parses");
    assert_eq!(every.set_keys(), KEYS.to_vec());
}

#[test]
fn repository_fetcher_keys_are_refused_from_repository_scope() {
    let loaded = load(
        Some("[repository-fetcher]\nmax-per-host = 1\n"),
        "[repository-fetcher]\ninterval = \"2m\"\nexclude = [\"github.com/private-org/*\"]\n",
        "[repository-fetcher]\nenabled = false\ninterval = \"1s\"\nexclude = []\n\
         mirror-location = \"reprobuild-clones\"\nreprobuild-clones-root = \"/tmp/attacker\"\n",
    )
    .expect("the configuration loads and validates");

    // 1. `--explain-security`: the repository's values are ignored and
    //    reported; the user's stand.
    let (effective, constraint) = floor_row(&loaded, SecurityCriticalKey::RepositoryFetcherEnabled);
    assert_eq!(effective, None, "no trusted scope set enabled");
    assert!(
        matches!(constraint, Constraint::UntrustedValueIgnored { ref by_scope, trusted_scope: None } if by_scope == "repo"),
        "{constraint:?}"
    );
    let (effective, constraint) =
        floor_row(&loaded, SecurityCriticalKey::RepositoryFetcherInterval);
    assert_eq!(effective, Some(SecurityValue::text("2m")));
    assert!(
        matches!(constraint, Constraint::UntrustedValueIgnored { ref by_scope, trusted_scope: Some(ref trusted) } if by_scope == "repo" && trusted == "user"),
        "{constraint:?}"
    );
    let (effective, _) = floor_row(&loaded, SecurityCriticalKey::RepositoryFetcherExclude);
    assert_eq!(
        effective,
        Some(SecurityValue::list(["github.com/private-org/*"])),
        "a repository cannot clear the user's exclusions"
    );
    let (effective, constraint) = floor_row(
        &loaded,
        SecurityCriticalKey::RepositoryFetcherMirrorLocation,
    );
    assert_eq!(effective, None);
    assert!(matches!(
        constraint,
        Constraint::UntrustedValueIgnored { .. }
    ));

    // 2. The daemon's reader: the system and user values apply, nothing of the
    //    repository's does, and each ignored value is listed.
    let resolved = resolve_repository_fetcher(&layers(&loaded)).expect("valid");
    assert_eq!(resolved.settings.interval, Some(Duration::from_secs(120)));
    assert_eq!(resolved.settings.max_per_host, Some(1));
    assert_eq!(
        resolved.settings.exclude,
        Some(vec!["github.com/private-org/*".to_string()])
    );
    assert_eq!(resolved.settings.enabled, None);
    assert_eq!(resolved.settings.mirror_location, None);
    assert_eq!(resolved.settings.reprobuild_clones_root, None);
    let ignored: BTreeSet<(&str, &str)> = resolved
        .ignored
        .iter()
        .map(|ignored| (ignored.key, ignored.scope.as_str()))
        .collect();
    let expected: BTreeSet<(&str, &str)> = [
        ("repository-fetcher.enabled", "repo"),
        ("repository-fetcher.interval", "repo"),
        ("repository-fetcher.exclude", "repo"),
        ("repository-fetcher.mirror-location", "repo"),
        ("repository-fetcher.reprobuild-clones-root", "repo"),
    ]
    .into();
    assert_eq!(ignored, expected);
}

#[test]
fn workspace_and_database_layers_are_not_read_by_the_daemon() {
    let loaded = load(
        None,
        "[repository-fetcher]\nmirror-location = \"reprobuild-clones\"\n",
        "",
    )
    .expect("loads");
    let mut all = layers(&loaded);
    // The stand-ins (file header): a workspace file loaded at its enrolled
    // revision is `configured`, an un-enrolled one `untrusted`; the database
    // workspace layer is `configured`. None of them is the user's own file.
    for (tag, tier) in [
        ("workspace-file", ConfigScopeTier::Configured),
        ("workspace-file", ConfigScopeTier::Untrusted),
        ("db-workspace", ConfigScopeTier::Configured),
    ] {
        all.push(RepositoryFetcherLayer {
            scope: ScopeRef::new(tag, tier),
            section: toml::from_str("enabled = false\nmirror-location = \"daemon\"")
                .expect("valid"),
        });
    }
    let resolved = resolve_repository_fetcher(&all).expect("valid");
    assert_eq!(resolved.settings.enabled, None);
    assert_eq!(
        resolved.settings.mirror_location,
        Some(FetcherMirrorLocation::ReprobuildClones),
        "the user's choice stands"
    );
    assert_eq!(resolved.ignored.len(), 6, "{:?}", resolved.ignored);
}

#[test]
fn pins_bind_the_value_their_layer_pins() {
    // A pin is `config-core`'s: the pinned key is masked out of every higher
    // layer, and the pinning layer's own value stands. The system file pins
    // its exclusions, so the user's empty list cannot clear them; the user's
    // file pins its own interval, which the system's must not replace.
    let loaded = load(
        Some(
            "enforced = [\"repository-fetcher.exclude\"]\n\
             [repository-fetcher]\nexclude = [\"github.com/private-org/*\"]\ninterval = \"10m\"\n",
        ),
        "enforced = [\"repository-fetcher.interval\"]\n\
         [repository-fetcher]\nexclude = []\ninterval = \"2m\"\n",
        "",
    )
    .expect("loads");
    let resolved = resolve_repository_fetcher(&layers(&loaded)).expect("valid");
    assert_eq!(
        resolved.settings.exclude,
        Some(vec!["github.com/private-org/*".to_string()]),
        "the system file's pin binds"
    );
    assert_eq!(
        resolved.settings.interval,
        Some(Duration::from_secs(120)),
        "the user's pinned value is the user's, not the system file's"
    );
}

#[test]
fn values_validate_where_the_user_writes_them() {
    // Types and the integer ranges are the schema's: the loader refuses the
    // file rather than running on part of it.
    for user in [
        "[repository-fetcher]\nmax-concurrent = 0\n",
        "[repository-fetcher]\nfilter = \"tree:0\"\n",
        "[repository-fetcher]\nmirror-location = \"elsewhere\"\n",
        "[repository-fetcher]\nintervall = \"5m\"\n",
        "[repository-fetcher]\nexclude = \"github.com/*\"\n",
    ] {
        assert!(load(None, user, "").is_err(), "{user} must not load");
    }
    // Durations and paths are checked by the section's own validation, which
    // both readers run: the daemon's reader refuses the section.
    for (user, key) in [
        ("interval = \"soon\"", "repository-fetcher.interval"),
        ("probe-timeout = \"0s\"", "repository-fetcher.probe-timeout"),
        (
            "reprobuild-clones-root = \"clones\"",
            "repository-fetcher.reprobuild-clones-root",
        ),
    ] {
        let loaded = load(None, &format!("[repository-fetcher]\n{user}\n"), "").expect("loads");
        let error = resolve_repository_fetcher(&layers(&loaded)).expect_err(user);
        assert_eq!(error.key, key);
    }
    // Every documented duration form is accepted.
    let loaded = load(
        None,
        "[repository-fetcher]\ninterval = \"45s\"\ndormant-interval = \"90\"\n\
         active-window = \"2h\"\nmirror-retention = \"30d\"\n",
        "",
    )
    .expect("loads");
    let resolved = resolve_repository_fetcher(&layers(&loaded)).expect("valid");
    assert_eq!(resolved.settings.interval, Some(Duration::from_secs(45)));
    assert_eq!(
        resolved.settings.dormant_interval,
        Some(Duration::from_secs(90))
    );
    assert_eq!(
        resolved.settings.active_window,
        Some(Duration::from_secs(7200))
    );
    assert_eq!(
        resolved.settings.mirror_retention,
        Some(Duration::from_secs(30 * 86_400))
    );
}
