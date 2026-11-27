// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[vcs-activity-metrics]` keys (`specs/Configuration.md`
//! § "`[vcs-activity-metrics]` Section"; `specs/VCS-Activity-Metrics.md`
//! § "Configuration"; milestones VAM-M1 and VAM-M2) are host scope: honoured only from
//! trusted scopes by the policy floor `ah config --explain-security`
//! renders, and read by the daemon only from the system, managed and user
//! files (the shared machine-wide reader, `ah_config_types::host_section`).
//!
//! Configuration is read by the real `config-core` loader from real files in
//! a temporary directory.
//!
//! # Mocks
//!
//! One stand-in, as in `tests/badges.rs`: the workspace-file, database,
//! environment and command-line layers are built in the test rather than
//! loaded, because loading them needs an enrolled workspace, the daemon's
//! database or the process's own environment and argv. They are handed to
//! the same reader with the scope tags and tiers `config-core` gives those
//! layers (`Scope::policy_tag`).

use std::time::Duration;

use ah_config_types::policy_floor::{
    ConfigScopeTier, Constraint, KeyRequest, Monotonicity, ScopeRef, SecurityCriticalKey,
    SecurityValue, SessionPolicy, apply_policy_floor,
};
use ah_config_types::vcs_activity_metrics::{
    ExportSurface, UnresolvedAuthors, VcsActivityMetricsConfig, VcsActivityMetricsLayer,
    resolve_vcs_activity_metrics,
};

/// Every key of the section VAM-M1 and VAM-M2 read, as
/// `specs/Configuration.md` lists them.
const KEYS: [&str; 11] = [
    "vcs-activity-metrics.enabled",
    "vcs-activity-metrics.include-repos",
    "vcs-activity-metrics.exclude-repos",
    "vcs-activity-metrics.max-commits-per-pass",
    "vcs-activity-metrics.min-pass-interval",
    "vcs-activity-metrics.export",
    "vcs-activity-metrics.refresh-interval",
    "vcs-activity-metrics.max-series",
    "vcs-activity-metrics.unresolved-authors",
    "vcs-activity-metrics.include-authors",
    "vcs-activity-metrics.exclude-authors",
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

fn layers(loaded: &Loaded) -> Vec<VcsActivityMetricsLayer> {
    loaded
        .resolved
        .layers
        .iter()
        .filter_map(|layer| {
            VcsActivityMetricsLayer::from_layer_document(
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
fn vam_keys_are_trusted_scopes_only_and_the_section_declares_exactly_them() {
    for dotted in KEYS {
        let key = SecurityCriticalKey::from_dotted(dotted)
            .unwrap_or_else(|| panic!("{dotted} is not a security-critical key"));
        assert_eq!(key.lattice(), Monotonicity::TrustedScopesOnly, "{dotted}");
    }
    let every: VcsActivityMetricsConfig = toml::from_str(
        "enabled = true\ninclude-repos = [\"**\"]\nexclude-repos = []\n\
         max-commits-per-pass = 2000\nmin-pass-interval = \"5m\"\nexport = [\"otlp\"]\n\
         refresh-interval = \"60s\"\nmax-series = 20000\nunresolved-authors = \"email\"\n\
         include-authors = [\"*\"]\nexclude-authors = []",
    )
    .expect("every documented key parses");
    use ah_config_types::host_section::HostSection as _;
    assert_eq!(every.set_keys(), KEYS.to_vec());
}

/// VAM-M1's and VAM-M2's host-scope guard: a repository, a workspace file, a
/// database layer, the environment or a command line can neither switch
/// counting or export on, nor widen what is counted or exported, nor turn
/// the user's `unresolved-authors = "other"` back into emails.
#[test]
fn vam_config_is_read_from_host_files_only() {
    let loaded = load(
        "[vcs-activity-metrics]\nmin-pass-interval = \"10m\"\n",
        "[vcs-activity-metrics]\nexclude-repos = [\"github.com/acme/secret\"]\n\
         unresolved-authors = \"other\"\nexclude-authors = [\"bot@*\"]\n",
        "[vcs-activity-metrics]\nenabled = true\nmin-pass-interval = \"10s\"\n\
         exclude-repos = []\ninclude-repos = [\"**\"]\nexport = [\"otlp\"]\n\
         unresolved-authors = \"email\"\nexclude-authors = []\nmax-series = 1000000\n\
         refresh-interval = \"5s\"\n",
    )
    .expect("the configuration loads");

    // `--explain-security`: the repository's value is ignored and reported;
    // the trusted value stands.
    let (effective, constraint) = floor_row(
        &loaded,
        SecurityCriticalKey::VcsActivityMetricsMinPassInterval,
    );
    assert_eq!(effective, Some(SecurityValue::text("10m")));
    assert!(
        matches!(constraint, Constraint::UntrustedValueIgnored { ref by_scope, trusted_scope: Some(ref trusted) } if by_scope == "repo" && trusted == "system"),
        "{constraint:?}"
    );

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
        all.push(VcsActivityMetricsLayer {
            scope: ScopeRef::new(tag, tier),
            section: toml::from_str(
                "enabled = true\nexclude-repos = []\nexport = [\"otlp\"]\n\
                 unresolved-authors = \"email\"\nexclude-authors = []\ninclude-authors = [\"*\"]",
            )
            .expect("valid"),
        });
    }
    let resolved = resolve_vcs_activity_metrics(&all).expect("valid");
    // Counting stays off (its default) and the user's exclusion stands.
    assert_eq!(resolved.settings.enabled, None);
    assert_eq!(
        resolved.settings.exclude_repos.as_deref(),
        Some(&["github.com/acme/secret".to_string()][..])
    );
    assert_eq!(resolved.settings.include_repos, None);
    assert_eq!(
        resolved.settings.min_pass_interval,
        Some(Duration::from_secs(600))
    );
    // Export stays off; the user's author choices stand.
    assert_eq!(resolved.settings.export, None);
    assert_eq!(
        resolved.settings.unresolved_authors,
        Some(UnresolvedAuthors::Other)
    );
    assert_eq!(
        resolved.settings.exclude_authors.as_deref(),
        Some(&["bot@*".to_string()][..])
    );
    assert_eq!(resolved.settings.include_authors, None);
    assert_eq!(resolved.settings.max_series, None);
    assert_eq!(resolved.settings.refresh_interval, None);
    assert!(
        resolved
            .ignored
            .iter()
            .any(|ignored| ignored.scope == "repo" && ignored.key == "vcs-activity-metrics.export")
    );
    // The user's own file turns export on.
    let loaded = load("", "[vcs-activity-metrics]\nexport = [\"otlp\"]\n", "").expect("loads");
    let own = resolve_vcs_activity_metrics(&layers(&loaded)).expect("valid");
    assert_eq!(own.settings.export, Some(vec![ExportSurface::Otlp]));
    let mut scopes: Vec<&str> =
        resolved.ignored.iter().map(|ignored| ignored.scope.as_str()).collect();
    scopes.sort_unstable();
    scopes.dedup();
    assert_eq!(
        scopes,
        vec![
            "cli-config",
            "command-line",
            "db-org",
            "db-workspace",
            "environment",
            "repo",
            "workspace-file",
        ],
        "{:?}",
        resolved.ignored
    );
    assert!(
        resolved
            .ignored
            .iter()
            .any(|ignored| ignored.scope == "repo" && ignored.key == "vcs-activity-metrics.enabled")
    );
}

#[test]
fn vam_values_are_checked_where_the_user_writes_them() {
    for user in [
        "[vcs-activity-metrics]\nenabled = \"yes\"\n",
        "[vcs-activity-metrics]\nforge-import = true\n",
        "[vcs-activity-metrics]\nexport = [\"textfile\"]\n",
    ] {
        assert!(load("", user, "").is_err(), "{user} must not load");
    }
    for (user, key) in [
        (
            "[vcs-activity-metrics]\nmin-pass-interval = \"1s\"\n",
            "vcs-activity-metrics.min-pass-interval",
        ),
        (
            "[vcs-activity-metrics]\nexclude-repos = [\"\"]\n",
            "vcs-activity-metrics.exclude-repos",
        ),
        (
            "[vcs-activity-metrics]\nexport = [\"prometheus\"]\n",
            "vcs-activity-metrics.export",
        ),
        (
            "[vcs-activity-metrics]\nrefresh-interval = \"10m\"\n",
            "vcs-activity-metrics.refresh-interval",
        ),
    ] {
        let loaded = load("", user, "").expect("schema-valid");
        let error = resolve_vcs_activity_metrics(&layers(&loaded)).expect_err(user);
        assert_eq!(error.key, key);
    }
}
