// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA4: resolving execution profiles — grants, narrowing, capabilities, the
//! schema's refusal of `concurrency`, inline/profile ambiguity, and the
//! separation of a binding's source credential from released credential
//! references (`specs/Execution-Profiles.md`; campaign
//! `milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org`).
//!
//! # Mocks
//!
//! None. Profiles enter as configuration layers through the real loader
//! (`config_core::load_all_with_injected`, the injection path the database
//! configuration source uses) or, in the property tests, as the
//! `EffectiveConfig` layers that loader produces; the resolver, merge rules,
//! narrowing and validation are the production ones.

use std::collections::BTreeSet;
use std::path::PathBuf;

use ah_config_types::execution_profiles::{
    ExecutionBindingBody, ExecutionProfileBody, ProfileBudget, ProfileBudgetUnit, ProfileExecutor,
    ProfileNetwork, capabilities, parse_max_runtime, render_max_runtime,
};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
use ah_config_types::sandbox_profiles::{ConfigLayerView, EffectiveConfig, NetworkSetting};
use ah_domain_types::scheduled_task::ScheduledTaskSpec;
use ah_domain_types::{AutoAnswerCategory, AutoAnswerTiming, QuestionAutomationMode};
use ah_execution_profiles::binding::{parse_binding, resolve_binding, source_credential};
use ah_execution_profiles::merge::network_within;
use ah_execution_profiles::narrow::{ParentUsage, narrow_child};
use ah_execution_profiles::normalize::{
    Tenancy, agent_selection, launch_request, normalize_create_task_request,
    normalize_scheduled_task, scheduled_launch,
};
use ah_execution_profiles::validate::validate_binding_table;
use ah_execution_profiles::{ExecutionProfileCatalog, LaunchSettings, resolve_contract};
use ah_rest_api_contract::{
    AgentChoice, CreateTaskRequest, DiagnosticCode, FieldDiagnostic, FieldOrigin, ManagerRequest,
};
use config_core::{InjectedLayer, Scope, load_all_with_injected, paths::Paths};
use proptest::prelude::*;
use serde_json::{Value, json};

fn no_files() -> Paths {
    Paths {
        system: PathBuf::from("/nonexistent/agent-harbor/system.toml"),
        user: PathBuf::from("/nonexistent/agent-harbor/user.toml"),
        repo: None,
        repo_user: None,
        cli_config: None,
    }
}

/// The scope's configuration through the real loader.
fn loaded(layers: &[InjectedLayer]) -> EffectiveConfig {
    load_all_with_injected(&no_files(), None, layers)
        .expect("layers load")
        .sandbox_effective_config()
}

fn layer(scope: Scope, profiles: Value) -> InjectedLayer {
    InjectedLayer::with_fragment(
        scope,
        json!({ "execution-profiles": profiles }),
        "execution-profiles",
    )
}

/// A minimal valid inline launch.
fn inline_request(extra: Value) -> CreateTaskRequest {
    let mut body = json!({
        "prompt": "fix the bug",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "agents": [{ "agent": { "software": "claude", "version": "latest" }, "model": "sonnet" }],
        "output": { "format": "text", "flavor": "native" },
    });
    for (key, value) in extra.as_object().expect("object") {
        body[key] = value.clone();
    }
    serde_json::from_value(body).expect("a valid CreateTaskRequest")
}

fn codes(diagnostics: &[FieldDiagnostic]) -> Vec<(String, DiagnosticCode)> {
    diagnostics.iter().map(|d| (d.field.clone(), d.code)).collect()
}

/// A per-test log file (AGENTS.md, "Test writing guidelines"): the test
/// writes what it observed to its own file and prints nothing on success; on
/// failure the file's path and size go to stderr, so the log can be opened
/// without flooding the console. The name is unique (`tempfile` creates it
/// exclusively) and the file is kept after the test.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-execution-profiles-test-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("{test}-"))
            .suffix(".log")
            .tempfile_in(&dir)
            .expect("create the test log file")
            .keep()
            .expect("keep the test log file");
        Self { path, file }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        use std::io::Write as _;
        writeln!(self.file, "{}", line.as_ref()).expect("write the test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            use std::io::Write as _;
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            // A direct write: `eprintln!` is a disallowed method here
            // (`specs/Logging-Guidelines.md`), and a failed write while
            // unwinding is nothing to act on.
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Grants
// ---------------------------------------------------------------------------

const REPOS: &[&str] = &["web", "api", "shared", "docs", "infra", "mobile"];
const CREDS: &[&str] = &["bot", "tracker", "deploy", "registry", "chat"];
const SCOPES: &[(&str, ConfigScopeTier)] = &[
    ("system", ConfigScopeTier::Configured),
    ("db-org", ConfigScopeTier::Configured),
    ("db-team", ConfigScopeTier::Configured),
    ("user", ConfigScopeTier::InvokingUser),
    ("db-workspace", ConfigScopeTier::Configured),
    ("repo", ConfigScopeTier::Untrusted),
];

fn subset(universe: &'static [&'static str]) -> impl Strategy<Value = Vec<String>> {
    proptest::sample::subsequence(universe.to_vec(), 0..=universe.len())
        .prop_map(|items| items.into_iter().map(str::to_string).collect())
}

/// One layer's (or override's) grants: each field may be absent.
#[derive(Clone, Debug)]
struct Grants {
    repositories: Option<Vec<String>>,
    capabilities: Option<Vec<String>>,
    credential_refs: Option<Vec<String>>,
}

fn grants() -> impl Strategy<Value = Grants> {
    (
        proptest::option::of(subset(REPOS)),
        proptest::option::of(subset(&capabilities::VOCABULARY[..7])),
        proptest::option::of(subset(CREDS)),
    )
        .prop_map(|(repositories, capabilities, credential_refs)| Grants {
            repositories,
            capabilities,
            credential_refs,
        })
}

impl Grants {
    fn body(&self) -> ExecutionProfileBody {
        ExecutionProfileBody {
            repositories: self.repositories.clone(),
            capabilities: self.capabilities.clone(),
            credential_refs: self.credential_refs.clone(),
            ..ExecutionProfileBody::default()
        }
    }

    fn get(&self, field: &str) -> Option<&Vec<String>> {
        match field {
            "repositories" => self.repositories.as_ref(),
            "capabilities" => self.capabilities.as_ref(),
            _ => self.credential_refs.as_ref(),
        }
    }
}

fn config_of(layers: &[Grants]) -> EffectiveConfig {
    EffectiveConfig::new(
        layers
            .iter()
            .enumerate()
            .map(|(index, grants)| {
                let (tag, tier) = SCOPES[index % SCOPES.len()];
                ConfigLayerView {
                    scope: ScopeRef::new(tag, tier),
                    origin: Some(format!("layer {index}")),
                    document: json!({ "execution-profiles": { "triage": grants.body() } }),
                }
            })
            .collect(),
    )
}

/// The grants a layered profile resolves to, through a binding with
/// `overrides`.
fn resolved_grants(layers: &[Grants], overrides: Option<&Grants>) -> ExecutionProfileBody {
    let catalog = ExecutionProfileCatalog::from_config(&config_of(layers));
    let binding = ExecutionBindingBody {
        execution_profile: Some("triage".to_string()),
        execution_overrides: overrides.map(Grants::body),
        ..ExecutionBindingBody::default()
    };
    let contract = resolve_binding("new-issue", &binding, &catalog);
    assert!(
        contract.is_launchable(),
        "the generated grants are valid: {:?}",
        contract.diagnostics
    );
    contract.body()
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    /// Across layered profiles and binding overrides, the resolved
    /// repositories, capabilities and credential references are always
    /// subsets of every contributing grant.
    ///
    /// Falsifying mutation: merging grant lists by union
    /// (`MergeRule::Intersect` in `merge::combine` keeping both lists) turns
    /// this red.
    #[test]
    fn test_profile_grants_intersect_never_union(
        layers in proptest::collection::vec(grants(), 1..6),
        overrides in proptest::option::of(grants()),
    ) {
        let resolved = resolved_grants(&layers, overrides.as_ref());
        for field in ["repositories", "capabilities", "credential-refs"] {
            let value: Option<&Vec<String>> = match field {
                "repositories" => resolved.repositories.as_ref(),
                "capabilities" => resolved.capabilities.as_ref(),
                _ => resolved.credential_refs.as_ref(),
            };
            let contributors: Vec<&Vec<String>> = layers
                .iter()
                .chain(overrides.iter())
                .filter_map(|grants| grants.get(field))
                .collect();
            match value {
                None => prop_assert!(
                    contributors.is_empty(),
                    "{field}: contributors set it but nothing resolved"
                ),
                Some(resolved) => {
                    prop_assert!(!contributors.is_empty(), "{field}: resolved from nowhere");
                    for grant in &contributors {
                        let allowed: BTreeSet<&String> = grant.iter().collect();
                        for item in resolved {
                            prop_assert!(
                                allowed.contains(item),
                                "{field}: {item} resolved but a contributing grant {grant:?} \
                                 lacks it"
                            );
                        }
                    }
                    // And nothing granted by every contributor is lost.
                    let everywhere: BTreeSet<&String> = contributors[0]
                        .iter()
                        .filter(|item| contributors.iter().all(|grant| grant.contains(item)))
                        .collect();
                    let got: BTreeSet<&String> = resolved.iter().collect();
                    prop_assert_eq!(got, everywhere, "{} is the exact intersection", field);
                }
            }
        }
    }
}

/// The property test's vacuity guard: a fixed case where union and
/// intersection differ resolves to the intersection, with every contributor
/// recorded as an origin.
#[test]
fn grant_intersection_is_observable() {
    let layers = [
        Grants {
            repositories: Some(vec!["web".into(), "api".into(), "shared".into()]),
            capabilities: Some(vec!["issues.read".into(), "issues.comment".into()]),
            credential_refs: Some(vec!["bot".into(), "deploy".into()]),
        },
        Grants {
            repositories: Some(vec!["api".into(), "shared".into(), "docs".into()]),
            capabilities: Some(vec!["issues.read".into(), "pulls.create".into()]),
            credential_refs: None,
        },
    ];
    let overrides = Grants {
        repositories: None,
        capabilities: None,
        credential_refs: Some(vec!["deploy".into(), "registry".into()]),
    };
    let resolved = resolved_grants(&layers, Some(&overrides));
    assert_eq!(
        resolved.repositories,
        Some(vec!["api".into(), "shared".into()])
    );
    assert_eq!(resolved.capabilities, Some(vec!["issues.read".into()]));
    assert_eq!(resolved.credential_refs, Some(vec!["deploy".into()]));

    let catalog = ExecutionProfileCatalog::from_config(&config_of(&layers));
    let profile = catalog.resolve("triage").expect("resolves");
    let origins = &profile.merged.field("repositories").expect("set").origins;
    assert_eq!(
        origins.len(),
        2,
        "both layers constrain the grant: {origins:?}"
    );
}

// ---------------------------------------------------------------------------
// Narrowing
// ---------------------------------------------------------------------------

const HOSTS: &[&str] = &["a.example", "b.example", "c.example", "d.example"];
const FEATURES: &[&str] = &["gpu.cuda", "os.linux", "vm.kvm", "browser.automation"];

fn network() -> impl Strategy<Value = ProfileNetwork> {
    prop_oneof![
        Just(ProfileNetwork {
            mode: NetworkSetting::None,
            allowlist: None
        }),
        subset(HOSTS).prop_map(|hosts| ProfileNetwork {
            mode: NetworkSetting::Allowlist,
            allowlist: Some(hosts),
        }),
        Just(ProfileNetwork {
            mode: NetworkSetting::Brokered,
            allowlist: None
        }),
        Just(ProfileNetwork {
            mode: NetworkSetting::Host,
            allowlist: None
        }),
    ]
}

fn requirements() -> impl Strategy<Value = Vec<Value>> {
    subset(FEATURES)
        .prop_map(|names| names.into_iter().map(|name| json!({ "feature": name })).collect())
}

#[derive(Clone, Debug)]
struct Side {
    network: Option<ProfileNetwork>,
    requires: Vec<Value>,
    hosts: Vec<String>,
    budget: Option<f64>,
    runtime: Option<u64>,
}

fn side() -> impl Strategy<Value = Side> {
    (
        proptest::option::of(network()),
        requirements(),
        subset(&["h1", "h2", "h3"]),
        proptest::option::of(1u32..200),
        proptest::option::of(60u64..20_000),
    )
        .prop_map(|(network, requires, hosts, budget, runtime)| Side {
            network,
            requires,
            hosts,
            budget: budget.map(f64::from),
            runtime,
        })
}

impl Side {
    fn body(&self) -> ExecutionProfileBody {
        ExecutionProfileBody {
            network: self.network.clone(),
            executor: Some(ProfileExecutor {
                requires: Some(self.requires.clone()),
                required_hosts: Some(self.hosts.clone()),
                ..ProfileExecutor::default()
            }),
            budget: self.budget.map(|total| ProfileBudget {
                unit: ProfileBudgetUnit::Usd,
                total,
            }),
            max_runtime: self.runtime.map(render_max_runtime),
            ..ExecutionProfileBody::default()
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

    /// Over parent and child contracts: the child's network allowance is
    /// within the parent's, executor requirements are only added, the
    /// child's budget comes out of the parent's remaining budget and its
    /// `max-runtime` never exceeds the parent's remaining runtime. Each
    /// violation is a field-level diagnostic.
    ///
    /// Falsifying mutation: letting a child replace the parent's executor
    /// requirements (`narrow::added` returning the child's list alone) turns
    /// this red.
    #[test]
    fn test_child_narrowing_rules_property(
        parent in side(),
        child in side(),
        spent in 0u32..250,
        elapsed in 0u64..25_000,
    ) {
        let usage = ParentUsage { spent: f64::from(spent), elapsed_secs: elapsed };
        let parent_body = parent.body();
        let child_body = child.body();

        // The violations the rules predict, computed independently.
        let mut expected: BTreeSet<&str> = BTreeSet::new();
        if let (Some(p), Some(c)) = (&parent.network, &child.network) {
            if !network_within(c, p) {
                expected.insert("network");
            }
        }
        if let Some(total) = parent.budget {
            let remaining = (total - usage.spent).max(0.0);
            if child.budget.is_some_and(|asked| asked > remaining) {
                expected.insert("budget");
            }
        }
        if let Some(total) = parent.runtime {
            let remaining = total.saturating_sub(usage.elapsed_secs);
            let asked = child.runtime.map(|secs| parse_max_runtime(&render_max_runtime(secs)).unwrap());
            if remaining == 0 || asked.is_some_and(|asked| asked > remaining) {
                expected.insert("max-runtime");
            }
        }

        match narrow_child(&parent_body, usage, &child_body) {
            Ok(narrowed) => {
                prop_assert!(expected.is_empty(), "violations {expected:?} were not reported");
                if let (Some(p), Some(n)) = (&parent.network, &narrowed.network) {
                    prop_assert!(network_within(n, p), "network widened: {n:?} vs {p:?}");
                }
                if parent.network.is_some() {
                    prop_assert!(narrowed.network.is_some(), "the parent's allowance was dropped");
                }
                let executor = narrowed.executor.clone().unwrap_or_default();
                let requires = executor.requires.unwrap_or_default();
                for requirement in parent.requires.iter().chain(child.requires.iter()) {
                    prop_assert!(
                        requires.contains(requirement),
                        "requirement {requirement} was removed: {requires:?}"
                    );
                }
                let hosts = executor.required_hosts.unwrap_or_default();
                for host in parent.hosts.iter().chain(child.hosts.iter()) {
                    prop_assert!(hosts.contains(host), "required host {host} was removed");
                }
                if let Some(total) = parent.budget {
                    let remaining = (total - usage.spent).max(0.0);
                    let budget = narrowed.budget.expect("a capped parent caps its child");
                    prop_assert!(budget.total <= remaining, "{} > {}", budget.total, remaining);
                }
                if let Some(total) = parent.runtime {
                    let remaining = total.saturating_sub(usage.elapsed_secs);
                    let runtime = narrowed.max_runtime.as_deref().expect("a bounded parent bounds its child");
                    prop_assert!(parse_max_runtime(runtime).unwrap() <= remaining);
                }
            }
            Err(diagnostics) => {
                let fields: BTreeSet<&str> = diagnostics.iter().map(|d| d.field.as_str()).collect();
                prop_assert_eq!(&fields, &expected, "diagnostics {:?}", diagnostics);
                for diagnostic in &diagnostics {
                    prop_assert!(diagnostic.is_error());
                    prop_assert!(diagnostic.origins.contains(&FieldOrigin::Parent));
                }
            }
        }
    }
}

/// Vacuity guard of the narrowing property: each rule is exercised by a fixed
/// case that violates it, and a fixed case that satisfies all of them adds the
/// child's requirements to the parent's.
#[test]
fn narrowing_rules_each_fire() {
    let parent = Side {
        network: Some(ProfileNetwork {
            mode: NetworkSetting::Allowlist,
            allowlist: Some(vec!["a.example".into(), "b.example".into()]),
        }),
        requires: vec![json!({ "feature": "gpu.cuda" })],
        hosts: vec!["h1".into()],
        budget: Some(10.0),
        runtime: Some(3_600),
    };
    let usage = ParentUsage {
        spent: 4.0,
        elapsed_secs: 1_800,
    };
    let wide = Side {
        network: Some(ProfileNetwork {
            mode: NetworkSetting::Host,
            allowlist: None,
        }),
        requires: Vec::new(),
        hosts: Vec::new(),
        budget: Some(7.0),
        runtime: Some(2_400),
    };
    let diagnostics = narrow_child(&parent.body(), usage, &wide.body()).expect_err("widens");
    let fields: BTreeSet<&str> = diagnostics.iter().map(|d| d.field.as_str()).collect();
    assert_eq!(fields, BTreeSet::from(["network", "budget", "max-runtime"]));
    assert!(codes(&diagnostics).contains(&("budget".into(), DiagnosticCode::ExceedsParentBudget)));

    let narrow = Side {
        network: Some(ProfileNetwork {
            mode: NetworkSetting::Allowlist,
            allowlist: Some(vec!["a.example".into()]),
        }),
        requires: vec![json!({ "feature": "vm.kvm" })],
        hosts: vec!["h2".into()],
        budget: None,
        runtime: None,
    };
    let child = narrow_child(&parent.body(), usage, &narrow.body()).expect("narrows");
    let executor = child.executor.expect("executor");
    assert_eq!(
        executor.requires,
        Some(vec![
            json!({ "feature": "gpu.cuda" }),
            json!({ "feature": "vm.kvm" })
        ])
    );
    assert_eq!(
        executor.required_hosts,
        Some(vec!["h1".into(), "h2".into()])
    );
    assert_eq!(
        child.budget.map(|b| b.total),
        Some(6.0),
        "the remaining budget is shared"
    );
    assert_eq!(
        child.max_runtime.as_deref(),
        Some("30m"),
        "the remaining runtime"
    );
}

// ---------------------------------------------------------------------------
// Capabilities, concurrency, ambiguity, credentials
// ---------------------------------------------------------------------------

/// A profile naming a capability outside the vocabulary fails validation with
/// a field-level diagnostic naming the layer. Negative control: every name of
/// the vocabulary validates.
#[test]
fn test_unknown_capability_names_rejected() {
    let config = loaded(&[layer(
        Scope::DbTeam,
        json!({ "triage": { "capabilities": ["issues.read", "issues.delete"] } }),
    )]);
    let profile = ExecutionProfileCatalog::from_config(&config)
        .resolve("triage")
        .expect("defined");
    let unknown: Vec<&FieldDiagnostic> = profile
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagnosticCode::UnknownCapability)
        .collect();
    assert_eq!(unknown.len(), 1, "{:?}", profile.diagnostics);
    assert_eq!(unknown[0].field, "capabilities");
    assert!(unknown[0].message.contains("issues.delete"));
    assert!(unknown[0].is_error());
    assert!(
        matches!(&unknown[0].origins[..], [FieldOrigin::Layer { scope, .. }] if scope == "db-team"),
        "{:?}",
        unknown[0].origins
    );
    let contract = resolve_contract(&LaunchSettings {
        profile: Some(profile),
        ..LaunchSettings::default()
    });
    assert!(!contract.is_launchable());

    // Negative control: the whole vocabulary.
    let config = loaded(&[layer(
        Scope::DbTeam,
        json!({ "triage": { "capabilities": capabilities::VOCABULARY } }),
    )]);
    let profile = ExecutionProfileCatalog::from_config(&config)
        .resolve("triage")
        .expect("defined");
    assert!(profile.diagnostics.is_empty(), "{:?}", profile.diagnostics);
    let contract = resolve_contract(&LaunchSettings {
        profile: Some(profile),
        ..LaunchSettings::default()
    });
    assert!(contract.is_launchable());
    assert_eq!(
        contract.body().capabilities.map(|c| c.len()),
        Some(capabilities::VOCABULARY.len())
    );
}

/// A profile that sets `concurrency` fails schema validation — both the
/// configuration schema a layer loads against and the resolver's field-level
/// check. Negative control: the same key on a trigger binding validates.
#[test]
fn test_profile_cannot_declare_concurrency() {
    let document = json!({ "execution-profiles": { "triage": {
        "agent": "claude",
        "concurrency": "queue",
    } } });
    let faults = config_core::loader::schema_faults(&document);
    assert!(
        faults.iter().any(|fault| fault.to_string().contains("concurrency")),
        "the configuration schema refuses concurrency in a profile: {faults:?}"
    );
    let parsed = config_core::loader::parse_layer(
        "[execution-profiles.triage]\nagent = \"claude\"\nconcurrency = \"queue\"\n",
        Scope::User,
    );
    assert!(parsed.is_err(), "a layer with it does not load");

    let config = EffectiveConfig::new(vec![ConfigLayerView {
        scope: ScopeRef::new("user", ConfigScopeTier::InvokingUser),
        origin: Some("config.toml".into()),
        document,
    }]);
    let profile = ExecutionProfileCatalog::from_config(&config)
        .resolve("triage")
        .expect("defined");
    assert_eq!(
        codes(&profile.diagnostics),
        vec![("concurrency".to_string(), DiagnosticCode::SchemaViolation)]
    );

    // Negative control: a binding owns its concurrency.
    let binding = json!({ "execution-profile": "triage", "concurrency": "queue" });
    assert!(validate_binding_table(&binding, &FieldOrigin::Override).is_empty());
    let parsed = parse_binding("new-issue", &binding).expect("a binding may set it");
    assert!(parsed.concurrency.is_some());
    let clean = config_core::loader::schema_faults(
        &json!({ "execution-profiles": { "triage": { "agent": "claude" } } }),
    );
    assert!(clean.is_empty(), "{clean:?}");
}

/// The same field set inline and through a profile without an explicit
/// override is a field-level diagnostic with both origins. With an explicit
/// override the override applies; an inline field the profile leaves unset
/// fills it.
#[test]
fn test_ambiguous_inline_and_profile_fields_rejected() {
    let config = loaded(&[layer(
        Scope::DbWorkspace,
        json!({ "triage": {
            "sandbox-profile": "local",
            "budget": { "unit": "usd", "total": 5.0 },
        } }),
    )]);
    let catalog = ExecutionProfileCatalog::from_config(&config);
    let launch = inline_request(json!({
        "sandbox": { "profile": "disabled" },
        "workspace_path": "/srv/checkout",
    }));
    let inline = normalize_create_task_request(&launch, Tenancy::SingleTenant)
        .expect("normalizes")
        .profile;

    let contract = resolve_contract(&LaunchSettings {
        profile: Some(catalog.resolve("triage").expect("defined")),
        inline: Some(inline.clone()),
        ..LaunchSettings::default()
    });
    let ambiguous: Vec<&FieldDiagnostic> = contract
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagnosticCode::AmbiguousField)
        .collect();
    assert_eq!(ambiguous.len(), 1, "{:?}", contract.diagnostics);
    let diagnostic = ambiguous[0];
    assert_eq!(diagnostic.field, "sandbox-profile");
    assert!(diagnostic.is_error());
    assert!(
        diagnostic
            .origins
            .iter()
            .any(|o| matches!(o, FieldOrigin::Layer { scope, .. } if scope == "db-workspace")),
        "the profile's origin: {:?}",
        diagnostic.origins
    );
    assert!(
        diagnostic.origins.contains(&FieldOrigin::Inline {
            field: "CreateTaskRequest.sandbox.profile".into()
        }),
        "the inline origin: {:?}",
        diagnostic.origins
    );
    assert!(!contract.is_launchable());
    assert_eq!(
        contract.body().sandbox_profile.as_deref(),
        Some("local"),
        "an ambiguous inline value is never silently applied"
    );
    // The inline field the profile leaves unset fills it, from its origin.
    assert_eq!(
        contract.body().workspace_path.as_deref(),
        Some("/srv/checkout")
    );

    // With an explicit override the override applies and nothing is ambiguous.
    let contract = resolve_contract(&LaunchSettings {
        profile: Some(catalog.resolve("triage").expect("defined")),
        overrides: Some(ExecutionProfileBody {
            sandbox_profile: Some("disabled".into()),
            ..ExecutionProfileBody::default()
        }),
        inline: Some(inline),
        ..LaunchSettings::default()
    });
    assert!(contract.is_launchable(), "{:?}", contract.diagnostics);
    assert_eq!(contract.body().sandbox_profile.as_deref(), Some("disabled"));
    assert_eq!(
        contract.origins()["sandbox-profile"],
        vec![FieldOrigin::Override]
    );
}

/// A binding's source-authentication credential cannot be released to a run
/// through a profile's `credential-refs`, and a released credential reference
/// cannot authenticate a trigger source.
#[test]
fn test_trigger_credential_and_credential_refs_not_interchangeable() {
    let config = loaded(&[layer(
        Scope::DbTeam,
        json!({
            "leaky": { "agent": "claude", "credential-refs": ["hook-secret", "tracker-bot"] },
            "clean": { "agent": "claude", "credential-refs": ["tracker-bot"] },
        }),
    )]);
    let catalog = ExecutionProfileCatalog::from_config(&config);
    let binding = |profile: &str, credential: Option<&str>, overrides: Option<Value>| {
        let mut document = json!({ "execution-profile": profile, "concurrency": "queue" });
        if let Some(credential) = credential {
            document["credential"] = json!(credential);
        }
        if let Some(overrides) = overrides {
            document["execution-overrides"] = overrides;
        }
        parse_binding("new-issue", &document).expect("valid binding")
    };

    // The source credential listed by the profile is refused, naming every
    // origin: the profile layer and the binding.
    let leaky = binding("leaky", Some("hook-secret"), None);
    let contract = resolve_binding("new-issue", &leaky, &catalog);
    let refused: Vec<&FieldDiagnostic> = contract
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagnosticCode::CredentialNotInterchangeable)
        .collect();
    assert_eq!(refused.len(), 1, "{:?}", contract.diagnostics);
    assert_eq!(refused[0].field, "credential-refs");
    assert!(refused[0].origins.iter().any(|o| matches!(o, FieldOrigin::Layer { .. })));
    assert!(refused[0].origins.contains(&FieldOrigin::Binding {
        binding: "new-issue".into()
    }));
    assert!(!contract.is_launchable());

    // A binding cannot release its own source credential through its
    // overrides either: overrides intersect, so it cannot add it, and a
    // profile that lists it is refused as above.
    let sneaky = binding(
        "clean",
        Some("hook-secret"),
        Some(json!({ "credential-refs": ["hook-secret", "tracker-bot"] })),
    );
    let contract = resolve_binding("new-issue", &sneaky, &catalog);
    assert!(contract.is_launchable(), "{:?}", contract.diagnostics);
    assert_eq!(
        contract.body().credential_refs,
        Some(vec!["tracker-bot".into()])
    );
    assert_eq!(
        source_credential("new-issue", &sneaky, &contract).as_deref(),
        Ok("hook-secret"),
        "the source is authenticated by the binding's own credential"
    );

    // A released credential reference cannot authenticate the source: not
    // when the binding names it, and not as a fallback when it names none.
    let reused = binding("clean", Some("tracker-bot"), None);
    let contract = resolve_binding("new-issue", &reused, &catalog);
    let refusal = source_credential("new-issue", &reused, &contract).expect_err("refused");
    assert_eq!(refusal.code, DiagnosticCode::CredentialNotInterchangeable);
    assert_eq!(refusal.field, "credential");
    let anonymous = binding("clean", None, None);
    let contract = resolve_binding("new-issue", &anonymous, &catalog);
    let refusal = source_credential("new-issue", &anonymous, &contract).expect_err("refused");
    assert_eq!(refusal.code, DiagnosticCode::CredentialNotInterchangeable);
    assert!(contract.is_launchable(), "the run itself is fine");
}

/// A task's read-only carve-outs (`sandbox.ro-paths`) are admitted and survive
/// the admission rebuild. They are a per-launch setting, not a profile key, so
/// the profile schema does not know them; left in the anonymous profile they
/// failed it and every such task was refused as a schema violation. The hidden
/// paths beside them (a profile key) still travel through the profile.
#[test]
fn test_sandbox_ro_paths_are_admitted_and_survive_the_admission_rebuild() {
    let launch = inline_request(json!({
        "sandbox": {
            "mode": "static",
            "blacklist-paths": ["/srv/traces"],
            "ro-paths": ["/srv/traces/own"],
        }
    }));
    let normalized =
        normalize_create_task_request(&launch, Tenancy::SingleTenant).expect("normalizes");
    assert_eq!(
        normalized.input.sandbox_ro_paths,
        vec!["/srv/traces/own".to_string()]
    );
    let contract = resolve_contract(&LaunchSettings {
        inline: Some(normalized.profile.clone()),
        ..LaunchSettings::default()
    });
    assert!(contract.is_launchable(), "{:?}", contract.diagnostics);
    let rebuilt = contract.launch_request(&normalized.input).expect("launches");
    let sandbox = rebuilt.sandbox.expect("the rebuilt request keeps its sandbox");
    assert_eq!(
        sandbox.ro_paths,
        vec!["/srv/traces/own".to_string()],
        "the carve-out was dropped"
    );
    assert_eq!(
        sandbox.blacklist_paths,
        vec!["/srv/traces".to_string()],
        "the hidden path was dropped"
    );

    // Control: a task without one rebuilds without one.
    let launch = inline_request(json!({ "sandbox": { "mode": "static" } }));
    let normalized =
        normalize_create_task_request(&launch, Tenancy::SingleTenant).expect("normalizes");
    let contract = resolve_contract(&LaunchSettings {
        inline: Some(normalized.profile.clone()),
        ..LaunchSettings::default()
    });
    let rebuilt = contract.launch_request(&normalized.input).expect("launches");
    assert!(rebuilt.sandbox.expect("sandbox").ro_paths.is_empty());
}

/// A task's tool allow-list survives admission: the request is split into a
/// profile and caller input and rebuilt from them, and the rebuilt request is
/// what the server launches. Dropping the list there would launch the agent
/// with every tool of its CLI while the caller believed it bounded; an empty
/// list (no tools) and an absent one (no bound) stay distinct.
#[test]
fn test_allowed_tools_survive_the_admission_rebuild() {
    for allowed in [
        Some(vec![
            "Read".to_string(),
            "Edit(//srv/report/**)".to_string(),
        ]),
        Some(Vec::new()),
        None,
    ] {
        let mut launch = inline_request(json!({}));
        launch.allowed_tools = allowed.clone();
        let normalized =
            normalize_create_task_request(&launch, Tenancy::SingleTenant).expect("normalizes");
        assert_eq!(normalized.input.allowed_tools, allowed);
        let contract = resolve_contract(&LaunchSettings {
            inline: Some(normalized.profile.clone()),
            ..LaunchSettings::default()
        });
        let rebuilt = contract.launch_request(&normalized.input).expect("launches");
        assert_eq!(
            rebuilt.allowed_tools, allowed,
            "the rebuilt request dropped the list"
        );
    }
}

/// The `agent` shorthand selects one agent (`specs/Execution-Profiles.md`,
/// "Profile schema"): `claude@2.1.0` names its software and version, `model`
/// its model, and the launch rebuilt from a profile that sets them names that
/// one agent. The shorthand expands to the flat configuration shape of a
/// single `AgentChoice`, which was read as a list of them, so every shorthand,
/// with a version or without, was refused when the launch was rebuilt as "not
/// an agent this build knows". The `agents` list form rebuilds as written.
#[test]
fn test_agent_shorthand_selects_one_agent_in_the_rebuilt_launch() {
    let mut log = TestLog::new("test_agent_shorthand_selects_one_agent_in_the_rebuilt_launch");
    let config = loaded(&[layer(
        Scope::DbWorkspace,
        json!({
            "pinned": { "agent": "claude@2.1.0", "model": "sonnet" },
            "unpinned": { "agent": "codex" },
            "listed": { "agents": [
                { "software": "claude", "version": "2.1.0", "model": "sonnet" },
                { "software": "codex", "model": "gpt-5", "count": 2 },
            ] },
        }),
    )]);
    let catalog = ExecutionProfileCatalog::from_config(&config);
    // The launch names no agent, so the selection is its profile's.
    let launch = inline_request(json!({ "agents": [] }));
    let normalized =
        normalize_create_task_request(&launch, Tenancy::SingleTenant).expect("normalizes");
    let rebuilt_agents = |log: &mut TestLog, name: &str| -> Vec<AgentChoice> {
        let contract = resolve_contract(&LaunchSettings {
            profile: Some(catalog.resolve(name).expect("defined")),
            inline: Some(normalized.profile.clone()),
            ..LaunchSettings::default()
        });
        log.record(format!("{name}: diagnostics {:?}", contract.diagnostics));
        assert!(
            contract.is_launchable(),
            "{name}: {:?}",
            contract.diagnostics
        );
        let rebuilt = contract.launch_request(&normalized.input);
        log.record(format!(
            "{name}: rebuilt agents {:?}",
            rebuilt.as_ref().map(|request| &request.agents)
        ));
        rebuilt
            .unwrap_or_else(|errors| panic!("the {name} profile's launch rebuilds: {errors:?}"))
            .agents
    };
    // Expected choices in the native shape, so they are not read through the
    // flat shape the shorthand expands to.
    let choice =
        |value: Value| -> AgentChoice { serde_json::from_value(value).expect("an agent choice") };

    // The single-object form: one agent at the pinned version.
    assert_eq!(
        rebuilt_agents(&mut log, "pinned"),
        vec![choice(
            json!({ "agent": { "software": "claude", "version": "2.1.0" }, "model": "sonnet" })
        )],
    );
    // Without `@<version>` the version is `latest`; without `model` the
    // agent's own default model (the empty model).
    assert_eq!(
        rebuilt_agents(&mut log, "unpinned"),
        vec![choice(
            json!({ "agent": { "software": "codex", "version": "latest" }, "model": "" })
        )],
    );
    // The list form: every entry as written.
    assert_eq!(
        rebuilt_agents(&mut log, "listed"),
        vec![
            choice(
                json!({ "agent": { "software": "claude", "version": "2.1.0" }, "model": "sonnet" })
            ),
            choice(json!({
                "agent": { "software": "codex", "version": "latest" },
                "model": "gpt-5",
                "count": 2,
            })),
        ],
    );

    // A shorthand that is not `<software>` or `<software>@<version>`, or that
    // names software this build does not know, is refused, naming the field,
    // and the message says which of the two it is.
    let malformed = "must be <software> or <software>@<version>";
    for (agent, message) in [
        ("", malformed),
        ("@2.1.0", malformed),
        ("claude@", malformed),
        ("claude@2.1.0@beta", malformed),
        ("clade@2.1.0", "clade is not an agent this build knows"),
    ] {
        let refused = agent_selection(&ExecutionProfileBody {
            agent: Some(agent.to_string()),
            ..ExecutionProfileBody::default()
        })
        .expect_err(agent);
        log.record(format!("refused {agent:?}: {refused:?}"));
        assert_eq!(
            (
                refused.field.as_str(),
                refused.code,
                refused.message.as_str()
            ),
            ("agent", DiagnosticCode::InvalidValue, message),
            "{agent:?}: {refused:?}"
        );
    }
}

/// The Manager block's `questionAutomation` and `autoAnswerTiming` survive
/// the admission rebuild. They are the caller's launch input, carried beside
/// the profile's `auto-answer` categories; neither was classified, and the
/// rebuild wrote both as unset, so a task that asked for `oracle-consensus` or
/// `cache-deadline` was created with the defaults (`manager`, `elapsed`) and
/// its clarifying questions waited in the human Inbox. A launch that sets
/// neither rebuilds with neither: the defaults, applied where they are read.
#[test]
fn test_manager_question_automation_and_timing_survive_the_admission_rebuild() {
    let mut log =
        TestLog::new("test_manager_question_automation_and_timing_survive_the_admission_rebuild");
    let cases = [
        (Some("oracle-consensus"), Some("cache-deadline")),
        (Some("manager"), Some("earliest")),
        (Some("oracle-consensus"), None),
        (None, Some("elapsed")),
        (None, None),
    ];
    for categories in [json!(["permissions"]), json!([])] {
        for (mode, timing) in cases {
            let mut manager = json!({ "autoAnswer": categories });
            if let Some(mode) = mode {
                manager["questionAutomation"] = json!(mode);
            }
            if let Some(timing) = timing {
                manager["autoAnswerTiming"] = json!(timing);
            }
            let launch = inline_request(json!({ "manager": manager }));
            let normalized =
                normalize_create_task_request(&launch, Tenancy::SingleTenant).expect("normalizes");
            let contract = resolve_contract(&LaunchSettings {
                inline: Some(normalized.profile.clone()),
                ..LaunchSettings::default()
            });
            log.record(format!(
                "sent {manager}: diagnostics {:?}",
                contract.diagnostics
            ));
            assert!(contract.is_launchable(), "{:?}", contract.diagnostics);
            let rebuilt = contract.launch_request(&normalized.input).expect("launches");
            log.record(format!("  rebuilt {:?}", rebuilt.manager));
            assert_eq!(
                rebuilt.manager, launch.manager,
                "the rebuild changed the Manager block {manager}"
            );

            // A scheduled task's payload is split and rebuilt the same way.
            let (profile, input) = normalize_scheduled_task(
                &ScheduledTaskSpec::Task {
                    task_payload_json: serde_json::to_value(&launch).expect("encodes"),
                },
                None,
                Tenancy::SingleTenant,
            )
            .expect("normalizes");
            let (target, _) = scheduled_launch(&profile.body, &input).expect("rebuilds");
            let ScheduledTaskSpec::Task { task_payload_json } = target else {
                panic!("a task target stays a task target");
            };
            log.record(format!("  scheduled {}", task_payload_json["manager"]));
            assert_eq!(
                task_payload_json["manager"], manager,
                "the scheduled rebuild changed the Manager block"
            );
        }
    }

    // The zero-human mode reaches the server: `oracle-consensus` puts
    // `questions` into the set the task's Manager may answer.
    let launch = inline_request(json!({ "manager": {
        "autoAnswer": ["permissions"],
        "questionAutomation": "oracle-consensus",
    } }));
    let normalized =
        normalize_create_task_request(&launch, Tenancy::SingleTenant).expect("normalizes");
    let contract = resolve_contract(&LaunchSettings {
        inline: Some(normalized.profile.clone()),
        ..LaunchSettings::default()
    });
    let rebuilt = contract.launch_request(&normalized.input).expect("launches");
    let effective = rebuilt
        .manager
        .as_ref()
        .map(ManagerRequest::effective_auto_answer)
        .unwrap_or_default();
    log.record(format!("oracle-consensus effective set: {effective:?}"));
    assert!(
        effective.contains(&AutoAnswerCategory::Questions),
        "{effective:?}"
    );

    // The caller's settings are kept even when the resolved profile carries
    // no categories: the Manager block is rebuilt with an empty set. Through
    // admission a launch that sends a Manager block always contributes
    // `auto-answer` (an empty list when it names none), so this pins the
    // rebuild itself, which must not depend on that.
    let rebuilt =
        launch_request(&ExecutionProfileBody::default(), &normalized.input).expect("launches");
    log.record(format!("no categories: rebuilt {:?}", rebuilt.manager));
    let manager = rebuilt.manager.expect("the caller's Manager settings");
    assert!(manager.auto_answer.is_empty(), "{manager:?}");
    assert_eq!(
        manager.question_automation,
        Some(QuestionAutomationMode::OracleConsensus)
    );

    // A profile's categories under a launch with no Manager block: the
    // settings stay unset, so the defaults (`manager`, `elapsed`) apply.
    let config = loaded(&[layer(
        Scope::DbWorkspace,
        json!({ "triage": { "auto-answer": ["questions"] } }),
    )]);
    let catalog = ExecutionProfileCatalog::from_config(&config);
    let launch = inline_request(json!({}));
    let normalized =
        normalize_create_task_request(&launch, Tenancy::SingleTenant).expect("normalizes");
    let contract = resolve_contract(&LaunchSettings {
        profile: Some(catalog.resolve("triage").expect("defined")),
        inline: Some(normalized.profile.clone()),
        ..LaunchSettings::default()
    });
    assert!(contract.is_launchable(), "{:?}", contract.diagnostics);
    let manager = contract
        .launch_request(&normalized.input)
        .expect("launches")
        .manager
        .expect("the profile's categories");
    log.record(format!(
        "profile categories, no Manager block: rebuilt {manager:?}"
    ));
    assert_eq!(manager.auto_answer, vec![AutoAnswerCategory::Questions]);
    assert_eq!(
        (manager.question_automation, manager.auto_answer_timing),
        (None, None)
    );
    // Unset reads as the defaults the specification names, as the server
    // reads them (`ManagerRequest::effective_auto_answer` and the evaluation
    // scheduler take `unwrap_or_default`).
    assert_eq!(
        manager.question_automation.unwrap_or_default(),
        QuestionAutomationMode::Manager
    );
    assert_eq!(
        manager.auto_answer_timing.unwrap_or_default(),
        AutoAnswerTiming::Elapsed
    );
}
