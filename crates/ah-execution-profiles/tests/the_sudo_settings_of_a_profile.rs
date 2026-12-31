// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! No workspace or repository layer sets or pins an execution profile's `sudo`
//! or `sandbox.sudo`; every other layer does (`specs/Configuration.md` §
//! "`[sudo]` Section", `specs/Execution-Profiles.md` § "Profile schema").
//!
//! No mocks. The layers go through the production loader over real files in a
//! temporary directory (a workspace file and a database layer are handed in as
//! the resolver and the fragments store hand them in), and the profile through
//! the production catalog and contract resolver.

use std::path::PathBuf;

use ah_config_types::execution_profiles::ExecutionProfileBody;
use ah_execution_profiles::binding::parse_binding;
use ah_execution_profiles::normalize::AnonymousProfile;
use ah_execution_profiles::sudo_origin::{
    Judgement, effective, judge, needs_publishing_again, refusals,
};
use ah_execution_profiles::{
    ExecutionProfileCatalog, LaunchSettings, ResolvedProfile, normalize_revision, resolve_contract,
};
use ah_rest_api_contract::DiagnosticCode;
use config_core::provenance::PinRefusal;
use config_core::workspace_file::{
    EnrolledSource, LoadedRevision, SourceLocator, SourceRevision, WORKSPACE_FILE_PATH,
    WorkspaceFileLayer,
};
use config_core::{
    FileLayerPolicy, InjectedLayer, Resolved, Scope, load_all_with_workspace_file, paths::Paths,
};
use serde_json::{Value, json};

const COMMIT_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const COMMIT_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// Profile names: the second holds a dot, so its dotted key looks like that of
/// a table one level deeper.
const NAMES: &[&str] = &["nightly", "night.ly"];

/// What the layer under test sets beside the two tables.
fn rest(name: &str) -> String {
    format!(
        "[execution-profiles.\"{name}\"]\nagent = \"claude\"\nmodel = \"layers-model\"\n\
         [execution-profiles.\"{name}\".sandbox]\ncontainers = false\n"
    )
}

/// The two tables, run as `account`.
fn sudo_tables(name: &str, account: &str) -> String {
    format!(
        "[execution-profiles.\"{name}\".sudo]\nrun-as = \"{account}\"\n\
         [execution-profiles.\"{name}\".sandbox.sudo]\nrun-as = \"{account}\"\n"
    )
}

/// The two tables on the command line.
fn flags(name: &str) -> Value {
    let sudo = json!({ "run-as": "flags-account" });
    let profile = json!({ "sudo": sudo, "sandbox": { "sudo": sudo } });
    json!({ "execution-profiles": { name: profile } })
}

/// Load `user` as the user's file, `flags` as the command line and `document`
/// as the layer at `scope`; a workspace file at `revision`, in a workspace
/// enrolled at [`COMMIT_A`] or not at all.
fn load(
    user: &str,
    document: &str,
    scope: Scope,
    (revision, enrolled): (LoadedRevision, bool),
    flags: Option<&Value>,
) -> Resolved {
    let dir = tempfile::tempdir().expect("a directory");
    let write = |name: &str, text: &str| -> PathBuf {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("a directory");
        std::fs::write(&path, text).expect("a file");
        path
    };
    let mut paths = Paths {
        system: dir.path().join("system.toml"),
        user: write("user.toml", user),
        repo: None,
        repo_user: None,
        cli_config: None,
    };
    let mut injected = Vec::new();
    let mut workspace = None;
    match scope {
        Scope::System => paths.system = write("system.toml", document),
        Scope::User => paths.user = write("user.toml", document),
        Scope::Repo => paths.repo = Some(write("config.toml", document)),
        Scope::RepoUser => paths.repo_user = Some(write("config.user.toml", document)),
        Scope::CliConfig => paths.cli_config = Some(write("given.toml", document)),
        Scope::Managed => {
            let path = config_core::paths::managed_config_path(&paths.system)
                .expect("a managed file beside the system file");
            let name = path.strip_prefix(dir.path()).expect("in the test's directory");
            write(name.to_str().expect("text"), document);
        }
        Scope::WorkspaceFile => {
            let locator = SourceLocator {
                repository: ".".to_string(),
                path: WORKSPACE_FILE_PATH.to_string(),
            };
            workspace = Some(WorkspaceFileLayer {
                locator: locator.clone(),
                origin: dir.path().join(WORKSPACE_FILE_PATH).display().to_string(),
                contents: document.to_string(),
                loaded_revision: revision,
                enrolled: enrolled.then(|| EnrolledSource {
                    locator,
                    revision: SourceRevision::parse(COMMIT_A).expect("a revision"),
                }),
            });
        }
        Scope::DbOrg | Scope::DbTeam | Scope::DbWorkspace | Scope::DbRepo => {
            injected.push(InjectedLayer::with_fragment(
                scope,
                toml::from_str(document).expect("a document"),
                "execution-profiles",
            ));
        }
        Scope::BuiltIn | Scope::Env | Scope::Flags => panic!("{scope:?} has no document"),
    }
    load_all_with_workspace_file(
        &paths,
        flags,
        &injected,
        workspace.as_ref(),
        FileLayerPolicy::RejectInvalid,
    )
    .expect("the layers load")
}

/// The profile a launch of `name` runs with, which is also the one that is
/// published.
fn launched(resolved: &Resolved, name: &str) -> ExecutionProfileBody {
    let catalog = ExecutionProfileCatalog::from_config(&resolved.sandbox_effective_config());
    let contract = resolve_contract(&LaunchSettings {
        profile: Some(catalog.resolve(name).expect("the profile is defined")),
        ..LaunchSettings::default()
    });
    let published = normalize_revision(&contract, None, None).expect("a revision");
    let body = contract.body();
    assert_eq!(accounts(&published.document.fields), accounts(&body));
    body
}

/// The accounts of `sudo` and `sandbox.sudo`.
fn accounts(body: &ExecutionProfileBody) -> [Option<&str>; 2] {
    let embedded = body.sandbox.as_ref().and_then(|sandbox| sandbox.sudo.as_ref());
    [body.sudo.as_ref(), embedded].map(|sudo| sudo.and_then(|sudo| sudo.run_as.as_deref()))
}

/// The layer at `scope`, at each of `revisions`, neither sets nor pins the
/// tables; the rest of its profile counts.
fn refused_from(scope: Scope, revisions: &[(&str, LoadedRevision, bool)]) {
    for (revision, loaded, enrolled) in revisions {
        for name in NAMES {
            let (sudo, embedded) = (
                format!("execution-profiles.{name}.sudo"),
                format!("execution-profiles.{name}.sandbox.sudo"),
            );
            let value = rest(name) + &sudo_tables(name, "made-up-account");
            let empty = format!(
                "{}[execution-profiles.\"{name}\".sudo]\n\
                 [execution-profiles.\"{name}\".sandbox.sudo]\n",
                rest(name)
            );
            let whole = "enforced = [\"execution-profiles\"]\n";
            let set = vec![format!("{embedded}.run-as"), format!("{sudo}.run-as")];
            let mut cases = vec![
                ("a value", value.clone(), set.clone()),
                (
                    "an empty table",
                    empty,
                    vec![embedded.clone(), sudo.clone()],
                ),
                (
                    "a pin on every profile",
                    whole.to_string() + &rest(name),
                    vec![],
                ),
                (
                    "a value and that pin",
                    whole.to_string() + &value,
                    set.clone(),
                ),
            ];
            // A pin is a dotted key, so it cannot name the other profile.
            if !name.contains('.') {
                let pins = [&sudo, &embedded, &format!("execution-profiles.{name}")]
                    .map(|pin| format!("{pin:?}"))
                    .join(", ");
                cases.push((
                    "a value and pins on the profile",
                    format!("enforced = [{pins}]\n{value}"),
                    set,
                ));
            }
            for (kind, document, ignored) in cases {
                let pinned = document.contains("enforced");
                for (user, flags, expected) in [
                    ("", None, None),
                    (
                        sudo_tables(name, "users-account").as_str(),
                        None,
                        Some("users-account"),
                    ),
                    ("", Some(flags(name)), Some("flags-account")),
                ] {
                    let label =
                        format!("{scope:?}, {revision}, {name}, {kind}, expecting {expected:?}");
                    let source = (loaded.clone(), *enrolled);
                    let resolved = load(user, &document, scope, source, flags.as_ref());
                    let body = launched(&resolved, name);
                    // The rest of the layer counts, also beside another
                    // layer's `sandbox.sudo`.
                    assert_eq!(body.model.as_deref(), Some("layers-model"), "{label}");
                    let sandbox = serde_json::to_value(&body.sandbox).expect("a table");
                    assert_eq!(sandbox["containers"], json!(false), "{label}");
                    assert_eq!(accounts(&body), [expected; 2], "{label}");

                    let provenance = &resolved.provenance;
                    let refusals = &provenance.scope_refusals;
                    let keys: Vec<&str> = refusals.iter().map(|r| r.key.as_str()).collect();
                    assert_eq!(keys, ignored, "{label}");
                    for refusal in refusals {
                        assert_eq!(refusal.scope, scope, "{label}");
                        let reason = refusal.reason();
                        assert!(
                            reason.contains("workspace or repository"),
                            "{label}: {reason}"
                        );
                    }
                    for key in ["sudo", "sandbox.sudo"] {
                        let refused = provenance.refused_pins.iter().any(|pin| {
                            pin.key == format!("execution-profiles.*.{key}")
                                && pin.scope == scope
                                && pin.reason == PinRefusal::OutOfScope
                        });
                        assert_eq!(refused, pinned, "{label}: the pin on {key}");
                    }
                }
            }
        }
    }
}

/// The layer at `scope` sets the tables, and its pin holds the command line's
/// back.
fn counts_from(scope: Scope) {
    for name in NAMES {
        let value = rest(name) + &sudo_tables(name, "made-up-account");
        let pinned = format!("enforced = [\"execution-profiles\"]\n{value}");
        for (document, flags) in [(value, None), (pinned, Some(flags(name)))] {
            let resolved = load("", &document, scope, no_revision(), flags.as_ref());
            let body = launched(&resolved, name);
            assert_eq!(
                accounts(&body),
                [Some("made-up-account"); 2],
                "{scope:?}, {name}"
            );
            assert!(
                resolved.provenance.scope_refusals.is_empty(),
                "{scope:?}, {name}"
            );
            assert!(
                resolved.provenance.refused_pins.is_empty(),
                "{scope:?}, {name}"
            );
        }
    }
}

/// The profile `p` from database layers, lowest precedence first.
fn from_layers(layers: &[(Scope, Value)]) -> ResolvedProfile {
    let layers: Vec<InjectedLayer> = layers
        .iter()
        .map(|(scope, profile)| {
            let document = json!({ "execution-profiles": { "p": profile } });
            InjectedLayer::with_fragment(*scope, document, "execution-profiles")
        })
        .collect();
    let paths = Paths {
        system: "/nonexistent/system.toml".into(),
        user: "/nonexistent/user.toml".into(),
        repo: None,
        repo_user: None,
        cli_config: None,
    };
    let resolved =
        config_core::load_all_with_injected(&paths, None, &layers).expect("the layers load");
    ExecutionProfileCatalog::from_config(&resolved.sandbox_effective_config())
        .resolve("p")
        .expect("the profile is defined")
}

/// A `sandbox` with a `sudo` table.
fn sandbox_with_sudo() -> Value {
    json!({ "sandbox": { "sudo": { "run-as": "org-account" } } })
}

fn body(value: Value) -> ExecutionProfileBody {
    serde_json::from_value(value).expect("a profile")
}

#[test]
#[serial_test::parallel(env)]
fn a_null_sandbox_replaces_no_sudo_table() {
    for scope in [Scope::DbTeam, Scope::DbWorkspace, Scope::DbRepo] {
        let profile = from_layers(&[
            (Scope::DbOrg, sandbox_with_sudo()),
            (scope, json!({ "sandbox": null })),
        ]);
        let contract = resolve_contract(&LaunchSettings {
            profile: Some(profile),
            ..LaunchSettings::default()
        });
        assert_eq!(
            accounts(&contract.body()),
            [None, Some("org-account")],
            "{scope:?}"
        );
    }
}

/// A later trusted layer, or an override, that sets another key of `sandbox`
/// keeps `sandbox.sudo`; an empty table turns it off.
#[test]
#[serial_test::parallel(env)]
fn sandbox_sudo_stays_until_a_trusted_layer_or_an_override_empties_it() {
    for (later, expected) in [
        (
            json!({ "sandbox": { "containers": false } }),
            Some("org-account"),
        ),
        (
            json!({ "sandbox": { "containers": false, "sudo": {} } }),
            None,
        ),
    ] {
        let layered = from_layers(&[
            (Scope::DbOrg, sandbox_with_sudo()),
            (Scope::DbTeam, later.clone()),
        ]);
        for (profile, overrides) in [
            (layered, None),
            (
                from_layers(&[(Scope::DbOrg, sandbox_with_sudo())]),
                Some(body(later.clone())),
            ),
        ] {
            let contract = resolve_contract(&LaunchSettings {
                profile: Some(profile),
                overrides,
                ..LaunchSettings::default()
            });
            assert!(contract.is_launchable(), "{:?}", contract.diagnostics);
            let body = contract.body();
            assert_eq!(accounts(&body), [None, expected], "{later}");
            let sandbox = body.sandbox.expect("a sandbox");
            assert_eq!(sandbox.containers, Some(false), "{later}");
        }
    }
}

/// A request's `sandbox` and a profile's `sandbox` are one field, whichever part
/// of it each sets: a caller gets no `sandbox.sudo` that the request does not show.
#[test]
#[serial_test::parallel(env)]
fn an_inline_sandbox_beside_a_profiles_is_ambiguous() {
    let mode = json!({ "sandbox": { "containers": false } });
    for (of_profile, of_request, ambiguous) in [
        (sandbox_with_sudo(), mode.clone(), true),
        (mode.clone(), sandbox_with_sudo(), true),
        (
            json!({ "model": "m", "agent": "claude" }),
            json!({ "sandbox": { "containers": false, "sudo": { "run-as": "a" } } }),
            false,
        ),
    ] {
        let label = format!("{of_profile}, {of_request}");
        let inline = AnonymousProfile {
            body: body(of_request),
            ..AnonymousProfile::default()
        };
        let mut settings = LaunchSettings {
            profile: Some(from_layers(&[(Scope::DbOrg, of_profile)])),
            inline: Some(inline),
            ..LaunchSettings::default()
        };
        let contract = resolve_contract(&settings);
        assert_eq!(
            contract.is_launchable(),
            !ambiguous,
            "{label}: {:?}",
            contract.diagnostics
        );
        let said = contract
            .diagnostics
            .iter()
            .any(|d| d.is_error() && d.code == DiagnosticCode::AmbiguousField);
        assert_eq!(said, ambiguous, "{label}");

        // An explicit override decides, whichever part it sets.
        settings.overrides = Some(body(mode.clone()));
        let contract = resolve_contract(&settings);
        assert!(
            contract.is_launchable(),
            "{label}: {:?}",
            contract.diagnostics
        );
    }
}

/// The profile `p` with `sudo` in both tables, set at `scope`.
fn armed_at(scope: Scope) -> ResolvedProfile {
    let document = "[execution-profiles.p]\nagent = \"claude\"\nmodel = \"m\"\n\
                    [execution-profiles.p.sudo]\nallowed-commands = \"made-up-command\"\n\
                    [execution-profiles.p.sandbox.sudo]\nrun-as = \"made-up-account\"\n";
    let resolved = load("", document, scope, no_revision(), None);
    ExecutionProfileCatalog::from_config(&resolved.sandbox_effective_config())
        .resolve("p")
        .expect("the profile is defined")
}

/// A revision that allows commands records the layers its settings came from,
/// and no other layer's are published.
#[test]
#[serial_test::serial(env)]
fn a_revision_records_where_its_sudo_settings_came_from() {
    std::env::remove_var(config_core::paths::MANAGED_CONFIG_ENV);
    for (scope, tag) in [
        (Scope::System, "system"),
        (Scope::Managed, "managed"),
        (Scope::User, "user"),
        (Scope::DbOrg, "db-org"),
        (Scope::DbTeam, "db-team"),
    ] {
        let contract = resolve_contract(&LaunchSettings {
            profile: Some(armed_at(scope)),
            ..LaunchSettings::default()
        });
        let document = normalize_revision(&contract, None, None).expect("a revision").document;
        let recorded = serde_json::to_value(&document.pins).expect("the pins");
        let expected = json!({ "sudo": [tag], "sandbox.sudo": [tag] });
        assert_eq!(recorded["sudo-origins"], expected, "{scope:?}");
        assert!(!needs_publishing_again(&document), "{scope:?}");

        let mut old = document.clone();
        old.pins = Default::default();
        assert!(needs_publishing_again(&old), "{scope:?}");
        for origins in [
            json!({ "sudo": [tag] }),
            json!({ "sudo": [tag], "sandbox.sudo": [] }),
            json!({ "sudo": [tag], "sandbox.sudo": ["db-repo"] }),
            json!({ "sudo": [tag, "later"], "sandbox.sudo": [tag] }),
        ] {
            let mut partly = document.clone();
            partly.pins.sudo_origins = serde_json::from_value(origins.clone()).expect("origins");
            assert!(needs_publishing_again(&partly), "{origins}");
        }
    }
    let given = LaunchSettings {
        profile: Some(armed_at(Scope::CliConfig)),
        ..LaunchSettings::default()
    };
    let sudo = json!({ "agent": "claude", "model": "m", "sudo": { "allow-dynamic": true } });
    let stated = LaunchSettings {
        overrides: Some(body(sudo)),
        ..LaunchSettings::default()
    };
    for settings in [given, stated] {
        let refusals = normalize_revision(&resolve_contract(&settings), None, None)
            .expect_err("not published");
        assert!(refusals.iter().all(|refusal| refusal.code == DiagnosticCode::UntrustedLayer));
        assert!(!format!("{refusals:?}").contains("made-up"), "{refusals:?}");
    }
}

/// The id of a revision that allows no command stays the one it always was.
#[test]
#[serial_test::parallel(env)]
fn a_revision_that_allows_nothing_records_nothing() {
    for sudo in [
        json!({}),
        json!({ "run-as": "a" }),
        json!({ "allow-dynamic": false }),
    ] {
        let profile = json!({ "agent": "claude", "model": "m", "sudo": sudo });
        let contract = resolve_contract(&LaunchSettings {
            profile: Some(from_layers(&[(Scope::DbOrg, profile)])),
            ..LaunchSettings::default()
        });
        let published = normalize_revision(&contract, None, None).expect("a revision");
        assert!(!published.canonical_json.contains("origins"), "{sudo}");
        assert!(!needs_publishing_again(&published.document), "{sudo}");
    }
}

/// For a layer that is no workspace file.
fn no_revision() -> (LoadedRevision, bool) {
    (LoadedRevision::Uncommitted, false)
}

#[test]
#[serial_test::parallel(env)]
fn a_workspace_file_neither_sets_nor_pins_a_profiles_sudo() {
    let commit = |rev| LoadedRevision::Commit(SourceRevision::parse(rev).expect("a revision"));
    refused_from(
        Scope::WorkspaceFile,
        &[
            ("never enrolled", commit(COMMIT_A), false),
            ("another revision", commit(COMMIT_B), true),
            ("uncommitted", LoadedRevision::Uncommitted, true),
            ("the enrolled revision", commit(COMMIT_A), true),
        ],
    );
}

#[test]
#[serial_test::parallel(env)]
fn a_repository_file_neither_sets_nor_pins_a_profiles_sudo() {
    refused_from(
        Scope::Repo,
        &[("the file", LoadedRevision::Uncommitted, false)],
    );
}

#[test]
#[serial_test::parallel(env)]
fn a_repo_user_file_neither_sets_nor_pins_a_profiles_sudo() {
    refused_from(
        Scope::RepoUser,
        &[("the file", LoadedRevision::Uncommitted, false)],
    );
}

#[test]
#[serial_test::parallel(env)]
fn a_workspace_database_layer_neither_sets_nor_pins_a_profiles_sudo() {
    refused_from(
        Scope::DbWorkspace,
        &[("the fragment", LoadedRevision::Uncommitted, false)],
    );
}

#[test]
#[serial_test::parallel(env)]
fn a_repository_database_layer_neither_sets_nor_pins_a_profiles_sudo() {
    refused_from(
        Scope::DbRepo,
        &[("the fragment", LoadedRevision::Uncommitted, false)],
    );
}

#[test]
#[serial_test::parallel(env)]
fn an_organization_database_layer_sets_and_pins_a_profiles_sudo() {
    counts_from(Scope::DbOrg);
}

#[test]
#[serial_test::parallel(env)]
fn a_team_database_layer_sets_and_pins_a_profiles_sudo() {
    counts_from(Scope::DbTeam);
}

#[test]
#[serial_test::parallel(env)]
fn the_system_file_sets_and_pins_a_profiles_sudo() {
    counts_from(Scope::System);
}

#[test]
#[serial_test::serial(env)]
fn the_managed_file_sets_and_pins_a_profiles_sudo() {
    std::env::remove_var(config_core::paths::MANAGED_CONFIG_ENV);
    counts_from(Scope::Managed);
}

#[test]
#[serial_test::parallel(env)]
fn the_user_file_sets_and_pins_a_profiles_sudo() {
    counts_from(Scope::User);
}

#[test]
#[serial_test::parallel(env)]
fn a_file_given_with_config_sets_and_pins_a_profiles_sudo() {
    counts_from(Scope::CliConfig);
}

/// A binding carries no sudo settings of its own: a contract that has them from a
/// binding is refused, whoever starts it. The same settings as an explicit override
/// are the caller's to state.
#[test]
#[serial_test::parallel(env)]
fn a_binding_gives_no_sudo_settings() {
    let armed = json!({ "allowed-commands": "made-up-command" });
    let beside = json!({ "agent": "claude", "model": "m" });
    let organizations = json!({ "sandbox": { "sudo": armed } });
    for (profile, field, stated) in [
        (&beside, "sudo", json!({ "sudo": armed })),
        (
            &beside,
            "sandbox.sudo",
            json!({ "sandbox": { "sudo": armed } }),
        ),
        // Beside settings that the organization allows.
        (
            &organizations,
            "sudo",
            json!({ "sudo": { "run-as": "made-up-account" } }),
        ),
    ] {
        let judged = |binding: Option<Value>, overrides: Option<Value>| {
            let binding = binding.map(|stated| {
                let table = json!({ "execution-overrides": stated });
                let parsed = parse_binding("nightly", &table).expect("a binding");
                ("nightly".to_string(), parsed)
            });
            let contract = resolve_contract(&LaunchSettings {
                profile: Some(from_layers(&[(Scope::DbOrg, profile.clone())])),
                binding,
                overrides: overrides.map(body),
                ..LaunchSettings::default()
            });
            assert!(
                effective(&contract.body()).is_armed(),
                "{field}: the premise"
            );
            (
                judge(field, &contract.origins(), None),
                refusals(&contract, None),
            )
        };
        let (judgement, refused) = judged(Some(stated.clone()), None);
        assert_eq!(judgement, Judgement::Unproven, "{field}");
        let fields: Vec<_> = refused.iter().map(|refusal| refusal.field.as_str()).collect();
        assert_eq!(fields, [field]);
        assert_eq!(refused[0].code, DiagnosticCode::UntrustedLayer, "{field}");
        assert!(
            !format!("{refused:?}").contains("made-up"),
            "a value is said"
        );

        let (judgement, refused) = judged(None, Some(stated));
        assert_eq!(judgement, Judgement::Stated, "{field}");
        assert!(refused.is_empty(), "{field}: {refused:?}");
    }
}
