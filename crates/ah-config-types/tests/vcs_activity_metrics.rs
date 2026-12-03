// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[vcs-activity-metrics]` keys (`specs/Configuration.md`
//! § "`[vcs-activity-metrics]` Section"; `specs/VCS-Activity-Metrics.md`
//! § "Configuration"; milestones VAM-M1 to VAM-M4) are host scope: honoured only from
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
    ConfigScopeTier, Constraint, KeyClass, KeyRequest, Monotonicity, ScopeRef, SecurityCriticalKey,
    SecurityValue, SessionPolicy, apply_policy_floor, classify_key,
};
use ah_config_types::vcs_activity_metrics::{
    ExportSurface, UnresolvedAuthors, VcsActivityMetricsConfig, VcsActivityMetricsLayer,
    resolve_vcs_activity_metrics,
};

/// Every key of the section VAM-M1 to VAM-M4 read, as
/// `specs/Configuration.md` lists them (the `authors` tables as their one
/// templated key).
const KEYS: [&str; 20] = [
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
    "vcs-activity-metrics.authors.*",
    "vcs-activity-metrics.forge-import",
    "vcs-activity-metrics.forge-import-max-requests",
    "vcs-activity-metrics.forge-import-github-api-url",
    "vcs-activity-metrics.forge-import-github-token-env",
    "vcs-activity-metrics.forge-import-github-token-file",
    "vcs-activity-metrics.forge-import-gitlab-api-url",
    "vcs-activity-metrics.forge-import-gitlab-token-env",
    "vcs-activity-metrics.forge-import-gitlab-token-file",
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
         include-authors = [\"*\"]\nexclude-authors = []\n\
         forge-import = true\nforge-import-max-requests = 100\n\
         forge-import-github-api-url = \"https://api.github.com\"\n\
         forge-import-github-token-env = \"GH_IMPORT\"\n\
         forge-import-github-token-file = \"/t\"\n\
         forge-import-gitlab-api-url = \"https://gitlab.com/api/v4\"\n\
         forge-import-gitlab-token-env = \"GL_IMPORT\"\n\
         forge-import-gitlab-token-file = \"/t\"\n\
         [authors.zahary]\ndisplay-name = \"Zahary\"\nemails = [\"z@example.com\"]\n\
         openpgp-keys = [\"79382D0B41C919BA\"]\n\
         ssh-keys = [\"SHA256:6ETA5mcqxLoF4kKOUNva6H7SW823AcZ12RHaN/D3kKM\"]\n\
         forge-accounts = [\"github:12345\"]",
    )
    .expect("every documented key parses");
    use ah_config_types::host_section::HostSection as _;
    assert_eq!(every.set_keys(), KEYS.to_vec());
    // Every concrete path under an author's table is the templated key.
    for path in [
        "vcs-activity-metrics.authors.zahary",
        "vcs-activity-metrics.authors.zahary.emails",
        "vcs-activity-metrics.authors.z.k.ssh-keys",
    ] {
        assert_eq!(
            classify_key(path),
            KeyClass::SecurityCritical(SecurityCriticalKey::VcsActivityMetricsAuthors),
            "{path}"
        );
    }
    assert_eq!(
        classify_key("vcs-activity-metrics.authors."),
        KeyClass::OrdinaryPreference
    );
}

/// VAM-M3's host-scope guard on the registry's configuration source: a
/// repository, a workspace file, a database layer, the environment or a
/// command line can neither add an author, nor claim the user's email or
/// signing key for an author of its choosing, nor take a feature away from
/// the user's own author. The user's tables replace the system file's
/// author by author.
#[test]
fn vam_authors_are_read_from_host_files_only() {
    let loaded = load(
        "[vcs-activity-metrics.authors.ops]\nemails = [\"ops@example.com\"]\n\
         [vcs-activity-metrics.authors.zahary]\nemails = [\"old@example.com\"]\n",
        "[vcs-activity-metrics.authors.zahary]\ndisplay-name = \"Zahary\"\n\
         emails = [\"zahary@example.com\"]\n\
         ssh-keys = [\"SHA256:6ETA5mcqxLoF4kKOUNva6H7SW823AcZ12RHaN/D3kKM\"]\n",
        "[vcs-activity-metrics.authors.intruder]\nemails = [\"zahary@example.com\"]\n\
         ssh-keys = [\"SHA256:6ETA5mcqxLoF4kKOUNva6H7SW823AcZ12RHaN/D3kKM\"]\n\
         [vcs-activity-metrics.authors.zahary]\nemails = []\n",
    )
    .expect("the configuration loads");
    let mut all = layers(&loaded);
    for (tag, tier) in [
        ("workspace-file", ConfigScopeTier::Configured),
        ("db-workspace", ConfigScopeTier::Configured),
        ("db-org", ConfigScopeTier::Configured),
        ("environment", ConfigScopeTier::InvokingUser),
        ("command-line", ConfigScopeTier::InvokingUser),
    ] {
        all.push(VcsActivityMetricsLayer {
            scope: ScopeRef::new(tag, tier),
            section: toml::from_str(
                "[authors.intruder]\nemails = [\"zahary@example.com\"]\n\
                 [authors.zahary]\nemails = []",
            )
            .expect("valid"),
        });
    }
    let resolved = resolve_vcs_activity_metrics(&all).expect("valid");
    let authors = resolved.settings.authors.expect("the host files' authors");
    let keys: Vec<&str> = authors.iter().map(|author| author.key.as_str()).collect();
    assert_eq!(keys, vec!["ops", "zahary"]);
    assert_eq!(authors[1].emails, vec!["zahary@example.com".to_string()]);
    assert_eq!(
        authors[1].ssh_keys,
        vec!["SHA256:6ETA5mcqxLoF4kKOUNva6H7SW823AcZ12RHaN/D3kKM".to_string()]
    );
    assert_eq!(authors[1].display_name.as_deref(), Some("Zahary"));
    let mut scopes: Vec<&str> = resolved
        .ignored
        .iter()
        .filter(|ignored| ignored.key == "vcs-activity-metrics.authors.*")
        .map(|ignored| ignored.scope.as_str())
        .collect();
    scopes.sort_unstable();
    assert_eq!(
        scopes,
        vec![
            "command-line",
            "db-org",
            "db-workspace",
            "environment",
            "repo",
            "workspace-file"
        ]
    );
    assert_eq!(
        SecurityCriticalKey::VcsActivityMetricsAuthors.lattice(),
        Monotonicity::TrustedScopesOnly
    );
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
         refresh-interval = \"5s\"\nforge-import = true\n\
         forge-import-github-api-url = \"http://127.0.0.1:9\"\n\
         forge-import-github-token-env = \"REPO_CHOSEN\"\n",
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
                 unresolved-authors = \"email\"\nexclude-authors = []\ninclude-authors = [\"*\"]\n\
                 forge-import = true\nforge-import-max-requests = 5000\n\
                 forge-import-gitlab-api-url = \"https://gitlab.example.test\"\n\
                 forge-import-gitlab-token-file = \"/home/someone/.ssh/id_ed25519\"",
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
    // VAM-M4: no other layer turns the forge import on, points it elsewhere
    // or chooses which variable or file is sent as a token.
    assert_eq!(resolved.settings.forge_import, None);
    assert_eq!(resolved.settings.forge_import_max_requests, None);
    assert_eq!(resolved.settings.forge_import_github, Default::default());
    assert_eq!(resolved.settings.forge_import_gitlab, Default::default());
    assert!(resolved.ignored.iter().any(|ignored| {
        ignored.scope == "repo"
            && ignored.key == "vcs-activity-metrics.forge-import-github-token-env"
    }));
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
        "[vcs-activity-metrics]\nforge-import = \"yes\"\n",
        "[vcs-activity-metrics]\nforge-import-github-token = \"inline\"\n",
        "[vcs-activity-metrics]\nexport = [\"textfile\"]\n",
        "[vcs-activity-metrics.authors.z]\nemail = [\"z@x.io\"]\n",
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
        (
            "[vcs-activity-metrics.authors.z]\nssh-keys = [\"MD5:00\"]\n",
            "vcs-activity-metrics.authors.z.ssh-keys",
        ),
        (
            "[vcs-activity-metrics]\nforge-import-github-api-url = \"http://api.github.com\"\n",
            "vcs-activity-metrics.forge-import-github-api-url",
        ),
        (
            "[vcs-activity-metrics]\nforge-import-gitlab-token-file = \"token\"\n",
            "vcs-activity-metrics.forge-import-gitlab-token-file",
        ),
    ] {
        let loaded = load("", user, "").expect("schema-valid");
        let error = resolve_vcs_activity_metrics(&layers(&loaded)).expect_err(user);
        assert_eq!(error.key, key);
    }
}
