// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Contracts of `ah_config_types::sandbox_profiles`: the catalog's built-in
//! profiles, and the policy floor's hold on the `[sandbox]` overrides a launch
//! resolves (`specs/Sandboxing/Sandbox-Profile-Catalog.md` § Built-in profiles
//! and § Resolution; `specs/Configuration.md` § "Security-critical keys and the
//! monotonic policy floor").

use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use ah_config_types::sandbox_defaults::SandboxHostCapacity;
use ah_config_types::sandbox_profiles::{
    ConfigLayerView, DEFAULT_PROFILE, EffectiveConfig, OverridesPolicy, SandboxProfileCatalog,
    SandboxRequest, SettingOrigin, resolve_sandbox_spec,
};
use ah_domain_types::sandbox::{NetworkPolicy, SandboxKind};

/// The configuration layer of the file `path`, loaded at scope `tag` of trust
/// `tier`, whose content is the TOML text `toml_text`.
fn toml_layer(tag: &str, tier: ConfigScopeTier, path: &str, toml_text: &str) -> ConfigLayerView {
    ConfigLayerView {
        scope: ScopeRef::new(tag, tier),
        origin: Some(path.to_string()),
        document: toml::from_str(toml_text).expect("the layer is valid TOML"),
    }
}

/// The four kind-named built-ins are the kind they are named after, accept any
/// override, and take their kind from the built-in definition itself.
/// `specs/Sandboxing/Sandbox-Profile-Catalog.md` § Built-in profiles (the table:
/// `devcontainer` is `kind = "devcontainer"` with `overrides` `any`; "`disabled`
/// takes overrides as `any` does"; "The four kind-named built-ins keep today's
/// selection values working"; "Built-in definitions are attributed to a
/// `built-in` origin").
#[test]
fn kind_named_builtins_are_their_kind_with_any_override() {
    let mut log = crate::TestLog::new("kind_named_builtins_are_their_kind_with_any_override");
    // No configuration at all: only the built-ins are defined.
    let catalog = SandboxProfileCatalog::from_config(&EffectiveConfig::default());
    for (name, kind) in [
        ("disabled", SandboxKind::Disabled),
        ("local", SandboxKind::Local),
        ("devcontainer", SandboxKind::Devcontainer),
        ("vm", SandboxKind::Vm),
    ] {
        let profile = catalog
            .normalize(name)
            .unwrap_or_else(|errors| panic!("the built-in {name} must resolve: {errors}"));
        log.record(name, &profile);
        assert_eq!(
            profile.kind(),
            kind,
            "{name}: a kind-named built-in is that kind"
        );
        assert_eq!(
            profile.overrides(),
            OverridesPolicy::Any,
            "{name}: a kind-named built-in accepts any override"
        );
        assert_eq!(
            profile.provenance.get("kind"),
            Some(&SettingOrigin::BuiltIn),
            "{name}: the kind comes from the built-in definition"
        );
    }
}

/// A repository's `[sandbox] allow-network = true` does not open the network:
/// the repository is an untrusted layer, which may make a security-critical key
/// stricter but never weaker, so the launch keeps the default (loopback only),
/// while the same line in the user's own file opens it.
/// `specs/Configuration.md` § "Security-critical keys and the monotonic policy
/// floor" (a repository requesting `allow-network = true` "MUST resolve (for a
/// normal session) to no-weaker-than the user/system value … never to the
/// relaxed repo values"); `specs/Sandboxing/Sandbox-Profile-Catalog.md`
/// § Resolution (the floor is applied to the overrides).
#[test]
fn a_repository_cannot_turn_the_sandbox_network_on() {
    let mut log = crate::TestLog::new("a_repository_cannot_turn_the_sandbox_network_on");
    // Spelled out rather than `SandboxRequest::default()`, which reads the
    // sensitive-path set from the running host's environment: this request
    // resolves the same everywhere (the default profile, no flags, no grant,
    // an unknown host, no sensitive paths).
    let request = SandboxRequest {
        profile: None,
        default_profile: DEFAULT_PROFILE.to_string(),
        overrides: Vec::new(),
        session: SessionPolicy::UNRESTRICTED,
        host: SandboxHostCapacity::UNKNOWN,
        sensitive_data_paths: Vec::new(),
    };
    let resolve = |layer: ConfigLayerView| {
        let config = EffectiveConfig::new(vec![layer]);
        let catalog = SandboxProfileCatalog::from_config(&config);
        resolve_sandbox_spec(&request, &config, &catalog)
    };
    let allow_network = "[sandbox]\nallow-network = true\n";

    let from_repository = resolve(toml_layer(
        "repo",
        ConfigScopeTier::Untrusted,
        "/work/repo/.agents/config.toml",
        allow_network,
    ));
    let from_user = resolve(toml_layer(
        "user",
        ConfigScopeTier::Configured,
        "/home/u/.config/agent-harbor/config.toml",
        allow_network,
    ));
    log.record("spec with the repository's allow-network", &from_repository);
    log.record("spec with the user's allow-network", &from_user);

    let repository_spec = from_repository.expect("the relaxation is clamped, not refused");
    assert_eq!(
        repository_spec.network,
        NetworkPolicy::None,
        "an untrusted repository layer must not open the sandbox's network"
    );
    // Control: the user's own file may relax the key, so the floor is what
    // closed the network above.
    let user_spec = from_user.expect("the user's own allow-network resolves");
    assert_eq!(
        user_spec.network,
        NetworkPolicy::Host,
        "the user's own file opens the sandbox's network"
    );
}
