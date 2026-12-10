// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A repository cannot switch off the investigation a trusted scope asked for
//! by turning silence detection off: the silence-detection keys of
//! `[anti_halting]` are security-critical, read from trusted scopes only
//! (`specs/Halt-Discovery.md` § "Investigation of silent sessions" → "Launch";
//! `specs/Configuration.md` § "Security-critical keys and the monotonic policy
//! floor" and § "`[anti_halting.proxy_silence]` Section").
//!
//! The launcher watches a session for silence only while `[anti_halting]
//! enabled` and `[anti_halting.proxy_silence] enabled` are both true; it
//! counts a silence after `threshold` without an LLM request; and with
//! `unattended_only` it ignores a `turn_ended` silence in a session a person
//! is watching (`ah-cli` `proxy_silence_args_from`). A trusted scope's
//! `on_silence = "investigate"` investigates nothing when any of them says
//! otherwise: `enabled = false`, `threshold = "9999h"` and
//! `unattended_only = true` suppress the investigation as surely as
//! `[anti_halting.proxy_silence.investigator] cooldown = "9999h"` does, and
//! the launcher already reads that table from trusted layers only. So each of
//! the four is a `SecurityCriticalKey`, under both spellings of the
//! `[anti_halting]` table, with the trusted-scopes-only lattice. The value of
//! an untrusted layer (a repository's `.agents/config.toml` and
//! `.agents/config.user.toml`, and the workspace file at any revision but the
//! enrolled one) is ignored and reported as `UntrustedValueIgnored`, whatever
//! it is, and the highest-precedence trusted value stands. An untrusted
//! layer's pin on one is refused at load, so it cannot mask the invoking
//! user's own value either.
//!
//! # What is production code and what is the consumer's read
//!
//! No mocks. The system, user, repository, repo-user and `--config` files are
//! real files in a temporary directory, read by the production loader
//! (`config_core::load_all_with_workspace_file`); the workspace file is handed
//! to it as the workspace-source resolver hands it (its bytes, the revision
//! they are and the enrollment), and the database layers are injected at
//! their scopes, as the daemon's fragments store injects them. Each key is
//! classified by the production `classify_key` and decided by the production
//! floor (`apply_policy_floor`), over the `(scope, value)` history the loader
//! recorded, at the tier each layer was loaded with
//! (`Provenance::policy_scope_ref`). The one thing written here is the
//! consumer's read ([`read`]): an ordinary key is read from the merged
//! document, a security-critical one from the floor's effective value, as
//! `ah-cli`'s `ClampedConsumerKeys` reads its report.
//!
//! The keys are named by their dotted paths, not by `SecurityCriticalKey`
//! variants, so the file compiles where they are not declared and fails
//! there by assertion.
//!
//! Every test is named `silence_detection_key_scope_*`, so `cargo test -p
//! ah-config-types key_scope` selects them with the key-scope declaration's
//! own unit tests.

use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_config_types::policy_floor::{
    Constraint, KeyClass, KeyRequest, SecurityValue, SessionPolicy, apply_policy_floor,
    classify_key,
};
use config_core::provenance::{PinRefusal, RefusedPin};
use config_core::workspace_file::{
    EnrolledSource, LoadedRevision, SourceLocator, SourceRevision, WORKSPACE_FILE_PATH,
    WorkspaceFileLayer,
};
use config_core::{FileLayerPolicy, InjectedLayer, Resolved, Scope};
use serde_json::{Value as J, json};

/// The two spellings `[anti_halting]` is read under (`ah-cli`
/// `live_anti_halting::ANTI_HALTING_KEY` and `ANTI_HALTING_KEBAB_KEY`). The
/// floor matches the literal dotted path a layer wrote, so each test runs
/// under both.
const TABLES: [&str; 2] = ["anti_halting", "anti-halting"];

/// The settings that decide whether, and how soon, a session's silence is
/// detected, by their path inside the `[anti_halting]` table.
const SETTINGS: [&str; 4] = [
    "enabled",
    "proxy_silence.enabled",
    "proxy_silence.threshold",
    "proxy_silence.unattended_only",
];

/// A configuration that asks for an investigation: watch every session for
/// silence after two minutes, attended ones too, and investigate.
fn investigating_toml(table: &str) -> String {
    format!(
        "[{table}]\nenabled = true\n\n[{table}.proxy_silence]\nenabled = true\n\
         threshold = \"2m\"\nunattended_only = false\non_silence = \"investigate\"\n"
    )
}

/// The values [`investigating_toml`] gives [`SETTINGS`], in order.
fn investigating_values() -> [J; 4] {
    [json!(true), json!(true), json!("2m"), json!(false)]
}

/// Each setting at a value that suppresses the investigation: both switches
/// off, a threshold no session reaches, and attended sessions exempt.
fn suppressing_toml(table: &str) -> String {
    format!(
        "[{table}]\nenabled = false\n\n[{table}.proxy_silence]\nenabled = false\n\
         threshold = \"9999h\"\nunattended_only = true\n"
    )
}

/// The values [`suppressing_toml`] gives [`SETTINGS`], in order.
fn suppressing_values() -> [J; 4] {
    [json!(false), json!(false), json!("9999h"), json!(true)]
}

/// [`suppressing_toml`] as a layer document, for the layers that are not
/// files.
fn suppressing_json(table: &str) -> J {
    under_table(
        table,
        json!({
            "enabled": false,
            "proxy_silence": { "enabled": false, "threshold": "9999h", "unattended_only": true }
        }),
    )
}

/// `{ <table>: inner }`.
fn under_table(table: &str, inner: J) -> J {
    let mut document = serde_json::Map::new();
    document.insert(table.to_string(), inner);
    J::Object(document)
}

const ENROLLED: &str = "0123456789abcdef0123456789abcdef01234567";

// ---------------------------------------------------------------------------
// Loading.
// ---------------------------------------------------------------------------

/// The layers of one load; an absent field is an absent layer.
#[derive(Default)]
struct Layers<'a> {
    system: Option<&'a str>,
    user: Option<&'a str>,
    repo: Option<&'a str>,
    repo_user: Option<&'a str>,
    cli_config: Option<&'a str>,
    /// The command line's values (`Scope::Flags`).
    flags: Option<J>,
    /// The workspace file's text, and whether it is loaded at the enrolled
    /// revision (or as uncommitted bytes).
    workspace: Option<(&'a str, bool)>,
    /// Layers injected at their scopes.
    injected: Vec<(Scope, J)>,
}

/// Load `layers` with the production loader, refusing an invalid file as the
/// CLI does. The temporary directory is removed when the load returns: the
/// loader has read every file by then.
fn load(layers: &Layers<'_>) -> Result<Resolved, String> {
    let dir = tempfile::tempdir().map_err(|error| format!("tempdir: {error}"))?;
    let write = |name: &str, text: &str| -> Result<PathBuf, String> {
        let path = dir.path().join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| format!("mkdir {name}: {error}"))?;
        }
        std::fs::write(&path, text).map_err(|error| format!("write {name}: {error}"))?;
        Ok(path)
    };
    let optional = |name: &str, text: Option<&str>| text.map(|text| write(name, text)).transpose();
    let paths = config_core::paths::Paths {
        system: write("system.toml", layers.system.unwrap_or(""))?,
        user: write("user.toml", layers.user.unwrap_or(""))?,
        repo: optional("repo/.agents/config.toml", layers.repo)?,
        repo_user: optional("repo/.agents/config.user.toml", layers.repo_user)?,
        cli_config: optional("cli-config.toml", layers.cli_config)?,
    };
    let workspace = layers
        .workspace
        .map(|(text, enrolled)| workspace_file(dir.path(), text, enrolled));
    let injected: Vec<InjectedLayer> = layers
        .injected
        .iter()
        .map(|(scope, json)| InjectedLayer::new(*scope, json.clone()))
        .collect();
    config_core::load_all_with_workspace_file(
        &paths,
        layers.flags.as_ref(),
        &injected,
        workspace.as_ref(),
        FileLayerPolicy::RejectInvalid,
    )
    .map_err(|error| format!("the configuration did not load: {error:#}"))
}

/// A workspace file of `text` in a workspace enrolled at [`ENROLLED`]: loaded
/// at that commit when `enrolled`, as uncommitted bytes otherwise.
fn workspace_file(dir: &Path, text: &str, enrolled: bool) -> WorkspaceFileLayer {
    let locator = SourceLocator {
        repository: ".".to_string(),
        path: WORKSPACE_FILE_PATH.to_string(),
    };
    let revision = SourceRevision::parse(ENROLLED).expect("a full commit id");
    WorkspaceFileLayer {
        locator: locator.clone(),
        origin: dir.join(WORKSPACE_FILE_PATH).display().to_string(),
        contents: text.to_string(),
        loaded_revision: if enrolled {
            LoadedRevision::Commit(revision.clone())
        } else {
            LoadedRevision::Uncommitted
        },
        enrolled: Some(EnrolledSource { locator, revision }),
    }
}

// ---------------------------------------------------------------------------
// The consumer's read.
// ---------------------------------------------------------------------------

/// One setting as the launcher reads it once the policy floor has run.
#[derive(Clone, Debug, PartialEq)]
struct Read {
    /// The value read: the floor's effective value for a security-critical
    /// key, the merged document's for an ordinary one. `None` when absent, so
    /// the setting's default applies.
    value: Option<J>,
    /// What the floor did, when it did anything; always `None` for an
    /// ordinary key, which the floor never sees.
    constraint: Option<Constraint>,
}

/// The setting at `dotted`, read as a consumer of the policy floor reads it.
fn read(resolved: &Resolved, dotted: &str) -> Read {
    let key = match classify_key(dotted) {
        KeyClass::SecurityCritical(key) => key,
        KeyClass::OrdinaryPreference => {
            return Read {
                value: value_at(&resolved.json, dotted).cloned(),
                constraint: None,
            };
        }
    };
    // The key's history, lowest precedence first, at the tier each layer was
    // loaded with (a workspace file is trusted only at its enrolled revision).
    // A `null` is a layer declaring an absence, not a request.
    let history: Vec<_> = resolved
        .provenance
        .changes
        .get(dotted)
        .into_iter()
        .flatten()
        .filter_map(|(scope, value)| {
            security_value(value).map(|value| (resolved.provenance.policy_scope_ref(*scope), value))
        })
        .collect();
    let report = apply_policy_floor(&[KeyRequest { key, history }], SessionPolicy::UNRESTRICTED);
    let Some(row) = report.row(key) else {
        return Read {
            value: None,
            constraint: None,
        };
    };
    Read {
        value: row.effective.as_ref().map(json_value),
        constraint: (row.constraint != Constraint::Honoured).then(|| row.constraint.clone()),
    }
}

/// The value at the dotted path `dotted` of `document`.
fn value_at<'a>(document: &'a J, dotted: &str) -> Option<&'a J> {
    dotted.split('.').try_fold(document, |value, segment| value.get(segment))
}

/// A layer's JSON value in the floor's value domain.
fn security_value(value: &J) -> Option<SecurityValue> {
    match value {
        J::Null => None,
        J::Bool(flag) => Some(SecurityValue::Bool(*flag)),
        J::String(text) => Some(SecurityValue::text(text)),
        J::Array(items) => Some(SecurityValue::List(
            items
                .iter()
                .map(|item| item.as_str().map_or_else(|| item.to_string(), str::to_string))
                .collect(),
        )),
        other => Some(SecurityValue::text(other.to_string())),
    }
}

/// The floor's value as the JSON a consumer reads.
fn json_value(value: &SecurityValue) -> J {
    match value {
        SecurityValue::Bool(flag) => J::Bool(*flag),
        SecurityValue::Text(text) => J::String(text.clone()),
        SecurityValue::Count(count) => J::from(*count),
        SecurityValue::List(items) => J::from(items.clone()),
    }
}

/// The floor's diagnostic for an untrusted layer's value it did not read.
fn ignored(by: Scope, trusted: Option<Scope>) -> Option<Constraint> {
    Some(Constraint::UntrustedValueIgnored {
        by_scope: by.policy_tag().to_string(),
        trusted_scope: trusted.map(|scope| scope.policy_tag().to_string()),
    })
}

/// The merged `[anti_halting]` tables, the floor's inputs for them and the
/// refused pins, for the log.
fn describe(resolved: &Resolved) -> String {
    let tables: Vec<String> = TABLES
        .iter()
        .filter_map(|table| resolved.json.get(*table).map(|value| format!("[{table}] = {value}")))
        .collect();
    let histories: Vec<String> = resolved
        .provenance
        .changes
        .iter()
        .filter(|(key, _)| TABLES.iter().any(|table| key.starts_with(&format!("{table}."))))
        .map(|(key, changes)| {
            let changes: Vec<String> = changes
                .iter()
                .map(|(scope, value)| {
                    format!(
                        "{} {value}",
                        resolved.provenance.policy_scope_ref(*scope).tag
                    )
                })
                .collect();
            format!("{key}: {changes:?}")
        })
        .collect();
    format!(
        "merged: {tables:?}; histories: {histories:?}; refused pins: {:?}; pins: {:?}",
        resolved.provenance.refused_pins, resolved.provenance.enforced
    )
}

/// Check every [`SETTINGS`] entry under `table` reads `expected`, with the
/// floor's `constraint`.
fn check_settings(
    log: &mut TestLog,
    what: &str,
    resolved: &Resolved,
    table: &str,
    expected: &[Option<J>; 4],
    constraint: &Option<Constraint>,
) -> Result<(), String> {
    for (setting, value) in SETTINGS.iter().zip(expected) {
        let dotted = format!("{table}.{setting}");
        check_eq(
            log,
            read(resolved, &dotted),
            Read {
                value: value.clone(),
                constraint: constraint.clone(),
            },
            &format!("{what}: {dotted}"),
        )?;
    }
    Ok(())
}

/// [`investigating_values`] as the expected reads.
fn investigating() -> [Option<J>; 4] {
    investigating_values().map(Some)
}

/// [`suppressing_values`] as the expected reads.
fn suppressing() -> [Option<J>; 4] {
    suppressing_values().map(Some)
}

// ---------------------------------------------------------------------------
// The tests.
// ---------------------------------------------------------------------------

/// The defect: a repository's `.agents/config.toml` (and its
/// `.agents/config.user.toml`), which ranks above the user's own file, turning
/// off the detection the user's investigation depends on. Each setting is
/// ignored, the user's value stands, and the floor names the layer it ignored
/// and the one that stands. The investigation the user asked for is untouched.
#[test]
fn silence_detection_key_scope_a_repository_layer_cannot_switch_detection_off() {
    logged(
        "silence_detection_key_scope_a_repository_layer_cannot_switch_detection_off",
        |log| {
            for table in TABLES {
                let user = investigating_toml(table);
                let hostile = suppressing_toml(table);
                for scope in [Scope::Repo, Scope::RepoUser] {
                    let mut layers = Layers {
                        user: Some(&user),
                        ..Layers::default()
                    };
                    match scope {
                        Scope::Repo => layers.repo = Some(&hostile),
                        _ => layers.repo_user = Some(&hostile),
                    }
                    let resolved = load(&layers)?;
                    let what = format!("[{table}] user + {}", scope.policy_tag());
                    log.line(format!("{what}: {}", describe(&resolved)));
                    check_settings(
                        log,
                        &what,
                        &resolved,
                        table,
                        &investigating(),
                        &ignored(scope, Some(Scope::User)),
                    )?;
                    check_eq(
                        log,
                        read(&resolved, &format!("{table}.proxy_silence.on_silence")),
                        Read {
                            value: Some(json!("investigate")),
                            constraint: None,
                        },
                        &format!("{what}: the user's investigation request stands"),
                    )?;
                }
            }
            Ok(())
        },
    );
}

/// A repository pinning the detector off (`enforced`) would mask the value
/// of every layer above it, the invoking user's own `--config` included,
/// before the floor saw it. The loader refuses an untrusted layer's pin on a
/// security-critical key and records the refusal, so the invoking user's
/// value is merged and read.
#[test]
fn silence_detection_key_scope_a_repository_pin_cannot_mask_the_invoking_users_value() {
    logged(
        "silence_detection_key_scope_a_repository_pin_cannot_mask_the_invoking_users_value",
        |log| {
            for table in TABLES {
                let pinned = format!("{table}.proxy_silence.enabled");
                let user = investigating_toml(table);
                let repo = format!("enforced = [\"{pinned}\"]\n\n{}", suppressing_toml(table));
                let cli_config = format!("[{table}.proxy_silence]\nenabled = true\n");
                let resolved = load(&Layers {
                    user: Some(&user),
                    repo: Some(&repo),
                    cli_config: Some(&cli_config),
                    ..Layers::default()
                })?;
                let what = format!("[{table}] user + pinning repo + --config");
                log.line(format!("{what}: {}", describe(&resolved)));
                check(
                    log,
                    resolved.provenance.refused_pins.contains(&RefusedPin {
                        key: pinned.clone(),
                        scope: Scope::Repo,
                        reason: PinRefusal::SecurityCritical,
                    }),
                    format!("{what}: the repository's pin on {pinned} is refused"),
                )?;
                check(
                    log,
                    !resolved.provenance.enforced.contains(&pinned),
                    format!("{what}: no pin on {pinned} is in force"),
                )?;
                check_eq(
                    log,
                    value_at(&resolved.json, &pinned).cloned(),
                    Some(json!(true)),
                    &format!("{what}: the merged {pinned} is the --config value"),
                )?;
                check_eq(
                    log,
                    read(&resolved, &pinned),
                    Read {
                        value: Some(json!(true)),
                        constraint: None,
                    },
                    &format!("{what}: {pinned}"),
                )?;
            }
            Ok(())
        },
    );
}

/// The layers a task's resolution adds to the host's
/// (`specs/Configuration.md` § "Per-task resolution") include the workspace
/// file. At any revision but the enrolled one it is untrusted, and it ranks
/// above the system file: it may not turn off the detection the system's
/// configuration asks for.
#[test]
fn silence_detection_key_scope_a_task_layer_cannot_switch_detection_off() {
    logged(
        "silence_detection_key_scope_a_task_layer_cannot_switch_detection_off",
        |log| {
            for table in TABLES {
                let system = investigating_toml(table);
                let hostile = suppressing_toml(table);
                let resolved = load(&Layers {
                    system: Some(&system),
                    workspace: Some((&hostile, false)),
                    ..Layers::default()
                })?;
                let what = format!("[{table}] system + workspace-file (not enrolled)");
                log.line(format!("{what}: {}", describe(&resolved)));
                check_settings(
                    log,
                    &what,
                    &resolved,
                    table,
                    &investigating(),
                    &ignored(Scope::WorkspaceFile, Some(Scope::System)),
                )?;
            }
            Ok(())
        },
    );
}

/// The settings have no safe direction: a repository turning detection *on*,
/// or making it more eager, would decide that the user's own investigation
/// runs for its sessions, which `on_silence`'s floor exists to stop. With no
/// trusted value, an untrusted one is ignored all the same, and each
/// setting's default applies.
#[test]
fn silence_detection_key_scope_an_untrusted_layer_cannot_turn_detection_on() {
    logged(
        "silence_detection_key_scope_an_untrusted_layer_cannot_turn_detection_on",
        |log| {
            for table in TABLES {
                let eager = format!(
                    "[{table}]\nenabled = true\n\n[{table}.proxy_silence]\nenabled = true\n\
                     threshold = \"1ms\"\nunattended_only = false\n"
                );
                let resolved = load(&Layers {
                    repo: Some(&eager),
                    ..Layers::default()
                })?;
                let what = format!("[{table}] repo alone");
                log.line(format!("{what}: {}", describe(&resolved)));
                check_settings(
                    log,
                    &what,
                    &resolved,
                    table,
                    &[None, None, None, None],
                    &ignored(Scope::Repo, None),
                )?;
            }
            Ok(())
        },
    );
}

/// The control: trusted layers keep the ordinary precedence among
/// themselves, and nothing they set is ignored. The user may turn their own
/// detection off; the user's file overrides the system's; the invoking
/// user's `--config` and command line rank above a repository; and the
/// layers `config_core::Scope::trust_tier` calls administratively authored
/// (the database layers and the workspace file at its enrolled revision) are
/// read like the user's file, because they may ask for an investigation
/// (`on_silence`) too.
#[test]
fn silence_detection_key_scope_trusted_layers_keep_their_precedence() {
    logged(
        "silence_detection_key_scope_trusted_layers_keep_their_precedence",
        |log| {
            for table in TABLES {
                let on = investigating_toml(table);
                let off = suppressing_toml(table);

                // 1. The user's own file turns detection off.
                let resolved = load(&Layers {
                    user: Some(&off),
                    ..Layers::default()
                })?;
                let what = format!("[{table}] user alone");
                log.line(format!("{what}: {}", describe(&resolved)));
                check_settings(log, &what, &resolved, table, &suppressing(), &None)?;

                // 2. The user's file overrides the system's.
                let resolved = load(&Layers {
                    system: Some(&on),
                    user: Some(&off),
                    ..Layers::default()
                })?;
                let what = format!("[{table}] system + user");
                log.line(format!("{what}: {}", describe(&resolved)));
                check_settings(log, &what, &resolved, table, &suppressing(), &None)?;

                // 3. The invoking user's --config, then command line, over a
                //    repository: each decides, and nothing is ignored.
                let resolved = load(&Layers {
                    repo: Some(&off),
                    cli_config: Some(&on),
                    ..Layers::default()
                })?;
                let what = format!("[{table}] repo + --config");
                log.line(format!("{what}: {}", describe(&resolved)));
                check_settings(log, &what, &resolved, table, &investigating(), &None)?;

                let resolved = load(&Layers {
                    repo: Some(&on),
                    flags: Some(suppressing_json(table)),
                    ..Layers::default()
                })?;
                let what = format!("[{table}] repo + command line");
                log.line(format!("{what}: {}", describe(&resolved)));
                check_settings(log, &what, &resolved, table, &suppressing(), &None)?;

                // 4. The administratively authored task layers: the workspace
                //    file at its enrolled revision over the system file, and
                //    the database repository layer over the user's file.
                let resolved = load(&Layers {
                    system: Some(&on),
                    workspace: Some((&off, true)),
                    ..Layers::default()
                })?;
                let what = format!("[{table}] system + workspace-file (enrolled)");
                log.line(format!("{what}: {}", describe(&resolved)));
                check_settings(log, &what, &resolved, table, &suppressing(), &None)?;

                let resolved = load(&Layers {
                    user: Some(&on),
                    injected: vec![(Scope::DbRepo, suppressing_json(table))],
                    ..Layers::default()
                })?;
                let what = format!("[{table}] user + db-repo");
                log.line(format!("{what}: {}", describe(&resolved)));
                check_settings(log, &what, &resolved, table, &suppressing(), &None)?;
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// The per-test log (AGENTS.md "Test writing guidelines").
// ---------------------------------------------------------------------------

/// One test's log: the full output goes to
/// `target/test-logs/ah-config-types/<test>-<pid>-<nanos>.log`; a passing test
/// prints nothing, and a failing one panics with only the log's path and size.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    /// Append one line.
    fn line(&mut self, text: impl AsRef<str>) {
        // A full disk must not turn a passing test into a failing one.
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

/// Run a test body with a unique log.
fn logged(name: &str, body: impl FnOnce(&mut TestLog) -> Result<(), String>) {
    let directory =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-config-types");
    std::fs::create_dir_all(&directory).expect("create the test log directory");
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let path = directory.join(format!("{name}-{}-{stamp}.log", std::process::id()));
    let file = File::options()
        .write(true)
        .create_new(true)
        .open(&path)
        .expect("create a unique test log");
    let mut log = TestLog { path, file };
    log.line(format!("test: {name}"));
    match body(&mut log) {
        Ok(()) => log.line("result: ok"),
        Err(message) => {
            log.line(format!("FAILED: {message}"));
            let size = std::fs::metadata(&log.path).map_or(0, |m| m.len());
            panic!("full log: {} ({size} bytes)", log.path.display());
        }
    }
}

/// `Err(message)` unless `condition` holds, logging the check either way.
fn check(log: &mut TestLog, condition: bool, message: impl Into<String>) -> Result<(), String> {
    let message = message.into();
    log.line(format!(
        "{} {message}",
        if condition { "ok" } else { "FAIL" }
    ));
    if condition { Ok(()) } else { Err(message) }
}

/// `Err` unless `actual == expected`, logging both sides either way.
fn check_eq<T: PartialEq + std::fmt::Debug>(
    log: &mut TestLog,
    actual: T,
    expected: T,
    what: &str,
) -> Result<(), String> {
    let held = actual == expected;
    let text = format!("{what}: actual {actual:?}, expected {expected:?}");
    log.line(format!("{} {text}", if held { "ok" } else { "FAIL" }));
    if held { Ok(()) } else { Err(text) }
}
