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

/// The cases of [`tighten_rows`] as a trusted layer's profile and a wider value
/// for one of its fields.
fn untrusted_cases() -> Vec<Row> {
    tighten_rows()
        .into_iter()
        .map(|mut case| {
            match case.key {
                // The list has an effect only under the policy that names it.
                "mmap-exec-allowlist" => {
                    case.widen.0["mmap-exec-policy"] = json!("deny-with-allowlist");
                }
                // The user's profile states a value, which then stands.
                "kind" => case.widen.0["kind"] = json!("local"),
                "vm-orchestrator" => case.widen.0["vm-orchestrator"] = json!("lima"),
                "vm-guest-os" => case.widen.0["vm-guest-os"] = json!("macos"),
                _ => {}
            }
            case
        })
        .collect()
}

/// The keys an [`ResolutionErrorKind::UntrustedWidening`] refusal names; every
/// error must be one, from the repository's layer.
fn widened_keys(errors: SandboxResolutionErrors) -> Vec<String> {
    errors
        .errors
        .into_iter()
        .map(|e| {
            assert_eq!(e.kind, ResolutionErrorKind::UntrustedWidening, "{e}");
            assert_eq!(
                e.origin,
                Some(SettingOrigin::Layer {
                    scope: "repo".into(),
                    origin: Some(REPO_FILE.into()),
                }),
                "{e}"
            );
            e.key.expect("a refusal names its key")
        })
        .collect()
}

/// An untrusted layer never makes the selected profile wider, for every field of the
/// tighten-only table: set in the user's profile, or as a `[sandbox]` override of
/// it. The launch is refused, or it runs with exactly what the user's own layers
/// give. The user's own wider value applies.
#[test]
fn an_untrusted_layer_never_widens_a_field_of_the_result() {
    let mut refused = BTreeSet::new();
    let cases = untrusted_cases();
    for case in &cases {
        let (fields, widening) = &case.widen;
        // The most permissive policy, so only the layer's trust is in question.
        let profile = with_field(fields, "overrides", &json!("any"));
        let users = || user(json!({ "sandbox-profiles": { "p": profile } }));
        let without = resolve(&select("p"), vec![users()]).expect("the user's profile resolves");

        let field = with_field(&json!({}), case.key, widening);
        let mut routes = vec![json!({ "sandbox-profiles": { "p": field } })];
        if let (Via::Section, (Some(section), _)) =
            (case.via, override_for(case.key, case.via, widening))
        {
            routes.push(section);
        }
        for document in routes {
            match resolve(&select("p"), vec![users(), repo(document.clone())]) {
                // The floor empties a path list that an untrusted layer grew in the
                // profile: stricter than the user's, never wider.
                Ok(spec)
                    if (case.key == "rw-paths" && spec.filesystem.rw_paths.is_empty())
                        || (case.key == "overlay-paths"
                            && spec.filesystem.overlay_paths.is_empty()) => {}
                Ok(spec) => assert_eq!(
                    without_origin(&spec),
                    without_origin(&without),
                    "{}: {document}",
                    case.key
                ),
                Err(errors) => {
                    widened_keys(errors);
                    refused.insert(case.key);
                }
            }
            // Control: the same value from the user's own layer applies.
            let own = resolve(&select("p"), vec![users(), user(document)])
                .unwrap_or_else(|e| panic!("{}: the user's own value: {e}", case.key));
            assert_ne!(
                without_origin(&own),
                without_origin(&without),
                "{}",
                case.key
            );
        }
    }
    // The policy floor clamps the others, whichever way they are set.
    let clamped = ["allow-kvm", "overlay-paths", "rw-paths"];
    let expected: BTreeSet<&str> =
        cases.iter().map(|case| case.key).filter(|key| !clamped.contains(key)).collect();
    assert_eq!(refused, expected);
}

/// A repository may not choose another parent for the user's profile. The refusal
/// also names each setting that would be wider.
#[test]
fn an_untrusted_parent_does_not_drop_what_the_users_parent_set() {
    let strict = json!({
        "network": "none",
        "host-view": "system",
        "mode": "static",
        "debug": false,
        "containers": false,
        "vm": false,
        "allow-kvm": false,
        "allow-escape": false,
        "rw-paths": ["/w"],
        "overlay-paths": ["/o"],
        "blacklist-paths": ["/s"],
        "tmpfs-size": "256m",
        "limits": {
            "pids-max": 512,
            "memory-max": "1g",
            "memory-high": "512m",
            "cpu-max": "50000 100000",
            "io-max": "8:0 rbps=1000",
        },
        "mmap-exec-policy": "deny-with-allowlist",
        "mmap-exec-allowlist": ["/bin/a"],
    });
    let users = || {
        user(json!({ "sandbox-profiles": {
            "strict": strict,
            "worker": { "extends": "strict" },
        } }))
    };
    let reparent =
        |parent: &str| json!({ "sandbox-profiles": { "worker": { "extends": parent } } });
    resolve(&select("worker"), vec![users()]).expect("control: the user's own profile");

    // Vacuity guard: the strict profile sets every field that has an order.
    for (key, order) in TIGHTEN_ORDERS {
        let set = match key.strip_prefix("limits.") {
            Some(limit) => strict["limits"].get(limit).is_some(),
            None => strict.get(key).is_some(),
        };
        let aside = matches!(*key, "allow-network" | "egress-allowlist")
            || *order == TightenOrder::NotOverridable;
        assert!(set || aside, "{key} is not covered");
    }

    let errors = resolve(&select("worker"), vec![users(), repo(reparent("local"))])
        .expect_err("a repository cannot choose a wider parent");
    let found: BTreeSet<String> = widened_keys(errors).into_iter().collect();
    // Not here: the fields whose default is already the strictest value, and the
    // allowlist of a policy that no longer applies.
    let expected: BTreeSet<String> = [
        "allow-escape",
        "blacklist-paths",
        "containers",
        "debug",
        "extends",
        "host-view",
        "limits.cpu-max",
        "limits.io-max",
        "limits.memory-high",
        "limits.memory-max",
        "limits.pids-max",
        "mmap-exec-policy",
        "mode",
        "tmpfs-size",
        "vm",
    ]
    .iter()
    .map(|key| format!("sandbox-profiles.worker.{key}"))
    .collect();
    assert_eq!(found, expected);

    // A parent that is as strict, or stricter, is refused too: for its own sake.
    let stricter = json!({ "sandbox-profiles": {
        "stricter": { "extends": "strict", "blacklist-paths": ["/s", "/t"] },
        "worker": { "extends": "stricter" },
    } });
    let errors = resolve(&select("worker"), vec![users(), repo(stricter)])
        .expect_err("the parent is the user's to choose");
    assert_eq!(widened_keys(errors), ["sandbox-profiles.worker.extends"]);

    // Further up the chain as well, and where the user's profile has no parent.
    for changed in ["strict", "alone"] {
        let alone = user(json!({ "sandbox-profiles": {
            "alone": { "host-view": "none" },
            "below": { "extends": changed },
        } }));
        let to = json!({ "sandbox-profiles": { changed: { "extends": "local" } } });
        let errors = resolve(&select("below"), vec![users(), alone, repo(to)])
            .expect_err("nor of a profile in between");
        assert!(
            widened_keys(errors).contains(&format!("sandbox-profiles.{changed}.extends")),
            "{changed}"
        );
    }

    // Control: the user may choose another parent.
    resolve(&select("worker"), vec![users(), user(reparent("local"))])
        .expect("the user may choose it");
}

/// With one setting in the user's parent profile, the refusal of another parent
/// names that setting as well.
fn a_dropped_field_is_refused_by_name(field: &str, strict: Value) {
    let users = user(json!({ "sandbox-profiles": {
        "strict": { "overrides": "any", field: strict },
        "worker": { "extends": "strict" },
    } }));
    let changed = repo(json!({ "sandbox-profiles": { "worker": { "extends": "local" } } }));
    let errors = resolve(&select("worker"), vec![users, changed]).expect_err(field);
    assert_eq!(
        widened_keys(errors),
        [
            "sandbox-profiles.worker.extends".to_string(),
            format!("sandbox-profiles.worker.{field}"),
        ]
    );
}

#[test]
fn an_untrusted_parent_cannot_widen_host_view() {
    a_dropped_field_is_refused_by_name("host-view", json!("system"));
}

#[test]
fn an_untrusted_parent_cannot_widen_mode() {
    a_dropped_field_is_refused_by_name("mode", json!("static"));
}

#[test]
fn an_untrusted_parent_cannot_widen_allow_escape() {
    a_dropped_field_is_refused_by_name("allow-escape", json!(false));
}

/// A repository's own profile may tighten what it inherits from a profile of the
/// user or a built-in, and loosen nothing of it.
#[test]
fn an_untrusted_profile_only_tightens_what_it_inherits() {
    let strict = || {
        user(json!({ "sandbox-profiles": { "strict": {
            "host-view": "system", "allow-escape": false, "limits": { "memory-max": "4g" },
        } } }))
    };
    let theirs = |parent: &str, field: &str, value: Value| {
        // Through a second profile of the repository, so the nearest trusted one counts.
        repo(json!({ "sandbox-profiles": {
            "between": { "extends": parent },
            "theirs": with_field(&json!({ "extends": "between" }), field, &value),
        } }))
    };
    for (parent, field, looser, tighter) in [
        ("strict", "host-view", json!("full"), json!("none")),
        ("strict", "limits.memory-max", json!("8g"), json!("2g")),
        ("default-tight", "host-view", json!("full"), json!("none")),
        ("default-tight", "allow-escape", json!(true), json!(false)),
        (
            "default-tight",
            "overrides",
            json!("any"),
            json!("tighten-only"),
        ),
    ] {
        let errors = resolve(
            &select("theirs"),
            vec![strict(), theirs(parent, field, looser)],
        )
        .expect_err(field);
        assert_eq!(
            widened_keys(errors),
            [format!("sandbox-profiles.theirs.{field}")]
        );
        resolve(
            &select("theirs"),
            vec![strict(), theirs(parent, field, tighter)],
        )
        .unwrap_or_else(|e| panic!("{parent} {field}: may tighten: {e}"));
    }
}

/// The user's own `[sandbox]` values and flags bind an untrusted layer as the
/// profile does, and are not held against the user when a repository defines the
/// profile.
#[test]
fn an_untrusted_override_is_held_to_the_users_overrides() {
    let users = || user(json!({ "sandbox": { "allow-escape": false } }));
    let repos = || repo(json!({ "sandbox": { "allow-escape": true } }));
    let errors = resolve(&select("local"), vec![users(), repos()])
        .expect_err("a repository cannot turn it on again");
    assert_eq!(widened_keys(errors), ["sandbox.allow-escape"]);

    // The user's flag is the last word, over both.
    let flag = |key: &str, value: Value, profile: &str| SandboxRequest {
        overrides: vec![FlagOverride {
            key: key.into(),
            value,
            flag: format!("--{key}"),
        }],
        ..select(profile)
    };
    let spec = resolve(
        &flag("allow-escape", json!(true), "local"),
        vec![users(), repos()],
    )
    .expect("the user's flag applies");
    assert_eq!(spec.escape, EscapePolicy::Allowed);

    // An allowlist under a policy the repository itself tightened is no widening.
    let tighter = repo(json!({ "sandbox": {
        "mmap-exec-policy": "deny-with-allowlist", "mmap-exec-allowlist": ["/bin/a"],
    } }));
    let spec = resolve(&select("local"), vec![tighter]).expect("a repository may tighten");
    assert_eq!(
        spec.process.mmap_exec.policy,
        MmapExecPolicy::DenyWithAllowlist
    );

    // The user's own profile keeps its override policy: a value it refuses as an
    // override is refused also when a repository writes it into the profile.
    let profile = || {
        user(json!({
            "sandbox-profiles": { "p": { "allow-escape": false } },
            "sandbox": { "allow-escape": true },
        }))
    };
    let errors = resolve(&select("p"), vec![profile()]).expect_err("control").errors;
    assert_eq!(errors[0].kind, ResolutionErrorKind::WideningOverride);
    let theirs = repo(json!({ "sandbox-profiles": { "p": { "allow-escape": true } } }));
    let errors = resolve(&select("p"), vec![profile(), theirs]).expect_err("still refused");
    assert_eq!(errors.errors.len(), 1, "{errors}");
    assert_eq!(
        errors.errors[0].kind,
        ResolutionErrorKind::UntrustedWidening
    );

    // A repository's own profile, widened by the user's flag.
    let theirs = repo(json!({ "sandbox-profiles": { "theirs": {
        "extends": "local", "overrides": "any",
    } } }));
    let spec = resolve(&flag("network", json!("host"), "theirs"), vec![theirs])
        .expect("the user's flag applies to a repository's profile");
    assert_eq!(spec.network, NetworkPolicy::Host);
}

/// The backend and its image are a trusted layer's to choose: a repository sets
/// neither, stated or not, and may only run on the `local` one what is `disabled`.
#[test]
fn an_untrusted_layer_chooses_no_backend_and_no_image() {
    let p = |fields: Value| json!({ "sandbox-profiles": { "p": fields } });
    for (users, theirs, keys) in [
        (
            json!({ "kind": "devcontainer" }),
            json!({ "image": "img-repo" }),
            &["image"][..],
        ),
        (
            json!({ "kind": "devcontainer", "image": "img-user" }),
            json!({ "image": "img-repo" }),
            &["image"],
        ),
        (
            json!({ "kind": "devcontainer" }),
            json!({ "kind": "local" }),
            &["kind"],
        ),
        (json!({}), json!({ "kind": "devcontainer" }), &["kind"]),
        (
            json!({ "kind": "disabled" }),
            json!({ "kind": "vm" }),
            &["kind"],
        ),
        (
            json!({ "kind": "vm" }),
            json!({ "vm-orchestrator": "lima", "vm-guest-os": "linux" }),
            &["vm-guest-os", "vm-orchestrator"],
        ),
    ] {
        let errors = resolve(
            &select("p"),
            vec![user(p(users.clone())), repo(p(theirs.clone()))],
        )
        .err()
        .unwrap_or_else(|| panic!("{users} {theirs} is accepted"));
        let found: BTreeSet<String> = widened_keys(errors).into_iter().collect();
        let expected: BTreeSet<String> =
            keys.iter().map(|key| format!("sandbox-profiles.p.{key}")).collect();
        assert_eq!(found, expected, "{users} {theirs}");
        // The user's own applies.
        resolve(
            &select("p"),
            vec![user(p(users.clone())), user(p(theirs.clone()))],
        )
        .unwrap_or_else(|e| panic!("{users} {theirs}: {e}"));
    }
    // Nor in a profile of its own, or as an override.
    let errors = resolve(
        &select("p"),
        vec![repo(p(json!({ "kind": "devcontainer" })))],
    )
    .expect_err("its own profile");
    assert_eq!(widened_keys(errors), ["sandbox-profiles.p.kind"]);
    let section = json!({ "sandbox": { "image": "img-repo" } });
    let errors = resolve(&select("devcontainer"), vec![repo(section)])
        .expect_err("no setting of [sandbox]")
        .errors;
    assert_eq!(
        errors[0].kind,
        ResolutionErrorKind::UnknownKey,
        "{errors:?}"
    );
    // Nor `disabled`, through a parent and below a profile of the user's.
    let safe = || repo(json!({ "sandbox-profiles": { "safe": { "extends": "disabled" } } }));
    let above = user(json!({ "sandbox-profiles": { "above": { "extends": "safe" } } }));
    for (name, layers) in [("safe", vec![safe()]), ("above", vec![above, safe()])] {
        let errors = resolve(&select(name), layers).expect_err(name).errors;
        let key = format!("sandbox-profiles.{name}.kind");
        assert!(
            errors.iter().any(|e| e.kind == ResolutionErrorKind::UntrustedWidening
                && e.key.as_ref() == Some(&key)),
            "{name}: {errors:?}"
        );
    }

    // Control: a disabled profile may run confined.
    let spec = resolve(
        &select("p"),
        vec![
            user(p(json!({ "kind": "disabled" }))),
            repo(p(json!({ "kind": "local" }))),
        ],
    )
    .expect("confined after all");
    assert_eq!(spec.backend.kind().as_str(), "local");
}

/// A repository selects only profiles of kind `local`: neither the built-in ones of
/// another kind nor the user's. Against a trusted layer's selection it selects nothing.
#[test]
fn an_untrusted_layer_selects_no_other_kind() {
    let selects = |layer: fn(Value) -> ConfigLayerView, name: &str| {
        layer(json!({ "sandbox": { "profile": name } }))
    };
    let users = || {
        user(json!({ "sandbox-profiles": {
            "dev": { "kind": "devcontainer", "image": "img-user" },
            "machine": { "extends": "vm" },
            "open": { "network": "host" },
        } }))
    };
    let none = SandboxRequest::default();
    for (name, kind) in [
        ("devcontainer", "devcontainer"),
        ("vm", "vm"),
        ("dev", "devcontainer"),
        ("machine", "vm"),
    ] {
        let system = || {
            layer(
                "system",
                ConfigScopeTier::Configured,
                None,
                json!({ "sandbox": { "profile": name } }),
            )
        };
        for layers in [
            vec![users(), selects(repo, name)],
            // The floor falls back to the lower trusted layer's, against the user's.
            vec![
                system(),
                users(),
                selects(user, "local"),
                selects(repo, "local"),
            ],
        ] {
            let errors =
                resolve(&none, layers).err().unwrap_or_else(|| panic!("{name} is accepted"));
            let message = errors.to_string();
            assert!(message.contains(&format!("{name:?}")), "{message}");
            assert_eq!(widened_keys(errors), ["sandbox.profile"], "{name}");
        }
        // The user's selection stands against the repository's.
        let layers = vec![users(), selects(user, "default-tight"), selects(repo, name)];
        let spec = resolve(&none, layers).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(spec.origin.profile.as_str(), "default-tight", "{name}");

        // Controls: the user's flag over the repository's selection, the user's file,
        // also beside another selection or the same one in the repository.
        for (request, layers) in [
            (select(name), vec![users(), selects(repo, "local")]),
            (select(name), vec![users(), selects(repo, name)]),
            (none.clone(), vec![users(), selects(user, name)]),
            (
                none.clone(),
                vec![users(), selects(user, name), selects(repo, "local")],
            ),
            (
                none.clone(),
                vec![users(), selects(user, name), selects(repo, name)],
            ),
        ] {
            let spec = resolve(&request, layers).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(spec.backend.kind().as_str(), kind);
        }
    }
    // Controls: another profile of kind `local`, where no trusted layer selects one.
    for name in ["local", "default-tight", "open"] {
        let layers = vec![users(), selects(repo, name)];
        let spec = resolve(&none, layers).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(spec.origin.profile.as_str(), name);
    }
}

/// Nor does a repository's profile pass another kind on: not to its own selection and
/// not to a profile of the user's above it, unless that one states the kind itself.
#[test]
fn an_untrusted_parent_passes_no_other_kind_on() {
    let users = user(json!({ "sandbox-profiles": {
        "machine": { "kind": "vm", "vm-orchestrator": "lima", "vm-guest-os": "linux" },
        "upper": { "extends": "theirs" },
        "stated": { "extends": "plain", "kind": "vm" },
        "linked": { "extends": "machine" },
    } }));
    let repos = |parent: &str| {
        repo(json!({ "sandbox-profiles": {
            "theirs": { "extends": parent },
            "plain": { "host-view": "none" },
        } }))
    };
    for parent in ["vm", "devcontainer", "machine"] {
        for name in ["theirs", "upper"] {
            let errors = resolve(&select(name), vec![users.clone(), repos(parent)])
                .err()
                .unwrap_or_else(|| panic!("{name} extends {parent} is accepted"));
            assert!(
                widened_keys(errors).contains(&format!("sandbox-profiles.{name}.kind")),
                "{name} extends {parent}"
            );
        }
    }
    for name in ["stated", "linked"] {
        let spec = resolve(&select(name), vec![users.clone(), repos("local")])
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(spec.backend.kind().as_str(), "vm");
    }
}

/// Every value that turns a protection off, in a repository without any trusted
/// setting: refused, or without effect because it is the default.
#[test]
fn an_untrusted_layer_turns_no_protection_off() {
    let without = |name: &str| {
        without_origin(&resolve(&select(name), vec![]).expect("the built-in resolves"))
    };
    let mut refused = Vec::new();
    for (key, off) in [
        ("tmpfs-size", json!("0")),
        ("network", json!("host")),
        ("host-view", json!("full")),
        ("mode", json!("dynamic")),
        ("debug", json!(true)),
        ("containers", json!(true)),
        ("vm", json!(true)),
        ("allow-kvm", json!(true)),
        ("allow-escape", json!(true)),
        ("mmap-exec-policy", json!("allow")),
        ("blacklist-paths", json!([])),
        ("kind", json!("disabled")),
        ("overrides", json!("any")),
    ] {
        for parent in ["local", "default-tight"] {
            let fields = with_field(&json!({ "extends": parent }), key, &off);
            let theirs = repo(json!({ "sandbox-profiles": { "p": fields } }));
            match resolve(&select("p"), vec![theirs]) {
                Ok(spec) => assert_eq!(without_origin(&spec), without(parent), "{key} {parent}"),
                Err(errors) => {
                    assert!(
                        widened_keys(errors).contains(&format!("sandbox-profiles.p.{key}")),
                        "{key} {parent}"
                    );
                    refused.push(format!("{parent} {key}"));
                }
            }
        }
    }
    // Vacuity guard.
    for case in [
        "local tmpfs-size",
        "local network",
        "local kind",
        "default-tight mode",
        "default-tight allow-escape",
        "default-tight overrides",
    ] {
        assert!(
            refused.iter().any(|found| found == case),
            "{case}: {refused:?}"
        );
    }
}

/// With two trusted path lists of which none contains the other, the later one
/// applies, also beside a repository that asks for it, narrows it or widens it.
#[test]
fn an_untrusted_path_list_is_held_to_the_trusted_list_that_applies() {
    let section = |key: &str, paths: &[&str]| json!({ "sandbox": { key: paths } });
    let grant = SandboxRequest {
        session: SessionPolicy::THIRD_PARTY,
        ..select(THIRD_PARTY_SANDBOX_PROFILE)
    };
    for (key, theirs, expected) in [
        ("rw-paths", &["/b"][..], &["/b"][..]),
        ("rw-paths", &["/b", "/c"], &["/b"]),
        ("overlay-paths", &["/b"], &["/b"]),
        ("blacklist-paths", &["/b", "/c"], &["/b", "/c"]),
        ("blacklist-paths", &["/c"], &["/b"]),
    ] {
        for request in [&select("local"), &grant] {
            if request.session == SessionPolicy::THIRD_PARTY && key != "blacklist-paths" {
                continue; // A grant allows no host path in the other two.
            }
            let spec = resolve(
                request,
                vec![
                    db_org(section(key, &["/a"])),
                    user(section(key, &["/b"])),
                    repo(section(key, theirs)),
                ],
            )
            .unwrap_or_else(|e| panic!("{key} {theirs:?}: {e}"));
            let list = match key {
                "rw-paths" => &spec.filesystem.rw_paths,
                "overlay-paths" => &spec.filesystem.overlay_paths,
                _ => &spec.filesystem.hidden_paths,
            };
            let configured: Vec<&str> = list
                .iter()
                .map(|path| path.as_str())
                .filter(|path| ["/a", "/b", "/c"].contains(path))
                .collect();
            assert_eq!(configured, expected, "{key} {theirs:?}");
        }
    }
}

/// A limit or size that nobody trusted states is the host's default, and a repository
/// may ask for that much or less, in the profile and in `[sandbox]`.
#[test]
fn an_untrusted_limit_is_held_to_the_hosts_default() {
    let host = SandboxHostCapacity {
        available_cpus: Some(8),
        physical_memory_bytes: Some(64 << 30),
    };
    let on_host = |profile: &str| SandboxRequest {
        host,
        ..select(profile)
    };
    let defaults = resolve(&on_host("local"), vec![]).expect("the defaults resolve");
    let pids = defaults.limits.pids_max().expect("a default");
    let memory = defaults.limits.memory_max().expect("a default").bytes();
    let tmpfs = defaults.filesystem.tmpfs_size.bytes();
    let size = |bytes: u64| json!(bytes.to_string());
    for (key, above, at_most) in [
        (
            "limits.pids-max",
            vec![json!(pids + 1)],
            vec![json!(pids), json!(pids - 1)],
        ),
        (
            "limits.memory-max",
            vec![size(memory + 1)],
            vec![size(memory), size(memory - 1)],
        ),
        // It has no default of its own, but above memory-max it raises that one.
        (
            "limits.memory-high",
            vec![size(memory + 1)],
            vec![size(memory), size(memory - 1)],
        ),
        (
            "tmpfs-size",
            vec![size(tmpfs + 1), json!("0")],
            vec![size(tmpfs), size(tmpfs - 1)],
        ),
        // Unlimited by default: every value is a limit.
        ("limits.cpu-max", vec![], vec![json!("800000 100000")]),
        ("limits.io-max", vec![], vec![json!("8:0 rbps=1000000000")]),
    ] {
        let field = |value: &Value| with_field(&json!({}), key, value);
        let routes = |value: &Value| {
            [
                (
                    "p",
                    "sandbox-profiles.p",
                    json!({ "sandbox-profiles": { "p": field(value) } }),
                ),
                ("local", "sandbox", json!({ "sandbox": field(value) })),
            ]
        };
        for value in &above {
            for (profile, prefix, document) in routes(value) {
                let errors = resolve(&on_host(profile), vec![repo(document.clone())])
                    .err()
                    .unwrap_or_else(|| panic!("{document} is accepted"));
                assert_eq!(widened_keys(errors), [format!("{prefix}.{key}")]);
                // The user's own applies.
                resolve(&on_host(profile), vec![user(document.clone())])
                    .unwrap_or_else(|e| panic!("{document}: {e}"));
            }
        }
        for value in &at_most {
            for (profile, _, document) in routes(value) {
                resolve(&on_host(profile), vec![repo(document.clone())])
                    .unwrap_or_else(|e| panic!("{document}: {e}"));
            }
        }
    }

    // The default of the size follows the user's memory-max, not the host's.
    let users = user(json!({ "sandbox": { "limits": { "memory-max": "4g" } } }));
    let theirs = |size: &str| repo(json!({ "sandbox": { "tmpfs-size": size } }));
    let errors = resolve(&on_host("local"), vec![users.clone(), theirs("3g")])
        .expect_err("above half of the user's memory-max");
    assert_eq!(widened_keys(errors), ["sandbox.tmpfs-size"]);
    resolve(&on_host("local"), vec![users, theirs("2g")]).expect("half of it");

    // Limits above the defaults that the user states pass through a repository's
    // profile, below the user's or on its own.
    let users = user(json!({ "sandbox-profiles": {
        "large": {
            "limits": { "pids-max": pids * 2, "memory-high": (memory * 2).to_string() },
            "tmpfs-size": (memory * 2).to_string(),
        },
        "upper": { "extends": "between" },
    } }));
    let between = repo(json!({ "sandbox-profiles": {
        "between": { "extends": "large", "host-view": "none" },
    } }));
    for name in ["between", "upper"] {
        let spec = resolve(&on_host(name), vec![users.clone(), between.clone()])
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(spec.limits.pids_max(), Some(pids * 2));
    }
}

/// A repository's profile between two of the user's passes on what the lower one
/// states, or something stricter; what the user's upper one states is the user's.
#[test]
fn an_untrusted_profile_between_two_trusted_ones_only_tightens() {
    let users = |upper: Value| {
        user(json!({ "sandbox-profiles": {
            "lower": { "host-view": "system", "allow-escape": false, "blacklist-paths": ["/s"] },
            "upper": with_field(&upper, "extends", &json!("between")),
        } }))
    };
    // A second profile of the repository, so the nearest trusted one counts.
    let between = |fields: Value| {
        repo(json!({ "sandbox-profiles": {
            "between": with_field(&fields, "extends", &json!("beside")),
            "beside": { "extends": "lower" },
        } }))
    };
    let looser = json!({ "host-view": "full", "allow-escape": true, "blacklist-paths": [] });
    let errors = resolve(
        &select("upper"),
        vec![users(json!({})), between(looser.clone())],
    )
    .expect_err("what the user's lower profile states stands");
    let found: BTreeSet<String> = widened_keys(errors).into_iter().collect();
    let expected = ["allow-escape", "blacklist-paths", "host-view"]
        .map(|key| format!("sandbox-profiles.upper.{key}"));
    assert_eq!(found, BTreeSet::from(expected));

    // Controls: a stricter one, and the user's own wider values above it.
    let stricter = between(json!({ "host-view": "none" }));
    let spec = resolve(&select("upper"), vec![users(json!({})), stricter]).expect("it may tighten");
    assert_eq!(spec.filesystem.host_view, HostView::None);
    assert_eq!(spec.escape, EscapePolicy::Denied);
    let spec = resolve(&select("upper"), vec![users(looser), between(json!({}))])
        .expect("the user may widen the user's own");
    assert_eq!(spec.filesystem.host_view, HostView::Full);
}

/// Naming the parent the user's profile already has changes nothing: also not the
/// values a parent of the repository's choice would not pass on.
#[test]
fn an_untrusted_layer_may_repeat_the_trusted_parent() {
    let users = || {
        user(json!({ "sandbox-profiles": {
            "open": { "network": "host", "allow-kvm": true, "rw-paths": ["/w"] },
            "worker": { "extends": "open" },
        } }))
    };
    let extends = |parent: &str| json!({ "sandbox-profiles": { "worker": { "extends": parent } } });
    let without = resolve(&select("worker"), vec![users()]).expect("control");
    assert_eq!(without.network, NetworkPolicy::Host);
    let with =
        resolve(&select("worker"), vec![users(), repo(extends("open"))]).expect("the same parent");
    assert_eq!(with.to_json_value(), without.to_json_value());

    // Two untrusted layers count as one: the later value holds, whoever wrote it.
    let second = |document: Value| {
        layer(
            "repo-user",
            ConfigScopeTier::Untrusted,
            Some(REPO_FILE),
            document,
        )
    };
    let with = resolve(
        &select("worker"),
        vec![users(), repo(extends("local")), second(extends("open"))],
    )
    .expect("the same parent in the end");
    assert_eq!(with.to_json_value(), without.to_json_value());
    let escape =
        |value: bool| json!({ "sandbox-profiles": { "worker": { "allow-escape": value } } });
    let errors = resolve(
        &select("worker"),
        vec![
            users(),
            user(escape(false)),
            repo(escape(true)),
            second(json!({ "sandbox-profiles": { "worker": { "mode": "static" } } })),
        ],
    )
    .expect_err("the first one's value still holds");
    assert_eq!(
        widened_keys(errors),
        ["sandbox-profiles.worker.allow-escape"]
    );
}

/// The user's profile without a sandbox stays usable: no other field has an effect.
#[test]
fn an_untrusted_field_of_a_disabled_profile_is_not_compared() {
    let users =
        user(json!({ "sandbox-profiles": { "p": { "kind": "disabled", "allow-escape": false } } }));
    let theirs = repo(json!({ "sandbox-profiles": { "p": { "allow-escape": true } } }));
    let spec = resolve(&select("p"), vec![users, theirs]).expect("nothing to widen");
    assert_eq!(spec.backend.kind().as_str(), "disabled");
}

/// Every untrusted profile between trusted ones is compared, not only the topmost.
#[test]
fn an_untrusted_profile_further_down_only_tightens() {
    let users = user(json!({ "sandbox-profiles": {
        "top": { "extends": "first" },
        "middle": { "extends": "second" },
        "lowest": { "host-view": "system" },
    } }));
    let repos = |fields: Value| {
        repo(json!({ "sandbox-profiles": {
            "first": { "extends": "middle" },
            "second": with_field(&fields, "extends", &json!("lowest")),
        } }))
    };
    let errors = resolve(
        &select("top"),
        vec![users.clone(), repos(json!({ "host-view": "full" }))],
    )
    .expect_err("the lowest profile's value stands");
    assert_eq!(widened_keys(errors), ["sandbox-profiles.top.host-view"]);
    resolve(&select("top"), vec![users, repos(json!({}))]).expect("control: nothing loosened");
}

/// The user's profile above a repository's has the override policy the user's lower
/// profile or the built-in passes on; only a repository that writes a looser one is
/// refused.
#[test]
fn an_untrusted_profile_passes_the_trusted_override_policy_on() {
    let users = || {
        user(json!({ "sandbox-profiles": {
            "lower": { "extends": "local" },
            "upper": { "extends": "between" },
            "simple": { "extends": "plain" },
        } }))
    };
    let repos = |fields: Value| {
        repo(json!({ "sandbox-profiles": {
            "between": with_field(&fields, "extends", &json!("lower")),
            "plain": { "extends": "local" },
            "theirs": { "extends": "simple" },
        } }))
    };
    let tighter = json!({ "host-view": "none" });
    let spec = resolve(&select("upper"), vec![users(), repos(tighter.clone())])
        .expect("a repository may tighten");
    assert_eq!(spec.filesystem.host_view, HostView::None);

    // The user's own wider values apply, as a flag and as a `[sandbox]` value.
    let flag = |profile: &str| SandboxRequest {
        overrides: vec![FlagOverride {
            key: "network".into(),
            value: json!("host"),
            flag: "--network".into(),
        }],
        ..select(profile)
    };
    let section = || user(json!({ "sandbox": { "allow-network": true } }));
    for name in ["upper", "simple", "theirs"] {
        resolve(&select(name), vec![users(), repos(tighter.clone())])
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        for (request, layers) in [
            (flag(name), vec![users(), repos(tighter.clone())]),
            (
                select(name),
                vec![users(), repos(tighter.clone()), section()],
            ),
        ] {
            let spec = resolve(&request, layers).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(spec.network, NetworkPolicy::Host, "{name}");
        }
    }

    // Also over a repository's profile that extends nothing.
    let alone = repo(json!({ "sandbox-profiles": { "alone": { "overrides": "any" } } }));
    let spec = resolve(&flag("alone"), vec![alone]).expect("the user's flag applies");
    assert_eq!(spec.network, NetworkPolicy::Host);

    // A repository that writes the looser policy itself, in its own profile below the
    // user's or in the user's.
    let any = json!({ "overrides": "any" });
    let strict = user(json!({ "sandbox-profiles": { "lower": { "extends": "default-tight" } } }));
    let errors = resolve(&select("upper"), vec![users(), strict, repos(any.clone())])
        .expect_err("the policy of the user's lower profile stands");
    assert_eq!(widened_keys(errors), ["sandbox-profiles.upper.overrides"]);
    let own = user(json!({ "sandbox-profiles": { "own": { "mode": "static" } } }));
    let theirs = repo(json!({ "sandbox-profiles": { "own": any } }));
    let errors =
        resolve(&select("own"), vec![own, theirs]).expect_err("and that of the user's own");
    assert_eq!(widened_keys(errors), ["sandbox-profiles.own.overrides"]);
}

/// Keys the sandbox resolution reads, as wholes and in part.
const READ: &[&str] = &[
    "sandbox",
    "sandbox.debug",
    "sandbox.limits.pids-max",
    "sandbox-profiles",
    "sandbox-profiles.team.network",
    "sandbox-profile",
];

/// Keys it does not read, those that only look alike included.
const NOT_READ: &[&str] = &[
    "editor",
    "sudo",
    "sandbox.sudo",
    "sandboxes",
    "network.sandbox",
];

/// A pin counts on a key the resolution reads, below one and on the whole
/// table.
#[test]
fn only_a_pin_on_what_the_resolution_reads_counts() {
    for (keys, counts) in [(READ, true), (NOT_READ, false)] {
        for key in keys {
            let pin = BindingSource::Pin { key: (*key).into() };
            assert_eq!(pin.counts(), counts, "a pin on {key}");
        }
    }
}

/// An administrator's layer counts when one of its keys is read.
#[test]
fn only_a_layer_that_sets_what_the_resolution_reads_counts() {
    let layer = |keys: &[&str]| BindingSource::Administrator {
        scope: "managed".into(),
        origin: None,
        keys: keys.iter().map(ToString::to_string).collect(),
    };
    assert!(!layer(NOT_READ).counts(), "a layer without such a key");
    for key in READ {
        assert!(layer(&["editor", key]).counts(), "a layer that sets {key}");
    }
}

/// What a source that could not be read is about is unknown.
#[test]
fn an_unreadable_source_always_counts() {
    let source = BindingSource::Unreadable {
        scope: "user".into(),
        origin: "config.toml".into(),
    };
    assert!(source.counts(), "an unreadable source counts");
}
