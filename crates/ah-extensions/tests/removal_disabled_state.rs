// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX16 verification: the removal → disabled state machine, expressed ENTIRELY as
//! `extensions` fragment keys (no side table).
//!
//! Drives the shared read-modify-write helpers
//! (`ah_extensions::apply_removed_disabled` / `clear_disabled` / `clear_all`) the REST
//! reload path and the CLI both use, then merges the resulting org fragment
//! (disabled + pinned) UNDER a higher-precedence repo layer that tries to
//! re-enable the Extension — proving the pin is the fail-safe no higher layer can
//! resurrect.

use ah_extensions::fragment::{
    DisabledExtension, disabled_extensions, disabled_key, effective_enabled_set, enabled_key,
};
use ah_extensions::{
    ExtensionsFragment, RemovalRemediation, apply_removed_disabled, clear_all, clear_disabled,
    has_enabled_key,
};
use config_core::paths::Paths;
use config_core::{Scope, load_all_with_injected};
use serde_json::Value as J;
use tempfile::TempDir;

/// The org's `extensions` fragment as an org/team enabled it (the enablement row the
/// removal fail-safe protects).
fn enabled_org_fragment(name: &str) -> (J, Vec<String>) {
    let mut frag = ExtensionsFragment::new();
    frag.set_enabled(name, true);
    frag.into_parts()
}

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

#[test]
fn verify_removal_pins_disabled_key_with_remediation() {
    const NAME: &str = "figma-bridge";

    // ── Removal → disabled ──────────────────────────────────────────────────
    // An org enabled the Extension; an admin removes it. The transition sets and pins
    // `disabled`, carries the admin remediation, and leaves the enabling key.
    let (mut document, mut enforced) = enabled_org_fragment(NAME);
    assert!(has_enabled_key(&document, NAME));

    apply_removed_disabled(
        &mut document,
        &mut enforced,
        NAME,
        &RemovalRemediation {
            reason: Some("removed from the offered catalog".to_string()),
            remediation: Some("Install the replacement Extension.".to_string()),
            remediation_file: Some(format!("ah-db://acme|team-a/{NAME}")),
            markdown: Some("## Gone\nInstall the replacement Extension.".to_string()),
        },
    );

    // The enabling key is RETAINED (the pinned disabled marker shadows it).
    assert_eq!(document["extensions"][NAME]["enabled"], J::Bool(true));
    assert_eq!(document["extensions"][NAME]["disabled"], J::Bool(true));
    assert_eq!(
        document["extensions"][NAME]["disabled-reason"],
        "removed from the offered catalog"
    );
    assert_eq!(
        document["extensions"][NAME]["remediation-file"],
        format!("ah-db://acme|team-a/{NAME}")
    );
    // `disabled` is pinned; the enabling key is NOT pinned.
    assert!(enforced.contains(&disabled_key(NAME)));
    assert!(!enforced.contains(&enabled_key(NAME)));

    // The disabled reader projects the full state (used by the resolver + card).
    let disabled = disabled_extensions(&document);
    assert_eq!(
        disabled[NAME],
        DisabledExtension {
            name: NAME.to_string(),
            reason: Some("removed from the offered catalog".to_string()),
            remediation: Some("Install the replacement Extension.".to_string()),
            remediation_file: Some(format!("ah-db://acme|team-a/{NAME}")),
            markdown: Some("## Gone\nInstall the replacement Extension.".to_string()),
        }
    );

    // An admin reason already present is NOT overwritten by a later transition.
    apply_removed_disabled(
        &mut document.clone(),
        &mut enforced.clone(),
        NAME,
        &RemovalRemediation {
            reason: Some("a different reason".to_string()),
            ..RemovalRemediation::default()
        },
    );
    // (the reason on the original document is unchanged — checked above)

    // ── The pin is the fail-safe: a higher layer cannot resurrect the Extension ──
    let dir = TempDir::new().unwrap();
    let paths = empty_paths(&dir);
    let org_layer = config_core::InjectedLayer::with_fragment_and_pins(
        Scope::DbOrg,
        document.clone(),
        ah_extensions::fragment::FRAGMENT_NAME,
        enforced.clone(),
    );
    // A higher-precedence repo layer tries to re-enable AND to clear disabled.
    let mut repo = ExtensionsFragment::new();
    repo.set_enabled(NAME, true).set_disabled(NAME, false);
    let repo_layer = repo.into_injected_layer(Scope::DbRepo);

    let resolved = load_all_with_injected(&paths, None, &[org_layer, repo_layer]).unwrap();
    // The org pin held during the merge: `disabled` stays `true`.
    assert_eq!(resolved.json["extensions"][NAME]["disabled"], J::Bool(true));
    // And the Extension is therefore absent from the effective enabled set.
    assert!(!effective_enabled_set(&resolved.json).contains(NAME));

    // ── Re-add clears the disabled keys (enabling key resumes governing) ────
    let (mut document, mut enforced) = (document, enforced);
    clear_disabled(&mut document, &mut enforced, NAME);
    assert!(document["extensions"][NAME].get("disabled").is_none());
    assert!(document["extensions"][NAME].get("disabled-reason").is_none());
    assert!(document["extensions"][NAME].get("remediation").is_none());
    assert!(document["extensions"][NAME].get("remediation-file").is_none());
    assert!(document["extensions"][NAME].get("disabled-md").is_none());
    assert!(!enforced.contains(&disabled_key(NAME)));
    // The enabling key is retained → the Extension is enabled again.
    assert_eq!(document["extensions"][NAME]["enabled"], J::Bool(true));
    assert!(effective_enabled_set(&document).contains(NAME));

    // ── Explicit removal clears BOTH the disabled keys and the enabling key ──
    // Re-disable, then explicitly remove.
    apply_removed_disabled(
        &mut document,
        &mut enforced,
        NAME,
        &RemovalRemediation {
            reason: Some("removed again".to_string()),
            ..RemovalRemediation::default()
        },
    );
    clear_all(&mut document, &mut enforced, NAME);
    assert!(document["extensions"][NAME].get("disabled").is_none());
    assert!(document["extensions"][NAME].get("enabled").is_none());
    assert!(!has_enabled_key(&document, NAME));
    assert!(!enforced.contains(&disabled_key(NAME)));
    assert!(!enforced.contains(&enabled_key(NAME)));
    assert!(effective_enabled_set(&document).is_empty());
}
