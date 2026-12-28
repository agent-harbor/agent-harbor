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
use config_core::workspace_file::{
    EnrolledSource, LoadedRevision, SourceLocator, SourceRevision, WORKSPACE_FILE_PATH,
    WorkspaceFileLayer,
};
use config_core::{
    FileLayerPolicy, InjectedLayer, Scope, load_all_with_injected, load_all_with_workspace_file,
    paths::Paths,
};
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

/// From real files to the resolved spec: either file of a repository may tighten the
/// user's profile and is refused, by its path, where it loosens it.
#[test]
fn an_untrusted_file_only_tightens_the_users_profile() {
    for name in ["config.toml", "config.user.toml"] {
        let dir = tempfile::tempdir().expect("temporary directory");
        let user = dir.path().join("user.toml");
        let agents = dir.path().join("repo").join(".agents");
        std::fs::create_dir_all(&agents).expect("create directory");
        std::fs::write(&user, USERS_PROFILE).expect("write the user's file");
        let file = agents.join(name);
        let paths = Paths {
            user,
            repo: Some(agents.join("config.toml")),
            repo_user: Some(agents.join("config.user.toml")),
            ..no_files()
        };
        let launch = |fields: &str| {
            std::fs::write(&file, format!("[sandbox-profiles.p]\n{fields}\n"))
                .expect("write the repository's file");
            selected_spec(&load_all_with_injected(&paths, None, &[]).expect("layers load"))
        };
        let spec = launch("host-view = \"none\"").expect("it may tighten");
        assert_eq!(spec["origin"]["profile"], "p", "{spec}");
        let error = launch("allow-escape = true").expect_err("it may not loosen");
        assert!(error.contains("sandbox-profiles.p.allow-escape"), "{error}");
        assert!(
            error.contains(file.to_str().expect("UTF-8 path")),
            "{error}"
        );
    }
}

/// The user's `sandbox.profile` stands against the one in either file of a repository.
#[test]
fn the_users_selected_profile_stands_against_a_repositorys_file() {
    for name in ["config.toml", "config.user.toml"] {
        let dir = tempfile::tempdir().expect("temporary directory");
        let user = dir.path().join("user.toml");
        let agents = dir.path().join("repo").join(".agents");
        std::fs::create_dir_all(&agents).expect("create directory");
        let file = agents.join(name);
        let paths = Paths {
            user: user.clone(),
            repo: Some(agents.join("config.toml")),
            repo_user: Some(agents.join("config.user.toml")),
            ..no_files()
        };
        let selected = |users: &str, theirs: &str| {
            std::fs::write(&user, users).expect("write the user's file");
            std::fs::write(&file, format!("[sandbox]\nprofile = \"{theirs}\"\n"))
                .expect("write the repository's file");
            let resolved = load_all_with_injected(&paths, None, &[]).expect("layers load");
            let spec = selected_spec(&resolved).expect("the spec resolves");
            spec["origin"]["profile"].as_str().expect("a profile").to_string()
        };
        let users = "[sandbox]\nprofile = \"default-tight\"\n";
        assert_eq!(selected(users, "local"), "default-tight", "{name}");
        // Control: the repository's file is read, and selects where the user does not.
        assert_eq!(selected("", "default-tight"), "default-tight", "{name}");
    }
}

const USERS_PROFILE: &str =
    "[sandbox]\nprofile = \"p\"\n[sandbox-profiles.p]\nallow-escape = false\n";

/// The spec of a launch without flags, as JSON.
fn selected_spec(resolved: &config_core::Resolved) -> Result<Value, String> {
    assert!(
        resolved.layer_errors.is_empty(),
        "{:?}",
        resolved.layer_errors
    );
    let config = resolved.sandbox_effective_config();
    let catalog = SandboxProfileCatalog::from_config(&config);
    resolve_sandbox_spec(&SandboxRequest::default(), &config, &catalog)
        .map(|spec| spec.to_json_value())
        .map_err(|errors| errors.to_string())
}

/// A workspace file's pin on the user's profile holds at the revision the user
/// enrolled, and binds nothing at another.
#[test]
fn an_untrusted_workspace_file_pins_no_value_over_the_users() {
    let revision = |digit: &str| SourceRevision::parse(&digit.repeat(40)).expect("revision");
    for (loaded, escape) in [("a", "allowed"), ("b", "denied")] {
        let dir = tempfile::tempdir().expect("temporary directory");
        let user = dir.path().join("user.toml");
        std::fs::write(&user, USERS_PROFILE).expect("write the user's file");
        let paths = Paths { user, ..no_files() };
        let locator = SourceLocator {
            repository: ".".to_string(),
            path: WORKSPACE_FILE_PATH.to_string(),
        };
        let layer = WorkspaceFileLayer {
            locator: locator.clone(),
            origin: dir.path().join(WORKSPACE_FILE_PATH).display().to_string(),
            contents: "enforced = [\"sandbox-profiles.p.allow-escape\"]\n\
                       [sandbox-profiles.p]\nallow-escape = true\n"
                .to_string(),
            loaded_revision: LoadedRevision::Commit(revision(loaded)),
            enrolled: Some(EnrolledSource {
                locator,
                revision: revision("a"),
            }),
        };
        let resolved = load_all_with_workspace_file(
            &paths,
            None,
            &[],
            Some(&layer),
            FileLayerPolicy::RejectInvalid,
        )
        .expect("layers load");
        let spec = selected_spec(&resolved).expect("the spec resolves");
        assert_eq!(spec["escape"], escape, "revision {loaded}: {spec}");
    }
}
