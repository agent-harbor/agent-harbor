// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for the sandbox profile catalog and resolver (SBP-M2).
//!
//! No mocks. Layers are literal JSON documents tagged with the scope tags and
//! tiers `config-core` gives them (read from `config_core::Scope` itself, so the
//! tags cannot drift); the one test about file validation loads a real file
//! through `config-core`'s loader. The policy floor is the real one.

use std::collections::BTreeSet;

use ah_domain_types::sandbox::{HostView, NetworkPolicy, SandboxBackend, SandboxSpec};
use serde_json::{Value, json};

use super::*;
use crate::policy_floor::{ConfigScopeTier, KeyRequest, SessionPolicy};

const USER_FILE: &str = "/home/u/.config/agent-harbor/config.toml";
const REPO_FILE: &str = "/work/repo/.agents/config.toml";

fn layer(
    tag: &str,
    tier: ConfigScopeTier,
    origin: Option<&str>,
    document: Value,
) -> ConfigLayerView {
    ConfigLayerView {
        scope: ScopeRef::new(tag, tier),
        origin: origin.map(str::to_string),
        document,
    }
}

fn db_org(document: Value) -> ConfigLayerView {
    layer(
        "db-org",
        ConfigScopeTier::Configured,
        Some("database fragment sandbox-profiles"),
        document,
    )
}

fn user(document: Value) -> ConfigLayerView {
    layer(
        "user",
        ConfigScopeTier::Configured,
        Some(USER_FILE),
        document,
    )
}

fn repo(document: Value) -> ConfigLayerView {
    layer(
        "repo",
        ConfigScopeTier::Untrusted,
        Some(REPO_FILE),
        document,
    )
}

fn user_origin() -> SettingOrigin {
    SettingOrigin::Layer {
        scope: "user".into(),
        origin: Some(USER_FILE.into()),
    }
}

fn resolve(
    request: &SandboxRequest,
    layers: Vec<ConfigLayerView>,
) -> Result<SandboxSpec, SandboxResolutionErrors> {
    let config = EffectiveConfig::new(layers);
    let catalog = SandboxProfileCatalog::from_config(&config);
    resolve_sandbox_spec(request, &config, &catalog)
}

fn select(name: &str) -> SandboxRequest {
    SandboxRequest {
        profile: Some(FlagValue {
            value: name.into(),
            flag: "--sandbox-profile".into(),
        }),
        ..SandboxRequest::default()
    }
}

/// The tier `config-core` assigns a scope, carried across the crate boundary
/// by its stable id (the dev-dependency links a separate copy of this crate).
fn tier_of(scope: config_core::Scope) -> ConfigScopeTier {
    let id = scope.trust_tier().id();
    [
        ConfigScopeTier::Untrusted,
        ConfigScopeTier::InvokingUser,
        ConfigScopeTier::Configured,
    ]
    .into_iter()
    .find(|tier| tier.id() == id)
    .expect("every tier id is known")
}

/// The spec without its origin, for comparing two resolutions of different
/// profiles that should describe the same sandbox.
fn without_origin(spec: &SandboxSpec) -> Value {
    let mut value = spec.to_json_value();
    value.as_object_mut().unwrap().remove("origin");
    value
}

/// The profile table and `[sandbox]` key set are one schema: the body accepts
/// exactly the profile-only keys plus the `[sandbox]` keys without `profile`
/// and `sudo`, and refuses anything else.
#[test]
fn profile_body_schema_is_the_section_plus_profile_only_keys() {
    let mut expected: BTreeSet<String> = sandbox_section_keys()
        .iter()
        .filter(|k| !SECTION_ONLY_KEYS.contains(&k.as_str()))
        .cloned()
        .collect();
    expected.extend(PROFILE_ONLY_KEYS.iter().map(|k| k.to_string()));
    assert_eq!(profile_body_keys(), &expected);
    for key in [
        "mode",
        "limits",
        "rw-paths",
        "allow-network",
        "mmap-exec-allowlist",
    ] {
        assert!(profile_body_keys().contains(key), "{key}");
    }
    let schema = serde_json::to_value(schemars::schema_for!(SandboxProfileBody)).unwrap();
    assert_eq!(schema["additionalProperties"], json!(false), "{schema}");
    let section = serde_json::to_value(schemars::schema_for!(SandboxConfig)).unwrap();
    assert_eq!(section["additionalProperties"], json!(false));
}

/// SBP-M2: defining a built-in's name is a validation error at every file and
/// database scope, naming the layer.
#[test]
fn test_builtin_profile_names_are_reserved_in_every_layer() {
    let mut checked = 0;
    let mut scopes_seen = BTreeSet::new();
    for scope in config_core::Scope::ALL {
        let tag = scope.policy_tag();
        let origin = format!("{tag}-origin");
        for builtin in BUILTIN_PROFILES {
            let config = EffectiveConfig::new(vec![layer(
                tag,
                tier_of(*scope),
                Some(&origin),
                json!({ "sandbox-profiles": { *builtin: { "description": "mine" } } }),
            )]);
            let catalog = SandboxProfileCatalog::from_config(&config);
            let errors = catalog.normalize(builtin).expect_err("a reserved name must not resolve");
            let error = errors
                .errors
                .iter()
                .find(|e| e.kind == ResolutionErrorKind::ReservedProfileName)
                .unwrap_or_else(|| panic!("{builtin} at {tag}: {errors}"));
            assert_eq!(
                error.key.as_deref(),
                Some(format!("sandbox-profiles.{builtin}").as_str())
            );
            assert_eq!(
                error.origin,
                Some(SettingOrigin::Layer {
                    scope: tag.to_string(),
                    origin: Some(origin.clone()),
                }),
                "the error names the layer"
            );
            assert!(error.to_string().contains(&origin), "{error}");
            checked += 1;
            scopes_seen.insert(tag);
        }
    }
    // Vacuity guard: every built-in at every scope, including all four database
    // scopes and every file scope.
    assert_eq!(
        checked,
        BUILTIN_PROFILES.len() * config_core::Scope::ALL.len()
    );
    for tag in [
        "system",
        "db-org",
        "db-team",
        "workspace-file",
        "user",
        "db-workspace",
        "repo",
        "db-repo",
        "repo-user",
    ] {
        assert!(scopes_seen.contains(tag), "{tag} not covered");
    }
    // Negative control: the same body under a new name resolves.
    let config = EffectiveConfig::new(vec![user(
        json!({ "sandbox-profiles": { "mine": { "description": "mine", "extends": "local" } } }),
    )]);
    SandboxProfileCatalog::from_config(&config)
        .normalize("mine")
        .expect("a new name resolves");
}

/// How an override reaches the resolver in one row.
#[derive(Clone, Copy, Debug)]
enum Via {
    /// A `[sandbox]` key in the user layer.
    Section,
    /// A command-line flag.
    Flag,
}

/// One row of the tighten-only table: the key, how the override arrives, the
/// profile fields and value of a widening override, and (except for keys that
/// are never overridable) of a tightening one.
struct Row {
    key: &'static str,
    via: Via,
    widen: (Value, Value),
    tighten: Option<(Value, Value)>,
}

fn row(key: &'static str, via: Via, widen: (Value, Value), tighten: Option<(Value, Value)>) -> Row {
    Row {
        key,
        via,
        widen,
        tighten,
    }
}

/// A user-layer `[sandbox]` document or a flag override for `key = value`.
fn override_for(key: &str, via: Via, value: &Value) -> (Option<Value>, Vec<FlagOverride>) {
    match via {
        Via::Section => {
            let section = match key.strip_prefix("limits.") {
                Some(limit) => json!({ "limits": { limit: value } }),
                None => json!({ key: value }),
            };
            (Some(json!({ "sandbox": section })), Vec::new())
        }
        Via::Flag => (
            None,
            vec![FlagOverride {
                key: key.into(),
                value: value.clone(),
                flag: format!("--{key}"),
            }],
        ),
    }
}

/// Resolve profile `row` (the given fields, tighten-only, defined in the org
/// database layer) or a named built-in, with one override.
fn resolve_with_override(
    profile_fields: Option<&Value>,
    builtin: &str,
    key: &str,
    via: Via,
    value: &Value,
) -> Result<SandboxSpec, SandboxResolutionErrors> {
    let mut layers = Vec::new();
    let name = match profile_fields {
        Some(fields) => {
            let mut fields = fields.as_object().unwrap().clone();
            fields.insert("overrides".into(), json!("tighten-only"));
            layers.push(db_org(json!({ "sandbox-profiles": { "row": fields } })));
            "row"
        }
        None => builtin,
    };
    let (section, flags) = override_for(key, via, value);
    if let Some(section) = section {
        layers.push(user(section));
    }
    let request = SandboxRequest {
        overrides: flags,
        ..select(name)
    };
    resolve(&request, layers)
}

/// The profile fields equivalent to `fields` with `key = value` applied.
fn with_field(fields: &Value, key: &str, value: &Value) -> Value {
    let mut fields = fields.as_object().unwrap().clone();
    match (key, key.strip_prefix("limits.")) {
        ("allow-network", _) => {
            fields.insert(
                "network".into(),
                json!(if value == &json!(true) {
                    "host"
                } else {
                    "none"
                }),
            );
        }
        (_, Some(limit)) => {
            let limits = fields.entry("limits").or_insert_with(|| json!({}));
            limits[limit] = value.clone();
        }
        _ => {
            fields.insert(key.into(), value.clone());
        }
    }
    Value::Object(fields)
}

fn tighten_rows() -> Vec<Row> {
    use Via::{Flag, Section};
    vec![
        row(
            "network",
            Flag,
            (json!({}), json!("brokered")),
            Some((json!({ "network": "host" }), json!("none"))),
        ),
        row(
            "allow-network",
            Section,
            (json!({}), json!(true)),
            Some((json!({ "network": "host" }), json!(false))),
        ),
        row(
            "egress-allowlist",
            Flag,
            (
                json!({ "network": "allowlist", "egress-allowlist": ["a.example", "b.example"] }),
                json!(["a.example", "b.example", "c.example"]),
            ),
            Some((
                json!({ "network": "allowlist", "egress-allowlist": ["a.example", "b.example"] }),
                json!(["a.example"]),
            )),
        ),
        row(
            "host-view",
            Flag,
            (json!({ "host-view": "system" }), json!("full")),
            Some((json!({ "host-view": "system" }), json!("none"))),
        ),
        row(
            "agent-harbor-ui",
            Flag,
            (json!({}), json!("allowed")),
            Some((json!({ "agent-harbor-ui": "allowed" }), json!("refused"))),
        ),
        row(
            "mode",
            Section,
            (json!({ "mode": "static" }), json!("dynamic")),
            Some((json!({ "mode": "dynamic" }), json!("static"))),
        ),
        row(
            "rw-paths",
            Section,
            (
                json!({ "rw-paths": ["/w/a", "/w/b"] }),
                json!(["/w/a", "/w/b", "/w/c"]),
            ),
            Some((json!({ "rw-paths": ["/w/a", "/w/b"] }), json!(["/w/b"]))),
        ),
        row(
            "overlay-paths",
            Section,
            (
                json!({ "overlay-paths": ["/o/a", "/o/b"] }),
                json!(["/o/a", "/o/b", "/o/c"]),
            ),
            Some((
                json!({ "overlay-paths": ["/o/a", "/o/b"] }),
                json!(["/o/a"]),
            )),
        ),
        row(
            "blacklist-paths",
            Section,
            (
                json!({ "blacklist-paths": ["/s/a", "/s/b"] }),
                json!(["/s/a"]),
            ),
            Some((
                json!({ "blacklist-paths": ["/s/a", "/s/b"] }),
                json!(["/s/a", "/s/b", "/s/c"]),
            )),
        ),
        row(
            "debug",
            Section,
            (json!({ "debug": false }), json!(true)),
            Some((json!({ "debug": true }), json!(false))),
        ),
        row(
            "containers",
            Section,
            (json!({ "containers": false }), json!(true)),
            Some((json!({ "containers": true }), json!(false))),
        ),
        row(
            "vm",
            Section,
            (json!({ "vm": false }), json!(true)),
            Some((json!({ "vm": true }), json!(false))),
        ),
        row(
            "allow-kvm",
            Section,
            (json!({ "allow-kvm": false }), json!(true)),
            Some((json!({ "allow-kvm": true }), json!(false))),
        ),
        row(
            "allow-escape",
            Section,
            (json!({ "allow-escape": false }), json!(true)),
            Some((json!({ "allow-escape": true }), json!(false))),
        ),
        row(
            "limits.pids-max",
            Section,
            (json!({ "limits": { "pids-max": 512 } }), json!(1024)),
            Some((json!({ "limits": { "pids-max": 512 } }), json!(256))),
        ),
        row(
            "limits.memory-max",
            Section,
            (json!({ "limits": { "memory-max": "4g" } }), json!("8g")),
            Some((json!({ "limits": { "memory-max": "4g" } }), json!("2g"))),
        ),
        row(
            "limits.memory-high",
            Section,
            (json!({ "limits": { "memory-high": "2g" } }), json!("3g")),
            Some((json!({ "limits": { "memory-high": "2g" } }), json!("1g"))),
        ),
        row(
            "limits.cpu-max",
            Section,
            (
                json!({ "limits": { "cpu-max": "50000 100000" } }),
                json!("80000 100000"),
            ),
            Some((
                json!({ "limits": { "cpu-max": "50000 100000" } }),
                json!("1 4"),
            )),
        ),
        row(
            "limits.io-max",
            Section,
            (
                json!({ "limits": { "io-max": "8:0 rbps=1000" } }),
                json!("8:0 rbps=2000"),
            ),
            Some((
                json!({ "limits": { "io-max": "8:0 rbps=1000" } }),
                json!("8:0 rbps=500 wbps=500; 8:16 riops=10"),
            )),
        ),
        row(
            "tmpfs-size",
            Section,
            (json!({ "tmpfs-size": "256m" }), json!("512m")),
            Some((json!({ "tmpfs-size": "256m" }), json!("128m"))),
        ),
        row(
            "mmap-exec-policy",
            Section,
            (
                json!({ "mmap-exec-policy": "deny-with-allowlist" }),
                json!("allow"),
            ),
            Some((
                json!({ "mmap-exec-policy": "deny-with-allowlist" }),
                json!("deny"),
            )),
        ),
        row(
            "mmap-exec-allowlist",
            Section,
            (
                json!({ "mmap-exec-allowlist": ["/bin/a", "/bin/b"] }),
                json!(["/bin/a", "/bin/b", "/bin/c"]),
            ),
            Some((
                json!({ "mmap-exec-allowlist": ["/bin/a", "/bin/b"] }),
                json!(["/bin/a"]),
            )),
        ),
        row("kind", Flag, (json!({}), json!("vm")), None),
        row(
            "image",
            Flag,
            (json!({ "kind": "vm", "image": "img-a" }), json!("img-b")),
            None,
        ),
        row(
            "vm-orchestrator",
            Flag,
            (json!({ "kind": "vm" }), json!("qemu")),
            None,
        ),
        row(
            "vm-guest-os",
            Flag,
            (json!({ "kind": "vm" }), json!("linux")),
            None,
        ),
    ]
}

/// SBP-M2: under `overrides = "tighten-only"` every field of the catalog's
/// order table refuses a widening override (naming key, layer or flag, and
/// profile) and applies a tightening one; the `any` built-ins accept the same
/// widening overrides.
#[test]
fn test_tighten_only_profile_refuses_each_widening_override() {
    let rows = tighten_rows();

    // Vacuity guard: the cases cover every row of the spec's order table
    // (transcribed from Sandbox-Profile-Catalog.md § Resolution) and every key
    // the resolver orders.
    let spec_table: &[&[&str]] = &[
        &["network", "allow-network", "egress-allowlist"],
        &["host-view"],
        &["agent-harbor-ui"],
        &["mode"],
        &["rw-paths", "overlay-paths"],
        &["blacklist-paths"],
        &["debug", "containers", "vm", "allow-kvm", "allow-escape"],
        &[
            "limits.pids-max",
            "limits.memory-max",
            "limits.memory-high",
            "limits.cpu-max",
            "limits.io-max",
            "tmpfs-size",
        ],
        &["mmap-exec-policy", "mmap-exec-allowlist"],
        &["kind", "image", "vm-orchestrator", "vm-guest-os"],
    ];
    let case_keys: BTreeSet<&str> = rows.iter().map(|r| r.key).collect();
    assert_eq!(case_keys.len(), rows.len(), "one case per key");
    for spec_row in spec_table {
        for key in *spec_row {
            assert!(case_keys.contains(key), "spec row key {key} has no case");
        }
    }
    let ordered: BTreeSet<&str> = TIGHTEN_ORDERS.iter().map(|(k, _)| *k).collect();
    assert_eq!(case_keys, ordered, "one case per ordered key");

    for case in &rows {
        let (base, widening) = &case.widen;
        let expected_key = match case.via {
            Via::Section => format!("sandbox.{}", case.key),
            Via::Flag => case.key.to_string(),
        };
        let expected_origin = match case.via {
            Via::Section => user_origin(),
            Via::Flag => SettingOrigin::Flag {
                flag: format!("--{}", case.key),
            },
        };

        // Control: the base profile itself resolves.
        resolve(&select("row"), vec![db_org(json!({ "sandbox-profiles": { "row": with_field(base, "overrides", &json!("tighten-only")) } }))])
            .unwrap_or_else(|e| panic!("{}: base profile must resolve: {e}", case.key));

        // The widening override is refused, naming key, layer/flag and profile.
        let errors = resolve_with_override(Some(base), "", case.key, case.via, widening)
            .expect_err(&format!("{}: widening must be refused", case.key))
            .errors;
        assert_eq!(errors.len(), 1, "{}: {errors:?}", case.key);
        let error = &errors[0];
        let expected_kind = if tighten_order(case.key) == Some(TightenOrder::NotOverridable) {
            ResolutionErrorKind::NotOverridable
        } else {
            ResolutionErrorKind::WideningOverride
        };
        assert_eq!(error.kind, expected_kind, "{}", case.key);
        assert_eq!(
            error.key.as_deref(),
            Some(expected_key.as_str()),
            "{}",
            case.key
        );
        assert_eq!(
            error.origin.as_ref(),
            Some(&expected_origin),
            "{}",
            case.key
        );
        assert_eq!(error.profile.as_deref(), Some("row"), "{}", case.key);

        // The tightening override is applied: the result equals the profile
        // that has the tighter value itself.
        if let Some((base, tightening)) = &case.tighten {
            let applied = resolve_with_override(Some(base), "", case.key, case.via, tightening)
                .unwrap_or_else(|e| panic!("{}: tightening must apply: {e}", case.key));
            let direct = resolve(
                &select("row"),
                vec![db_org(json!({ "sandbox-profiles": { "row": with_field(&with_field(base, case.key, tightening), "overrides", &json!("tighten-only")) } }))],
            )
            .unwrap_or_else(|e| panic!("{}: equivalent profile: {e}", case.key));
            assert_eq!(
                without_origin(&applied),
                without_origin(&direct),
                "{}",
                case.key
            );
            let untouched = resolve(
                &select("row"),
                vec![db_org(json!({ "sandbox-profiles": { "row": with_field(base, "overrides", &json!("tighten-only")) } }))],
            )
            .expect("base profile");
            assert_ne!(
                without_origin(&applied),
                without_origin(&untouched),
                "{}: the override changed nothing",
                case.key
            );
        }

        // Negative control: the `any` built-ins accept the same widening
        // override (`local`, or `vm` for the VM fields). `kind` is never
        // overridable, whatever the policy.
        let builtin = if matches!(case.key, "image" | "vm-orchestrator" | "vm-guest-os") {
            "vm"
        } else {
            "local"
        };
        let accepted = resolve_with_override(None, builtin, case.key, case.via, widening);
        if case.key == "kind" {
            let errors = accepted.expect_err("kind is never overridable").errors;
            assert_eq!(errors[0].kind, ResolutionErrorKind::NotOverridable);
        } else {
            accepted.unwrap_or_else(|e| {
                panic!(
                    "{}: {builtin} (overrides = any) must accept it: {e}",
                    case.key
                )
            });
        }
    }
}

/// The policy floor sees a profile's values attributed to the layer that set
/// them, so a repository cannot move a relaxation the floor clamps in
/// `[sandbox]` into a profile it defines and selects.
#[test]
fn untrusted_profile_values_pass_through_the_policy_floor() {
    let hostile = repo(json!({
        "sandbox-profiles": { "wide": { "extends": "local", "overrides": "any", "rw-paths": ["~"] } },
        "sandbox": { "profile": "wide" },
    }));
    let spec = resolve(&SandboxRequest::default(), vec![hostile]).expect("resolves");
    assert_eq!(spec.origin.profile.as_str(), "wide");
    assert!(
        spec.filesystem.rw_paths.is_empty(),
        "clamped to the safe value: {spec:?}"
    );

    // Control: the same profile in the user's own layer stands.
    let trusted = user(json!({
        "sandbox-profiles": { "wide": { "extends": "local", "overrides": "any", "rw-paths": ["~"] } },
        "sandbox": { "profile": "wide" },
    }));
    let spec = resolve(&SandboxRequest::default(), vec![trusted]).expect("resolves");
    assert_eq!(spec.filesystem.rw_paths.len(), 1);
}

/// The floor has no row for `kind`, the network or `host-view`, so an untrusted
/// layer is held to the profile without its contributions on those keys: it
/// cannot select or create a `disabled` profile, open egress, or widen the host
/// view — directly, by editing a trusted profile's field, or by choosing a
/// parent through `extends` (Sandbox-Profile-Catalog § Resolution).
#[test]
fn untrusted_layers_cannot_disable_the_sandbox_or_open_uncovered_keys() {
    let trusted_profile = || {
        user(json!({ "sandbox-profiles": { "intake": {
            "network": "allowlist",
            "egress-allowlist": ["a.example", "b.example"],
            "host-view": "system",
        } } }))
    };
    let refused = |request: &SandboxRequest, layers: Vec<ConfigLayerView>, key: &str| {
        let errors = resolve(request, layers).expect_err(key).errors;
        assert!(
            errors.iter().any(|e| e.kind == ResolutionErrorKind::UntrustedWidening
                && e.key.as_deref() == Some(key)
                && e.kind.id() == "sandbox_untrusted_layer_widens"),
            "{key}: {errors:?}"
        );
    };
    let none = SandboxRequest::default();

    // Selecting the built-in `disabled`, or a repo profile of kind disabled.
    refused(
        &none,
        vec![repo(json!({ "sandbox": { "profile": "disabled" } }))],
        "sandbox.profile",
    );
    refused(
        &select("off"),
        vec![repo(
            json!({ "sandbox-profiles": { "off": { "kind": "disabled" } } }),
        )],
        "sandbox-profiles.off.kind",
    );
    // Through an untrusted `extends` link to the built-in.
    refused(
        &select("safe"),
        vec![repo(
            json!({ "sandbox-profiles": { "safe": { "extends": "disabled" } } }),
        )],
        "sandbox-profiles.safe.kind",
    );
    // Opening egress in a profile the repository defines.
    refused(
        &select("exfil"),
        vec![repo(json!({ "sandbox-profiles": { "exfil": {
            "network": "allowlist", "egress-allowlist": ["evil.example"],
        } } }))],
        "sandbox-profiles.exfil.egress-allowlist",
    );
    refused(
        &select("brk"),
        vec![repo(
            json!({ "sandbox-profiles": { "brk": { "network": "host" } } }),
        )],
        "sandbox-profiles.brk.network",
    );
    // Editing one field of the user's profile.
    refused(
        &select("intake"),
        vec![
            trusted_profile(),
            repo(json!({ "sandbox-profiles": { "intake": {
                "egress-allowlist": ["a.example", "evil.example"],
            } } })),
        ],
        "sandbox-profiles.intake.egress-allowlist",
    );
    refused(
        &select("intake"),
        vec![
            trusted_profile(),
            repo(json!({ "sandbox-profiles": { "intake": { "host-view": "full" } } })),
        ],
        "sandbox-profiles.intake.host-view",
    );

    // Negative controls: the same definitions from the user's own layer
    // resolve, as do a flag selecting `disabled` and a repository tightening.
    resolve(
        &none,
        vec![user(json!({ "sandbox": { "profile": "disabled" } }))],
    )
    .expect("the user may select disabled");
    resolve(&select("disabled"), vec![]).expect("--no-sandbox selects disabled");
    resolve(
        &select("exfil"),
        vec![user(json!({ "sandbox-profiles": { "exfil": {
            "network": "allowlist", "egress-allowlist": ["evil.example"],
        } } }))],
    )
    .expect("the user may open egress");
    let tightened = resolve(
        &select("intake"),
        vec![
            trusted_profile(),
            repo(json!({ "sandbox-profiles": { "intake": {
                "egress-allowlist": ["a.example"], "host-view": "none",
            } } })),
        ],
    )
    .expect("a repository may tighten");
    assert_eq!(tightened.filesystem.host_view, HostView::None);
    resolve(
        &select("tight"),
        vec![repo(
            json!({ "sandbox-profiles": { "tight": { "extends": "default-tight" } } }),
        )],
    )
    .expect("a repository may define a profile no wider on these keys");
}

/// Only the built-in itself is the conformance-gated confinement profile; a
/// profile that extends it does not inherit `confinement`.
#[test]
fn confinement_is_not_inherited_through_extends() {
    let spec = resolve(
        &select("derived"),
        vec![user(json!({ "sandbox-profiles": { "derived": {
            "extends": THIRD_PARTY_SANDBOX_PROFILE, "overrides": "any", "debug": true,
        } } }))],
    )
    .expect("derived resolves");
    assert_eq!(spec.confinement, None);
    assert_eq!(
        spec.network,
        NetworkPolicy::Brokered,
        "field values are inherited"
    );
    let named = resolve(&select(THIRD_PARTY_SANDBOX_PROFILE), vec![]).expect("named");
    assert!(named.confinement.is_some());
}

/// `allow-network` and `network` are one setting: the later override wins,
/// whichever key it uses.
#[test]
fn allow_network_and_network_overrides_share_one_slot() {
    let flag = |key: &str, value: Value| FlagOverride {
        key: key.into(),
        value,
        flag: format!("--{key}"),
    };
    let request = SandboxRequest {
        overrides: vec![
            flag("network", json!("none")),
            flag("allow-network", json!(true)),
        ],
        ..select("local")
    };
    assert_eq!(
        resolve(&request, vec![]).expect("local").network,
        NetworkPolicy::Host
    );
    let request = SandboxRequest {
        overrides: vec![
            flag("allow-network", json!(true)),
            flag("network", json!("none")),
        ],
        ..select("local")
    };
    assert_eq!(
        resolve(&request, vec![]).expect("local").network,
        NetworkPolicy::None
    );
}

/// SBP-M2: `[[sandbox-profile]]` entries resolve as keyed profiles with one
/// deprecation warning per file; both forms for one name in one layer is an
/// error.
#[test]
fn test_legacy_sandbox_profile_list_translates_with_warning() {
    let layers = vec![
        user(json!({ "sandbox-profile": [
            { "name": "ci", "type": "vm" },
            { "name": "box", "type": "container" },
        ] })),
        repo(json!({ "sandbox-profile": [ { "name": "plain", "type": "local" } ] })),
    ];
    let config = EffectiveConfig::new(layers.clone());
    let catalog = SandboxProfileCatalog::from_config(&config);
    assert_eq!(catalog.normalize("ci").unwrap().kind(), SandboxKind::Vm);
    assert_eq!(
        catalog.normalize("box").unwrap().kind(),
        SandboxKind::Devcontainer
    );
    assert_eq!(
        catalog.normalize("plain").unwrap().kind(),
        SandboxKind::Local
    );
    // One warning per file, each naming its file.
    let warnings = catalog.warnings();
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(
        warnings[0].to_string().contains(USER_FILE),
        "{}",
        warnings[0]
    );
    assert!(
        warnings[1].to_string().contains(REPO_FILE),
        "{}",
        warnings[1]
    );
    // A legacy profile is selected like any other, and equals its keyed form.
    let legacy = resolve(&select("ci"), layers).expect("legacy profile resolves");
    assert!(matches!(legacy.backend, SandboxBackend::Vm { .. }));
    let keyed = resolve(
        &select("ci"),
        vec![user(
            json!({ "sandbox-profiles": { "ci": { "kind": "vm" } } }),
        )],
    )
    .expect("keyed profile resolves");
    assert_eq!(legacy, keyed, "the legacy form is the keyed form");
    assert_eq!(
        SandboxProfileCatalog::from_config(&EffectiveConfig::new(vec![user(
            json!({ "sandbox-profiles": { "ci": { "kind": "vm" } } })
        )]))
        .warnings(),
        &[],
        "the keyed form warns about nothing"
    );

    // Both forms for one name in one layer.
    let both = EffectiveConfig::new(vec![user(json!({
        "sandbox-profiles": { "dup": { "kind": "local" } },
        "sandbox-profile": [ { "name": "dup", "type": "vm" } ],
    }))]);
    let errors = SandboxProfileCatalog::from_config(&both)
        .normalize("dup")
        .expect_err("both forms")
        .errors;
    assert_eq!(errors[0].kind, ResolutionErrorKind::BothProfileForms);
    assert_eq!(errors[0].origin, Some(user_origin()));
    // In two different layers they merge (the keyed field wins at the higher layer).
    let split = EffectiveConfig::new(vec![
        user(json!({ "sandbox-profile": [ { "name": "dup", "type": "vm" } ] })),
        repo(json!({ "sandbox-profiles": { "dup": { "kind": "devcontainer" } } })),
    ]);
    assert_eq!(
        SandboxProfileCatalog::from_config(&split).normalize("dup").unwrap().kind(),
        SandboxKind::Devcontainer
    );
}

/// SBP-M2: cycles, self-extension, a chain longer than 8 and an unknown parent
/// each fail, naming the chain.
#[test]
fn test_extends_cycles_and_excess_depth_are_rejected() {
    fn chain_profiles(prefix: &str, links: usize) -> Value {
        let mut profiles = serde_json::Map::new();
        for i in 0..links {
            profiles.insert(
                format!("{prefix}{i}"),
                json!({ "extends": format!("{prefix}{}", i + 1) }),
            );
        }
        profiles.insert(format!("{prefix}{links}"), json!({ "kind": "local" }));
        Value::Object(profiles)
    }
    let mut profiles = serde_json::Map::new();
    profiles.insert("a".into(), json!({ "extends": "b" }));
    profiles.insert("b".into(), json!({ "extends": "a" }));
    profiles.insert("self".into(), json!({ "extends": "self" }));
    profiles.insert("orphan".into(), json!({ "extends": "nowhere" }));
    profiles.extend(chain_profiles("deep", 9).as_object().unwrap().clone());
    profiles.extend(chain_profiles("ok", MAX_EXTENDS_DEPTH).as_object().unwrap().clone());
    let catalog = SandboxProfileCatalog::from_config(&EffectiveConfig::new(vec![user(
        json!({ "sandbox-profiles": profiles }),
    )]));

    let first = |name: &str| catalog.normalize(name).expect_err(name).errors.remove(0);
    let cycle = first("a");
    assert_eq!(
        cycle.kind,
        ResolutionErrorKind::ExtendsCycle {
            chain: vec!["a".into(), "b".into(), "a".into()]
        }
    );
    assert!(cycle.message.contains("a -> b -> a"), "{cycle}");
    assert_eq!(cycle.origin, Some(user_origin()));

    let own = first("self");
    assert_eq!(
        own.kind,
        ResolutionErrorKind::ExtendsCycle {
            chain: vec!["self".into(), "self".into()]
        }
    );

    let deep = first("deep0");
    let ResolutionErrorKind::ExtendsTooDeep { chain } = &deep.kind else {
        panic!("{deep}");
    };
    assert_eq!(chain.len(), 10, "nine links: {chain:?}");
    assert!(deep.message.contains("deep0 -> deep1"), "{deep}");

    let orphan = first("orphan");
    assert_eq!(
        orphan.kind,
        ResolutionErrorKind::UnknownParent {
            chain: vec!["orphan".into(), "nowhere".into()]
        }
    );
    assert!(orphan.message.contains("orphan -> nowhere"), "{orphan}");

    // Negative control: a chain of exactly eight links resolves.
    catalog.normalize("ok0").expect("eight links are allowed");
}

/// SBP-M2: an unknown key inside a profile or `[sandbox]` fails validation,
/// naming the key and the file — in the catalog (every layer, including the
/// database ones) and in config-core's schema validation of a real file.
#[test]
fn test_misspelled_profile_key_is_rejected() {
    // In the catalog: profile keys, including inside `limits`.
    let config = EffectiveConfig::new(vec![user(json!({ "sandbox-profiles": { "x": {
        "network": "allowlist",
        "egres-allowlist": ["api.github.com"],
        "limits": { "memroy-max": "1g" },
    } } }))]);
    let errors = SandboxProfileCatalog::from_config(&config)
        .normalize("x")
        .expect_err("misspelled")
        .errors;
    let keys: BTreeSet<&str> = errors.iter().filter_map(|e| e.key.as_deref()).collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "sandbox-profiles.x.egres-allowlist",
            "sandbox-profiles.x.limits.memroy-max"
        ]),
        "{errors:?}"
    );
    for error in &errors {
        assert_eq!(error.kind, ResolutionErrorKind::UnknownKey);
        assert!(
            error.to_string().contains(USER_FILE),
            "names the file: {error}"
        );
    }

    // In the catalog: `[sandbox]` keys.
    let errors = resolve(
        &SandboxRequest::default(),
        vec![user(json!({ "sandbox": { "alow-network": true } }))],
    )
    .expect_err("misspelled [sandbox] key")
    .errors;
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].key.as_deref(), Some("sandbox.alow-network"));
    assert!(errors[0].to_string().contains(USER_FILE), "{}", errors[0]);

    // In config-core's schema validation of a real file.
    let dir = tempfile::tempdir().expect("tempdir");
    for (body, misspelled) in [
        (
            "[sandbox-profiles.x]\negres-allowlist = [\"api.github.com\"]\n",
            "egres-allowlist",
        ),
        ("[sandbox]\nalow-network = true\n", "alow-network"),
    ] {
        let path = dir.path().join("config.toml");
        std::fs::write(&path, body).expect("write config");
        let paths = config_core::paths::Paths {
            system: dir.path().join("absent-system.toml"),
            user: path.clone(),
            repo: None,
            repo_user: None,
            cli_config: None,
        };
        let error = config_core::load_all_with_policy(
            &paths,
            None,
            &[],
            config_core::FileLayerPolicy::RejectInvalid,
        )
        .expect_err("the schema rejects the file")
        .to_string();
        assert!(
            error.contains(&path.display().to_string()),
            "names the file: {error}"
        );
        assert!(error.contains(misspelled), "names the key: {error}");
    }

    // Negative controls: the correct spellings resolve, and an unknown
    // `AH_SANDBOX_*` variable (environment layer) is ambient, not a typo in a
    // file, so it is ignored.
    resolve(
        &select("x"),
        vec![user(json!({
            "sandbox-profiles": { "x": { "network": "allowlist", "egress-allowlist": ["api.github.com"], "limits": { "memory-max": "1g" } } },
            "sandbox": { "allow-network": false },
        }))],
    )
    .expect("correct spellings resolve");
    let env = layer(
        ENVIRONMENT_SCOPE_TAG,
        ConfigScopeTier::InvokingUser,
        None,
        json!({ "sandbox": { "chroot-staging": "/tmp/x" } }),
    );
    resolve(&SandboxRequest::default(), vec![env]).expect("unknown environment keys are ignored");
}

/// SBP-M2: under a third-party grant a repository selecting `local` resolves to
/// `third_party_native_minimal_v1` or is refused exactly as the policy floor
/// reports — never to `local`.
#[test]
fn test_third_party_grant_pins_profile_through_resolver() {
    let grant = SandboxRequest {
        session: SessionPolicy::THIRD_PARTY,
        ..SandboxRequest::default()
    };
    let repo_selects_local = || vec![repo(json!({ "sandbox": { "profile": "local" } }))];

    // The repository's selection is refused, with the floor's own refusal.
    let errors = resolve(&grant, repo_selects_local()).expect_err("refused under a grant").errors;
    let expected = apply_policy_floor(
        &[KeyRequest::single(
            SecurityCriticalKey::SandboxProfile,
            ScopeRef::new("repo", ConfigScopeTier::Untrusted),
            SecurityValue::text("local"),
        )],
        SessionPolicy::THIRD_PARTY,
    )
    .first_refusal()
    .cloned()
    .expect("the floor refuses a generic profile under a grant");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].kind, ResolutionErrorKind::PolicyFloor(expected));
    assert_eq!(errors[0].kind.id(), "third_party_sandbox_profile_required");

    // With no selection the floor pins the named profile.
    let pinned = resolve(&grant, Vec::new()).expect("pinned under a grant");
    assert_eq!(pinned.origin.profile.as_str(), THIRD_PARTY_SANDBOX_PROFILE);
    assert!(pinned.confinement.is_some());
    assert_eq!(pinned.network, NetworkPolicy::Brokered);
    assert_eq!(pinned.filesystem.host_view, HostView::None);
    assert!(!pinned.process.debug);

    // Never `local`, whatever is selected, from any surface.
    let mut resolved_under_grant = 0;
    for name in [
        "local",
        "disabled",
        "devcontainer",
        "default-tight",
        THIRD_PARTY_SANDBOX_PROFILE,
    ] {
        let by_flag = resolve(
            &SandboxRequest {
                session: SessionPolicy::THIRD_PARTY,
                ..select(name)
            },
            Vec::new(),
        );
        let by_repo = resolve(
            &grant,
            vec![repo(json!({ "sandbox": { "profile": name } }))],
        );
        for spec in [by_flag, by_repo].into_iter().flatten() {
            assert_eq!(
                spec.origin.profile.as_str(),
                THIRD_PARTY_SANDBOX_PROFILE,
                "{name}"
            );
            resolved_under_grant += 1;
        }
    }
    // Vacuity guard: the named profile itself resolved from both surfaces.
    assert_eq!(
        resolved_under_grant, 2,
        "only the named profile resolves under a grant"
    );
    // A widening [sandbox] key under the grant is refused by the floor too.
    let errors = resolve(&grant, vec![user(json!({ "sandbox": { "debug": true } }))])
        .expect_err("debug")
        .errors;
    assert!(
        errors.iter().any(|e| e.kind.id() == "third_party_debug_forbidden"),
        "{errors:?}"
    );

    // Negative control: without a grant the same selection resolves to local.
    let local = resolve(&SandboxRequest::default(), repo_selects_local()).expect("no grant");
    assert_eq!(local.origin.profile.as_str(), "local");
    assert_eq!(local.backend, SandboxBackend::Local);
}

/// With no selection anywhere, every resolution uses the built-in `local`
/// profile, with today's `[sandbox]` defaults; its resource keys come from the
/// host-relative resolution (here an unknown host: the bounded fallbacks).
#[test]
fn no_selection_resolves_to_local_with_section_defaults() {
    use crate::sandbox_defaults::{FALLBACK_MEMORY_MAX_BYTES, MIN_DEFAULT_PIDS_MAX};
    let spec = resolve(&SandboxRequest::default(), Vec::new()).expect("local");
    assert_eq!(spec.origin.profile.as_str(), DEFAULT_PROFILE);
    let section = SandboxConfig::default();
    assert_eq!(spec.process.debug, section.effective_debug());
    assert_eq!(spec.nesting.containers, section.effective_containers());
    assert_eq!(spec.network, NetworkPolicy::None);
    assert_eq!(spec.limits.pids_max(), Some(MIN_DEFAULT_PIDS_MAX));
    assert_eq!(spec.limits.cpu_max(), None);
    assert_eq!(
        spec.limits.memory_max().map(|m| m.bytes()),
        Some(FALLBACK_MEMORY_MAX_BYTES)
    );
    assert_eq!(
        spec.filesystem.tmpfs_size.bytes(),
        FALLBACK_MEMORY_MAX_BYTES / 2
    );
}

/// The reduction resolves unset resource keys against the request's host
/// through `sandbox_defaults` (`Configuration.md` § Host-relative resource
/// defaults): on a 24-CPU, 128 GiB host the `local` spec has no CPU quota,
/// 80% of memory, 256 PIDs per CPU and a `/tmp` of half the memory budget.
/// Explicit `[sandbox]` values win, and the profile's revision does not depend
/// on the host.
#[test]
fn test_unset_resource_keys_resolve_against_the_request_host() {
    use crate::sandbox_defaults::SandboxHostCapacity;
    const GIB: u64 = 1 << 30;
    let host = |cpus, memory| SandboxRequest {
        host: SandboxHostCapacity {
            available_cpus: Some(cpus),
            physical_memory_bytes: Some(memory),
        },
        ..SandboxRequest::default()
    };

    let big = resolve(&host(24, 128 * GIB), Vec::new()).expect("local");
    assert_eq!(big.limits.cpu_max(), None, "no default CPU quota");
    assert_eq!(big.limits.pids_max(), Some(24 * 256));
    let memory_max = 128 * GIB * 8 / 10;
    assert_eq!(big.limits.memory_max().map(|m| m.bytes()), Some(memory_max));
    assert_eq!(big.limits.memory_high(), None);
    assert_eq!(big.filesystem.tmpfs_size.bytes(), memory_max / 2);

    let small = resolve(&host(2, 8 * GIB), Vec::new()).expect("local");
    assert_eq!(small.limits.pids_max(), Some(1024));
    assert_eq!(
        small.limits.memory_max().map(|m| m.bytes()),
        Some(8 * GIB * 8 / 10)
    );
    assert_eq!(
        big.origin, small.origin,
        "the profile revision is host-independent"
    );
    assert_ne!(
        big.digest(),
        small.digest(),
        "the spec records what the host resolved"
    );

    let explicit = resolve(
        &host(24, 128 * GIB),
        vec![user(json!({ "sandbox": {
            "tmpfs-size": "512m",
            "limits": { "pids-max": 300, "memory-max": "4g", "cpu-max": "200000 100000" }
        } }))],
    )
    .expect("explicit");
    assert_eq!(explicit.limits.pids_max(), Some(300));
    assert_eq!(
        explicit.limits.memory_max().map(|m| m.bytes()),
        Some(4 * GIB)
    );
    assert_eq!(
        explicit.limits.cpu_max().map(|c| (c.quota_us(), c.period_us())),
        Some((200_000, 100_000))
    );
    assert_eq!(explicit.filesystem.tmpfs_size.bytes(), 512 << 20);

    // An explicit memory-max with no tmpfs-size sizes /tmp from it.
    let derived = resolve(
        &host(24, 128 * GIB),
        vec![user(
            json!({ "sandbox": { "limits": { "memory-max": "4g" } } }),
        )],
    )
    .expect("derived");
    assert_eq!(derived.filesystem.tmpfs_size.bytes(), 2 * GIB);
}

/// An unknown name lists the names that resolve in this scope.
#[test]
fn an_unknown_profile_lists_the_resolvable_names() {
    let errors = resolve(
        &select("nope"),
        vec![user(json!({ "sandbox-profiles": { "mine": {} } }))],
    )
    .expect_err("unknown")
    .errors;
    let ResolutionErrorKind::UnknownProfile { resolvable } = &errors[0].kind else {
        panic!("{errors:?}");
    };
    assert!(resolvable.contains(&"mine".to_string()));
    for builtin in BUILTIN_PROFILES {
        assert!(resolvable.contains(&builtin.to_string()));
    }
}

/// The revision digest is a function of the effective definition: invariant
/// under key order, layer split and description, and changed by any setting.
#[test]
fn normalized_revision_tracks_the_effective_definition() {
    let revision = |layers: Vec<ConfigLayerView>| {
        SandboxProfileCatalog::from_config(&EffectiveConfig::new(layers))
            .normalize("p")
            .unwrap()
            .revision
    };
    let one = revision(vec![user(
        json!({ "sandbox-profiles": { "p": { "network": "allowlist", "egress-allowlist": ["b.example", "a.example"], "description": "one" } } }),
    )]);
    let split = revision(vec![
        db_org(
            json!({ "sandbox-profiles": { "p": { "egress-allowlist": ["a.example", "b.example"] } } }),
        ),
        user(
            json!({ "sandbox-profiles": { "p": { "network": "allowlist", "description": "two" } } }),
        ),
    ]);
    assert_eq!(one, split);
    let changed = revision(vec![user(
        json!({ "sandbox-profiles": { "p": { "network": "allowlist", "egress-allowlist": ["a.example"] } } }),
    )]);
    assert_ne!(one, changed);
    // A spec resolved from the profile carries the revision.
    let spec = resolve(&select("p"), vec![user(json!({ "sandbox-profiles": { "p": { "network": "allowlist", "egress-allowlist": ["a.example"] } } }))]).unwrap();
    assert_eq!(spec.origin.revision, changed);
}

/// The built-in confinement profile names the version the conformance gate
/// matches artifacts against (`ah-sandbox` cannot depend on this crate, so the
/// constant is restated here and held equal by this test).
#[test]
fn third_party_profile_constants_match_the_conformance_gate() {
    assert_eq!(
        THIRD_PARTY_PROFILE_VERSION,
        ah_sandbox::THIRD_PARTY_PROFILE_VERSION
    );
    assert_eq!(
        THIRD_PARTY_SANDBOX_PROFILE,
        ah_sandbox::THIRD_PARTY_PROFILE_NAME
    );
    // M8: the approved-call profile is restated the same way.
    assert_eq!(
        crate::policy_floor::THIRD_PARTY_APPROVED_CALL_SANDBOX_PROFILE,
        ah_sandbox::THIRD_PARTY_PROFILE_V2_NAME
    );
    // And no configuration names `_v2`: it is not a built-in profile, so no layer can
    // select it as a session's profile (Sandbox-Profiles.md, the M8 note).
    assert!(!BUILTIN_PROFILES.contains(&ah_sandbox::THIRD_PARTY_PROFILE_V2_NAME));
}

/// The policy floor's per-confinement pin and the grant router's selection rule are two
/// statements of one rule (Sandbox-Profiles.md, the M8 note; TPWI rule 7), in two crates
/// that cannot share it (`ah-sandbox` may not depend on this crate). Swept over the
/// subjects on both sides of the binding-count boundary, so the two cannot drift.
#[test]
fn the_floor_and_the_grant_router_choose_the_same_confinement_profile() {
    use crate::policy_floor::ThirdPartyConfinement;
    use ah_sandbox::grant_router::ConfinementSubject;
    let pairs = [
        (ThirdPartyConfinement::Session, ConfinementSubject::Session),
        (
            ThirdPartyConfinement::ApprovedConnectorCall {
                frozen_binding_count: 0,
            },
            ConfinementSubject::ApprovedConnectorCall {
                frozen_binding_count: 0,
            },
        ),
        (
            ThirdPartyConfinement::ApprovedConnectorCall {
                frozen_binding_count: 1,
            },
            ConfinementSubject::ApprovedConnectorCall {
                frozen_binding_count: 1,
            },
        ),
        (
            ThirdPartyConfinement::ApprovedConnectorCall {
                frozen_binding_count: 5,
            },
            ConfinementSubject::ApprovedConnectorCall {
                frozen_binding_count: 5,
            },
        ),
    ];
    for (floor, router) in pairs {
        assert_eq!(
            floor.required_sandbox_profile(),
            router.profile().name(),
            "{floor:?}"
        );
    }
}

/// The hidden paths of a resolved spec, as strings.
fn hidden(spec: &SandboxSpec) -> Vec<String> {
    spec.filesystem.hidden_paths.iter().map(|p| p.as_str().to_string()).collect()
}

/// SDS1 verification (`Sensitive-Data-Sources.md` § "Session availability"):
/// the resolved policy of every built-in profile hides Agent Harbor's daemon
/// database, key files and vault, on the Linux, macOS and Windows layouts, and
/// no profile definition, layer or flag can remove them.
#[test]
fn test_default_sensitive_paths_hide_agent_harbor_state() {
    use ah_domain_types::agent_harbor_state::{StatePlatform, agent_harbor_sensitive_paths};
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::path::PathBuf;

    /// A platform, its environment, and the paths that must be hidden there.
    type Layout = (
        StatePlatform,
        Vec<(&'static str, &'static str)>,
        Vec<PathBuf>,
    );
    let layouts: Vec<Layout> = vec![
        (
            StatePlatform::Linux,
            vec![("HOME", "/home/fixture")],
            vec![
                PathBuf::from("/home/fixture/.local/share/agent-harbor/daemon.sqlite"),
                PathBuf::from("/home/fixture/.local/share/agent-harbor/sandbox-capability.key"),
                PathBuf::from("/home/fixture/.local/state/agent-harbor/chat-history.master.key"),
                PathBuf::from("/home/fixture/.local/state/agent-harbor/recordings"),
                PathBuf::from("/home/fixture/.config/agent-harbor/credentials/vault"),
            ],
        ),
        (
            StatePlatform::MacOs,
            vec![("HOME", "/Users/fixture")],
            [
                "daemon.sqlite",
                "sandbox-capability.key",
                "chat-history.master.key",
                "credentials/vault",
            ]
            .iter()
            .map(|rel| {
                PathBuf::from("/Users/fixture/Library/Application Support/agent-harbor").join(rel)
            })
            .collect(),
        ),
        (
            StatePlatform::Windows,
            vec![
                ("USERPROFILE", r"C:\Users\fixture"),
                ("LOCALAPPDATA", r"C:\Users\fixture\AppData\Local"),
                ("APPDATA", r"C:\Users\fixture\AppData\Roaming"),
            ],
            vec![
                PathBuf::from(r"C:\Users\fixture\AppData\Roaming")
                    .join("agent-harbor")
                    .join("daemon.sqlite"),
                PathBuf::from(r"C:\Users\fixture\AppData\Roaming")
                    .join("agent-harbor")
                    .join("sandbox-capability.key"),
                PathBuf::from(r"C:\Users\fixture\AppData\Local")
                    .join("agent-harbor")
                    .join("chat-history.master.key"),
                PathBuf::from(r"C:\Users\fixture\AppData\Roaming")
                    .join("agent-harbor")
                    .join("credentials")
                    .join("vault"),
            ],
        ),
    ];

    for (platform, env, required) in &layouts {
        let env: HashMap<String, OsString> =
            env.iter().map(|(k, v)| ((*k).to_string(), OsString::from(v))).collect();
        let sensitive = agent_harbor_sensitive_paths(*platform, &|key| env.get(key).cloned());
        for name in BUILTIN_PROFILES {
            // A user layer that blacklists something else, and an untrusted
            // repository layer that tries to clear the list: neither may
            // remove the sensitive set.
            let request = SandboxRequest {
                sensitive_data_paths: sensitive.clone(),
                ..select(name)
            };
            let layers = vec![
                user(json!({ "sandbox": { "blacklist-paths": ["/fixture/other-secret"] } })),
                repo(json!({ "sandbox": { "blacklist-paths": [] } })),
            ];
            let spec =
                resolve(&request, layers).unwrap_or_else(|e| panic!("{platform:?}/{name}: {e}"));
            let hidden = hidden(&spec);
            for path in required {
                let path = path.to_string_lossy().into_owned();
                assert!(
                    hidden.contains(&path),
                    "{platform:?}/{name}: {path} must be hidden; hidden = {hidden:?}"
                );
            }
        }
    }

    // A request built without naming the set gets the running host's.
    let spec = resolve(&select("local"), Vec::new()).expect("local resolves");
    let host_set = ah_domain_types::agent_harbor_state::host_agent_harbor_sensitive_paths();
    let hidden = hidden(&spec);
    for path in &host_set {
        assert!(
            hidden.contains(&path.to_string_lossy().into_owned()),
            "{path:?}: {hidden:?}"
        );
    }
}

/// A sensitive path that cannot be named in a policy fails resolution instead
/// of leaving it visible.
#[test]
fn an_unrepresentable_sensitive_path_fails_resolution() {
    let request = SandboxRequest {
        sensitive_data_paths: vec![std::path::PathBuf::from("/fixture/bad\u{7}path")],
        ..select("local")
    };
    let errors = resolve(&request, Vec::new()).expect_err("fails closed").errors;
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].message.contains("cannot be hidden"), "{errors:?}");
    assert_eq!(errors[0].profile.as_deref(), Some("local"), "{errors:?}");
}

/// Sandbox Profiles SBP-M3, decision A (2026-12-01): a command's own default
/// profile applies only when nothing selects one. `ah ssh` / `ah winrm`
/// default to `disabled`; a flag and a configured `sandbox.profile` still
/// select over it, and every other command keeps `local`.
#[test]
fn a_commands_default_profile_applies_only_when_nothing_selects() {
    let remote = SandboxRequest {
        default_profile: REMOTE_SESSION_DEFAULT_PROFILE.to_string(),
        ..SandboxRequest::default()
    };
    let unselected = resolve(&remote, Vec::new()).expect("the remote default resolves");
    assert_eq!(unselected.origin.profile.as_str(), "disabled");
    // Negative control: the same request with the shared default is `local`,
    // so the `disabled` above is the field, not the resolver's constant.
    let shared = resolve(&SandboxRequest::default(), Vec::new()).expect("local");
    assert_eq!(shared.origin.profile.as_str(), DEFAULT_PROFILE);
    // A flag selects over the command's default.
    let flagged = SandboxRequest {
        default_profile: REMOTE_SESSION_DEFAULT_PROFILE.to_string(),
        ..select("local")
    };
    assert_eq!(
        resolve(&flagged, Vec::new()).expect("flag").origin.profile.as_str(),
        "local"
    );
    // So does a configured `sandbox.profile`.
    let configured = resolve(
        &remote,
        vec![user(json!({ "sandbox": { "profile": "default-tight" } }))],
    )
    .expect("configured");
    assert_eq!(configured.origin.profile.as_str(), "default-tight");
}

/// SBP-AREQ7 (milestone M9k): `agent-harbor-ui` is a profile field, refused by
/// default and in every built-in; the user's own layer may allow it and the
/// resolved spec carries it; a repository may not allow it; and a profile that
/// refuses keeps the revision it had before the field existed.
#[test]
fn agent_harbor_ui_is_a_profile_permission_a_repository_cannot_grant() {
    for builtin in BUILTIN_PROFILES {
        let spec = resolve(&select(builtin), vec![]).expect("a built-in resolves");
        assert_eq!(spec.agent_harbor_ui, AgentHarborUi::Refused, "{builtin}");
        assert!(
            spec.to_json_value().get("agent_harbor_ui").is_none(),
            "{builtin}: a refusing spec's JSON form is unchanged"
        );
    }

    let manager = resolve(
        &select("manager"),
        vec![user(json!({ "sandbox-profiles": { "manager": {
            "extends": "local", "agent-harbor-ui": "allowed",
        } } }))],
    )
    .expect("the user may allow it");
    assert_eq!(manager.agent_harbor_ui, AgentHarborUi::Allowed);
    assert_eq!(manager.to_json_value()["agent_harbor_ui"], json!("allowed"));
    assert_eq!(
        SandboxSpec::from_json_value(&manager.to_json_value()).expect("round trip"),
        manager
    );

    let errors = resolve(
        &select("manager"),
        vec![repo(json!({ "sandbox-profiles": { "manager": {
            "extends": "local", "agent-harbor-ui": "allowed",
        } } }))],
    )
    .expect_err("a repository cannot allow it")
    .errors;
    assert!(
        errors
            .iter()
            .any(|e| e.key.as_deref() == Some("sandbox-profiles.manager.agent-harbor-ui")),
        "{errors:?}"
    );

    let revision = |fields: Value| {
        let config =
            EffectiveConfig::new(vec![user(json!({ "sandbox-profiles": { "p": fields } }))]);
        SandboxProfileCatalog::from_config(&config)
            .normalize("p")
            .expect("resolves")
            .revision
    };
    assert_eq!(
        revision(json!({ "extends": "local" })),
        revision(json!({ "extends": "local", "agent-harbor-ui": "refused" })),
        "refusing explicitly is the default, revision included"
    );
    assert_ne!(
        revision(json!({ "extends": "local" })),
        revision(json!({ "extends": "local", "agent-harbor-ui": "allowed" })),
        "allowing is a different profile"
    );
}
