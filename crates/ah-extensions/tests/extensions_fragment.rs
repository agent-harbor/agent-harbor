// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX11 verification: ALL Extensions state — enablement, options, and the admin
//! disabled/remediation state — is the `extras` named config fragment merged by
//! the general engine (CFG1). These tests assert the fragment's per-extra keys
//! merge across scopes as a union by construction, that grant pins bind higher
//! layers, and that the pinned disabled marker excludes an Extension as a fail-safe.

use ah_extensions::fragment::{
    ExtensionsFragment, disabled_extensions, effective_enabled_set, enabled_flags,
};
use config_core::paths::Paths;
use config_core::{Scope, load_all_with_injected};
use tempfile::TempDir;

/// A [`Paths`] pointing only at non-existent files, so the merge draws from the
/// injected database `extensions` fragment layers alone (no on-disk config layers).
fn empty_paths(dir: &TempDir) -> Paths {
    Paths {
        system: dir.path().join("system.toml"),
        user: dir.path().join("user.toml"),
        repo: Some(dir.path().join("repo.toml")),
        repo_user: Some(dir.path().join("repo.user.toml")),
        cli_config: None,
    }
}

/// The `extensions.<name>.enabled` keys at the org/team/workspace/repo scopes merge
/// through the general engine: because the per-extra keys are namespace-disjoint,
/// different scopes enabling different Extensions accumulate as a UNION by
/// construction (no bespoke union pass), and a same-Extension conflict resolves by
/// layer precedence (higher scope wins).
#[test]
fn verify_extensions_fragment_enablement_keys_merge_across_scopes() {
    let dir = TempDir::new().unwrap();
    let paths = empty_paths(&dir);

    // Each scope enables a *different* Extension (disjoint keys), plus a same-Extension
    // conflict on `echo`: org says false, repo says true (no pin).
    let mut org = ExtensionsFragment::new();
    org.set_enabled("alpha", true).set_enabled("echo", false);
    let mut team = ExtensionsFragment::new();
    team.set_enabled("bravo", true);
    let mut ws = ExtensionsFragment::new();
    ws.set_enabled("charlie", true);
    let mut repo = ExtensionsFragment::new();
    repo.set_enabled("delta", true).set_enabled("echo", true);

    let injected = vec![
        org.into_injected_layer(Scope::DbOrg),
        team.into_injected_layer(Scope::DbTeam),
        ws.into_injected_layer(Scope::DbWorkspace),
        repo.into_injected_layer(Scope::DbRepo),
    ];
    let resolved = load_all_with_injected(&paths, None, &injected).unwrap();

    // Union by construction: every scope's enabled Extension accumulates, and the
    // `echo` conflict resolves to `true` because the repo scope out-ranks org.
    let enabled = effective_enabled_set(&resolved.json);
    assert_eq!(
        enabled,
        ["alpha", "bravo", "charlie", "delta", "echo"]
            .into_iter()
            .map(String::from)
            .collect()
    );

    // The same-Extension conflict resolved by layer precedence (DbRepo > DbOrg).
    assert_eq!(resolved.json["extensions"]["echo"]["enabled"], true);
    assert_eq!(
        resolved.provenance.winner["extensions.echo.enabled"],
        Scope::DbRepo
    );
}

/// An org `extensions` fragment pin on `extensions.<name>.enabled` binds higher layers:
/// a mandatory-true pin cannot be dropped and a forbidden-false pin cannot be
/// re-enabled, and provenance names the owning `extensions` fragment + pin state.
#[test]
fn verify_extras_enablement_pin_enforced() {
    let dir = TempDir::new().unwrap();
    let paths = empty_paths(&dir);

    // Org mandates `alpha` (pinned true) and forbids `bravo` (pinned false).
    let mut org = ExtensionsFragment::new();
    org.set_enabled("alpha", true)
        .pin_enabled("alpha")
        .set_enabled("bravo", false)
        .pin_enabled("bravo");
    // A higher-precedence repo layer tries the opposite for both.
    let mut repo = ExtensionsFragment::new();
    repo.set_enabled("alpha", false).set_enabled("bravo", true);

    let injected = vec![
        org.into_injected_layer(Scope::DbOrg),
        repo.into_injected_layer(Scope::DbRepo),
    ];
    let resolved = load_all_with_injected(&paths, None, &injected).unwrap();

    // Pins win during the merge: mandatory-true stays enabled, forbidden-false
    // stays disabled — the repo layer's overrides are masked out.
    assert_eq!(resolved.json["extensions"]["alpha"]["enabled"], true);
    assert_eq!(resolved.json["extensions"]["bravo"]["enabled"], false);
    let enabled = enabled_flags(&resolved.json);
    assert!(enabled.contains("alpha"));
    assert!(!enabled.contains("bravo"));

    // Provenance: both keys are pinned by the org tier and owned by the `extras`
    // fragment, so `--explain` can name the owning subsystem and pin state.
    for key in ["extensions.alpha.enabled", "extensions.bravo.enabled"] {
        assert!(resolved.provenance.enforced.contains(key), "{key} enforced");
        assert_eq!(
            resolved.provenance.pinned_by[key],
            Scope::DbOrg,
            "{key} pinned by org"
        );
        assert_eq!(
            resolved.provenance.fragment[key], "extensions",
            "{key} owned by extras fragment"
        );
    }
    // The would-be repo override of the mandatory-true pin is recorded as dropped.
    assert!(resolved.provenance.dropped.contains_key("extensions.alpha.enabled"));
}

/// `extensions.<name>.disabled = true` pinned in the org fragment (with reason /
/// remediation / markdown) excludes the Extension from the resolved set even when a
/// higher layer sets `enabled = true` and tries to clear `disabled`; provenance
/// names the owning fragment + pin state, and the remediation markdown is carried.
#[test]
fn verify_disabled_marker_is_pinned_config_and_excludes() {
    let dir = TempDir::new().unwrap();
    let paths = empty_paths(&dir);

    // Admin removes `gamma` at the org scope: disabled=true + remediation, pinned.
    let mut org = ExtensionsFragment::new();
    org.set_disabled("gamma", true)
        .set_disabled_reason("gamma", "removed from the offered catalog")
        .set_disabled_md(
            "gamma",
            "## Gamma removed\nInstall the replacement Extension.",
        )
        .set_remediation(
            "gamma",
            "install the replacement Extension from https://example.test/x",
        )
        .set_remediation_file("gamma", "ah-db://acme|team-a/gamma")
        .pin_disabled("gamma");
    // A higher layer tries to enable gamma AND to clear the disabled marker.
    let mut repo = ExtensionsFragment::new();
    repo.set_enabled("gamma", true).set_disabled("gamma", false);

    let injected = vec![
        org.into_injected_layer(Scope::DbOrg),
        repo.into_injected_layer(Scope::DbRepo),
    ];
    let resolved = load_all_with_injected(&paths, None, &injected).unwrap();

    // Fail-safe: the pinned disabled marker cannot be cleared by the repo layer.
    assert_eq!(resolved.json["extensions"]["gamma"]["disabled"], true);
    // The `enabled=true` the repo set is present, yet gamma is EXCLUDED from the
    // resolved set because it is disabled.
    assert!(enabled_flags(&resolved.json).contains("gamma"));
    assert!(!effective_enabled_set(&resolved.json).contains("gamma"));

    // Provenance names the owning `extensions` fragment and the org pin.
    let disabled_key = "extensions.gamma.disabled";
    assert!(resolved.provenance.enforced.contains(disabled_key));
    assert_eq!(resolved.provenance.pinned_by[disabled_key], Scope::DbOrg);
    assert_eq!(resolved.provenance.fragment[disabled_key], "extensions");

    // The remediation markdown (and the rest of the disabled state) is carried.
    let disabled = disabled_extensions(&resolved.json);
    let gamma = &disabled["gamma"];
    assert_eq!(
        gamma.reason.as_deref(),
        Some("removed from the offered catalog")
    );
    assert_eq!(
        gamma.markdown.as_deref(),
        Some("## Gamma removed\nInstall the replacement Extension.")
    );
    assert_eq!(
        gamma.remediation.as_deref(),
        Some("install the replacement Extension from https://example.test/x")
    );
    assert_eq!(
        gamma.remediation_file.as_deref(),
        Some("ah-db://acme|team-a/gamma")
    );
}
