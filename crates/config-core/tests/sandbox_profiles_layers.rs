// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SBP-M2: sandbox profiles are ordinary configuration. They merge field by
//! field across the database and file layers through the real loader
//! (`load_all_with_injected`), and the catalog reports which layer set each
//! field (`specs/Sandboxing/Sandbox-Profile-Catalog.md` § Resolution).
//!
//! No mocks: database layers enter through the same injection path the
//! database configuration source uses, file layers are real files, and the
//! catalog and resolver are the production ones.

use std::path::PathBuf;

use ah_config_types::sandbox_profiles::{
    ENVIRONMENT_SCOPE_TAG, SandboxProfileCatalog, SandboxRequest, SettingOrigin,
    resolve_sandbox_spec,
};
use config_core::{InjectedLayer, Scope, load_all_with_injected, paths::Paths};
use serde_json::{Value, json};

/// Paths with no file layers, so only the injected layers participate.
fn no_files() -> Paths {
    Paths {
        system: PathBuf::from("/nonexistent/agent-harbor/system.toml"),
        user: PathBuf::from("/nonexistent/agent-harbor/user.toml"),
        repo: None,
        repo_user: None,
        cli_config: None,
    }
}

/// The org's `public-intake` profile, as the `sandbox-profiles` fragment.
fn org_profile(memory_max: &str) -> InjectedLayer {
    InjectedLayer::with_fragment(
        Scope::DbOrg,
        json!({ "sandbox-profiles": { "public-intake": {
            "extends": "default-tight",
            "network": "allowlist",
            "egress-allowlist": ["api.github.com", "*.githubusercontent.com"],
            "host-view": "none",
            "limits": { "memory-max": memory_max, "pids-max": 512 },
        } } }),
        "sandbox-profiles",
    )
}

/// The workspace overrides one field of the org profile.
fn workspace_override() -> InjectedLayer {
    InjectedLayer::with_fragment(
        Scope::DbWorkspace,
        json!({ "sandbox-profiles": { "public-intake": {
            "egress-allowlist": ["api.github.com"],
        } } }),
        "sandbox-profiles",
    )
}

/// The resolved spec's JSON form and the profile's normalized definition.
fn resolve(
    injected: &[InjectedLayer],
) -> (Value, ah_config_types::sandbox_profiles::NormalizedProfile) {
    let resolved = load_all_with_injected(&no_files(), None, injected).expect("layers load");
    let config = resolved.sandbox_effective_config();
    let catalog = SandboxProfileCatalog::from_config(&config);
    let profile = catalog.normalize("public-intake").expect("public-intake resolves");
    let request = SandboxRequest {
        profile: Some(ah_config_types::sandbox_profiles::FlagValue {
            value: "public-intake".into(),
            flag: "--sandbox-profile".into(),
        }),
        ..SandboxRequest::default()
    };
    let spec = resolve_sandbox_spec(&request, &config, &catalog).expect("spec resolves");
    (spec.to_json_value(), profile)
}

/// The allowlisted hosts of a spec's JSON form.
fn hosts(spec: &Value) -> Vec<String> {
    assert_eq!(spec["network"]["mode"], "allowlist", "{spec}");
    spec["network"]["hosts"]
        .as_array()
        .expect("hosts")
        .iter()
        .map(|h| h.as_str().expect("host").to_string())
        .collect()
}

fn layer_of(origin: Option<&SettingOrigin>) -> &str {
    match origin {
        Some(SettingOrigin::Layer { scope, .. }) => scope,
        other => panic!("expected a layer origin, got {other:?}"),
    }
}

/// SBP-M2: an org database layer defines `public-intake`; a workspace layer
/// overrides only `egress-allowlist`. A later org change to `limits` reaches
/// the workspace's resolution while the workspace allowlist stands, and the
/// provenance names the layer of each field.
#[test]
fn test_profile_fields_merge_across_layers_by_key() {
    let (spec, profile) = resolve(&[org_profile("4g"), workspace_override()]);
    assert_eq!(hosts(&spec), vec!["api.github.com".to_string()]);
    assert_eq!(spec["limits"]["memory_max"], json!(4u64 << 30));
    assert_eq!(spec["limits"]["pids_max"], json!(512));

    // Provenance per field.
    assert_eq!(
        layer_of(profile.provenance.get("egress-allowlist")),
        "db-workspace"
    );
    assert_eq!(
        layer_of(profile.provenance.get("limits.memory-max")),
        "db-org"
    );
    assert_eq!(layer_of(profile.provenance.get("network")), "db-org");
    // Inherited from the built-in parent.
    assert_eq!(
        profile.provenance.get("mode"),
        Some(&SettingOrigin::BuiltIn)
    );
    // The database fragment is named in the origin.
    match profile.provenance.get("egress-allowlist") {
        Some(SettingOrigin::Layer {
            origin: Some(origin),
            ..
        }) => {
            assert!(origin.contains("sandbox-profiles"), "{origin}");
        }
        other => panic!("{other:?}"),
    }
    // Vacuity guard: both layers contributed.
    let layers: std::collections::BTreeSet<&str> = profile
        .provenance
        .values()
        .filter_map(|o| match o {
            SettingOrigin::Layer { scope, .. } => Some(scope.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(layers, ["db-org", "db-workspace"].into_iter().collect());

    // A later org change to limits reaches the workspace resolution; the
    // workspace allowlist stands.
    let (later, later_profile) = resolve(&[org_profile("8g"), workspace_override()]);
    assert_eq!(later["limits"]["memory_max"], json!(8u64 << 30));
    assert_eq!(hosts(&later), vec!["api.github.com".to_string()]);
    assert_ne!(
        later_profile.revision, profile.revision,
        "the revision follows the change"
    );

    // Negative control: without the workspace layer the org allowlist is
    // effective.
    let (org_only, _) = resolve(&[org_profile("4g")]);
    assert_eq!(
        hosts(&org_only),
        vec![
            "*.githubusercontent.com".to_string(),
            "api.github.com".to_string()
        ]
    );
}

/// An org pin on one profile field binds the workspace layer, exactly as for
/// any other key: pins apply per key.
#[test]
fn an_org_pin_on_a_profile_field_binds_the_workspace() {
    let pinned = InjectedLayer::with_fragment_and_pins(
        Scope::DbOrg,
        org_profile("4g").json,
        "sandbox-profiles",
        ["sandbox-profiles.public-intake.egress-allowlist".to_string()],
    );
    let (spec, profile) = resolve(&[pinned, workspace_override()]);
    assert_eq!(
        hosts(&spec).len(),
        2,
        "the workspace override is masked by the pin"
    );
    assert_eq!(
        layer_of(profile.provenance.get("egress-allowlist")),
        "db-org"
    );
}

/// The effective configuration carries each file layer's path, so catalog
/// diagnostics can name the file; and the environment layer carries the tag the
/// catalog treats as ambient.
#[test]
fn effective_config_names_files_and_the_environment_layer() {
    let dir = tempfile::tempdir().expect("tempdir");
    let user = dir.path().join("config.toml");
    std::fs::write(&user, "[[sandbox-profile]]\nname = \"ci\"\ntype = \"vm\"\n").expect("write");
    let paths = Paths {
        system: dir.path().join("absent.toml"),
        user: user.clone(),
        repo: None,
        repo_user: None,
        cli_config: None,
    };
    let resolved = load_all_with_injected(&paths, None, &[]).expect("loads");
    let config = resolved.sandbox_effective_config();
    let user_layer = config.layers().iter().find(|l| l.scope.tag == "user").expect("user layer");
    assert_eq!(
        user_layer.origin.as_deref(),
        Some(user.display().to_string().as_str())
    );
    assert!(config.layers().iter().any(|l| l.scope.tag == ENVIRONMENT_SCOPE_TAG));
    assert_eq!(Scope::Env.policy_tag(), ENVIRONMENT_SCOPE_TAG);

    let catalog = SandboxProfileCatalog::from_config(&config);
    let warning = catalog.warnings().first().expect("deprecation warning").to_string();
    assert!(warning.contains(&user.display().to_string()), "{warning}");
    let ci = catalog.normalize("ci").expect("legacy profile");
    let normalized: Value = serde_json::from_str(&ci.canonical_json).expect("JSON");
    assert_eq!(normalized["kind"], "vm");
}

/// `AH_SANDBOX_PROFILE` selects a profile through the launching commands'
/// request, never as the environment layer's flat `sandbox-profile` key, which
/// is the legacy `[[sandbox-profile]]` list: set beside a user file's list, the
/// list's profile still resolves, and the merged document carries no string
/// in its place (`specs/Sandboxing/Sandbox-Profile-Catalog.md` § Configuration
/// representation).
///
/// Negative control: without the variable the same file resolves the same
/// legacy profile, so the assertion is about the variable and not the file.
#[test]
#[serial_test::serial(env)]
fn test_ah_sandbox_profile_env_leaves_the_legacy_profile_list_intact() {
    const VARIABLE: &str = "AH_SANDBOX_PROFILE";
    let tmp = tempfile::tempdir().expect("tempdir");
    let user = tmp.path().join("user.toml");
    std::fs::write(
        &user,
        "[[sandbox-profile]]\nname = \"legacy-vm\"\ntype = \"vm\"\n",
    )
    .expect("user file");
    let paths = Paths {
        system: tmp.path().join("nonexistent-system.toml"),
        user,
        repo: None,
        repo_user: None,
        cli_config: None,
    };
    let legacy_resolves = |resolved: &config_core::Resolved| {
        let catalog = SandboxProfileCatalog::from_config(&resolved.sandbox_effective_config());
        catalog.normalize("legacy-vm").map(|profile| profile.kind().as_str())
    };

    let control = config_core::load_all(&paths, None).expect("resolve");
    assert_eq!(
        legacy_resolves(&control).expect("the legacy profile resolves"),
        "vm"
    );

    struct Unset;
    impl Drop for Unset {
        fn drop(&mut self) {
            // SAFETY: serial with every other test that touches the environment.
            unsafe { std::env::remove_var(VARIABLE) };
        }
    }
    let _unset = Unset;
    // SAFETY: serial with every other test that touches the environment.
    unsafe { std::env::set_var(VARIABLE, "legacy-vm") };
    let with_variable = config_core::load_all(&paths, None).expect("resolve");
    assert!(
        with_variable.json["sandbox-profile"].is_array(),
        "the environment replaced the legacy list: {}",
        with_variable.json["sandbox-profile"]
    );
    assert_eq!(
        legacy_resolves(&with_variable).expect("the legacy profile still resolves"),
        "vm"
    );
    assert!(
        with_variable
            .sandbox_effective_config()
            .layers()
            .iter()
            .filter(|layer| layer.scope.tag == ENVIRONMENT_SCOPE_TAG)
            .all(|layer| layer.document.get("sandbox-profile").is_none()),
        "the environment layer carries no sandbox-profile key"
    );
}
