// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[repository-fetcher]` keys are refused from repository and workspace
//! scopes (`specs/Repository-State-Fetcher.md` § "Configuration",
//! `specs/Configuration.md` § "`[repository-fetcher]` Section" and § "Key
//! scopes"; RSF-M1 stage 4, `repository_fetcher_keys_are_refused_from_repository_scope`;
//! CKS-M1).
//!
//! A repository's `.agents/config.toml` ranks above the user's own file, so
//! without the rule a cloned repository could switch the user's background
//! fetching off, widen what it fetches or point its mirrors at another
//! location. Every key is `host` scope: the real `config-core` loader removes
//! a value any layer but the system, managed and user files set (a
//! repository's file, a workspace file at any revision, a database layer, the
//! environment, `--config`, the command line), records it, and the daemon's
//! own reader (`resolve_repository_fetcher`) sees only what is left. The
//! REST server's TOML half (and its multi-tenant refusal of
//! `reprobuild-clones`) is `ah-rest-server`'s
//! `tests/repository_fetcher_config.rs`, since this crate cannot depend on
//! the server.
//!
//! No mocks: files are real files in a temporary directory; the workspace
//! file is handed to the loader as the workspace-source resolver hands it
//! (its bytes, the revision they are, the enrollment), and the database,
//! environment, `--config` and command-line layers are injected at their
//! scopes as the daemon's fragments store and the CLI inject theirs.

use std::collections::BTreeSet;
use std::time::Duration;

use ah_config_types::policy_floor::{
    Constraint, KeyRequest, Monotonicity, ScopeRef, SecurityCriticalKey, SecurityValue,
    SessionPolicy, apply_policy_floor,
};
use ah_config_types::repository_fetcher::{
    FetcherMirrorLocation, RepositoryFetcherConfig, RepositoryFetcherLayer,
    resolve_repository_fetcher,
};
use config_core::workspace_file::{
    EnrolledSource, LoadedRevision, SourceLocator, SourceRevision, WORKSPACE_FILE_PATH,
    WorkspaceFileLayer,
};
use config_core::{InjectedLayer, Scope};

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
    load_with(system, user, repo, None, &[])
}

/// [`load`] with a workspace file and injected layers too.
fn load_with(
    system: Option<&str>,
    user: &str,
    repo: &str,
    workspace: Option<WorkspaceFileLayer>,
    injected: &[InjectedLayer],
) -> Result<Loaded, LoadError> {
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
    let resolved = config_core::load_all_with_workspace_file(
        &paths,
        None,
        injected,
        workspace.as_ref(),
        config_core::FileLayerPolicy::RejectInvalid,
    )?;
    Ok(Loaded {
        _dir: dir,
        resolved,
    })
}

const ENROLLED: &str = "0123456789abcdef0123456789abcdef01234567";

/// A workspace file of `text` in a workspace enrolled at [`ENROLLED`]:
/// loaded at that commit when `enrolled`, as uncommitted bytes otherwise.
fn workspace_file(text: &str, enrolled: bool) -> WorkspaceFileLayer {
    let locator = SourceLocator {
        repository: ".".to_string(),
        path: WORKSPACE_FILE_PATH.to_string(),
    };
    let revision = SourceRevision::parse(ENROLLED).expect("a full commit id");
    WorkspaceFileLayer {
        locator: locator.clone(),
        origin: "/workspace/.agents/workspace.toml".to_string(),
        contents: text.to_string(),
        loaded_revision: if enrolled {
            LoadedRevision::Commit(revision.clone())
        } else {
            LoadedRevision::Uncommitted
        },
        enrolled: Some(EnrolledSource { locator, revision }),
    }
}

/// The `(key, scope)` of every value the loader refused by scope.
fn refused(loaded: &Loaded) -> BTreeSet<(String, &'static str)> {
    loaded
        .resolved
        .provenance
        .scope_refusals
        .iter()
        .map(|refusal| (refusal.key.clone(), refusal.scope.policy_tag()))
        .collect()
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

    // 1. The loader refuses the repository's values by scope, before the
    //    floor: `--explain-security` sees only the trusted values.
    let (effective, constraint) = floor_row(&loaded, SecurityCriticalKey::RepositoryFetcherEnabled);
    assert_eq!(effective, None, "no layer the daemon reads set enabled");
    assert!(
        !matches!(constraint, Constraint::UntrustedValueIgnored { .. }),
        "the repository's value never reached the floor: {constraint:?}"
    );
    let (effective, _) = floor_row(&loaded, SecurityCriticalKey::RepositoryFetcherInterval);
    assert_eq!(effective, Some(SecurityValue::text("2m")));
    let (effective, _) = floor_row(&loaded, SecurityCriticalKey::RepositoryFetcherExclude);
    assert_eq!(
        effective,
        Some(SecurityValue::list(["github.com/private-org/*"])),
        "a repository cannot clear the user's exclusions"
    );
    let (effective, _) = floor_row(
        &loaded,
        SecurityCriticalKey::RepositoryFetcherMirrorLocation,
    );
    assert_eq!(effective, None);

    // 2. The daemon's reader: the system and user values apply, nothing of the
    //    repository's does, and each refused value is recorded.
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
    let expected: BTreeSet<(String, &str)> = [
        "repository-fetcher.enabled",
        "repository-fetcher.interval",
        "repository-fetcher.exclude",
        "repository-fetcher.mirror-location",
        "repository-fetcher.reprobuild-clones-root",
    ]
    .into_iter()
    .map(|key| (key.to_string(), "repo"))
    .collect();
    assert_eq!(refused(&loaded), expected);
}

#[test]
fn workspace_and_database_layers_are_not_read_by_the_daemon() {
    // A workspace file at its enrolled revision and at another, and the
    // database, environment, `--config` and command-line layers: none of
    // them is the user's own file, and none admits the section.
    let other = serde_json::json!({
        "repository-fetcher": { "enabled": false, "mirror-location": "daemon" }
    });
    let injected: Vec<InjectedLayer> = [
        Scope::DbOrg,
        Scope::DbWorkspace,
        Scope::Env,
        Scope::CliConfig,
        Scope::Flags,
    ]
    .into_iter()
    .map(|scope| InjectedLayer::new(scope, other.clone()))
    .collect();
    for enrolled in [true, false] {
        let loaded = load_with(
            None,
            "[repository-fetcher]\nmirror-location = \"reprobuild-clones\"\n",
            "",
            Some(workspace_file(
                "[repository-fetcher]\nenabled = false\nmirror-location = \"daemon\"\n",
                enrolled,
            )),
            &injected,
        )
        .expect("loads");
        let resolved = resolve_repository_fetcher(&layers(&loaded)).expect("valid");
        assert_eq!(resolved.settings.enabled, None, "enrolled: {enrolled}");
        assert_eq!(
            resolved.settings.mirror_location,
            Some(FetcherMirrorLocation::ReprobuildClones),
            "the user's choice stands (enrolled: {enrolled})"
        );
        let scopes: BTreeSet<&str> = refused(&loaded).into_iter().map(|(_, scope)| scope).collect();
        assert_eq!(
            scopes,
            [
                "workspace-file",
                "db-org",
                "db-workspace",
                "environment",
                "cli-config",
                "command-line"
            ]
            .into(),
            "enrolled: {enrolled}"
        );
        assert_eq!(
            loaded.resolved.provenance.scope_refusals.len(),
            12,
            "two keys from each of six layers"
        );
    }
}

/// A malformed value in a layer the daemon does not read is removed with
/// that layer's other values of the section, not refused: a repository
/// cannot stop the user's fetcher by writing nonsense.
#[test]
fn a_repositorys_malformed_value_does_not_stop_the_daemons_fetcher() {
    let loaded = load(
        None,
        "[repository-fetcher]\nfetch-timeout = \"5m\"\n",
        "[repository-fetcher]\nfetch-timeout = \"0\"\n",
    )
    .expect("loads");
    let resolved = resolve_repository_fetcher(&layers(&loaded)).expect("the user's value stands");
    assert_eq!(
        resolved.settings.fetch_timeout,
        Some(Duration::from_secs(300))
    );
    assert_eq!(
        refused(&loaded),
        [("repository-fetcher.fetch-timeout".to_string(), "repo")].into()
    );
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
