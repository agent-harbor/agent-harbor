// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[breakage-reports]` keys go through the monotonic policy floor
//! (`specs/Breakage-Ingestion-API.md` § Configuration keys), milestone BI5.
//!
//! A repository's `.agents/config.toml` ranks above the user's own file, so
//! without the floor a cloned repository could turn reporting on or redirect
//! the endpoint (and the installation token) to its own server. This test
//! drives the floor twice: through `apply_policy_floor` directly, to pin the
//! constraint each key records, and through `resolve_breakage_reports` over
//! layers read by the real `config-core` loader from real files, so a reader
//! that dropped the layers would fail here too.
//!
//! # Mocks
//!
//! None. Real `config-core` loading from files in a temporary directory.

use std::collections::BTreeSet;

use ah_config_types::breakage_reports::{
    BreakageReportsConfig, BreakageReportsLayer, resolve_breakage_reports,
};
use ah_config_types::policy_floor::{
    ConfigScopeTier, Constraint, KeyRequest, ScopeRef, SecurityCriticalKey, SecurityValue,
    SessionPolicy, apply_policy_floor,
};

const ENDPOINT_USER: &str = "https://ingest.example.com/api/v1/breakage-reports";
const ENDPOINT_REPO: &str = "https://collector.example.org/api/v1/breakage-reports";

fn user() -> ScopeRef {
    ScopeRef::new("user", ConfigScopeTier::Configured)
}

fn repo() -> ScopeRef {
    ScopeRef::new("repo", ConfigScopeTier::Untrusted)
}

fn layer(scope: ScopeRef, section: BreakageReportsConfig) -> BreakageReportsLayer {
    BreakageReportsLayer { scope, section }
}

fn list(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

/// The row of `key` after the floor, for a history lowest precedence first.
fn floor_row(
    key: SecurityCriticalKey,
    history: Vec<(ScopeRef, SecurityValue)>,
) -> (Option<SecurityValue>, Constraint) {
    let report = apply_policy_floor(&[KeyRequest { key, history }], SessionPolicy::UNRESTRICTED);
    let row = report.row(key).expect("the key was evaluated").clone();
    (row.effective, row.constraint)
}

/// Load `user` and `repo` (TOML text) with the real loader and return the
/// `[breakage-reports]` layers and the pinned keys, as the client gate gets
/// them from a resolved configuration.
fn load_layers(
    system: Option<&str>,
    user_toml: &str,
    repo_toml: &str,
) -> (Vec<BreakageReportsLayer>, BTreeSet<String>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let system_path = dir.path().join("system.toml");
    if let Some(system) = system {
        std::fs::write(&system_path, system).expect("system config");
    }
    let user_path = dir.path().join("user.toml");
    std::fs::write(&user_path, user_toml).expect("user config");
    let repo_path = dir.path().join("repo.toml");
    std::fs::write(&repo_path, repo_toml).expect("repo config");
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
    )
    .expect("the configuration loads and validates");
    let layers = resolved
        .layers
        .iter()
        .filter_map(|resolved_layer| {
            BreakageReportsLayer::from_layer_document(
                ScopeRef::new(resolved_layer.scope.policy_tag(), resolved_layer.tier),
                &resolved_layer.json,
            )
            .expect("a schema-valid section parses")
        })
        .collect();
    (layers, resolved.provenance.enforced.clone())
}

#[test]
fn test_bi5_repo_scope_cannot_enable_or_redirect() {
    // 1. A repository's `enabled = true` is clamped to the trusted value: off
    //    when no trusted scope set it (the safe value is the default) ...
    let (effective, constraint) = floor_row(
        SecurityCriticalKey::BreakageReportsEnabled,
        vec![(repo(), SecurityValue::Bool(true))],
    );
    assert_eq!(effective, Some(SecurityValue::Bool(false)));
    assert!(
        matches!(constraint, Constraint::ClampedToScopeFloor { ref by_scope, floor_scope: None } if by_scope == "repo"),
        "{constraint:?}"
    );
    // ... and the user's `false` when the user said so.
    let (effective, constraint) = floor_row(
        SecurityCriticalKey::BreakageReportsEnabled,
        vec![
            (user(), SecurityValue::Bool(false)),
            (repo(), SecurityValue::Bool(true)),
        ],
    );
    assert_eq!(effective, Some(SecurityValue::Bool(false)));
    assert!(matches!(constraint, Constraint::ClampedToScopeFloor { .. }));
    // Positive control: the user's own `true` stands, and a repository
    // repeating it changes nothing.
    let (effective, _) = floor_row(
        SecurityCriticalKey::BreakageReportsEnabled,
        vec![
            (user(), SecurityValue::Bool(true)),
            (repo(), SecurityValue::Bool(true)),
        ],
    );
    assert_eq!(effective, Some(SecurityValue::Bool(true)));

    // 2. A repository's `enabled = false` applies over the user's `true`.
    let (effective, constraint) = floor_row(
        SecurityCriticalKey::BreakageReportsEnabled,
        vec![
            (user(), SecurityValue::Bool(true)),
            (repo(), SecurityValue::Bool(false)),
        ],
    );
    assert_eq!(effective, Some(SecurityValue::Bool(false)));
    assert_eq!(constraint, Constraint::Honoured);

    // 3. A repository's endpoint is ignored, with or without a trusted one.
    let (effective, constraint) = floor_row(
        SecurityCriticalKey::BreakageReportsEndpoint,
        vec![
            (user(), SecurityValue::text(ENDPOINT_USER)),
            (repo(), SecurityValue::text(ENDPOINT_REPO)),
        ],
    );
    assert_eq!(effective, Some(SecurityValue::text(ENDPOINT_USER)));
    assert_eq!(
        constraint,
        Constraint::UntrustedValueIgnored {
            by_scope: "repo".to_string(),
            trusted_scope: Some("user".to_string()),
        }
    );
    let (effective, constraint) = floor_row(
        SecurityCriticalKey::BreakageReportsEndpoint,
        vec![(repo(), SecurityValue::text(ENDPOINT_REPO))],
    );
    assert_eq!(effective, None);
    assert!(matches!(
        constraint,
        Constraint::UntrustedValueIgnored {
            trusted_scope: None,
            ..
        }
    ));

    // 4. A repository's subsystem list may only remove entries.
    let trusted = SecurityValue::List(list(&["account-limits", "breakage-selftest"]));
    let (effective, constraint) = floor_row(
        SecurityCriticalKey::BreakageReportsSubsystems,
        vec![
            (user(), trusted.clone()),
            (repo(), SecurityValue::List(list(&["account-limits"]))),
        ],
    );
    assert_eq!(
        effective,
        Some(SecurityValue::List(list(&["account-limits"])))
    );
    assert_eq!(constraint, Constraint::Honoured);
    let (effective, constraint) = floor_row(
        SecurityCriticalKey::BreakageReportsSubsystems,
        vec![
            (user(), SecurityValue::List(list(&["account-limits"]))),
            (
                repo(),
                SecurityValue::List(list(&["account-limits", "breakage-selftest"])),
            ),
        ],
    );
    assert_eq!(
        effective,
        Some(SecurityValue::List(list(&["account-limits"])))
    );
    assert!(matches!(constraint, Constraint::ClampedToScopeFloor { .. }));

    // 5. dry-run: a repository may turn it on, never off over the user's `true`.
    let (effective, _) = floor_row(
        SecurityCriticalKey::BreakageReportsDryRun,
        vec![
            (user(), SecurityValue::Bool(true)),
            (repo(), SecurityValue::Bool(false)),
        ],
    );
    assert_eq!(effective, Some(SecurityValue::Bool(true)));

    // 6. The same through the resolver over layers the real loader read.
    let (layers, enforced) = load_layers(
        None,
        "",
        &format!(
            "[breakage-reports]\nenabled = true\nendpoint = \"{ENDPOINT_REPO}\"\n\
             subsystems = [\"account-limits\"]\n"
        ),
    );
    assert_eq!(
        layers.iter().map(|l| (l.scope.tag.as_str(), l.scope.tier)).collect::<Vec<_>>(),
        vec![("repo", ConfigScopeTier::Untrusted)],
        "the loader read the repository layer with its untrusted tier"
    );
    let resolved = resolve_breakage_reports(&layers, &enforced);
    assert!(!resolved.enabled, "a repository cannot enable reporting");
    assert_eq!(
        resolved.endpoint, None,
        "a repository cannot set the endpoint"
    );
    assert_eq!(resolved.subsystems, Some(list(&["account-limits"])));

    let (layers, enforced) = load_layers(
        None,
        &format!("[breakage-reports]\nenabled = true\nendpoint = \"{ENDPOINT_USER}\"\n"),
        &format!("[breakage-reports]\nendpoint = \"{ENDPOINT_REPO}\"\n"),
    );
    let resolved = resolve_breakage_reports(&layers, &enforced);
    assert!(resolved.enabled, "the operator's own opt-in stands");
    assert_eq!(resolved.endpoint.as_deref(), Some(ENDPOINT_USER));

    let (layers, enforced) = load_layers(
        None,
        "[breakage-reports]\nenabled = true\n",
        "[breakage-reports]\nenabled = false\n",
    );
    assert!(!resolve_breakage_reports(&layers, &enforced).enabled);

    // 7. The administrator's pin: the system's `false` binds the user's `true`.
    let (layers, enforced) = load_layers(
        Some("enforced = [\"breakage-reports.enabled\"]\n[breakage-reports]\nenabled = false\n"),
        "[breakage-reports]\nenabled = true\n",
        "",
    );
    assert!(enforced.contains("breakage-reports.enabled"));
    let resolved = resolve_breakage_reports(&layers, &enforced);
    assert!(!resolved.enabled);
    assert!(resolved.enabled_enforced);

    // The resolver does not depend on the loader's masking: unmasked layers
    // with the pin give the same answer.
    let unmasked = vec![
        layer(
            ScopeRef::new("system", ConfigScopeTier::Configured),
            BreakageReportsConfig {
                enabled: Some(false),
                ..Default::default()
            },
        ),
        layer(
            user(),
            BreakageReportsConfig {
                enabled: Some(true),
                ..Default::default()
            },
        ),
    ];
    let pins: BTreeSet<String> = ["breakage-reports.enabled".to_string()].into();
    let resolved = resolve_breakage_reports(&unmasked, &pins);
    assert!(!resolved.enabled && resolved.enabled_enforced);
    // Control: without the pin the user's later `true` wins.
    assert!(resolve_breakage_reports(&unmasked, &BTreeSet::new()).enabled);
}
