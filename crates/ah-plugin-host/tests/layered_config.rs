// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The trusted `[plugin-host]` table loaded from the layered configuration
//! (`ah_plugin_host::config::effective_policy`): accepted from trusted
//! scopes, refused from a repository's scopes, unknown keys and values
//! outside the hard bounds refused, defaults when absent — each through the
//! real configuration engine (`config_core::load_all_with_policy`, real files
//! in real scope locations). Also the coverage gate between the knob table,
//! the checked-in JSON Schema and the two specifications that document it.
//!
//! The tests print nothing themselves (each writes a unique log). The engine
//! itself writes one two-line `warning: configuration_layer_invalid` to stderr
//! for each of the five deliberately invalid file layers below — the operator
//! diagnostic under test, kept to one layer per case.

mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_plugin_host::config::{ConfigError, effective_policy};
use ah_plugin_host::{Knob, PluginHostPolicy, PolicyError};
use config_core::paths::Paths;
use config_core::{FileLayerPolicy, InjectedLayer, Resolved, Scope};
use serde_json::{Value, json};
use support::*;

const BUDGET: Duration = Duration::from_secs(60);

/// A configuration tree in a temporary directory: every file scope at its
/// real relative location (`<repo>/.agents/config.toml` and
/// `config.user.toml` for the repository's two scopes).
struct Tree {
    dir: tempfile::TempDir,
}

/// One file layer.
#[derive(Clone, Copy, Debug)]
enum File {
    System,
    User,
    Repo,
    RepoUser,
    CliConfig,
}

impl Tree {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("ahph-config-")
            .tempdir()
            .expect("temporary directory");
        Self { dir }
    }

    fn path(&self, file: File) -> PathBuf {
        let root = self.dir.path();
        match file {
            File::System => root.join("system.toml"),
            File::User => root.join("user.toml"),
            File::Repo => root.join("repo").join(".agents").join("config.toml"),
            File::RepoUser => root.join("repo").join(".agents").join("config.user.toml"),
            File::CliConfig => root.join("cli.toml"),
        }
    }

    fn write(&self, file: File, text: &str) -> &Self {
        let path = self.path(file);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create layer directory");
        std::fs::write(&path, text).expect("write layer");
        self
    }

    fn paths(&self) -> Paths {
        let cli = self.path(File::CliConfig);
        Paths {
            system: self.path(File::System),
            user: self.path(File::User),
            repo: Some(self.path(File::Repo)),
            repo_user: Some(self.path(File::RepoUser)),
            cli_config: cli.exists().then_some(cli),
        }
    }

    /// Resolve through the engine exactly as `ah` does (lenient file policy).
    fn resolve(&self, flags: Option<&Value>, injected: &[InjectedLayer]) -> Resolved {
        config_core::load_all_with_policy(
            &self.paths(),
            flags,
            injected,
            FileLayerPolicy::IgnoreInvalid,
        )
        .expect("the configuration resolves")
    }
}

/// Log the outcome and return it.
fn effective(
    log: &TestLog,
    what: &str,
    resolved: &Resolved,
) -> Result<PluginHostPolicy, ConfigError> {
    let outcome = effective_policy(resolved);
    log.line(format!(
        "{what}: layer errors {:?}; outcome {outcome:?}",
        resolved.layer_errors
    ));
    outcome
}

const TABLE: &str = "[plugin-host]\nmax-crashes = 3\nqueue-capacity = 16\nmax-in-flight = 4\n";

fn assert_table_values(log: &TestLog, what: &str, policy: &PluginHostPolicy) {
    for knob in Knob::ALL {
        let expected = match knob {
            Knob::MaxCrashes => 3,
            Knob::QueueCapacity => 16,
            Knob::MaxInFlight => 4,
            other => other.default_value(),
        };
        check!(
            log,
            policy.get(*knob) == expected,
            "{what}: {} is {}, expected {expected}",
            knob.key(),
            policy.get(*knob)
        );
    }
}

#[test]
fn a_trusted_scope_s_table_is_the_effective_policy() {
    run(
        "a_trusted_scope_s_table_is_the_effective_policy",
        BUDGET,
        |log| async move {
            // Every trusted file scope.
            for file in [File::System, File::User, File::CliConfig] {
                let tree = Tree::new();
                tree.write(file, TABLE);
                let policy = effective(&log, &format!("{file:?}"), &tree.resolve(None, &[]))
                    .unwrap_or_else(|error| panic!("{file:?} refused: {error}"));
                assert_table_values(&log, &format!("{file:?}"), &policy);
            }
            // A database layer (injected, `configured` tier) and the flags
            // layer (`invoking-user` tier).
            let table = json!({"plugin-host": {"max-crashes": 3, "queue-capacity": 16, "max-in-flight": 4}});
            for scope in [
                Scope::DbOrg,
                Scope::DbTeam,
                Scope::DbWorkspace,
                Scope::DbRepo,
            ] {
                let tree = Tree::new();
                let resolved = tree.resolve(None, &[InjectedLayer::new(scope, table.clone())]);
                let policy = effective(&log, &format!("{scope:?}"), &resolved)
                    .unwrap_or_else(|error| panic!("{scope:?} refused: {error}"));
                assert_table_values(&log, &format!("{scope:?}"), &policy);
            }
            let tree = Tree::new();
            let policy = effective(&log, "flags", &tree.resolve(Some(&table), &[]))
                .unwrap_or_else(|error| panic!("flags refused: {error}"));
            assert_table_values(&log, "flags", &policy);

            // Ordinary precedence between trusted scopes: user over system.
            let tree = Tree::new();
            tree.write(
                File::System,
                "[plugin-host]\nmax-crashes = 3\nrestart-budget = 7\n",
            );
            tree.write(File::User, "[plugin-host]\nmax-crashes = 9\n");
            let policy = effective(&log, "system + user", &tree.resolve(None, &[]))
                .unwrap_or_else(|error| panic!("refused: {error}"));
            check!(log, policy.get(Knob::MaxCrashes) == 9, "user did not win");
            check!(
                log,
                policy.get(Knob::RestartBudget) == 7,
                "system's other key lost"
            );

            // A system pin binds the user scope.
            let tree = Tree::new();
            tree.write(
                File::System,
                "enforced = [\"plugin-host.max-crashes\"]\n[plugin-host]\nmax-crashes = 2\n",
            );
            tree.write(File::User, "[plugin-host]\nmax-crashes = 9\n");
            let policy = effective(&log, "pinned", &tree.resolve(None, &[]))
                .unwrap_or_else(|error| panic!("refused: {error}"));
            check!(
                log,
                policy.get(Knob::MaxCrashes) == 2,
                "the pin did not bind"
            );
        },
    );
}

#[test]
fn an_untrusted_scope_setting_the_table_is_refused() {
    run(
        "an_untrusted_scope_setting_the_table_is_refused",
        BUDGET,
        |log| async move {
            for (file, tag) in [(File::Repo, "repo"), (File::RepoUser, "repo-user")] {
                // Alone, and next to a trusted value it only tightens.
                for with_user in [false, true] {
                    let tree = Tree::new();
                    if with_user {
                        tree.write(File::User, "[plugin-host]\nmax-crashes = 5\n");
                    }
                    tree.write(file, "[plugin-host]\nmax-crashes = 3\n");
                    let outcome = effective(
                        &log,
                        &format!("{file:?} (user {with_user})"),
                        &tree.resolve(None, &[]),
                    );
                    check!(
                        log,
                        outcome
                            == Err(ConfigError::UntrustedScope {
                                scope: tag,
                                key: "plugin-host.max-crashes".to_owned(),
                            }),
                        "{file:?} was not refused as untrusted: {outcome:?}"
                    );
                    let error = outcome.expect_err("refused");
                    check!(
                        log,
                        error.id() == "plugin_host_untrusted_scope"
                            && error.to_string().starts_with("plugin_host_untrusted_scope: the "),
                        "unexpected id or message: {error}"
                    );
                }
                // An untrusted layer the engine dropped for its [plugin-host]
                // content is refused as untrusted too (once per scope; the
                // engine warns about the invalid layer on stderr).
                let tree = Tree::new();
                tree.write(file, "[plugin-host]\nno-such-knob = 3\n");
                let outcome =
                    effective(&log, &format!("{file:?} invalid"), &tree.resolve(None, &[]));
                check!(
                    log,
                    matches!(&outcome, Err(ConfigError::UntrustedScope { scope, .. }) if *scope == tag),
                    "{file:?}'s invalid table was not refused as untrusted: {outcome:?}"
                );
            }
            // A repository value a trusted pin masked never reaches the
            // resolved document, so it is not refused.
            let tree = Tree::new();
            tree.write(
                File::System,
                "enforced = [\"plugin-host.max-crashes\"]\n[plugin-host]\nmax-crashes = 2\n",
            );
            tree.write(File::Repo, "[plugin-host]\nmax-crashes = 50\n");
            let outcome = effective(&log, "repo masked by a pin", &tree.resolve(None, &[]));
            check!(
                log,
                matches!(&outcome, Ok(policy) if policy.get(Knob::MaxCrashes) == 2),
                "a pinned-away repository value changed the outcome: {outcome:?}"
            );
            // Other repository settings stay unaffected.
            let tree = Tree::new();
            tree.write(File::Repo, "log-level = \"debug\"\n");
            let outcome = effective(&log, "repo without the table", &tree.resolve(None, &[]));
            check!(
                log,
                outcome == Ok(PluginHostPolicy::default()),
                "a repository layer without the table changed the policy: {outcome:?}"
            );
        },
    );
}

/// An untrusted scope cannot veto trusted `[plugin-host]` values by *pinning*
/// the table or a key in it without setting it (X10 slice 2a review, repros A,
/// B and C): the pin used to mask the trusted values out before
/// `effective_policy` saw any history, so the policy silently fell back to the
/// defaults — the limit a repository a developer merely cloned loosened.
/// `config-core` now applies an untrusted layer's pin only to keys that layer
/// sets, and a repository setting a `[plugin-host]` key is refused.
#[test]
fn an_untrusted_pin_cannot_veto_trusted_values() {
    run(
        "an_untrusted_pin_cannot_veto_trusted_values",
        BUDGET,
        |log| async move {
            // A: flags tighten memory; the repository pins the whole table.
            let tree = Tree::new();
            tree.write(File::Repo, "enforced = [\"plugin-host\"]\n");
            let flags = json!({"plugin-host": {"memory-max-bytes": 67_108_864u64}});
            let outcome = effective(&log, "A", &tree.resolve(Some(&flags), &[]));
            check!(
                log,
                matches!(&outcome, Ok(policy) if policy.get(Knob::MemoryMaxBytes) == 67_108_864),
                "A: a repository table pin replaced the flags' memory-max-bytes: {outcome:?}"
            );

            // B: the database repository layer sets max-crashes; the
            // repository pins that one key.
            let tree = Tree::new();
            tree.write(File::Repo, "enforced = [\"plugin-host.max-crashes\"]\n");
            let db = InjectedLayer::new(Scope::DbRepo, json!({"plugin-host": {"max-crashes": 2}}));
            let outcome = effective(&log, "B", &tree.resolve(None, &[db]));
            check!(
                log,
                matches!(&outcome, Ok(policy) if policy.get(Knob::MaxCrashes) == 2),
                "B: a repository key pin replaced db-repo's max-crashes: {outcome:?}"
            );

            // C: `--config` sets queue-capacity; repo-user pins the table.
            let tree = Tree::new();
            tree.write(File::CliConfig, "[plugin-host]\nqueue-capacity = 8\n");
            tree.write(File::RepoUser, "enforced = [\"plugin-host\"]\n");
            let outcome = effective(&log, "C", &tree.resolve(None, &[]));
            check!(
                log,
                matches!(&outcome, Ok(policy) if policy.get(Knob::QueueCapacity) == 8),
                "C: a repo-user table pin replaced --config's queue-capacity: {outcome:?}"
            );

            // A repository pinning a key it does set is still refused: setting
            // any `[plugin-host]` key from an untrusted scope is the refusal.
            let tree = Tree::new();
            tree.write(
                File::Repo,
                "enforced = [\"plugin-host\"]\n[plugin-host]\nmemory-max-bytes = 1073741824\n",
            );
            let outcome = effective(&log, "set and pinned", &tree.resolve(Some(&flags), &[]));
            check!(
                log,
                outcome
                    == Err(ConfigError::UntrustedScope {
                        scope: "repo",
                        key: "plugin-host.memory-max-bytes".to_owned(),
                    }),
                "a repository that set and pinned a key was not refused: {outcome:?}"
            );

            // The restriction is the untrusted tier's alone: a trusted scope's
            // pin on the table at its defaults still binds the flags.
            let tree = Tree::new();
            tree.write(File::User, "enforced = [\"plugin-host\"]\n");
            let outcome = effective(&log, "user pin", &tree.resolve(Some(&flags), &[]));
            check!(
                log,
                outcome == Ok(PluginHostPolicy::default()),
                "a trusted pin at the defaults did not bind: {outcome:?}"
            );
        },
    );
}

#[test]
fn unknown_keys_are_refused() {
    run("unknown_keys_are_refused", BUDGET, |log| async move {
        // In a file: the schema rejects the layer, and the policy is refused
        // rather than silently computed from the remaining layers (the engine
        // warns about the invalid user layer on stderr).
        for file in [File::User, File::CliConfig] {
            let tree = Tree::new();
            tree.write(file, "[plugin-host]\nmax-crashes = 3\nmax-crash = 3\n");
            let resolved = match file {
                // `--config` is refused by the engine itself (an explicitly
                // named layer is never dropped silently).
                File::CliConfig => {
                    let refused = config_core::load_all_with_policy(
                        &tree.paths(),
                        None,
                        &[],
                        FileLayerPolicy::IgnoreInvalid,
                    );
                    log.line(format!("--config: {:?}", refused.as_ref().err()));
                    check!(
                        log,
                        refused.is_err(),
                        "the engine loaded an invalid --config layer"
                    );
                    continue;
                }
                _ => tree.resolve(None, &[]),
            };
            let outcome = effective(&log, &format!("{file:?}"), &resolved);
            check!(
                log,
                matches!(
                    &outcome,
                    Err(ConfigError::LayerRejected { scope: "user", key, problem, .. })
                        if key == "plugin-host" && problem.contains("max-crash")
                ),
                "{file:?}: an unknown key was not refused: {outcome:?}"
            );
        }
        // In a layer the engine does not validate (database, flags).
        let unknown = json!({"plugin-host": {"max-crash": 3}});
        let tree = Tree::new();
        for (what, resolved) in [
            (
                "db-org",
                tree.resolve(None, &[InjectedLayer::new(Scope::DbOrg, unknown.clone())]),
            ),
            ("flags", tree.resolve(Some(&unknown), &[])),
        ] {
            let outcome = effective(&log, what, &resolved);
            check!(
                log,
                outcome
                    == Err(ConfigError::UnknownKey {
                        key: "max-crash".to_owned()
                    }),
                "{what}: an unknown key was not refused: {outcome:?}"
            );
        }
    });
}

#[test]
fn defaults_apply_when_the_table_is_absent() {
    run(
        "defaults_apply_when_the_table_is_absent",
        BUDGET,
        |log| async move {
            let cases: [(&str, Option<&str>); 3] = [
                ("no configuration at all", None),
                (
                    "a user file without the table",
                    Some("log-level = \"info\"\n"),
                ),
                ("an empty table", Some("[plugin-host]\n")),
            ];
            for (what, user) in cases {
                let tree = Tree::new();
                if let Some(text) = user {
                    tree.write(File::User, text);
                }
                let policy = effective(&log, what, &tree.resolve(None, &[]))
                    .unwrap_or_else(|error| panic!("{what}: refused: {error}"));
                check!(
                    log,
                    policy == PluginHostPolicy::default(),
                    "{what}: not the defaults"
                );
                for knob in Knob::ALL {
                    check!(
                        log,
                        policy.get(*knob) == knob.default_value(),
                        "{what}: {} is not its default",
                        knob.key()
                    );
                }
            }
        },
    );
}

#[test]
fn values_outside_the_hard_bounds_are_refused() {
    run(
        "values_outside_the_hard_bounds_are_refused",
        BUDGET,
        |log| async move {
            for knob in Knob::ALL {
                // Exactly at the ceiling (and at the floor) is accepted, as long
                // as the combination stays satisfiable.
                for edge in [knob.floor(), knob.ceiling()] {
                    let tree = Tree::new();
                    tree.write(
                        File::User,
                        &format!("[plugin-host]\n{} = {edge}\n", knob.key()),
                    );
                    let outcome = effective(
                        &log,
                        &format!("{} = {edge}", knob.key()),
                        &tree.resolve(None, &[]),
                    );
                    let satisfiable = satisfiable_alone(*knob, edge);
                    if satisfiable {
                        check!(
                            log,
                            matches!(&outcome, Ok(policy) if policy.get(*knob) == edge),
                            "{} = {edge} (a hard bound) was not accepted: {outcome:?}",
                            knob.key()
                        );
                    } else {
                        check!(
                            log,
                            matches!(
                                &outcome,
                                Err(ConfigError::Policy(PolicyError::Impossible(_)))
                            ),
                            "{} = {edge} with the other defaults is unsatisfiable: {outcome:?}",
                            knob.key()
                        );
                    }
                }
                // One above the ceiling, and one below a non-zero floor: the
                // schema a file layer is validated against refuses both (checked
                // through the engine's validator directly, which prints nothing;
                // the end-to-end refusal of such a file layer is checked once
                // below), and a layer the schema does not check is refused when
                // the policy is built.
                let dotted = format!("plugin-host.{}", knob.key());
                let mut outside = vec![knob.ceiling() + 1];
                outside.extend(knob.floor().checked_sub(1));
                for value in outside {
                    let faults = config_core::loader::schema_faults(
                        &json!({"plugin-host": {knob.key(): value}}),
                    );
                    log.line(format!("schema faults for {dotted} = {value}: {faults:?}"));
                    check!(
                        log,
                        matches!(
                            faults.as_slice(),
                            [config_core::LayerFault::Key { key, .. }] if *key == dotted
                        ),
                        "the schema did not refuse {dotted} = {value}: {faults:?}"
                    );
                    let tree = Tree::new();
                    let layer = json!({"plugin-host": {knob.key(): value}});
                    let outcome = effective(
                        &log,
                        &format!("db-org {dotted} = {value}"),
                        &tree.resolve(None, &[InjectedLayer::new(Scope::DbOrg, layer)]),
                    );
                    check!(
                        log,
                        matches!(
                            &outcome,
                            Err(ConfigError::Policy(PolicyError::OutOfBounds { key, value: v, .. }))
                                if *key == knob.key() && *v == value
                        ),
                        "db-org {dotted} = {value} was not refused: {outcome:?}"
                    );
                }
            }
            // End to end through a file layer (the engine warns about each
            // deliberately invalid layer on stderr): above a ceiling, and below a
            // floor.
            for (text, dotted) in [
                (
                    "[plugin-host]
max-crashes = 1001
",
                    "plugin-host.max-crashes",
                ),
                (
                    "[plugin-host]
max-line-bytes = 1023
",
                    "plugin-host.max-line-bytes",
                ),
            ] {
                let tree = Tree::new();
                tree.write(File::User, text);
                let outcome = effective(&log, text, &tree.resolve(None, &[]));
                check!(
                    log,
                    matches!(
                        &outcome,
                        Err(ConfigError::LayerRejected { scope: "user", key, .. }) if key == dotted
                    ),
                    "an out-of-bounds file value was not refused: {outcome:?}"
                );
            }
            // An unsatisfiable combination of in-bounds values.
            let tree = Tree::new();
            tree.write(
                File::User,
                "[plugin-host]\nqueue-capacity = 4\nmax-in-flight = 8\n",
            );
            let outcome = effective(
                &log,
                "max-in-flight > queue-capacity",
                &tree.resolve(None, &[]),
            );
            check!(
                log,
                matches!(
                    &outcome,
                    Err(ConfigError::Policy(PolicyError::Impossible(_)))
                ),
                "an impossible combination was accepted: {outcome:?}"
            );
            // Shapes only a layer the schema does not check can produce.
            let tree = Tree::new();
            for (what, layer, expected) in [
                (
                    "a string",
                    json!({"plugin-host": {"max-crashes": "3"}}),
                    ConfigError::NotAnInteger { key: "max-crashes" },
                ),
                (
                    "a negative number",
                    json!({"plugin-host": {"max-crashes": -1}}),
                    ConfigError::NotAnInteger { key: "max-crashes" },
                ),
                (
                    "a fraction",
                    json!({"plugin-host": {"max-crashes": 2.5}}),
                    ConfigError::NotAnInteger { key: "max-crashes" },
                ),
                (
                    "not a table",
                    json!({"plugin-host": 5}),
                    ConfigError::NotATable,
                ),
            ] {
                let outcome = effective(&log, what, &tree.resolve(Some(&layer), &[]));
                check!(
                    log,
                    outcome == Err(expected.clone()),
                    "{what}: {outcome:?}, expected {expected:?}"
                );
            }
        },
    );
}

/// Whether `knob = value` with every other knob at its documented default
/// satisfies the two cross-knob rules (`specs/Plugin-Framework.md`:
/// `restart-max-delay-ms >= restart-initial-delay-ms`, `max-in-flight <=
/// queue-capacity`), stated independently of the code under test.
fn satisfiable_alone(knob: Knob, value: u64) -> bool {
    match knob {
        Knob::RestartMaxDelayMs => value >= Knob::RestartInitialDelayMs.default_value(),
        Knob::RestartInitialDelayMs => value <= Knob::RestartMaxDelayMs.default_value(),
        Knob::QueueCapacity => value >= Knob::MaxInFlight.default_value(),
        Knob::MaxInFlight => value <= Knob::QueueCapacity.default_value(),
        _ => true,
    }
}

/// The rows of the first Markdown table after `heading` in `document`:
/// `(key, cells)` per row, the key being the first cell's code span with the
/// `plugin-host.` prefix and any trailing prose removed.
fn table_rows(document: &str, heading: &str) -> Vec<(String, Vec<String>)> {
    let start = document.find(heading).unwrap_or_else(|| panic!("no {heading:?}"));
    let mut rows = Vec::new();
    let mut in_table = false;
    for line in document[start..].lines().skip(1) {
        if line.starts_with("#") {
            break;
        }
        if !line.starts_with('|') {
            if in_table {
                break;
            }
            continue;
        }
        in_table = true;
        let cells: Vec<String> =
            line.trim_matches('|').split('|').map(|cell| cell.trim().to_owned()).collect();
        let first = cells.first().cloned().unwrap_or_default();
        if !first.starts_with('`') {
            continue; // header or separator
        }
        let key = first
            .trim_start_matches('`')
            .split('`')
            .next()
            .unwrap_or_default()
            .trim_start_matches("plugin-host.")
            .to_owned();
        rows.push((key, cells));
    }
    rows
}

/// `"60 000"`, `"16 MiB"`, `"1 GiB"`, `"65536"` → the number.
fn documented_number(cell: &str) -> Option<u64> {
    let (digits, unit) = match cell.rsplit_once(' ') {
        Some((digits, "KiB")) => (digits, 1024),
        Some((digits, "MiB")) => (digits, 1024 * 1024),
        Some((digits, "GiB")) => (digits, 1024 * 1024 * 1024),
        _ => (cell, 1),
    };
    let digits: String = digits.chars().filter(|c| !c.is_whitespace()).collect();
    digits.parse::<u64>().ok().map(|n| n * unit)
}

fn repo_file(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The mutual coverage gate for the table: the knob table, the checked-in
/// JSON Schema (`specs/config.schema.expected.json`, generated by
/// `config-core`'s build script from its `SchemaRoot` mirror), the schema the
/// runtime validator uses (the real `SchemaRoot`) and both specifications'
/// tables agree key for key, default for default and bound for bound, in
/// both directions.
#[test]
fn the_schema_and_the_specs_cover_exactly_the_knobs() {
    run(
        "the_schema_and_the_specs_cover_exactly_the_knobs",
        BUDGET,
        |log| async move {
            // The checked-in snapshot equals the runtime SchemaRoot's table
            // (generated with the build script's settings).
            let settings = schemars::r#gen::SchemaSettings::draft2019_09()
                .with(|s| s.inline_subschemas = true);
            let runtime = serde_json::to_value(
                settings.into_generator().into_root_schema_for::<config_core::SchemaRoot>(),
            )
            .expect("the schema serializes");
            let snapshot: Value =
                serde_json::from_str(&repo_file("specs/config.schema.expected.json"))
                    .expect("snapshot parses");
            let canonical =
                |value: &Value| config_core::schema_gate::canonicalize_json(value.clone());
            let differences = config_core::schema_gate::describe_differences(
                &canonical(&snapshot["properties"]["plugin-host"]),
                &canonical(&runtime["properties"]["plugin-host"]),
            );
            log.line(format!("snapshot vs runtime: {differences:?}"));
            check!(
                log,
                differences.is_empty() && runtime["properties"]["plugin-host"].is_object(),
                "the checked-in plugin-host schema is not the runtime one: {differences:?}"
            );
            // The snapshot states exactly the knobs, with their defaults and
            // bounds, and no other key.
            let table = &snapshot["properties"]["plugin-host"];
            check!(
                log,
                table["additionalProperties"] == json!(false),
                "the schema admits unknown keys"
            );
            let properties = table["properties"].as_object().expect("properties");
            check!(
                log,
                properties.len() == Knob::ALL.len(),
                "the schema has {} keys, the table {}",
                properties.len(),
                Knob::ALL.len()
            );
            for knob in Knob::ALL {
                let property = &properties[knob.key()];
                log.line(format!("{}: {property}", knob.key()));
                check!(
                    log,
                    property["type"] == json!("integer")
                        && property["default"] == json!(knob.default_value())
                        && property["minimum"].as_f64() == Some(knob.floor() as f64)
                        && property["maximum"].as_f64() == Some(knob.ceiling() as f64)
                        && property["description"] == json!(knob.description())
                        && !knob.description().is_empty(),
                    "{} is not stated as the knob table says",
                    knob.key()
                );
            }

            // specs/Configuration.md §"`[plugin-host]` Section": key, default,
            // floor, ceiling, stricter, requestable.
            let configuration = table_rows(
                &repo_file("specs/Configuration.md"),
                "### `[plugin-host]` Section",
            );
            // specs/Plugin-Framework.md §"Trusted `[plugin-host]` policy".
            let framework = table_rows(
                &repo_file("specs/Plugin-Framework.md"),
                "### Trusted `[plugin-host]` policy",
            );
            for (document, rows) in [
                ("Configuration.md", &configuration),
                ("Plugin-Framework.md", &framework),
            ] {
                log.line(format!("{document}: {rows:?}"));
                let keys: Vec<&str> = rows.iter().map(|(key, _)| key.as_str()).collect();
                let expected: Vec<&str> = Knob::ALL.iter().map(|knob| knob.key()).collect();
                check!(
                    log,
                    keys == expected,
                    "{document} documents {keys:?}, the knob table is {expected:?}"
                );
                for (knob, (_, cells)) in Knob::ALL.iter().zip(rows.iter()) {
                    let stricter = match knob.tighter() {
                        ah_plugin_host::Tighter::Lower => "lower",
                        ah_plugin_host::Tighter::Higher => "higher",
                    };
                    let requestable = if knob.requestable() { "yes" } else { "no" };
                    let numbers: Vec<Option<u64>> =
                        cells.iter().skip(1).take(3).map(|cell| documented_number(cell)).collect();
                    check!(
                        log,
                        numbers
                            == [
                                Some(knob.default_value()),
                                Some(knob.floor()),
                                Some(knob.ceiling())
                            ],
                        "{document}: {} default/floor/ceiling {numbers:?}",
                        knob.key()
                    );
                    // A non-requestable knob has no manifest direction ("—").
                    let documented_stricter = cells.get(4).map(String::as_str);
                    check!(
                        log,
                        documented_stricter == Some(stricter)
                            || (!knob.requestable() && documented_stricter == Some("—")),
                        "{document}: {} stricter {documented_stricter:?}",
                        knob.key()
                    );
                    check!(
                        log,
                        cells.get(5).map(String::as_str) == Some(requestable),
                        "{document}: {} requestable {:?}",
                        knob.key(),
                        cells.get(5)
                    );
                }
            }
        },
    );
}
