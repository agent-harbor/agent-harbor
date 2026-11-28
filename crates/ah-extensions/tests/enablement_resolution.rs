// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX12 verification: the shared **Enablement Resolution** pipeline
//! (`ah_extensions::resolve_enablement`) over the merged `extensions` fragment.
//!
//! These tests assert the real resolution behavior end to end: the base set is
//! the UNION of every scope's enabled keys by construction, the per-task
//! `--with`/`--without` overrides apply after the merge (`--without` winning a
//! tie), the set is clamped by the merge-time pins + the paid-SKU entitlement
//! gate + the pinned disabled-state (surfaced with remediation), the classification
//! routes session-affecting vs `[[ui_plugins]]`-only Extensions, and a database-repo
//! vs in-tree disagreement rides the reform's conflict warning (CFG3).

use ah_extensions::enablement::{ExtensionFacts, resolve_enablement};
use ah_extensions::fragment::ExtensionsFragment;
use ah_extensions::{Extension, InMemoryEntitlementSource};
use config_core::paths::Paths;
use config_core::{Scope, load_all_with_injected};
use tempfile::TempDir;

/// A [`Paths`] pointing only at non-existent files, so the merge draws from the
/// injected database `extensions` fragment layers alone.
fn empty_paths(dir: &TempDir) -> Paths {
    Paths {
        system: dir.path().join("system.toml"),
        user: dir.path().join("user.toml"),
        repo: Some(dir.path().join("repo.toml")),
        repo_user: Some(dir.path().join("repo.user.toml")),
        cli_config: None,
    }
}

fn v(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// Every Extension is a free, session-affecting Extension (the common case for the union
/// / override tests).
fn all_session_free(_name: &str) -> Option<ExtensionFacts> {
    Some(ExtensionFacts {
        affects_sessions: true,
        paid_sku: None,
    })
}

/// The base set is the UNION of every scope's `extensions.<name>.enabled = true` keys
/// by construction (namespace-disjoint per-extra keys accumulate under the general
/// merge — no bespoke union pass), and the per-task `--with`/`--without` apply
/// AFTER the merge with `--without` winning a tie.
#[test]
fn verify_effective_set_is_union_of_scope_keys() {
    let dir = TempDir::new().unwrap();
    let paths = empty_paths(&dir);

    // Each scope enables a DIFFERENT (disjoint) Extension.
    let mut org = ExtensionsFragment::new();
    org.set_enabled("alpha", true);
    let mut team = ExtensionsFragment::new();
    team.set_enabled("bravo", true);
    let mut ws = ExtensionsFragment::new();
    ws.set_enabled("charlie", true);
    let mut repo = ExtensionsFragment::new();
    repo.set_enabled("delta", true);

    let injected = vec![
        org.into_injected_layer(Scope::DbOrg),
        team.into_injected_layer(Scope::DbTeam),
        ws.into_injected_layer(Scope::DbWorkspace),
        repo.into_injected_layer(Scope::DbRepo),
    ];
    let resolved = load_all_with_injected(&paths, None, &injected).unwrap();

    // Per-task overrides: `--with echo,foxtrot` adds two; `--without echo,delta`
    // removes `delta` from the base AND wins the tie on `echo` (requested by both
    // `--with` and `--without`).
    let with = v(&["echo", "foxtrot"]);
    let without = v(&["echo", "delta"]);

    let out = resolve_enablement(
        &resolved.json,
        &with,
        &without,
        all_session_free,
        &InMemoryEntitlementSource::new(),
        Some("acme"),
    );

    // Union by construction (name-sorted base) minus `delta`, plus the surviving
    // `--with foxtrot`; `echo` lost the tie to `--without`.
    assert_eq!(
        out.session_extras,
        v(&["alpha", "bravo", "charlie", "foxtrot"])
    );
    assert!(out.workspace_extras.is_empty());
    assert!(out.disabled.is_empty());
    assert!(out.entitlement_refused.is_empty());
}

/// The resolution is clamped by all three EX12 gates at once: a pinned-`false`
/// Extension never enters the base (a lower scope cannot re-enable it — the pin was
/// applied DURING the merge), an unentitled paid Extension is refused fail-closed, and
/// a pinned `extensions.<name>.disabled = true` Extension is excluded and reported with its
/// remediation.
#[test]
fn verify_resolution_clamped_by_pins_entitlement_and_disabled() {
    let dir = TempDir::new().unwrap();
    let paths = empty_paths(&dir);

    // Org forbids `forbidden` (pinned false), disables+pins `gone` with
    // remediation, and enables the free `ok` and the paid `paidx`.
    let mut org = ExtensionsFragment::new();
    org.set_enabled("forbidden", false)
        .pin_enabled("forbidden")
        .set_enabled("ok", true)
        .set_enabled("paidx", true)
        .set_disabled("gone", true)
        .set_disabled_reason("gone", "removed from the offered catalog")
        .set_remediation_file("gone", "ah-db://acme|team-a/gone")
        .set_disabled_md("gone", "## Gone\nInstall the replacement Extension.")
        .pin_disabled("gone");
    // A higher-precedence repo layer tries to re-enable `forbidden` and to enable
    // `gone` — both must lose to the org pins.
    let mut repo = ExtensionsFragment::new();
    repo.set_enabled("forbidden", true).set_enabled("gone", true);

    let injected = vec![
        org.into_injected_layer(Scope::DbOrg),
        repo.into_injected_layer(Scope::DbRepo),
    ];
    let resolved = load_all_with_injected(&paths, None, &injected).unwrap();

    // Pin held during the merge: `forbidden` stays disabled despite the repo layer.
    assert_eq!(resolved.json["extensions"]["forbidden"]["enabled"], false);

    // `paidx` is paid; the empty entitlement source entitles nothing → refused.
    let classify = |name: &str| -> Option<ExtensionFacts> {
        Some(ExtensionFacts {
            affects_sessions: true,
            paid_sku: (name == "paidx").then(|| "sku-paidx".to_string()),
        })
    };

    let out = resolve_enablement(
        &resolved.json,
        &[],
        &[],
        classify,
        &InMemoryEntitlementSource::new(),
        Some("acme"),
    );

    // Only the free, entitled, non-disabled `ok` survives.
    assert_eq!(out.session_extras, v(&["ok"]));
    // `forbidden` never appears (pinned false during the merge).
    assert!(!out.session_extras.iter().any(|n| n == "forbidden"));

    // The paid Extension is refused fail-closed with its SKU.
    assert_eq!(out.entitlement_refused.len(), 1);
    assert_eq!(out.entitlement_refused[0].name, "paidx");
    assert_eq!(out.entitlement_refused[0].sku, "sku-paidx");
    assert!(out.entitlement_refused[0].reason.contains("not entitled"));

    // The disabled Extension is excluded and surfaced with its remediation (the
    // `remediation-file` markdown, since a remediation file is set).
    assert_eq!(out.disabled.len(), 1);
    assert_eq!(out.disabled[0].name, "gone");
    assert_eq!(
        out.disabled[0].remediation.as_deref(),
        Some("## Gone\nInstall the replacement Extension.")
    );
    assert_eq!(
        out.disabled[0].state.reason.as_deref(),
        Some("removed from the offered catalog")
    );
}

/// An `affects_sessions = true` Extension resolves per-task (session set, responsive
/// to per-task overrides) while a `[[ui_plugins]]`-only (`affects_sessions =
/// false`) Extension resolves per-`(org, workspace)` and is always-on — never in a
/// per-task effective set, and a per-task `--without` cannot remove it. The
/// classification is manifest-derived (EX10's `affects_sessions()` accessor).
#[test]
fn verify_classification_routes_session_vs_workspace() {
    let dir = TempDir::new().unwrap();
    let paths = empty_paths(&dir);

    // A real session-affecting manifest (skills + MCP → affects_sessions = true).
    let session = Extension::from_str(
        r#"
name    = "repo-stats"
version = "1.0.0"
description = "Agent-affecting."
[[skills]]
path = "skills/query.md"
"#,
    )
    .expect("session manifest parses");
    assert!(session.manifest.affects_sessions());

    // A pure [[ui_plugins]]-only manifest → affects_sessions = false.
    let ui_only = Extension::from_str(
        r#"
name    = "stats-panel"
version = "1.0.0"
description = "Workspace surface only."
[[ui_plugins]]
path = "ui/stats-panel"
"#,
    )
    .expect("ui-only manifest parses");
    assert!(!ui_only.manifest.affects_sessions());

    // Both enabled in configuration.
    let mut ws = ExtensionsFragment::new();
    ws.set_enabled("repo-stats", true).set_enabled("stats-panel", true);
    let injected = vec![ws.into_injected_layer(Scope::DbWorkspace)];
    let resolved = load_all_with_injected(&paths, None, &injected).unwrap();

    // Classification is derived from the real manifests via the EX10 accessor.
    let classify = |name: &str| -> Option<ExtensionFacts> {
        match name {
            "repo-stats" => Some(ExtensionFacts::from_manifest(&session.manifest)),
            "stats-panel" => Some(ExtensionFacts::from_manifest(&ui_only.manifest)),
            _ => None,
        }
    };

    // A per-task `--without stats-panel` must NOT remove the always-on workspace
    // surface; it only ever acts on the session partition.
    let out = resolve_enablement(
        &resolved.json,
        &[],
        &v(&["stats-panel"]),
        classify,
        &InMemoryEntitlementSource::new(),
        None,
    );

    // The session-affecting Extension resolves per-task; the UI-only Extension resolves
    // per-(org, workspace) and is always-on.
    assert_eq!(out.session_extras, v(&["repo-stats"]));
    assert_eq!(out.workspace_extras, v(&["stats-panel"]));
    // The UI-only Extension never appears in the per-task (session) set, and the
    // session-only Extension never appears in the workspace set.
    assert!(!out.session_extras.iter().any(|n| n == "stats-panel"));
    assert!(!out.workspace_extras.iter().any(|n| n == "repo-stats"));
}

/// When the database repo `extensions` fragment and the in-tree repo scope set
/// `extensions.<name>.enabled` to DIFFERENT values, the database value wins the
/// ordinary merge (higher precedence) and the disagreement is surfaced as the
/// reform's db-repo-vs-in-tree conflict WARNING (CFG3) — there is no bespoke
/// "database authoritative when present" reconciliation in the resolver.
#[test]
fn verify_db_repo_fragment_wins_over_in_tree_with_warning() {
    let dir = TempDir::new().unwrap();

    // In-tree repo scope config file disables `contested`.
    let repo_toml = dir.path().join("repo.toml");
    std::fs::write(
        &repo_toml,
        "[extensions.contested]\nenabled = false\n[extensions.repo-only]\nenabled = true\n",
    )
    .unwrap();

    let paths = Paths {
        system: dir.path().join("system.toml"),
        user: dir.path().join("user.toml"),
        repo: Some(repo_toml),
        repo_user: Some(dir.path().join("repo.user.toml")),
        cli_config: None,
    };

    // The database repo `extensions` fragment ENABLES `contested` (the disagreement).
    let mut db_repo = ExtensionsFragment::new();
    db_repo.set_enabled("contested", true);
    let injected = vec![db_repo.into_injected_layer(Scope::DbRepo)];

    let resolved = load_all_with_injected(&paths, None, &injected).unwrap();

    // The database repo value wins by ordinary layer precedence (DbRepo > Repo).
    assert_eq!(resolved.json["extensions"]["contested"]["enabled"], true);

    // The disagreement is surfaced as a conflict warning (CFG3), naming the key,
    // the winning database value, the shadowed in-tree value, and the fragment.
    let conflict = resolved
        .conflicts
        .iter()
        .find(|c| c.key == "extensions.contested.enabled")
        .expect("db-repo vs in-tree disagreement is surfaced as a conflict warning");
    assert_eq!(conflict.db_value, serde_json::json!(true));
    assert_eq!(conflict.in_tree_value, serde_json::json!(false));
    assert_eq!(conflict.winning_scope, Scope::DbRepo);
    assert_eq!(conflict.shadowed_scope, Scope::Repo);
    assert_eq!(conflict.fragment.as_deref(), Some("extensions"));

    // The resolver reads the merged base with no config-vs-database reconciliation:
    // `contested` is enabled (database won) and `repo-only` accumulates as a union.
    let out = resolve_enablement(
        &resolved.json,
        &[],
        &[],
        all_session_free,
        &InMemoryEntitlementSource::new(),
        None,
    );
    assert_eq!(out.session_extras, v(&["contested", "repo-only"]));
}

/// `ExtensionFacts::from_store` — the `facts` callback every launch path hands the
/// resolvers — classifies an Extension from its manifest in a real on-disk
/// store, and answers `None` for a name the store lacks and for a manifest that
/// fails to load (the resolvers' conservative session-affecting default).
#[test]
fn verify_facts_from_store_reads_real_manifests() {
    use ah_extensions::store::DirExtensionStore;

    let dir = TempDir::new().unwrap();
    // Outside the TempDir, so the log survives a failing assertion's unwind.
    let log_path = std::env::temp_dir().join(format!(
        "verify_facts_from_store_reads_real_manifests-{}.log",
        std::process::id()
    ));
    let mut log = String::new();
    let root = dir.path().join("store");
    let write = |name: &str, manifest: &str| {
        std::fs::create_dir_all(root.join(name)).unwrap();
        std::fs::write(root.join(name).join("extension.toml"), manifest).unwrap();
    };
    write(
        "repo-stats",
        "name = \"repo-stats\"\nversion = \"1.0.0\"\ndescription = \"A skill.\"\n\
         [[skills]]\npath = \"skills/repo-stats.md\"\n",
    );
    std::fs::create_dir_all(root.join("repo-stats/skills")).unwrap();
    std::fs::write(root.join("repo-stats/skills/repo-stats.md"), "# skill\n").unwrap();
    write("broken", "this is = = not toml\n");
    let store = DirExtensionStore::new(vec![root.clone()]);

    let session = ExtensionFacts::from_store(&store, "repo-stats");
    let missing = ExtensionFacts::from_store(&store, "nowhere");
    let broken = ExtensionFacts::from_store(&store, "broken");
    log.push_str(&format!(
        "session={session:?} (load: {:?})\nmissing={missing:?}\nbroken={broken:?}\n",
        ah_extensions::load_extension(root.join("repo-stats")).err()
    ));
    std::fs::write(&log_path, &log).unwrap();

    assert_eq!(
        session,
        Some(ExtensionFacts {
            affects_sessions: true,
            paid_sku: None
        }),
        "log: {}",
        log_path.display()
    );
    assert_eq!(missing, None, "log: {}", log_path.display());
    assert_eq!(broken, None, "log: {}", log_path.display());
}
